//! Files rebuilt from sequencing reads alone, with no pool directory or
//! catalog: what comes back from a sequencer after a pool was synthesized
//! from an order sheet (`nucle hardware order`).
//!
//! The archive header strands say which files the pool holds, with each
//! file's codec, size, strand counts, primer pair and the first bytes of its
//! hash ([`crate::header`]). The primer library is generated from a fixed
//! seed, so a fresh library holds the same pairs the writing pool gave its
//! files, and each pair picks its file's reads out of the rest, whichever
//! way they run and whatever adapters they have ([`nucle_index::locate`]). A
//! file's reads are then sorted by the strand they are of, decoded as
//! [`crate::syscall::NucleOS`] decodes them, and the result is kept only if
//! its hash matches the header's.
//!
//! How a read's strand is told depends on the codec:
//!
//! - A HEDGES strand carries its number, parity strands included.
//! - A ternary or Yin-Yang data strand starts with its number. A parity
//!   strand is a weighted sum of its stripe's data strands, so its first
//!   bases are the same sum of their numbers, whatever the file holds. That
//!   names it as well as a number would.
//! - A screened strand starts with the way it was written, one of 16
//!   ([`nucle_codec::screened`]). With that undone, one of `yin-yang-screened`
//!   has its number, parity strands included, and the parity of
//!   `ternary-screened` starts as that of ternary does.
//! - A Fountain droplet starts with its seed. Its place among the droplets
//!   follows only if every one of them was read, so the parity of a Fountain
//!   file helps against wrong strands and not against lost ones. Against
//!   those it has its spare droplets.

use crate::header::{evenly, merged, read_headers};
use crate::screened::Screened;
use crate::syscall::{MOST_PRIMER_PAIRS, PRIMER_LENGTH, PRIMER_SEED};
use nucle_codec::base::{DnaCodec, DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::bootstrap::{
    codec_name, ArchiveHeader, FileEntry, CODEC_FOUNTAIN, CODEC_HEDGES, CODEC_TERNARY, CODEC_TERNARY_SCREENED, CODEC_YINYANG, CODEC_YINYANG_SCREENED,
};
use nucle_codec::fountain::FountainCodec;
use nucle_codec::hedges::HedgesCodec;
use nucle_codec::screened::{ScreenedTernary, ScreenedYinYang};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::cluster::{cluster_reads, ClusterConfig};
use nucle_ecc::consensus::{build_consensus, build_consensus_with_length};
use nucle_ecc::hedges_strands::{hedges_codec_for, hedges_rebuild_data_strands, HEDGES_PER_READ_EXPANSIONS};
use nucle_ecc::parallel::{one_of_few, parallel_map};
use nucle_ecc::pipeline::{pack_bases, retry_decode_within, RetryLimit, StrandLayout, RETRY_WORK};
use nucle_ecc::realdata::edit_distance;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, MAX_PARITY};
use nucle_index::locate::{Located, Motif, PrimerSearch};
use nucle_index::primer::{PrimerLibrary, PrimerPair};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Reads tried one by one before deciding whether single reads decode, and
/// decoded at a time if they do. One that does not takes a hundred times as
/// long as one that does.
const HEDGES_TRIAL_READS: usize = 8;
const READS_AT_ONCE: usize = 256;

/// Reads of a cluster that take part in naming its strand, and clusters
/// named at a time.
const NAMING_READS: usize = 64;
const NAMING_AT_ONCE: usize = 16;

/// Reads of a file looked at first, for each strand it has and at least.
/// Sorting them by likeness compares many with many others, and 64 of a
/// strand are as many as its consensus uses. Those that start as one of the
/// file's strands does are taken before the others ([`Starts`]).
const READS_PER_STRAND: usize = 64;
const LEAST_READS: usize = 2_048;

/// How many times as many are looked at if those gave half the strands or
/// more, but not the file: some strands have far fewer reads than others.
const MORE_READS: usize = 4;

/// Clusters of a file's reads that are decoded, for each strand it has. Each
/// strand is one, and errors split some.
const CLUSTERS_PER_STRAND: usize = 4;

/// Bases to each Reed-Solomon symbol in files written now.
const BASES_PER_SYMBOL: usize = 4;

/// Primer pairs tried for a header that does not name its files' pairs, in
/// turns. A pool uses a new pair for every store and never one again, so its
/// files can have any that its number of stores has reached.
const PAIRS_TRIED: [usize; 3] = [64, 512, MOST_PAIRS_TRIED];
const MOST_PAIRS_TRIED: usize = 4_096;

/// Files a pair's reads are tried as before all others.
const LIKELIEST_FILES: usize = 3;

/// One file the header lists, and what became of it.
#[derive(Debug, Clone)]
pub struct RestoredFile {
    pub name: String,
    pub size: usize,
    pub codec: &'static str,
    /// Reads that carried the primer pair the file was found under.
    pub reads: usize,
    /// The file's bytes, when they decoded to the header's hash.
    pub bytes: Option<Vec<u8>>,
    /// Why there are no bytes.
    pub problem: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub reads: usize,
    /// Reads that have the outer primers, or one of them.
    pub reads_inside_flanks: usize,
    /// The header, or where the tube had several, the files of all of them.
    pub header: ArchiveHeader,
    /// Why other headers among the reads could not be read, whose files are
    /// not listed.
    pub header_problems: Vec<String>,
    pub files: Vec<RestoredFile>,
}

/// What reads hold inside one outer primer pair (`--flank`), in the
/// direction it was written, and how many reads have it. Of a read with one
/// of the sites, it is all that lies behind it: the files' own primers are
/// still to be found there. Reads with neither are dropped. With no pair,
/// the reads as they are.
pub fn inside_flanks<'a>(reads: &'a [DnaStrand], flanks: Option<&PrimerPair>) -> (Cow<'a, [DnaStrand]>, usize) {
    let Some(pair) = flanks else { return (Cow::Borrowed(reads), reads.len()) };
    let search = PrimerSearch::new([pair]).of_any_length();
    let found = parallel_map(reads, |read| search.locate(read));
    let with_site = found.iter().filter(|strands| !strands.is_empty()).count();
    (Cow::Owned(found.into_iter().flatten().map(|found| found.strand).collect()), with_site)
}

/// Rebuilds every file the reads' header strands list. `flanks`, when the
/// order carried one outer primer pair (`--flank`), is cut off each read
/// first; reads without it are dropped.
pub fn restore_from_reads(reads: &[DnaStrand], flanks: Option<&PrimerPair>) -> Result<RestoreReport, String> {
    restore_and_say(reads, flanks, &|_| {})
}

/// [`restore_from_reads`], which says what it is doing where that takes long:
/// when the header does not name the files' primer pairs.
pub fn restore_and_say(reads: &[DnaStrand], flanks: Option<&PrimerPair>, say: &dyn Fn(String)) -> Result<RestoreReport, String> {
    let (inner, reads_inside_flanks) = inside_flanks(reads, flanks);
    if inner.is_empty() {
        return Err(format!("none of the {} reads carried the primer sites given", reads.len()));
    }
    let (header, mut header_problems) = merged(read_headers(&inner));
    let Some(header) = header else {
        let why = header_problems.swap_remove(0);
        return Err(if flanks.is_some() { format!("{reads_inside_flanks} of {} reads have the primer sites given. In what they hold: {why}", reads.len()) } else { why });
    };

    let mut files: Vec<RestoredFile> = header
        .files
        .iter()
        .map(|entry| RestoredFile {
            name: entry.name.clone(),
            size: entry.size as usize,
            codec: codec_name(entry.codec),
            reads: 0,
            bytes: None,
            problem: match entry.impossible() {
                Some(why) => Some(format!("the header's counts for it cannot be right: {why}")),
                None if entry.primer.is_some_and(|pair| pair as usize >= MOST_PRIMER_PAIRS) => {
                    Some(format!("the header gives it primer pair {}, more than any pool has used", entry.primer.unwrap_or_default()))
                }
                None if entry.data_strands_needed().is_none() => Some(format!("the header gives it codec {}, which this version of NucleOS does not know", entry.codec)),
                None => None,
            },
        })
        .collect();

    // Files whose pair the header names.
    let mut named: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for i in (0..files.len()).filter(|&i| files[i].problem.is_none()) {
        if let Some(pair) = header.files[i].primer {
            named.entry(pair).or_default().push(i);
        }
    }
    if let Some((&last, _)) = named.last_key_value() {
        let library = library(last as usize + 1);
        let lengths = named.values().map(|files| files.iter().flat_map(|&i| strand_lengths(&header.files[i])).collect()).collect();
        let groups = reads_by_pair(&inner, named.keys().map(|&n| &library.primers[n as usize]), lengths);
        for (of_pair, group) in named.values().zip(&groups) {
            let tried = Tried::new(of_pair.iter().map(|&i| strand_count(&header.files[i])).max().unwrap_or(0));
            for &i in of_pair {
                files[i].reads = group.strands.len();
                match rebuild(group, &tried, &header.files[i], header.rs_parity as usize, RETRY_WORK) {
                    Ok(bytes) => files[i].bytes = Some(bytes),
                    Err(looked_at) => files[i].problem = Some(not_rebuilt(group.strands.len(), looked_at, &header.files[i])),
                }
            }
        }
    }

    // Older headers do not. The pair the writing pool gave a file is one of
    // the library's; the hash says which.
    let mut left: Vec<usize> = (0..files.len()).filter(|&i| files[i].problem.is_none() && files[i].bytes.is_none()).collect();
    let looks: BTreeMap<usize, Option<Looks>> = left.iter().map(|&i| (i, Looks::of(&header.files[i], header.files[i].data_strands_needed().unwrap_or(0), header.rs_parity as usize))).collect();
    let mut pairs_tried = 0;
    for pairs in PAIRS_TRIED {
        if left.is_empty() {
            break;
        }
        say(match pairs_tried {
            0 => format!("The header is of an earlier release and does not say which primers each file has. Trying the first {pairs} primer pairs for {} file(s).", left.len()),
            _ => format!("Trying primer pairs {} to {pairs} for the {} file(s) left.", pairs_tried + 1, left.len()),
        });
        let library = library(pairs);
        let lengths: Vec<usize> = left.iter().flat_map(|&i| strand_lengths(&header.files[i])).collect();
        let mut groups = reads_by_pair(&inner, &library.primers[pairs_tried..], vec![lengths; pairs - pairs_tried]);
        groups.retain(|group| !group.strands.is_empty());
        groups.sort_by_key(|group| std::cmp::Reverse(group.strands.len()));
        pairs_tried = pairs;
        let most_strands = left.iter().map(|&i| strand_count(&header.files[i])).max().unwrap_or(0);
        let mut groups: Vec<(FileReads, Tried)> = groups.into_iter().map(|group| (group, Tried::new(most_strands))).collect();
        // Any file against any pair, but of every pair first the few files
        // whose strands are most like its reads: there are fewer left then to
        // try the others with. Retries are for what is left after that.
        for (most, retries) in [(LIKELIEST_FILES, false), (usize::MAX, false), (usize::MAX, true)] {
            groups.retain(|(group, tried)| {
                let mut can_be: Vec<usize> = left.iter().copied().filter(|i| can_be(group, looks[i].as_ref())).collect();
                if can_be.len() > 1 && group.strands.len() <= LEAST_READS {
                    let lengths = strands_read(group, tried.all.clusters(group));
                    can_be.sort_by_key(|i| looks[i].as_ref().map_or(0, |looks| looks.unlike(&lengths)));
                }
                can_be.truncate(most);
                let work = if retries { RETRY_WORK / (left.len().max(1) * pairs_tried) as u64 } else { 0 };
                let found = can_be.into_iter().find_map(|i| Some((i, rebuild(group, tried, &header.files[i], header.rs_parity as usize, work).ok()?)));
                if let Some((i, bytes)) = &found {
                    files[*i].reads = group.strands.len();
                    files[*i].bytes = Some(bytes.clone());
                    left.retain(|other| other != i);
                }
                found.is_none()
            });
        }
    }
    for i in left {
        files[i].problem = Some(format!("none of the first {MOST_PAIRS_TRIED} primer pairs has reads that decode to the header's hash; the header does not say which pair is the file's"));
    }

    Ok(RestoreReport { reads: reads.len(), reads_inside_flanks, header, header_problems, files })
}

fn library(pairs: usize) -> PrimerLibrary {
    PrimerLibrary::generate(pairs, PRIMER_LENGTH, PRIMER_SEED)
}

fn not_rebuilt(reads: usize, looked_at: usize, entry: &FileEntry) -> String {
    let some = if looked_at < reads { format!(" ({looked_at} looked at)") } else { String::new() };
    match reads {
        0 => "no read has its primers".to_string(),
        reads => format!(
            "its {reads} reads{some} do not decode to the header's hash; it was written as {} data and {} parity strands",
            entry.data_strands, entry.parity_strands
        ),
    }
}

/// The lengths a file's strands were written with, or near enough to tell a
/// whole one by.
fn strand_lengths(entry: &FileEntry) -> Vec<usize> {
    let size = entry.size as usize;
    let data = entry.data_strands_needed().unwrap_or(1);
    let last = data.saturating_sub(1);
    let of = |codec: &dyn DnaCodec| -> Vec<usize> { [0, last].into_iter().filter_map(|i| codec.strand_length(size, i)).collect() };
    match entry.codec {
        CODEC_HEDGES => vec![hedges_codec_for(data, entry.parity_strands as usize).strand_len()],
        CODEC_TERNARY => of(&TernaryCodec::new(TernaryConfig::no_overlap())),
        CODEC_YINYANG => of(&YinYangCodec::new(YinYangConfig::default())),
        CODEC_YINYANG_SCREENED => vec![ScreenedYinYang::STRAND_BASES],
        CODEC_TERNARY_SCREENED => of(&ScreenedTernary::default()).into_iter().flat_map(|len| [len, ScreenedTernary::parity_bases(len)]).collect(),
        CODEC_FOUNTAIN => FountainCodec::default_codec().strand_length(size, 0).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// How many strands the header says a file has.
fn strand_count(entry: &FileEntry) -> usize {
    entry.data_strands as usize + entry.parity_strands as usize
}

/// A file's reads, primers removed.
#[derive(Clone, Default)]
struct FileReads {
    /// First those that had both the file's primers, then those that had one
    /// and the length, a few of which may be another file's.
    strands: Vec<DnaStrand>,
    certain: usize,
}

impl FileReads {
    /// The reads of one strand to vote with, `members` being those that seem
    /// to be of it. One that may be another file's has no say against those
    /// that are not: where there are any, it has to be like one of them.
    fn voters(&self, members: &[usize]) -> Vec<DnaStrand> {
        /// Certain reads looked at, and how much of a read may differ from
        /// one: two reads of one strand by far less, and two strands by more.
        const LOOKED_AT: usize = 4;
        const ALIKE: f64 = 0.3;
        let (certain, doubtful): (Vec<usize>, Vec<usize>) = members.iter().partition(|&&i| i < self.certain);
        let alike = |a: &DnaStrand, b: &DnaStrand| edit_distance(a.bases(), b.bases()) as f64 <= ALIKE * a.len() as f64;
        let belongs = |i: &usize| certain.is_empty() || certain.iter().take(LOOKED_AT).any(|&c| alike(&self.strands[c], &self.strands[*i]));
        certain.iter().chain(doubtful.iter().filter(|i| belongs(i))).map(|&i| self.strands[i].clone()).collect()
    }

    fn only_certain(&self) -> Self {
        Self { strands: self.strands[..self.certain].to_vec(), certain: self.certain }
    }

    /// `count` of them: of the `likely` ones and then of the others, evenly
    /// spaced.
    fn some(&self, count: usize, likely: &[bool]) -> Self {
        let (first, rest): (Vec<usize>, Vec<usize>) = (0..self.strands.len()).partition(|&i| likely.get(i).is_none_or(|&likely| likely));
        let of_first = count.min(first.len());
        let mut chosen: Vec<usize> = evenly(first.len(), of_first).map(|i| first[i]).collect();
        chosen.extend(evenly(rest.len(), count - of_first).map(|i| rest[i]));
        // The certain ones stay in front.
        chosen.sort_unstable();
        Self { certain: chosen.partition_point(|&i| i < self.certain), strands: chosen.into_iter().map(|i| self.strands[i].clone()).collect() }
    }
}

/// What was found out about a group of reads, which holds whichever file they
/// are tried as: of all of them, and of the certain ones alone.
struct Tried {
    /// The strands of the largest file they can be.
    strands: usize,
    all: Sorted,
    certain: Sorted,
}

type StrandCounts = (usize, usize, usize, SortedBy);

/// How reads were given to the strands of a HEDGES file.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SortedBy {
    Clusters,
    /// With clusters of several strands taken apart.
    Nearest,
    /// With the reads that are like no other.
    Single,
}

/// Reads that are alike, and the HEDGES strand their consensus says they are
/// of, or the read if it is one: its number and payload.
struct Named {
    strand: Option<(u32, Vec<u8>)>,
    members: Vec<usize>,
}

/// What was found out about some reads.
#[derive(Default)]
struct Sorted {
    /// Those of one strand each.
    clusters: OnceCell<Vec<Vec<usize>>>,
    /// Those of a HEDGES file that were decoded alone and in clusters, and
    /// which are like no other. What the consensus of the latter would be is
    /// found out last: most have too many errors, which takes the longest.
    /// Both if its strands are numbered with two bytes, and if with three.
    hedges_named: [OnceCell<(Vec<Named>, Vec<usize>)>; 2],
    hedges_single: [OnceCell<Vec<Named>>; 2],
    /// The data strands of a HEDGES file, if all came back, by how many there
    /// are of those, of parity strands, and of these for each stripe, and how
    /// the reads were sorted.
    hedges_strands: RefCell<HashMap<StrandCounts, Option<Vec<DnaStrand>>>>,
    /// The droplet each cluster is of a Fountain file's.
    droplets: OnceCell<Vec<Droplet>>,
    /// The strands of a file of another codec, as voted and corrected without
    /// retries: most sets of files have many that differ in none of what this
    /// depends on.
    voted: RefCell<HashMap<VotedAs, Voted>>,
}

/// A Fountain strand's seed and consensus, whether a read of it was certain,
/// and how many there were.
type Droplet = (u64, DnaStrand, bool, usize);

/// Codec, lengths of the data strands, parity per stripe, and how many data
/// strands the file can do without.
type VotedAs = (u8, Vec<usize>, usize, usize);

/// How many of a file's strands there are reads of, and every set of data
/// strands to try, with whether it is one of many ([`decode_right`]).
type Voted = (usize, Vec<(Vec<DnaStrand>, bool)>);

impl Tried {
    fn new(strands: usize) -> Self {
        Self { strands, all: Sorted::default(), certain: Sorted::default() }
    }
}

impl Sorted {
    fn clusters(&self, reads: &FileReads) -> &[Vec<usize>] {
        self.clusters.get_or_init(|| cluster_reads(&reads.strands, &ClusterConfig::fitted(&reads.strands)))
    }
}

/// The strands found by each of `pairs`' primers, whose files' strands have
/// these `lengths`.
fn reads_by_pair<'a>(reads: &[DnaStrand], pairs: impl IntoIterator<Item = &'a PrimerPair>, lengths: Vec<Vec<usize>>) -> Vec<FileReads> {
    let pairs: Vec<&PrimerPair> = pairs.into_iter().collect();
    let search = PrimerSearch::new(pairs.iter().copied()).of_lengths(lengths);
    let mut groups = vec![FileReads::default(); pairs.len()];
    let (certain, doubtful): (Vec<Located>, Vec<Located>) = parallel_map(reads, |read| search.locate(read)).into_iter().flatten().partition(|found| found.certain);
    for found in certain {
        groups[found.pair].strands.push(found.strand);
        groups[found.pair].certain += 1;
    }
    for found in doubtful {
        groups[found.pair].strands.push(found.strand);
    }
    groups
}

/// How a file's strands start, which depends on their numbers alone.
pub(crate) enum Starts {
    /// Up to 16 bases each, two bits to a base.
    Of { len: usize, starts: HashSet<u32> },
    /// A Fountain droplet's seed is one of the first after a fixed one.
    Seeds(std::ops::Range<u64>),
}

impl Starts {
    pub(crate) fn new<'a>(starts: impl Iterator<Item = &'a [Nucleotide]>, len: usize) -> Self {
        let len = len.min(16);
        Self::Of { len, starts: starts.map(|start| Self::packed(&start[..len])).collect() }
    }

    fn packed(bases: &[Nucleotide]) -> u32 {
        bases.iter().fold(0, |bits, base| bits << 2 | u32::from(base.to_bits()))
    }

    /// Whether a read starts as one of the strands, with one error at most.
    pub(crate) fn fit(&self, read: &DnaStrand) -> bool {
        let (len, starts) = match self {
            Self::Of { len, starts } => (*len, starts),
            Self::Seeds(seeds) => return FountainCodec::seed_of(read).is_some_and(|seed| seeds.contains(&seed)),
        };
        let bases = read.bases();
        if bases.len() <= len {
            return false;
        }
        let has = |start: u32| starts.contains(&start);
        let start = Self::packed(&bases[..len]);
        // The first `at` bases as they are, and `rest` after `base`.
        let changed = |at: usize, base: u32, rest: &[Nucleotide]| {
            let rest = &rest[..len - at - 1];
            has((Self::packed(&bases[..at]) << 2 | base).checked_shl(2 * rest.len() as u32).unwrap_or(0) | Self::packed(rest))
        };
        has(start)
            || (0..len).any(|at| {
                // A base read as another, or lost, or gained.
                (0..4).any(|base| changed(at, base, &bases[at + 1..]) || changed(at, base, &bases[at..])) || {
                    let kept = [&bases[..at], &bases[at + 1..=len]].concat();
                    has(Self::packed(&kept))
                }
            })
    }
}

/// Whether a group of reads can be of a file whose strands have these starts:
/// if one read in 8 starts like one. Half of the reads of a file do at one
/// error in 10 bases. The seed a Fountain strand starts with is too long for
/// that.
fn can_be(reads: &FileReads, looks: Option<&Looks>) -> bool {
    const LOOKED_AT: usize = 32;
    let Some(starts @ Starts::Of { .. }) = looks.map(|looks| &looks.starts) else { return true };
    let count = reads.strands.len().min(LOOKED_AT);
    let fit = evenly(reads.strands.len(), count).filter(|&i| starts.fit(&reads.strands[i])).count();
    fit > 0 && 8 * fit >= count
}

/// How long the strands are that reads are of, by the middle one of each
/// cluster of two or more, the longest first.
fn strands_read(reads: &FileReads, clusters: &[Vec<usize>]) -> Vec<usize> {
    let middle = |cluster: &Vec<usize>| {
        let mut lengths: Vec<usize> = cluster.iter().map(|&i| reads.strands[i].len()).collect();
        lengths.sort_unstable();
        lengths[lengths.len() / 2]
    };
    let mut lengths: Vec<usize> = clusters.iter().filter(|cluster| cluster.len() > 1).map(middle).collect();
    lengths.sort_unstable_by_key(|&len| std::cmp::Reverse(len));
    lengths
}

/// What can be told of a file's strands from the header alone.
struct Looks {
    starts: Starts,
    /// Of data and parity strands, the longest first.
    lengths: Vec<usize>,
}

impl Looks {
    fn of(entry: &FileEntry, data: usize, header_parity: usize) -> Option<Self> {
        let numbered = |codec: &dyn DnaCodec, number_bases: &dyn Fn(usize) -> Option<Vec<Nucleotide>>| {
            let lengths: Vec<usize> = (0..data).map(|i| codec.strand_length(entry.size as usize, i)).collect::<Option<_>>()?;
            let numbers: Vec<Vec<Nucleotide>> = (0..data).map(number_bases).collect::<Option<_>>()?;
            let slots = Slots::new(&numbers, &lengths, *parity_per_stripe(entry, data, header_parity).first()?);
            Some((Starts::new(slots.by_start.keys().map(Vec::as_slice), slots.start_len), slots.lengths))
        };
        let (starts, mut lengths) = match entry.codec {
            CODEC_HEDGES => {
                // The number comes first, at a base for each of its bits. Of
                // one of three bytes, 256 in a row have the first 16 bits in
                // common.
                let strands = data + hedges_parity(entry, data);
                let codec = hedges_codec_for(data, strands - data);
                let alike = if codec.index_bytes() > 2 { 256 } else { 1 };
                let starts: Vec<DnaStrand> = (0..strands).step_by(alike).map(|i| codec.strand_for(i as u32, &[])).collect();
                (Starts::new(starts.iter().map(DnaStrand::bases), 16), vec![codec.strand_len(); strands])
            }
            CODEC_TERNARY => {
                let codec = TernaryCodec::new(TernaryConfig::no_overlap());
                numbered(&codec, &|i| codec.number_bases(i).ok())?
            }
            CODEC_YINYANG => {
                let codec = YinYangCodec::new(YinYangConfig::default());
                numbered(&codec, &|i| codec.number_bases(i).ok())?
            }
            CODEC_YINYANG_SCREENED => {
                let strands = (data + entry.parity_strands as usize).min(ScreenedYinYang::MAX_STRANDS);
                let starts: Vec<Vec<Nucleotide>> = (0..strands).flat_map(ScreenedYinYang::starts).collect();
                (Starts::new(starts.iter().map(Vec::as_slice), ScreenedYinYang::START_BASES), vec![ScreenedYinYang::STRAND_BASES; strands])
            }
            CODEC_TERNARY_SCREENED => {
                let slots = screened_ternary_slots(entry.size as usize, data, *parity_per_stripe(entry, data, header_parity).first()?)?;
                let of_data = slots.by_start.iter().filter(|(_, slots)| slots.iter().any(|&slot| slot < data)).map(|(start, _)| start.clone());
                let of_parity = slots.by_start.iter().filter(|(_, slots)| slots.iter().any(|&slot| slot >= data));
                let starts: Vec<Vec<Nucleotide>> = of_data.chain(of_parity.flat_map(|(start, _)| ScreenedTernary::parity_starts(start, slots.start_len))).collect();
                (Starts::new(starts.iter().map(Vec::as_slice), slots.start_len), slots.lengths)
            }
            CODEC_FOUNTAIN => {
                let len = FountainCodec::default_codec().strand_length(entry.size as usize, 0)?;
                (Starts::Seeds(droplet_seeds(data)), vec![len; strand_count(entry)])
            }
            _ => return None,
        };
        lengths.sort_unstable_by_key(|&len| std::cmp::Reverse(len));
        Some(Self { starts, lengths })
    }

    /// How far strands that were read are from being these, in bases. One
    /// too many or too few counts as much as a length that is off by a third:
    /// some are not read, and noise makes two clusters of one now and then.
    fn unlike(&self, read: &[usize]) -> usize {
        const ONE_MORE_OR_LESS: usize = 50;
        let off: usize = self.lengths.iter().zip(read).map(|(len, read)| len.abs_diff(*read)).sum();
        off + ONE_MORE_OR_LESS * self.lengths.len().abs_diff(read.len())
    }
}

/// The seeds a file of `droplets` droplets can have, with room for the many
/// that are passed over because their strand would be hard to make. A strand
/// of parity, or one that was read wrong, starts with a number far past the
/// last.
fn droplet_seeds(droplets: usize) -> std::ops::Range<u64> {
    const SEEDS_PER_DROPLET: u64 = 100_000_000;
    let first = FountainCodec::default_codec().config().seed;
    first..first + SEEDS_PER_DROPLET * (droplets as u64 + 1)
}

/// A file from its reads, if they decode to its hash, or how many of them
/// were looked at. The entry must have passed [`FileEntry::impossible`]: its
/// counts are allocated for. `work` is for decoding it again with other
/// strands left out ([`RetryLimit`]).
fn rebuild(reads: &FileReads, tried: &Tried, entry: &FileEntry, header_parity: usize, work: u64) -> Result<Vec<u8>, usize> {
    // The size gives the data strands; a header that kept 16 bits can have
    // cut the count itself by one. Only Fountain's is open.
    let data = match entry.codec {
        CODEC_FOUNTAIN => entry.data_strands as usize,
        _ => entry.data_strands_needed().ok_or(0usize)?,
    };
    let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
    let yin_yang = YinYangCodec::new(YinYangConfig::default());
    // The file, or how many of its strands there are reads of.
    let from = |reads: &FileReads, sorted: &Sorted| -> Result<Vec<u8>, usize> {
        if reads.strands.is_empty() {
            return Err(0);
        }
        match entry.codec {
            CODEC_HEDGES => rebuild_hedges(reads, (sorted, tried.strands), entry, data, (header_parity, work)),
            CODEC_TERNARY => rebuild_numbered((reads, sorted), entry, data, (header_parity, work), &ternary, |i| ternary.number_bases(i).ok()),
            CODEC_YINYANG => rebuild_numbered((reads, sorted), entry, data, (header_parity, work), &yin_yang, |i| yin_yang.number_bases(i).ok()),
            CODEC_YINYANG_SCREENED => rebuild_screened((reads, sorted), entry, data, (header_parity, work), Screened::YinYang),
            CODEC_TERNARY_SCREENED => rebuild_screened((reads, sorted), entry, data, (header_parity, work), Screened::Ternary),
            CODEC_FOUNTAIN => rebuild_fountain((reads, sorted), entry, data, header_parity, work),
            _ => Err(0),
        }
    };
    let strands = data + entry.parity_strands as usize;
    let first = LEAST_READS.max(strands.saturating_mul(READS_PER_STRAND)).min(reads.strands.len());
    let looks = if first < reads.strands.len() { Looks::of(entry, data, header_parity) } else { None };
    let likely = looks.map_or_else(Vec::new, |looks| parallel_map(&reads.strands, |read| looks.starts.fit(read)));
    // The likely ones alone, if there are some for each strand; then with
    // others.
    let only_likely = likely.iter().filter(|&&likely| likely).count().min(first);
    let mut sizes = vec![only_likely, first, first.saturating_mul(MORE_READS).min(reads.strands.len())];
    sizes.retain(|&size| size >= first || size >= 2 * strands);
    sizes.dedup();
    let mut looked_at = 0;
    for size in sizes {
        looked_at = size;
        let some = reads.some(size, &likely);
        // Of a selection, nothing holds for another file's.
        let selected = Tried::new(tried.strands);
        let tried = if size == reads.strands.len() { tried } else { &selected };
        let named = match from(&some, &tried.all) {
            Ok(bytes) => return Ok(bytes),
            Err(named) => named,
        };
        if some.certain < some.strands.len() {
            if let Ok(bytes) = from(&some.only_certain(), &tried.certain) {
                return Ok(bytes);
            }
        }
        if 2 * named < strands {
            break;
        }
    }
    Err(looked_at)
}

/// The file that `strands` decode to, if it has the hash the header gives.
/// `many` sets of strands are being tried, or this is worth more time
/// ([`DnaCodec::decode_right`]).
fn decode_right(codec: &dyn DnaCodec, strands: Vec<DnaStrand>, many: bool, entry: &FileEntry) -> Option<Vec<u8>> {
    let strands = StrandCollection::from_strands(strands, entry.size as usize);
    codec.decode_right(&strands, many, &|bytes| is_the_file(bytes, entry))
}

fn is_the_file(bytes: &[u8], entry: &FileEntry) -> bool {
    Sha256::digest(bytes)[..4] == entry.hash_prefix
}

/// Every parity per stripe that gives a file of `data` strands the parity
/// the header says it has. A header that names it leaves one; the others
/// keep the largest of any file, which goes first.
fn parity_per_stripe(entry: &FileEntry, data: usize, header_parity: usize) -> Vec<usize> {
    let parity = entry.parity_strands as usize;
    let gives_parity = |&p: &usize| parity > 0 && ReedSolomon::new(RsConfig::new(p)).parity_strands_for(data) == parity;
    if let Some(named) = entry.rs_parity.map(usize::from).filter(gives_parity) {
        return vec![named];
    }
    let mut per_stripe: Vec<usize> = (1..=MAX_PARITY).rev().filter(gives_parity).collect();
    if let Some(at) = per_stripe.iter().position(|&p| p == header_parity) {
        per_stripe[..=at].rotate_right(1);
    }
    // With no parity, or a count no stripe gives, the data strands alone.
    if per_stripe.is_empty() {
        per_stripe.push(0);
    }
    per_stripe
}

/// The parity strands of a HEDGES file that are of use: none, if there are
/// more than its stripes have room for.
fn hedges_parity(entry: &FileEntry, data: usize) -> usize {
    Some(entry.parity_strands as usize).filter(|&parity| parity <= data.saturating_mul(MAX_PARITY)).unwrap_or(0)
}

/// A HEDGES file. Every read names its strand's index; reads are sorted by
/// it, voted as the pool's own read path votes them, and Reed-Solomon fills
/// the gaps. All but the last step is the same for any file with as many
/// strands.
fn rebuild_hedges(reads: &FileReads, (sorted, most_strands): (&Sorted, usize), entry: &FileEntry, data: usize, (header_parity, work): (usize, u64)) -> Result<Vec<u8>, usize> {
    let parity = hedges_parity(entry, data);
    // As many strands have to be there as there are of data, whichever.
    if reads.strands.len() < data {
        return Err(reads.strands.len());
    }
    let codec = hedges_codec_for(data, parity);
    let wide = usize::from(codec.index_bytes() > 2);
    let (named, single) = sorted.hedges_named[wide].get_or_init(|| hedges_named(reads, &codec, most_strands));
    let place = |by_index: &mut Vec<Vec<usize>>, named: &[Named]| {
        for Named { strand, members } in named {
            if let Some(slot) = strand.as_ref().and_then(|(index, _)| by_index.get_mut(*index as usize)) {
                slot.extend_from_slice(members);
            }
        }
        by_index.iter().filter(|members| !members.is_empty()).count()
    };
    let decode = |by_index: &[Vec<usize>], parity_per_stripe: usize| -> Option<Vec<DnaStrand>> {
        let by_index: Vec<Vec<DnaStrand>> = parallel_map(by_index, |members| reads.voters(members));
        let (data_groups, parity_groups) = by_index.split_at(data);
        hedges_rebuild_data_strands(data_groups, parity_groups, parity_per_stripe).strands.into_iter().map(|strand| strand.map(Cow::into_owned)).collect()
    };
    let per_stripe = parity_per_stripe(entry, data, header_parity);
    // `sort` gives the reads of each strand, and is asked once for all files
    // with as many strands.
    let restore = |by: SortedBy, sort: &dyn Fn() -> Option<Vec<Vec<usize>>>| {
        let mut known = sorted.hedges_strands.borrow_mut();
        per_stripe.iter().find_map(|&p| {
            let strands = known.entry((data, parity, p, by)).or_insert_with(|| decode(&sort()?, p));
            decode_right(&codec, strands.clone()?, false, entry)
        })
    };
    let mut by_index: Vec<Vec<usize>> = vec![Vec::new(); data + parity];
    let mut count = place(&mut by_index, named);
    if let Some(bytes) = (count >= data).then(|| restore(SortedBy::Clusters, &|| Some(by_index.clone()))).flatten() {
        return Ok(bytes);
    }
    // Not on the first look at which file a pair's reads are.
    if work == 0 {
        return Err(count);
    }
    if let Some(bytes) = restore(SortedBy::Nearest, &|| hedges_told_apart(reads, named, &codec, data + parity)) {
        return Ok(bytes);
    }
    let single = sorted.hedges_single[wide].get_or_init(|| name_clusters(reads, &codec, single.iter().map(|&i| vec![i]).collect(), most_strands));
    count = place(&mut by_index, single);
    if let Some(bytes) = (count >= data).then(|| restore(SortedBy::Single, &|| Some(by_index.clone()))).flatten() {
        return Ok(bytes);
    }
    Err(count)
}

/// The reads of each of a HEDGES file's `strands`, where some strands were
/// taken for one. Those with the same payload differ only in the bases of
/// their number, of the 12 bits after it and of the checksum at the end, by
/// as few as 3 of 152, and nanopore reads of one strand by more. All strands
/// of a file of up to 16 bytes are like that, parity included, and so are
/// those of blocks that repeat. `None` if no strand has much more than its
/// share of the reads.
fn hedges_told_apart(reads: &FileReads, named: &[Named], codec: &HedgesCodec, strands: usize) -> Option<Vec<Vec<usize>>> {
    /// Times the reads are given to the strands and these are voted.
    const ROUNDS: usize = 3;
    let (heaps, others): (Vec<&Named>, Vec<&Named>) = named.iter().partition(|strand| is_heap(&strand.members, reads, strands));
    if heaps.is_empty() {
        return None;
    }
    let mut by_index: Vec<Vec<usize>> = vec![Vec::new(); strands];
    for Named { strand, members } in others {
        if let Some(slot) = strand.as_ref().and_then(|(index, _)| by_index.get_mut(*index as usize)) {
            slot.extend_from_slice(members);
        }
    }
    let vote = |members: &[usize]| {
        let group = reads.voters(members);
        build_consensus_with_length(&group[..group.len().min(NAMING_READS)], codec.strand_len())
    };
    for heap in heaps {
        // The payload is much the same in all, so it says what the strand of
        // each number looks like. A read is of the one it is nearest to.
        let payload = match &heap.strand {
            Some((_, payload)) => Some(payload.clone()),
            None => vote(&heap.members).and_then(|voted| one_of_few(|| codec.likeliest_payload(&voted.sequence, &voted.confidence))),
        };
        let Some(payload) = payload else { continue };
        let mut payloads: Vec<Vec<u8>> = vec![payload.clone(); strands];
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for _ in 0..ROUNDS {
            let written: Vec<DnaStrand> = (0..).zip(&payloads).map(|(index, payload)| codec.strand_for(index, payload)).collect();
            groups = by_nearest(reads, &heap.members, &written)?;
            let voted: Vec<Option<Vec<u8>>> = parallel_map(&groups, |members| {
                let voted = vote(members)?;
                one_of_few(|| codec.decode_consensus(&voted.sequence, &voted.confidence)).map(|(_, payload)| payload)
            });
            let mut votes: HashMap<&Vec<u8>, usize> = HashMap::new();
            for (payload, members) in voted.iter().zip(&groups).filter_map(|(payload, members)| Some((payload.as_ref()?, members))) {
                *votes.entry(payload).or_default() += members.len();
            }
            let most = votes.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))).map_or(&payload, |(payload, _)| payload).clone();
            payloads = voted.into_iter().map(|payload| payload.unwrap_or_else(|| most.clone())).collect();
        }
        for (slot, members) in by_index.iter_mut().zip(groups) {
            slot.extend(members);
        }
    }
    Some(by_index)
}

/// Whether reads taken for those of one strand are many more than its share
/// of the reads of so many.
fn is_heap(members: &[usize], reads: &FileReads, strands: usize) -> bool {
    2 * members.len() > 3 * reads.strands.len().div_ceil(strands.max(1))
}

/// Reads times strands compared at most to take a heap apart, half a minute's
/// work of one core: 10 reads of each of 2,500 strands, or 40 KB of zeros.
const MOST_COMPARED: usize = 1 << 26;

/// The groups that `members` make if each read goes to the one of `strands`
/// whose ends are nearest to its own, or `None` if that takes too long.
fn by_nearest(reads: &FileReads, members: &[usize], strands: &[DnaStrand]) -> Option<Vec<Vec<usize>>> {
    if members.len().saturating_mul(strands.len()) > MOST_COMPARED {
        return None;
    }
    let ends: Vec<Ends> = strands.iter().map(Ends::of).collect();
    let nearest = parallel_map(members, |&i| ends.iter().enumerate().min_by_key(|(_, ends)| ends.errors(&reads.strands[i])).map(|(at, _)| at));
    let mut groups = vec![Vec::new(); strands.len()];
    for (&i, at) in members.iter().zip(nearest) {
        if let Some(at) = at {
            groups[at].push(i);
        }
    }
    Some(groups)
}

/// What a strand's number shows in: its first bases, and in HEDGES strands
/// the last, a checksum.
struct Ends {
    first: Motif,
    last: Motif,
}

impl Ends {
    const FIRST: usize = 48;
    const LAST: usize = 24;

    fn of(strand: &DnaStrand) -> Self {
        let bases = strand.bases();
        let motif = |bases: &[Nucleotide]| Motif::new(&DnaStrand::new(bases.to_vec()), bases.len());
        Self { first: motif(&bases[..bases.len().min(Self::FIRST)]), last: motif(&bases[bases.len().saturating_sub(Self::LAST)..]) }
    }

    /// Edits between these and a read's, and how far off its ends they are: in
    /// strands that repeat a few bases, one number's look like another's a
    /// little further on.
    fn errors(&self, read: &DnaStrand) -> usize {
        const SLACK: usize = 8;
        let bases = read.bases();
        let start = &bases[..bases.len().min(Self::FIRST + SLACK)];
        let first = self.first.starts(start).map(|(at, errors)| errors + at).min().unwrap_or(Self::FIRST);
        let end = &bases[bases.len().saturating_sub(Self::LAST + SLACK)..];
        let place = end.len().saturating_sub(Self::LAST);
        let last = self.last.starts(end).map(|(at, errors)| errors + at.abs_diff(place)).min().unwrap_or(Self::LAST);
        first + last
    }
}

/// Which reads of a HEDGES file of up to `most_strands` strands are of which
/// strand, as `codec` numbers them, and those that are like no other.
fn hedges_named(reads: &FileReads, codec: &HedgesCodec, most_strands: usize) -> (Vec<Named>, Vec<usize>) {
    let indexer = codec.with_expansions(HEDGES_PER_READ_EXPANSIONS);
    let mut found: Vec<Named> = Vec::new();
    // Single reads name their index when the channel is clean enough; a
    // trial of the first few says whether it is, and so do those of each
    // batch. Otherwise, and for any read that does not decode, reads are
    // clustered and each cluster's consensus names the index for all its
    // reads.
    let strands = &reads.strands;
    let trial = strands.len().min(HEDGES_TRIAL_READS);
    let decoded_in_trial = strands[..trial].iter().filter(|r| indexer.decode_read(r).is_some()).count();
    let mut unplaced: Vec<usize> = Vec::new();
    let mut one_by_one = decoded_in_trial * 4 >= trial;
    for batch in (0..strands.len()).collect::<Vec<_>>().chunks(READS_AT_ONCE) {
        if !one_by_one {
            unplaced.extend(batch);
            continue;
        }
        let decoded = parallel_map(batch, |&i| indexer.decode_read(&strands[i]));
        one_by_one = 4 * decoded.iter().flatten().count() >= batch.len();
        for (&i, decoded) in batch.iter().zip(decoded) {
            match decoded {
                Some(strand) => found.push(Named { strand: Some(strand), members: vec![i] }),
                None => unplaced.push(i),
            }
        }
    }
    let left: Vec<DnaStrand> = unplaced.iter().map(|&i| strands[i].clone()).collect();
    let clusters = cluster_reads(&left, &ClusterConfig::fitted(&left)).into_iter().map(|cluster| cluster.into_iter().map(|i| unplaced[i]).collect::<Vec<_>>());
    let (clusters, single): (Vec<_>, Vec<_>) = clusters.partition(|cluster| cluster.len() > 1);
    found.extend(name_clusters(reads, codec, clusters, most_strands));
    (found, single.concat())
}

/// Which strands of a HEDGES file of up to `most_strands` clusters of reads
/// are of, given with the largest first. A consensus that is no strand of the
/// file's takes the longest to decode, so when there is no other for a while,
/// that is all of them.
fn name_clusters(reads: &FileReads, codec: &HedgesCodec, mut clusters: Vec<Vec<usize>>, most_strands: usize) -> Vec<Named> {
    clusters.truncate(CLUSTERS_PER_STRAND * most_strands + NAMING_AT_ONCE);
    let mut found = Vec::new();
    for clusters in clusters.chunks(NAMING_AT_ONCE) {
        let named = parallel_map(clusters, |members| {
            let group = reads.voters(members);
            let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], codec.strand_len());
            let strand = consensus.and_then(|consensus| one_of_few(|| codec.decode_consensus(&consensus.sequence, &consensus.confidence)));
            Named { strand, members: members.clone() }
        });
        let none = named.iter().all(|cluster| cluster.strand.is_none());
        found.extend(named);
        if none {
            break;
        }
    }
    found
}

/// A file whose data strands start with their number, as `number_bases`
/// gives it.
fn rebuild_numbered(
    (reads, sorted): (&FileReads, &Sorted),
    entry: &FileEntry,
    data: usize,
    (header_parity, work): (usize, u64),
    codec: &dyn DnaCodec,
    number_bases: impl Fn(usize) -> Option<Vec<Nucleotide>>,
) -> Result<Vec<u8>, usize> {
    let size = entry.size as usize;
    let lengths: Vec<usize> = (0..data).map(|i| codec.strand_length(size, i)).collect::<Option<_>>().ok_or(0usize)?;
    let numbers: Vec<Vec<Nucleotide>> = (0..data).map(number_bases).collect::<Option<_>>().ok_or(0usize)?;
    let clusters = sorted.clusters(reads);
    let mut named = 0;
    let restored = parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
        let (count, restored) = decode_slots((reads, sorted, clusters), (&numbers, &lengths, p), codec, entry, work);
        named = named.max(count);
        restored
    });
    restored.ok_or(named)
}

/// A file whose strands were written in one of several ways, which is undone
/// before anything else is read from them.
fn rebuild_screened((reads, sorted): (&FileReads, &Sorted), entry: &FileEntry, data: usize, (header_parity, work): (usize, u64), screened: Screened) -> Result<Vec<u8>, usize> {
    let size = entry.size as usize;
    let clusters = sorted.clusters(reads);
    let mut named = 0;
    let restored = parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
        let slots = match screened {
            Screened::YinYang => None,
            Screened::Ternary => Some(screened_ternary_slots(size, data, p)?),
        };
        let mut restore = |shared_out: bool| {
            let (data_groups, parity_groups) = match &slots {
                None => {
                    let strands = data + if p == 0 { 0 } else { entry.parity_strands as usize };
                    let number = |strand: &DnaStrand| Some(vec![ScreenedYinYang::read(strand)?.0]);
                    sort_by_strand(reads, clusters, &vec![ScreenedYinYang::STRAND_BASES; strands], data, shared_out, number)
                }
                Some(slots) => sort_by_strand(reads, clusters, &slots.lengths, data, shared_out, |strand| {
                    let undone = ScreenedTernary::read_parity(strand)?;
                    let as_data = slots.starting_as(strand).into_iter().flatten().filter(|&&slot| slot < data);
                    let as_parity = slots.starting_as(&undone).into_iter().flatten().filter(|&&slot| slot >= data);
                    Some(as_data.chain(as_parity).copied().collect())
                }),
            };
            let count = data_groups.iter().chain(&parity_groups).filter(|group| !group.is_empty()).count();
            named = named.max(count);
            if count < data {
                return None;
            }
            let limit = RetryLimit { work, per_check: 1_000 * data as u64, spare: 0 };
            screened.read((&data_groups, &parity_groups), size, p, limit, &|bytes| is_the_file(bytes, entry)).1
        };
        let repeats = slots.as_ref().is_some_and(|slots| slots.by_start.values().any(|same| same.iter().filter(|&&slot| slot >= data).count() > 1));
        restore(false).or_else(|| if repeats && work > 0 { restore(true) } else { None })
    });
    restored.ok_or(named)
}

/// How the strands of a `ternary-screened` file start, parity with its choice
/// undone, and the lengths they were written with.
fn screened_ternary_slots(size: usize, data: usize, parity_per_stripe: usize) -> Option<Slots> {
    let codec = ScreenedTernary::data();
    let numbers: Vec<Vec<Nucleotide>> = (0..data).map(|i| codec.number_bases(i).ok()).collect::<Option<_>>()?;
    let lengths: Vec<usize> = (0..data).map(|i| codec.strand_length(size, i)).collect::<Option<_>>()?;
    let mut slots = Slots::new(&numbers, &lengths, parity_per_stripe);
    slots.lengths[data..].iter_mut().for_each(|len| *len = ScreenedTernary::parity_bases(*len));
    Some(slots)
}

/// A Fountain file, whose droplets start with their seed.
fn rebuild_fountain((reads, sorted): (&FileReads, &Sorted), entry: &FileEntry, data: usize, header_parity: usize, work: u64) -> Result<Vec<u8>, usize> {
    let codec = FountainCodec::default_codec();
    let (size, seeds) = (entry.size as usize, droplet_seeds(data));
    let len = codec.strand_length(size, 0).ok_or(0usize)?;
    let clusters = sorted.clusters(reads);
    let named = sorted.droplets.get_or_init(|| {
        let name = |cluster: &Vec<usize>| {
            let group = reads.voters(cluster);
            let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?;
            Some((FountainCodec::seed_of(&consensus.sequence)?, consensus.sequence, cluster.iter().any(|&i| i < reads.certain), group.len()))
        };
        parallel_map(clusters, name).into_iter().flatten().collect()
    });
    // How many reads each droplet has, and its consensus: of two clusters
    // that give one seed, the one with reads that are certain, or the first.
    let mut droplets: BTreeMap<u64, usize> = BTreeMap::new();
    let mut votes: HashMap<u64, (bool, DnaStrand)> = HashMap::new();
    for (seed, consensus, certain, group) in named.iter().filter(|(seed, ..)| seeds.contains(seed)).cloned() {
        *droplets.entry(seed).or_default() += group;
        let vote = votes.entry(seed).or_insert((certain, consensus.clone()));
        if certain && !vote.0 {
            *vote = (certain, consensus);
        }
    }

    // The droplets were written in the order of their seeds, so with all of
    // them here each one's place is known, and the parity strands' with it.
    if droplets.len() == data {
        let numbers: Vec<Vec<Nucleotide>> = droplets.keys().map(|seed| votes[seed].1.bases()[..32].to_vec()).collect();
        let lengths = vec![len; data];
        let restored = parity_per_stripe(entry, data, header_parity)
            .into_iter()
            .find_map(|p| decode_slots((reads, sorted, clusters), (&numbers, &lengths, p), &codec, entry, work).1);
        if let Some(bytes) = restored {
            return Ok(bytes);
        }
    }

    // Without some, the rest are enough if they are right. Solving takes the
    // droplets in order, so those with the most reads go first, and those
    // with the fewest are left out one after the other.
    const LEFT_OUT: usize = 64;
    let mut by_support: Vec<(&u64, &usize)> = droplets.iter().collect();
    by_support.sort_by_key(|&(_, reads)| std::cmp::Reverse(reads));
    let mut strands: Vec<DnaStrand> = by_support.iter().map(|(seed, _)| votes[*seed].1.clone()).collect();
    for left_out in 0..=LEFT_OUT {
        if strands.len() < codec.segment_count(size) {
            break;
        }
        if let Some(bytes) = decode_right(&codec, strands.clone(), left_out > 0, entry) {
            return Ok(bytes);
        }
        strands.pop();
    }
    // The parity strands have no seed to be counted by.
    Err(droplets.len() + entry.parity_strands as usize)
}

/// Sorts reads by the strands of a file, given by how they start and how long
/// they are, votes and corrects these as a pool's own are, and decodes the
/// file. Also how many of the strands there are reads of. What is found
/// without `work` for retries is kept for other files with such strands.
fn decode_slots(
    (reads, sorted, clusters): (&FileReads, &Sorted, &[Vec<usize>]),
    (numbers, lengths, parity_per_stripe): (&[Vec<Nucleotide>], &[usize], usize),
    codec: &dyn DnaCodec,
    entry: &FileEntry,
    work: u64,
) -> (usize, Option<Vec<u8>>) {
    let strands = lengths.len() as u64;
    // What decoding and hashing the file takes, as for the pool's own reads.
    let per_check = if entry.codec == CODEC_FOUNTAIN { 1_500 * strands + strands * strands } else { 1_000 * strands };
    let spare = lengths.len() - codec.strands_needed(entry.size as usize, lengths.len());
    let slots = Slots::new(numbers, lengths, parity_per_stripe);
    let vote = |clusters: &[Vec<usize>], shared_out: bool, accept: &mut dyn FnMut(Vec<DnaStrand>, bool) -> bool| {
        let (data_groups, parity_groups) = slots.sort(reads, clusters, shared_out);
        let count = data_groups.iter().chain(&parity_groups).filter(|group| !group.is_empty()).count();
        if count >= lengths.len() {
            let limit = RetryLimit { work, per_check, spare };
            let layout = StrandLayout::new(RsConfig::new(parity_per_stripe).with_bases_per_symbol(BASES_PER_SYMBOL), lengths);
            retry_decode_within(&data_groups, &parity_groups, layout, limit, |strands, many| {
                accept(strands.iter().flatten().map(|strand| strand.as_ref().clone()).collect(), many)
            });
        }
        count
    };
    if work == 0 {
        let mut voted = sorted.voted.borrow_mut();
        let (count, sets) = voted.entry((entry.codec, lengths.to_vec(), parity_per_stripe, spare)).or_insert_with(|| {
            let mut sets = Vec::new();
            let count = vote(clusters, false, &mut |strands, many| {
                sets.push((strands, many));
                false
            });
            (count, sets)
        });
        return (*count, sets.iter().find_map(|(strands, many)| decode_right(codec, strands.clone(), *many, entry)));
    }
    let restore = |clusters: &[Vec<usize>], shared_out: bool| {
        let mut restored = None;
        let count = vote(clusters, shared_out, &mut |strands, many| {
            restored = decode_right(codec, strands, many, entry);
            restored.is_some()
        });
        (count, restored)
    };
    let first = restore(clusters, false);
    if first.1.is_some() {
        return first;
    }
    let apart = slots.told_apart(reads, clusters);
    if apart.is_none() && slots.by_start.values().all(|slots| slots.len() == 1) {
        return first;
    }
    let (count, restored) = restore(apart.as_deref().unwrap_or(clusters), true);
    (count.max(first.0), restored)
}

/// The strands a file was written as: how each starts and how long it is.
struct Slots {
    data: usize,
    /// Data strands, then parity strands, by how they start.
    by_start: HashMap<Vec<Nucleotide>, Vec<usize>>,
    start_len: usize,
    lengths: Vec<usize>,
}

impl Slots {
    /// From the bases each data strand starts with, all as many, and its
    /// length. A parity strand's symbols are weighted sums of the data
    /// strands' at the same place, so the parity of the starts is the start
    /// of the parity.
    fn new(starts: &[Vec<Nucleotide>], lengths: &[usize], parity_per_stripe: usize) -> Self {
        let config = RsConfig::new(parity_per_stripe).with_bases_per_symbol(BASES_PER_SYMBOL);
        let rs = ReedSolomon::new(config);
        let rows: Vec<Vec<u8>> = starts.iter().map(|start| pack_bases(start, BASES_PER_SYMBOL)).collect();
        let parity = if parity_per_stripe == 0 { Vec::new() } else { rs.encode_block(&rows).unwrap_or_default() };
        let layout = StrandLayout::new(config, lengths);
        let mut by_start: HashMap<Vec<Nucleotide>, Vec<usize>> = HashMap::new();
        let parity_starts = parity.iter().map(|row| DnaStrand::from_packed_bytes(row).bases().to_vec());
        for (slot, start) in starts.iter().cloned().chain(parity_starts).enumerate() {
            by_start.entry(start).or_default().push(slot);
        }
        let parity_lengths = layout.parity_lengths().unwrap_or_default();
        Self {
            data: starts.len(),
            by_start,
            start_len: starts.first().map_or(0, Vec::len),
            lengths: lengths.iter().copied().chain(parity_lengths).collect(),
        }
    }

    /// Clusters taken apart that hold the reads of several strands, if any
    /// do: strands with the same payload differ in how they start alone, which
    /// in Yin-Yang is by one base of 8.
    fn told_apart(&self, reads: &FileReads, clusters: &[Vec<usize>]) -> Option<Vec<Vec<usize>>> {
        let (heaps, mut others): (Vec<_>, Vec<_>) = clusters.iter().cloned().partition(|cluster| is_heap(cluster, reads, self.lengths.len()));
        let mut starts: Vec<&Vec<Nucleotide>> = self.by_start.keys().collect();
        starts.sort_unstable_by_key(|start| start.iter().map(|base| base.to_bits()).collect::<Vec<u8>>());
        for heap in &heaps {
            let group = reads.voters(heap);
            let Some(voted) = build_consensus(&group[..group.len().min(NAMING_READS)]) else { continue };
            let rest = voted.sequence.bases().get(self.start_len..).unwrap_or_default();
            let strands: Vec<DnaStrand> = starts.iter().map(|start| DnaStrand::new([start, rest].concat())).collect();
            others.extend(by_nearest(reads, heap, &strands)?.into_iter().filter(|group| !group.is_empty()));
        }
        (!heaps.is_empty()).then_some(others)
    }

    /// The strands that start as this one does.
    fn starting_as(&self, strand: &DnaStrand) -> Option<&Vec<usize>> {
        self.by_start.get(strand.bases().get(..self.start_len)?)
    }

    /// The reads of every data strand and of every parity strand
    /// ([`sort_by_strand`]).
    fn sort(&self, reads: &FileReads, clusters: &[Vec<usize>], shared_out: bool) -> (Vec<Vec<DnaStrand>>, Vec<Vec<DnaStrand>>) {
        sort_by_strand(reads, clusters, &self.lengths, self.data, shared_out, |strand| self.starting_as(strand).cloned())
    }
}

/// The reads of every data strand and of every parity strand, from clusters of
/// reads of one strand each. The strands were written with these `lengths`, the
/// first `data` of them data strands, and `strands_of` says which start as the
/// vote of a cluster does.
///
/// Strands that are the same, as all are of a file with one data strand, have a
/// cluster in common. Each gets all of it, or with `shared_out` its part: a
/// wrong vote of all is wrong in every strand, and of many votes the parity
/// corrects some.
fn sort_by_strand(
    reads: &FileReads,
    clusters: &[Vec<usize>],
    lengths: &[usize],
    data: usize,
    shared_out: bool,
    strands_of: impl Fn(&DnaStrand) -> Option<Vec<usize>> + Sync,
) -> (Vec<Vec<DnaStrand>>, Vec<Vec<DnaStrand>>) {
    /// Reads for each strand that a cluster is worth sharing out with.
    const LEAST_SHARE: usize = 4;
    let mut kinds = lengths.to_vec();
    kinds.sort_unstable();
    kinds.dedup();
    let named = parallel_map(clusters, |cluster| {
        let group = reads.voters(cluster);
        let mut read_lengths: Vec<usize> = group.iter().map(DnaStrand::len).collect();
        read_lengths.sort_unstable();
        let typical = read_lengths[read_lengths.len() / 2];
        // The length nearest the reads' first: strands of different
        // lengths can start alike.
        let mut kinds: Vec<usize> = kinds.iter().copied().filter(|len| len.abs_diff(typical) <= typical / 10 + 4).collect();
        kinds.sort_by_key(|len| len.abs_diff(typical));
        kinds.into_iter().find_map(|len| {
            let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?;
            let strands: Vec<usize> = strands_of(&consensus.sequence)?.into_iter().filter(|&strand| strand < lengths.len()).collect();
            // Parity is up to three bases longer than the strand it
            // repeats.
            if shared_out && cluster.len() >= LEAST_SHARE * strands.len() {
                return (!strands.is_empty()).then_some(strands);
            }
            let strands: Vec<usize> = strands.into_iter().filter(|&strand| lengths[strand] == len).collect();
            (!strands.is_empty()).then_some(strands)
        })
    });
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); lengths.len()];
    for (strands, cluster) in named.into_iter().zip(clusters) {
        let strands = strands.unwrap_or_default();
        if shared_out && cluster.len() >= LEAST_SHARE * strands.len() {
            cluster.iter().zip(strands.iter().cycle()).for_each(|(&read, &strand)| members[strand].push(read));
        } else {
            strands.into_iter().for_each(|strand| members[strand].extend_from_slice(cluster));
        }
    }
    let mut groups: Vec<Vec<DnaStrand>> = parallel_map(&members, |members| reads.voters(members));
    let parity = groups.split_off(data);
    (groups, parity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscall::{CodecKind, NucleOS};
    use nucle_codec::stable_rng::StableRng;
    use nucle_synth::noise::{NoiseEngine, SimulationConfig};
    use nucle_synth::profiles::HardwareProfile;

    /// `copies` reads of every strand through `profile`'s realistic channel.
    fn reads_of(strands: &[DnaStrand], profile: HardwareProfile, copies: u32, seed: u64) -> Vec<DnaStrand> {
        let collection = StrandCollection::from_strands(strands.to_vec(), 0);
        let result = NoiseEngine::new(SimulationConfig::realistic(profile, copies, seed)).simulate(&collection);
        result.pool.strands.into_iter().filter(|s| s.is_intact).map(|s| s.sequence).collect()
    }

    /// The same as a sequencer gives them: between adapters of 5 to 40
    /// bases, every other read from the opposite strand.
    fn sequenced(strands: &[DnaStrand], profile: HardwareProfile, copies: u32, seed: u64) -> Vec<DnaStrand> {
        let mut rng = StableRng::seed_from_u64(seed);
        let mut adapter = || -> Vec<Nucleotide> { (0..rng.gen_range(5..41)).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect() };
        reads_of(strands, profile, copies, seed)
            .into_iter()
            .enumerate()
            .map(|(i, read)| {
                let read = DnaStrand::new([&adapter()[..], read.bases(), &adapter()].concat());
                if i % 2 == 0 { read } else { read.reverse_complement() }
            })
            .collect()
    }

    fn data(len: u32, salt: u32) -> Vec<u8> {
        (0..len).map(|i| ((i * 31 + salt * 17) % 251) as u8).collect()
    }

    #[test]
    fn a_hedges_file_comes_back_from_noisy_reads_alone() {
        let bytes = data(300, 1);
        let mut os = NucleOS::new(100);
        os.dna_write_with_codec("pilot/a.bin", &bytes, 4, CodecKind::Hedges).unwrap();
        let reads = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::Illumina, 8, 7);
        let report = restore_from_reads(&reads, None).unwrap();
        assert_eq!(report.files.len(), 1);
        let file = &report.files[0];
        assert_eq!((file.name.as_str(), file.codec), ("pilot/a.bin", "hedges"));
        assert_eq!(file.bytes.as_deref(), Some(&bytes[..]), "{:?}", file.problem);
    }

    #[test]
    fn flanked_reads_of_two_files_each_find_their_own_primers() {
        let (a, b) = (data(200, 2), data(260, 3));
        let mut os = NucleOS::new(100);
        os.dna_write_with_codec("pilot/a.bin", &a, 4, CodecKind::Hedges).unwrap();
        os.dna_write_with_codec("pilot/b.bin", &b, 2, CodecKind::Hedges).unwrap();
        let flank = PrimerPair::new(
            "flank",
            DnaStrand::from_str("ACGTCAGTGCATGACTGACT").unwrap(),
            DnaStrand::from_str("TGCATCAGTCAGACTGCATG").unwrap(),
        );
        let ordered: Vec<DnaStrand> = os.strands_with_header().unwrap().iter().map(|s| flank.tag_strand(s)).collect();
        let reads = reads_of(&ordered, HardwareProfile::OxfordNanopore, 12, 11);
        let report = restore_from_reads(&reads, Some(&flank)).unwrap();
        let got: Vec<(&str, Option<&[u8]>)> = report.files.iter().map(|f| (f.name.as_str(), f.bytes.as_deref())).collect();
        assert_eq!(got, vec![("pilot/a.bin", Some(&a[..])), ("pilot/b.bin", Some(&b[..]))], "{:?}", report.files);
        // Nor do the flanks have to be named: every strand has primers of
        // its own inside them.
        assert!(restore_from_reads(&reads, None).unwrap().files.iter().all(|f| f.bytes.is_some()));
        let other = PrimerPair::new("other", DnaStrand::from_str("GATTGCCAACTGGTACCTTG").unwrap(), DnaStrand::from_str("CCTAGTTGACAGGCAATCGT").unwrap());
        assert!(restore_from_reads(&reads, Some(&other)).unwrap_err().contains("none of the"));
    }

    /// A header is whatever the reads say it is. Counts of 4,294,967,295
    /// used to be allocated for, and ended the program.
    #[test]
    fn counts_no_file_could_have_are_refused_and_the_other_files_restored() {
        let bytes = data(300, 5);
        let mut os = NucleOS::new(100);
        os.dna_write_with_codec("real.bin", &bytes, 4, CodecKind::Hedges).unwrap();
        let mut header = os.archive_header();
        let real = header.files[0].clone();
        for (size, data_strands, parity_strands) in [
            (300, u32::MAX, u32::MAX),
            (300, 19, u32::MAX),
            (300, 19, 19 * 255 + 1),
            (300, 19, 19 << 20),
            (300, 20, 4),
            (300, 0, 0),
            (u32::MAX, 268_435_456, 0),
        ] {
            let forged = FileEntry { name: "forged.bin".into(), size, data_strands, parity_strands, ..real.clone() };
            header.files = vec![forged, real.clone()];
            let mut reads = header.to_strands().unwrap();
            reads.extend(os.pool.all_strands().into_iter().cloned());
            let report = restore_from_reads(&reads, None).unwrap();
            let problem = report.files[0].problem.as_deref().unwrap();
            assert!(report.files[0].bytes.is_none() && problem.contains("cannot be right"), "{problem}");
            assert_eq!(report.files[1].bytes.as_deref(), Some(&bytes[..]), "{:?}", report.files[1].problem);
        }
    }

    /// `store -r 256` of releases up to v0.1.97 wrote 256 parity strands for
    /// each strand of data, which no version can decode with. The data
    /// strands are as good as any.
    #[test]
    fn a_file_stored_with_too_much_parity_comes_back_from_its_data_strands() {
        let bytes = data(300, 6);
        let mut os = NucleOS::new(100);
        os.dna_write_with_codec("old.bin", &bytes, 0, CodecKind::Hedges).unwrap();
        let mut header = os.archive_header();
        header.files[0].parity_strands = 256 * header.files[0].data_strands;
        header.rs_parity = 255;
        let mut reads = header.to_strands().unwrap();
        reads.extend(os.pool.all_strands().into_iter().cloned());
        let report = restore_from_reads(&reads, None).unwrap();
        assert_eq!(report.files[0].bytes.as_deref(), Some(&bytes[..]), "{:?}", report.files[0].problem);
        assert!(header.files[0].unusual().unwrap().contains("this version writes at most 255"));
    }

    /// Every codec, from reads that run both ways and carry adapters. They
    /// used to be dropped: a read had to start within 4 bases of its primer,
    /// and only HEDGES files were tried at all.
    #[test]
    fn files_of_every_codec_come_back_from_reads_as_sequenced() {
        let mut os = NucleOS::new(100);
        let files: Vec<Vec<u8>> = (0..6).map(|i| data(210 + 37 * i, i)).collect();
        for (i, (codec, file)) in CodecKind::ALL.into_iter().zip(&files).enumerate() {
            os.dna_write_with_codec(&format!("f{i}"), file, 4, codec).unwrap();
        }
        for (profile, copies) in [(HardwareProfile::Illumina, 8), (HardwareProfile::OxfordNanopore, 25)] {
            let reads = sequenced(&os.strands_with_header().unwrap(), profile, copies, 3);
            let report = restore_from_reads(&reads, None).unwrap();
            for (restored, file) in report.files.iter().zip(&files) {
                assert_eq!(restored.bytes.as_ref(), Some(file), "{} at {copies}x: {:?}", restored.codec, restored.problem);
            }
        }
    }

    /// As nanopore reads come: many end inside the last primer, or start
    /// inside the first, and some are two strands in one. A read needed both
    /// primers, and only its first strand was taken.
    #[test]
    fn files_come_back_from_reads_that_lost_a_primer_or_hold_two_strands() {
        let mut rng = StableRng::seed_from_u64(21);
        let mut os = NucleOS::new(100);
        let files: Vec<Vec<u8>> = (0..6).map(|i| data(210 + 37 * i, i)).collect();
        for (i, (codec, file)) in CodecKind::ALL.into_iter().zip(&files).enumerate() {
            os.dna_write_with_codec(&format!("f{i}"), file, 4, codec).unwrap();
        }
        let whole = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::Illumina, 6, 8);
        let mut cut: Vec<Vec<Nucleotide>> = Vec::new();
        for read in &whole {
            let lost = rng.gen_range(6..19);
            let bases = if rng.gen_range(0..2) == 0 { &read.bases()[..read.len() - lost] } else { &read.bases()[lost..] };
            cut.push(bases.to_vec());
        }
        let joined: Vec<Vec<Nucleotide>> = whole.chunks(2).map(|two| two.iter().flat_map(|read| read.bases().to_vec()).collect()).collect();
        for (what, reads) in [("cut", cut), ("joined", joined)] {
            let reads: Vec<DnaStrand> = reads.into_iter().enumerate().map(|(i, read)| if i % 2 == 0 { DnaStrand::new(read) } else { DnaStrand::new(read).reverse_complement() }).collect();
            let report = restore_from_reads(&reads, None).unwrap();
            for (restored, file) in report.files.iter().zip(&files) {
                assert_eq!(restored.bytes.as_ref(), Some(file), "{}, {what}: {:?}", restored.codec, restored.problem);
            }
        }
    }

    /// Reads of something else under a file's primers, ten times as many as
    /// its own.
    #[test]
    fn a_file_comes_back_from_a_selection_of_its_reads() {
        let mut rng = StableRng::seed_from_u64(23);
        let mut os = NucleOS::new(4);
        let bytes = data(90, 7);
        os.dna_write_with_codec("f", &bytes, 4, CodecKind::Ternary).unwrap();
        let pair = library(1).primers[0].clone();
        let mut reads = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::Illumina, 30, 8);
        let mut other = || pair.tag_strand(&DnaStrand::new((0..162).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect()));
        let others: Vec<DnaStrand> = (0..10 * reads.len()).map(|_| other()).collect();
        for (i, read) in others.iter().enumerate() {
            reads.insert((i * 11) % reads.len(), read.clone());
        }
        assert!(reads.len() > LEAST_READS, "{}", reads.len());
        let report = restore_from_reads(&reads, None).unwrap();
        assert_eq!(report.files[0].bytes.as_ref(), Some(&bytes), "{:?}", report.files[0].problem);

        // Without its own there is nothing to go on for after the first.
        let reads = [others, crate::header::header_strands(&os.archive_header()).unwrap()].concat();
        let problem = restore_from_reads(&reads, None).unwrap().files[0].problem.clone().unwrap();
        assert!(problem.contains("do not decode") && problem.contains(&format!("({LEAST_READS} looked at)")), "{problem}");
    }

    /// The strands of a file of up to 16 bytes hold the same, parity
    /// included, and so do those of blocks that repeat. Sorted by likeness
    /// alone, their noisy reads were taken for reads of one strand.
    #[test]
    fn strands_that_hold_the_same_are_told_apart() {
        let nanopore = Some(HardwareProfile::OxfordNanopore);
        for (seed, codec, bytes, profile) in [
            (1, CodecKind::Hedges, vec![7], nanopore),
            (2, CodecKind::Hedges, b"16 bytes, no more".to_vec()[..16].to_vec(), nanopore),
            (3, CodecKind::Hedges, vec![0; 100], nanopore),
            (4, CodecKind::YinYang, vec![0; 100], Some(HardwareProfile::Illumina)),
            (5, CodecKind::YinYang, vec![0; 1_000], Some(HardwareProfile::Illumina)),
            // The strands themselves, each once.
            (6, CodecKind::YinYang, vec![0; 1_000], None),
            // Screened strands are unlike each other whatever they hold.
            (7, CodecKind::YinYangScreened, vec![0; 100], nanopore),
            (8, CodecKind::YinYangScreened, vec![0; 1_000], nanopore),
            (9, CodecKind::TernaryScreened, vec![0; 16], nanopore),
        ] {
            let mut os = NucleOS::new(4);
            os.dna_write_with_codec("f", &bytes, 4, codec).unwrap();
            let strands = os.strands_with_header().unwrap();
            let reads = profile.map_or(strands.clone(), |profile| reads_of(&strands, profile, 15, seed));
            let report = restore_from_reads(&reads, None).unwrap();
            assert!(report.files[0].bytes.as_ref() == Some(&bytes), "{codec:?}, {} bytes, {profile:?}: {:?}", bytes.len(), report.files[0].problem);
        }
    }

    /// The parity strands of a file with one data strand are that strand
    /// again. One vote of all their reads can be wrong in a base, and then it
    /// was wrong in every strand.
    #[test]
    fn strands_that_are_the_same_are_voted_apart() {
        for seed in [6, 15, 24] {
            let mut rng = StableRng::seed_from_u64(1_000 * seed + 16);
            let bytes: Vec<u8> = (0..16).map(|_| rng.gen_u8()).collect();
            let mut os = NucleOS::new(4);
            os.dna_write_with_codec("small.bin", &bytes, 4, CodecKind::Ternary).unwrap();
            let reads = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::OxfordNanopore, 6, seed);
            let report = restore_from_reads(&reads, None).unwrap();
            assert_eq!(report.files[0].bytes.as_ref(), Some(&bytes), "{seed}: {:?}", report.files[0].problem);
        }
    }

    /// Whatever a file holds, its strands start alike, and a read with an
    /// error there is still told from others.
    #[test]
    fn a_files_reads_are_told_by_how_they_start() {
        let mut rng = StableRng::seed_from_u64(24);
        for codec in CodecKind::ALL {
            let mut os = NucleOS::new(4);
            let written = os.dna_write_with_codec("f", &data(700, 7), 4, codec).unwrap();
            let entry = os.archive_header().files[0].clone();
            let starts = Looks::of(&entry, written.data_strand_count, 4).unwrap().starts;
            let pair = library(1).primers[0].clone();
            // The droplets of a Fountain file, whose parity has no seed.
            let strands: Vec<DnaStrand> = os.pool.get_file_strand_ids(&written.file_id).iter().map(|&id| pair.untag_strand(&os.pool.get_strand(id).unwrap().strand).unwrap()).collect();
            let strands = if codec == CodecKind::Fountain { &strands[..written.data_strand_count] } else { &strands[..] };
            let (mut with_error, mut others) = (0, 0);
            for strand in strands {
                assert!(starts.fit(strand), "{codec:?}");
                for change in 0..3 {
                    let mut bases = strand.bases().to_vec();
                    let at = rng.gen_range(0..8);
                    match change {
                        0 => bases[at] = Nucleotide::ALL[rng.gen_range(0..4)],
                        1 => drop(bases.remove(at)),
                        _ => bases.insert(at, Nucleotide::ALL[rng.gen_range(0..4)]),
                    }
                    with_error += usize::from(starts.fit(&DnaStrand::new(bases)));
                }
            }
            for _ in 0..1_000 {
                others += usize::from(starts.fit(&DnaStrand::new((0..150).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect())));
            }
            if codec != CodecKind::Fountain {
                assert_eq!(with_error, 3 * strands.len(), "{codec:?}");
            }
            assert!(others < 60, "{codec:?}: {others} of 1,000");
        }
    }

    /// Reads that may be another file's have no say against those that are
    /// not, unless they say the same.
    #[test]
    fn doubtful_reads_do_not_outvote_certain_ones() {
        let mut rng = StableRng::seed_from_u64(22);
        let mut strand = || DnaStrand::new((0..150).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect());
        let (ours, theirs) = (strand(), strand());
        let mut noisy = ours.bases().to_vec();
        noisy.drain(40..45);
        let noisy = DnaStrand::new(noisy);
        let reads = FileReads { strands: vec![ours.clone(), theirs.clone(), noisy.clone(), theirs.clone(), theirs.clone()], certain: 1 };
        assert_eq!(reads.voters(&[0, 1, 2, 3, 4]), [ours, noisy]);
        assert_eq!(reads.voters(&[1, 3, 4]), [theirs.clone(), theirs.clone(), theirs]);
    }

    /// Parity strands are told by the bases they start with, so they mend
    /// lost strands here as they do in a pool. Two stripes for ternary.
    #[test]
    fn parity_restores_lost_strands_without_the_pool() {
        for (codec, size) in [(CodecKind::Ternary, 6_600), (CodecKind::Ternary, 90), (CodecKind::YinYang, 90), (CodecKind::YinYang, 640), (CodecKind::YinYangScreened, 90), (CodecKind::YinYangScreened, 9_000), (CodecKind::TernaryScreened, 90), (CodecKind::TernaryScreened, 6_600)] {
            let bytes = data(size, 9);
            let mut os = NucleOS::new(100);
            let written = os.dna_write_with_codec("f", &bytes, 3, codec).unwrap();
            let ids = os.pool.get_file_strand_ids(&written.file_id);
            // The first and last data strands and a parity strand.
            for lost in [0, written.data_strand_count - 1, written.data_strand_count + 1] {
                assert!(os.pool.remove_strand(ids[lost]));
            }
            let strands = os.strands_with_header().unwrap();
            let report = restore_from_reads(&strands, None).unwrap();
            assert_eq!(report.files[0].bytes.as_ref(), Some(&bytes), "{codec:?}, {size} bytes: {:?}", report.files[0].problem);
        }
    }

    #[test]
    fn a_fountain_file_comes_back_without_some_of_its_droplets() {
        let bytes = data(500, 4);
        let mut os = NucleOS::new(100);
        let written = os.dna_write_with_codec("f", &bytes, 2, CodecKind::Fountain).unwrap();
        let ids = os.pool.get_file_strand_ids(&written.file_id);
        for lost in [3, 11] {
            assert!(os.pool.remove_strand(ids[lost]));
        }
        let report = restore_from_reads(&os.strands_with_header().unwrap(), None).unwrap();
        assert_eq!(report.files[0].bytes.as_ref(), Some(&bytes), "{:?}", report.files[0].problem);
    }

    /// With a droplet lost, the places of the others are not known and the
    /// parity is of no use. A wrong one that has more reads than the others is
    /// not left out for having few, but it does not agree with them.
    #[test]
    fn a_fountain_file_comes_back_with_a_droplet_lost_and_another_wrong() {
        let bytes = data(500, 4);
        let mut os = NucleOS::new(100);
        let written = os.dna_write_with_codec("f", &bytes, 2, CodecKind::Fountain).unwrap();
        let ids = os.pool.get_file_strand_ids(&written.file_id);
        for wrong in [0, 5, 20] {
            let mut reads = crate::header::header_strands(&os.archive_header()).unwrap();
            for (i, &id) in ids.iter().enumerate().filter(|(i, _)| *i != 3) {
                let mut bases = os.pool.get_strand(id).unwrap().strand.bases().to_vec();
                if i == wrong {
                    bases[70..80].reverse();
                    bases[90] = Nucleotide::from_bits(bases[90].to_bits() ^ 1).unwrap();
                }
                reads.extend(vec![DnaStrand::new(bases); if i == wrong { 5 } else { 2 }]);
            }
            let report = restore_from_reads(&reads, None).unwrap();
            assert_eq!(report.files[0].bytes.as_ref(), Some(&bytes), "{wrong} wrong: {:?}", report.files[0].problem);
        }
    }

    /// 65,025 strands of data and 514 of parity: more than two bytes number.
    #[test]
    fn a_hedges_file_with_wide_strand_numbers_is_restored() {
        let bytes = data(1_040_400, 6);
        let mut os = NucleOS::new(100);
        let written = os.dna_write_with_codec("f", &bytes, 2, CodecKind::Hedges).unwrap();
        let ids = os.pool.get_file_strand_ids(&written.file_id);
        assert_eq!(ids.len(), 65_539);
        for lost in [0, 256, 65_538] {
            assert!(os.pool.remove_strand(ids[lost]));
        }
        let report = restore_from_reads(&os.strands_with_header().unwrap(), None).unwrap();
        assert!(report.files[0].bytes.as_ref() == Some(&bytes), "{:?}", report.files[0].problem);
    }

    /// Every store takes a new primer pair, versions and deleted files
    /// included, and `restore` used to try only the first 10.
    #[test]
    fn a_pool_with_a_long_history_is_restored() {
        let mut os = NucleOS::new(10);
        for version in 0..70 {
            os.dna_write_with_codec("notes", &data(40, version), 2, CodecKind::Hedges).unwrap();
        }
        let header = os.archive_header();
        assert_eq!(header.files[0].primer, Some(69));
        let report = restore_from_reads(&os.strands_with_header().unwrap(), None).unwrap();
        assert_eq!(report.files[0].bytes, Some(data(40, 69)), "{:?}", report.files[0].problem);

        // An archive written before the header named the pair.
        let mut old = header;
        (old.files[0].primer, old.files[0].rs_parity) = (None, None);
        let mut strands = old.to_strands().unwrap();
        strands.extend(os.pool.all_strands().into_iter().cloned());
        let report = restore_from_reads(&strands, None).unwrap();
        assert_eq!(report.files[0].bytes, Some(data(40, 69)), "{:?}", report.files[0].problem);
    }

    #[test]
    fn a_file_that_does_not_come_back_says_why() {
        let mut os = NucleOS::new(100);
        let written = os.dna_write_with_codec("f", &data(300, 1), 2, CodecKind::Ternary).unwrap();
        let ids = os.pool.get_file_strand_ids(&written.file_id);
        let header = os.archive_header();
        for id in &ids[..5] {
            assert!(os.pool.remove_strand(*id));
        }
        let problem = |os: &NucleOS, header: &ArchiveHeader| {
            let mut strands = crate::header::header_strands(header).unwrap();
            strands.extend(os.pool.all_strands().into_iter().cloned());
            restore_from_reads(&strands, None).unwrap().files[0].problem.clone().unwrap()
        };
        assert!(problem(&os, &header).contains("do not decode"), "{}", problem(&os, &header));
        let mut far = header.clone();
        far.files[0].primer = Some(MOST_PRIMER_PAIRS as u32);
        assert!(problem(&os, &far).contains("primer pair 65536"));
        far.files[0].primer = Some(7);
        assert!(problem(&os, &far).contains("no read has its primers"));
        far.files[0].codec = 9;
        assert!(problem(&os, &far).contains("codec 9"));
    }
}
