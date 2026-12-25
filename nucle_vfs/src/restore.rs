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

use crate::header::{evenly, headers_and_others, merged, primers, HeadersRead};
use crate::parity_choice::consistent;
use crate::screened::Screened;
use crate::syscall::{MOST_PRIMER_PAIRS, PRIMER_LENGTH, PRIMER_SEED};
use nucle_codec::base::{DnaCodec, DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::bootstrap::{
    codec_name, ArchiveHeader, FileEntry, CODEC_FOUNTAIN, CODEC_HEDGES, CODEC_TERNARY, CODEC_TERNARY_SCREENED, CODEC_YINYANG, CODEC_YINYANG_SCREENED,
};
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::hedges::HedgesCodec;
use nucle_codec::screened::{ScreenedTernary, ScreenedYinYang};
use nucle_codec::stable_rng::StableRng;
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::cluster::{cluster_reads, ClusterConfig};
use nucle_ecc::consensus::{build_consensus, build_consensus_with_length};
use nucle_ecc::hedges_strands::{hedges_codec_for, hedges_decode_rows, HEDGES_PER_READ_EXPANSIONS};
use nucle_ecc::parallel::{one_of_few, parallel_map};
use nucle_ecc::pipeline::{pack_bases, retry_decode_knowing, rs_decode_rows, unpack_bases, KnownVotes, RetryLimit, StrandLayout, RETRY_WORK};
use nucle_ecc::realdata::edit_distance;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, MAX_PARITY};
use nucle_index::locate::{Located, Motif, PrimerSearch};
use nucle_index::primer::{PrimerLibrary, PrimerPair};
use sha2::{Digest, Sha256};
use std::borrow::{Borrow, Cow};
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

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
    /// What is missing of the header itself, and that not all files may be
    /// listed.
    pub header_gap: Option<String>,
    /// Reads that no archive listed here accounts for.
    pub others: OtherReads,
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
    let HeadersRead { headers, of_no_header, partly } = headers_and_others(&inner);
    let (mut header, mut header_problems) = merged(headers);
    let mut header_gap = None;
    if let (None, Some((part, gap))) = (&header, partly) {
        header = Some(part);
        header_gap = Some(gap);
        header_problems.pop();
    }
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
        let mut to_look_at: usize = named.values().map(Vec::len).sum();
        for (of_pair, group) in named.values().zip(&groups) {
            let tried = Tried::new(of_pair.iter().map(|&i| strand_count(&header.files[i])).max().unwrap_or(0));
            let header_parity = header.rs_parity as usize;
            // Two pools in one tube that both began with the first pair.
            let shared = of_pair.len() > 1 && !group.strands.is_empty();
            let mixed = OnceCell::new();
            let mixed = || {
                mixed.get_or_init(|| {
                    Mixed::new(group, (tried.strands, of_pair.len()), Mixed::MOST_READS)
                })
            };
            let mut left = of_pair.clone();
            if shared {
                say(format!("{} files have the same primers. Finding out which of the strands in their {} reads belong together.", of_pair.len(), group.strands.len()));
            }
            if shared {
                let mut found = |i: usize, bytes| files[i].bytes = Some(bytes);
                // Sorting takes the longest, and some reads of each strand do.
                let some = Mixed::READS_PER_STRAND * of_pair.len() * tried.strands;
                if some < group.strands.len() {
                    Mixed::new(group, (tried.strands, of_pair.len()), some).by_parity(&mut left, &header.files, header_parity, &mut found);
                }
                if !left.is_empty() {
                    mixed().by_parity(&mut left, &header.files, header_parity, &mut found);
                }
            }
            for &i in of_pair {
                files[i].reads = group.strands.len();
            }
            to_look_at -= of_pair.len() - left.len();
            for i in left {
                to_look_at -= 1;
                let entry = &header.files[i];
                if shared && mixed().is_no_vote(entry) {
                    files[i].problem = Some(not_rebuilt(group.strands.len(), mixed().reads.strands.len(), entry));
                    continue;
                }
                match rebuild(group, &tried, entry, header_parity, if shared { Mixed::RETRY_WORK } else { RETRY_WORK }) {
                    Ok(bytes) => files[i].bytes = Some(bytes),
                    Err(looked_at) => {
                        files[i].problem = Some(not_rebuilt(group.strands.len(), looked_at, entry));
                        // One that cannot be rebuilt takes the longest.
                        if to_look_at > 0 {
                            say(format!("'{}' could not be rebuilt. Files left to look at: {to_look_at}.", files[i].name));
                        }
                    }
                }
            }
            if shared && of_pair.iter().any(|&i| files[i].bytes.is_none()) {
                for &i in of_pair.iter().filter(|&&i| files[i].bytes.is_none()).collect::<Vec<_>>() {
                    files[i].bytes = mixed().rebuild(&header.files[i], header_parity);
                    if files[i].bytes.is_some() {
                        files[i].problem = None;
                    }
                }
                for &i in of_pair {
                    let others: Vec<String> = of_pair.iter().filter(|&&other| other != i).map(|&other| format!("'{}'", files[other].name)).collect();
                    if let Some(problem) = &mut files[i].problem {
                        problem.push_str(&format!(
                            ". It has the same primers as {}, so its reads and those are mixed. An order for a tube that already holds a pool takes `--in-tube`, which gives its files other primers",
                            others.join(" and ")
                        ));
                    }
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

    // How often the strands of the file that was read the least were read.
    let depths = files.iter().zip(&header.files).filter(|(file, _)| file.bytes.is_some()).map(|(file, entry)| file.reads as f64 / strand_count(entry).max(1) as f64);
    let (of_files, a_file) = under_other_primers(&inner, &header, depths.fold(f64::INFINITY, f64::min));
    let others = OtherReads { of_header: of_no_header, of_files, a_file };
    Ok(RestoreReport { reads: reads.len(), reads_inside_flanks, header, header_problems, header_gap, others, files })
}

/// Reads that seem to be of an archive whose header could not be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OtherReads {
    /// With the primers of a header, and like no strand of those read.
    pub of_header: usize,
    /// With a primer pair that none of the listed files has.
    pub of_files: usize,
    /// Whether these are a file by the number of them, and not a trace.
    pub a_file: bool,
}

impl OtherReads {
    /// What to say of them, if there are any.
    pub fn note(&self) -> Option<String> {
        let files = (self.of_files > 0).then(|| format!("{} reads carry primers that no listed file has", self.of_files));
        let header = (self.of_header > 0).then(|| format!("{} reads carry the primers of an archive header and are of none that was read", self.of_header));
        let what: Vec<String> = files.into_iter().chain(header).collect();
        let means = if self.a_file {
            "that is as many as a file has, and it is missing here: the archive header that was read does not list it. An export from before the file was stored has such a header"
        } else {
            "perhaps another archive, too few of its reads to list it"
        };
        (!what.is_empty()).then(|| format!("{}: {means}", what.join(", and ")))
    }
}

/// How many reads have both primers of a pair that none of a header's files has,
/// and whether these are of a whole file: a pool that got another one after its
/// header was written, or another archive. A pool's first files have the first
/// pairs, and an order can be told to begin further on.
///
/// `depth` is how often the strands of the listed files were read. Where that is
/// once, as in an export, a file is no more than a read for each of its strands,
/// and a read with the very primers of a pair is not there by chance.
fn under_other_primers(reads: &[DnaStrand], header: &ArchiveHeader, depth: f64) -> (usize, bool) {
    /// Pairs looked for, at least.
    const PAIRS: usize = 256;
    const MOST_READS: usize = 200_000;
    /// Reads under one pair that chance does not explain, where strands were
    /// read many times and where they were not, and the share of all reads with
    /// primers that errors in those of the listed files do.
    const LEAST: usize = 4;
    const LEAST_OF_FEW: usize = 2;
    const BY_ERROR: usize = 2_000;
    /// Less than this many times read is few, and from this many reads on it is
    /// a file, however often its strands were read.
    const FEW: f64 = 2.0;
    const A_FILE: usize = 16;
    // Older headers do not say which pairs are theirs.
    let Some(listed) = header.files.iter().map(|file| file.primer.map(|pair| pair as usize)).collect::<Option<HashSet<usize>>>() else { return (0, false) };
    let pairs = PAIRS.max(2 * (listed.iter().max().unwrap_or(&0) + 1)).min(MOST_PAIRS_TRIED);
    let library = library(pairs);
    let of_header = primers();
    let search = PrimerSearch::new(library.primers.iter().chain([&of_header]));
    let count = reads.len().min(MOST_READS);
    let some: Vec<&DnaStrand> = evenly(reads.len(), count).map(|i| &reads[i]).collect();
    let mut with_primers = 0;
    let mut under: BTreeMap<usize, (Vec<DnaStrand>, bool)> = BTreeMap::new();
    let found = parallel_map(&some, |read| search.locate(read));
    let of_reads = some.iter().zip(found).flat_map(|(read, found)| found.into_iter().map(move |found| (read, found)));
    for (read, found) in of_reads.filter(|(_, found)| found.certain) {
        with_primers += 1;
        if found.pair < pairs && !listed.contains(&found.pair) {
            let whole = library.primers[found.pair].tag_strand(&found.strand);
            let whole = if found.turned { whole.reverse_complement() } else { whole };
            let of_pair = under.entry(found.pair).or_default();
            of_pair.1 |= read.bases().windows(whole.len()).any(|part| part == whole.bases());
            of_pair.0.push(found.strand);
        }
    }
    let few = depth < FEW;
    let least = if few { LEAST_OF_FEW } else { LEAST }.max(with_primers / BY_ERROR);
    under.retain(|_, (strands, exact)| strands.len() >= least || few && *exact);
    let others: usize = under.values().map(|(strands, _)| strands.len()).sum();
    let a_file = few && others > 0 || under.values().any(|(strands, _)| strands.len() >= A_FILE || is_read_often(strands));
    (others * reads.len() / count.max(1), a_file)
}

/// Whether most of these reads are of strands with three or more of them.
fn is_read_often(reads: &[DnaStrand]) -> bool {
    let often: usize = cluster_reads(reads, &ClusterConfig::fitted(reads)).iter().map(Vec::len).filter(|&reads| reads >= 3).sum();
    2 * often > reads.len()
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

/// Whether a read or vote is of a strand that has no base twice in a row, as
/// opposed to one of random bases, of which a quarter are like the one before.
/// Noise makes some, in fewer than one base in eight.
fn is_without_repeats(strand: &DnaStrand) -> bool {
    8 * strand.bases().windows(2).filter(|two| two[0] == two[1]).count() < strand.len()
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
    /// Whether no other file was in the tube, whose reads those could be.
    alone: bool,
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
        Self { strands: self.strands[..self.certain].to_vec(), certain: self.certain, alone: self.alone }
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
        Self { alone: self.alone, certain: chosen.partition_point(|&i| i < self.certain), strands: chosen.into_iter().map(|i| self.strands[i].clone()).collect() }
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
    /// The number they start with ([`PoolReads::by_start`]).
    Start,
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

/// The votes of clusters of some reads, by the length they were taken to. The
/// ways to sort a file ask for most of them again.
#[derive(Default)]
struct Votes(Mutex<HashMap<ClusterAt, Option<DnaStrand>>>);

/// The reads of a cluster, and the length of the strand they are taken for.
type ClusterAt = (Vec<usize>, usize);

impl Votes {
    fn of(&self, cluster: &[usize], len: usize, vote: impl FnOnce() -> Option<DnaStrand>) -> Option<DnaStrand> {
        let key = (cluster.to_vec(), len);
        if let Some(known) = self.0.lock().ok().and_then(|votes| votes.get(&key).cloned()) {
            return known;
        }
        let vote = vote();
        if let Ok(mut votes) = self.0.lock() {
            votes.insert(key, vote.clone());
        }
        vote
    }
}

/// What was found out about some reads.
#[derive(Default)]
struct Sorted {
    votes: Votes,
    known: KnownVotes,
    /// The share of its bases that a read can differ in from another of its
    /// strand, and those that are of one strand each.
    noise: OnceCell<f64>,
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
    /// What the strands of the one HEDGES file they are of hold, told by their
    /// numbers, if that is known from before.
    hedges_by_start: RefCell<Option<Vec<Row>>>,
    /// The droplet each cluster is of a Fountain file's.
    droplets: OnceCell<Vec<Droplet>>,
    /// The strands of a file of another codec, as voted and corrected without
    /// retries: most sets of files have many that differ in none of what this
    /// depends on.
    voted: RefCell<HashMap<VotedAs, Voted>>,
}

/// A Fountain strand's seed and consensus, whether a read of it was certain,
/// how many there were, and the share of them that agreed on the base they
/// agreed on least.
type Droplet = (u64, DnaStrand, bool, usize, f64);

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
        self.clusters.get_or_init(|| cluster_reads(&reads.strands, &within(self.noise(reads))))
    }

    fn noise(&self, reads: &FileReads) -> f64 {
        *self.noise.get_or_init(|| ClusterConfig::fitted(&reads.strands).max_distance_fraction)
    }
}

/// Clusters of reads that differ in up to this share of their bases.
fn within(noise: f64) -> ClusterConfig {
    ClusterConfig { max_distance_fraction: noise, ..ClusterConfig::default() }
}

/// The strands found by each of `pairs`' primers, whose files' strands have
/// these `lengths`.
fn reads_by_pair<'a>(reads: &[impl Borrow<DnaStrand> + Sync], pairs: impl IntoIterator<Item = &'a PrimerPair>, lengths: Vec<Vec<usize>>) -> Vec<FileReads> {
    let pairs: Vec<&PrimerPair> = pairs.into_iter().collect();
    let search = PrimerSearch::new(pairs.iter().copied()).of_lengths(lengths);
    let mut groups = vec![FileReads::default(); pairs.len()];
    let (certain, doubtful): (Vec<Located>, Vec<Located>) = parallel_map(reads, |read| search.locate(read.borrow())).into_iter().flatten().partition(|found| found.certain);
    for found in certain {
        groups[found.pair].strands.push(found.strand);
        groups[found.pair].certain += 1;
    }
    for found in doubtful {
        groups[found.pair].strands.push(found.strand);
    }
    groups
}

/// The reads of several files with the same primers. There are strands of each
/// for every number.
struct Mixed {
    reads: FileReads,
    /// How many files they are of.
    files: usize,
    tried: Tried,
    /// Those of the strands with many reads, and of those with few, if there
    /// is a gap between the two.
    by_depth: OnceCell<Vec<FileReads>>,
}

/// What the strands of a number are taken to be.
#[derive(Clone, Copy, PartialEq)]
enum Said {
    /// What single reads say, if most are whole strands: those of an export
    /// have each strand once. One that nothing else confirms counts where the
    /// files have no better, since it is misread more often than not.
    ByReads,
    /// What reads say that are alike, more than one of them.
    ByVotes,
}

impl Mixed {
    /// Reads sorted by likeness, which compares many with many others.
    const MOST_READS: usize = 16_384;
    /// Those of each strand that are enough for most files.
    const READS_PER_STRAND: usize = 24;
    /// Leaving out strands that are in doubt helps where few are, and not
    /// where those of each number are of several files.
    const RETRY_WORK: u64 = RETRY_WORK / 64;

    /// Of `files` files of up to `most_strands` strands. Reads enough for one of
    /// each strand are never left out.
    fn new(reads: &FileReads, (most_strands, files): (usize, usize), most_reads: usize) -> Self {
        let most_reads = most_reads.min(Self::MOST_READS.max(files * most_strands));
        let reads = reads.some(reads.strands.len().min(most_reads), &[]);
        Self { reads, files, tried: Tried::new(2 * most_strands), by_depth: OnceCell::new() }
    }

    fn by_depth(&self) -> &[FileReads] {
        /// How much more reads the last strand of many has than the first of
        /// few, in percent.
        const GAP: usize = 130;
        self.by_depth.get_or_init(|| {
            let reads = &self.reads;
            let mut clusters: Vec<&Vec<usize>> = self.tried.all.clusters(reads).iter().filter(|cluster| cluster.len() > 1).collect();
            clusters.sort_by_key(|cluster| std::cmp::Reverse(cluster.len()));
            let gap = |&at: &usize| 100 * clusters[at - 1].len() / clusters[at].len();
            let widest = (1..clusters.len()).max_by_key(gap).filter(|at| gap(at) >= GAP);
            let part = |clusters: &[&Vec<usize>]| {
                let mut members: Vec<usize> = clusters.iter().flat_map(|cluster| cluster.iter().copied()).collect();
                // The certain ones stay in front.
                members.sort_unstable();
                FileReads { alone: reads.alone, certain: members.partition_point(|&i| i < reads.certain), strands: members.into_iter().map(|i| reads.strands[i].clone()).collect() }
            };
            widest.map_or_else(Vec::new, |at| vec![part(&clusters[..at]), part(&clusters[at..])])
        })
    }

    /// What the reads of one number say it is, the most first, without what
    /// one read alone says, if it has no say.
    fn likely<T, K: Ord>(&self, votes: HashMap<T, usize>, said: Said, order: impl Fn(&T) -> K) -> Vec<(T, usize)> {
        let mut contents: Vec<(T, usize)> = votes.into_iter().collect();
        contents.sort_by_cached_key(|(content, reads)| (std::cmp::Reverse(*reads), order(content)));
        let confirmed = contents.partition_point(|&(_, reads)| reads > 1);
        if said == Said::ByVotes || confirmed >= self.files {
            contents.truncate(confirmed);
        }
        contents
    }

    /// The payloads that reads say each strand of a HEDGES file has, parity
    /// after data, and how many say so, the most first.
    fn payloads(&self, data: usize, parity: usize, said: Said) -> Vec<Vec<(&[u8], usize)>> {
        let codec = hedges_codec_for(data, parity);
        let wide = usize::from(codec.index_bytes() > 2);
        let (named, _) = self.tried.all.hedges_named[wide].get_or_init(|| hedges_named(&self.reads, &codec, self.tried.strands));
        let mut votes: Vec<HashMap<&[u8], usize>> = vec![HashMap::new(); data + parity];
        for Named { strand, members } in named {
            if let Some((votes, payload)) = strand.as_ref().and_then(|(index, payload)| Some((votes.get_mut(*index as usize)?, payload))) {
                *votes.entry(payload).or_default() += members.len();
            }
        }
        votes.into_iter().map(|votes| self.likely(votes, said, |payload| payload.to_vec())).collect()
    }

    /// The strands that reads say there are of each number of a ternary or
    /// Yin-Yang file, parity after data, and how many say so, the most first.
    /// Of screened ones, what they hold, which is what the parity is over.
    fn strands(&self, entry: &FileEntry, header_parity: usize, said: Said) -> Option<Vec<Vec<(DnaStrand, usize)>>> {
        let (data, size) = (entry.data_strands_needed()?, entry.size as usize);
        let per_stripe = *parity_per_stripe(entry, data, header_parity).first()?;
        let slots = match entry.codec {
            CODEC_TERNARY_SCREENED => Some(screened_ternary_slots(size, data, per_stripe)?),
            CODEC_YINYANG_SCREENED => None,
            _ => {
                let (ternary, yin_yang) = (TernaryCodec::new(TernaryConfig::no_overlap()), YinYangCodec::new(YinYangConfig::default()));
                let is_ternary = entry.codec == CODEC_TERNARY;
                let lengths: Vec<usize> = (0..data).map(|i| if is_ternary { ternary.strand_length(size, i) } else { yin_yang.strand_length(size, i) }).collect::<Option<_>>()?;
                let numbers: Vec<Vec<Nucleotide>> = (0..data).map(|i| if is_ternary { ternary.number_bases(i).ok() } else { yin_yang.number_bases(i).ok() }).collect::<Option<_>>()?;
                let slots = Slots::new(&numbers, &lengths, per_stripe);
                Some(if is_ternary { slots.of_ternary() } else { slots })
            }
        };
        let strands = slots.as_ref().map_or(data + entry.parity_strands as usize, |slots| slots.lengths.len());
        let mut kinds = slots.as_ref().map_or_else(|| vec![ScreenedYinYang::STRAND_BASES], |slots| slots.lengths.clone());
        kinds.sort_unstable();
        kinds.dedup();
        // Which strands a vote can be, and what it holds then.
        let holds = |voted: &DnaStrand, len: usize| -> Vec<(usize, DnaStrand)> {
            let Some(slots) = &slots else {
                let row = ScreenedYinYang::read(voted).filter(|(number, row)| *number < strands && row.len() == ScreenedYinYang::ROW);
                return row.into_iter().map(|(number, row)| (number, DnaStrand::from_packed_bytes(&row))).collect();
            };
            let of = |strand: &DnaStrand| slots.starting_as(strand).unwrap_or_default().into_iter().filter(|&slot| slots.lengths[slot] == len).collect::<Vec<_>>();
            if entry.codec != CODEC_TERNARY_SCREENED {
                return of(voted).into_iter().map(|slot| (slot, voted.clone())).collect();
            }
            let undone = ScreenedTernary::read_parity(voted);
            let as_data = of(voted).into_iter().filter(|&slot| slot < data).map(|slot| (slot, voted.clone()));
            let as_parity = undone.iter().flat_map(|undone| of(undone).into_iter().filter(|&slot| slot >= data).map(|slot| (slot, undone.clone())));
            as_data.chain(as_parity).collect()
        };
        let reads = &self.reads;
        let vote = |cluster: &Vec<usize>| -> Vec<(usize, DnaStrand)> {
            let group = reads.voters(cluster);
            let voted = kinds.iter().filter_map(|&len| Some((len, build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?.sequence)));
            voted.flat_map(|(len, voted)| holds(&voted, len)).collect()
        };
        let mut votes: Vec<HashMap<DnaStrand, usize>> = vec![HashMap::new(); strands];
        let mut count = |reads: usize, holds: Vec<(usize, DnaStrand)>| holds.into_iter().for_each(|(slot, strand)| *votes[slot].entry(strand).or_default() += reads);
        match said {
            Said::ByReads => {
                let held = parallel_map(&reads.strands, |read| if kinds.contains(&read.len()) { holds(read, read.len()) } else { Vec::new() });
                if 4 * held.iter().filter(|held| !held.is_empty()).count() < reads.strands.len() {
                    return None;
                }
                held.into_iter().for_each(|held| count(1, held));
            }
            Said::ByVotes => {
                let clusters: Vec<&Vec<usize>> = self.tried.all.clusters(reads).iter().filter(|cluster| cluster.len() > 1).collect();
                clusters.iter().zip(parallel_map(&clusters, |cluster| vote(cluster))).for_each(|(cluster, held)| count(cluster.len(), held));
            }
        }
        Some(votes.into_iter().map(|votes| self.likely(votes, said, DnaStrand::to_string)).collect())
    }

    /// Those of the files `left` whose strands can be told from the others' by
    /// their parity, which are given to `found` and left out of `left`. No
    /// strand of these is of another file, so one more look at the others can
    /// find what the first did not.
    fn by_parity(&self, left: &mut Vec<usize>, entries: &[FileEntry], header_parity: usize, found: &mut dyn FnMut(usize, Vec<u8>)) {
        let mut known: HashSet<(usize, Vec<u8>)> = HashSet::new();
        for said in [Said::ByReads, Said::ByVotes] {
            loop {
                let before = left.len();
                left.retain(|&i| match self.agreeing(&entries[i], (header_parity, said), &known) {
                    Some((bytes, rows)) => {
                        known.extend(rows.into_iter().enumerate());
                        found(i, bytes);
                        false
                    }
                    None => true,
                });
                if left.is_empty() {
                    return;
                }
                if left.len() == before {
                    break;
                }
            }
        }
    }

    /// A file whose parity agrees with its data, from strands of which some
    /// are `known` to be another's, and what its parity is over: a row of
    /// bytes for each strand, data and parity.
    fn agreeing(&self, entry: &FileEntry, (header_parity, said): (usize, Said), known: &HashSet<(usize, Vec<u8>)>) -> Option<(Vec<u8>, Vec<Vec<u8>>)> {
        /// Rows of one number that are tried.
        const MOST: usize = 8;
        let data = entry.data_strands_needed()?;
        let (ternary, yin_yang, screened) = (TernaryCodec::new(TernaryConfig::no_overlap()), YinYangCodec::new(YinYangConfig::default()), ScreenedTernary::default());
        // How the rows are decoded, if they are not the file's own bytes.
        let codec: Option<&dyn DnaCodec> = match entry.codec {
            CODEC_TERNARY => Some(&ternary),
            CODEC_YINYANG => Some(&yin_yang),
            CODEC_TERNARY_SCREENED => Some(&screened),
            _ => None,
        };
        let all: Vec<Vec<(Vec<u8>, usize)>> = match entry.codec {
            CODEC_HEDGES => {
                let payloads = self.payloads(data, hedges_parity(entry, data), said);
                payloads.into_iter().map(|payloads| payloads.into_iter().map(|(payload, reads)| (payload.to_vec(), reads)).collect()).collect()
            }
            CODEC_FOUNTAIN => return None,
            _ => {
                let strands = self.strands(entry, header_parity, said)?;
                let len = strands.iter().flatten().map(|(strand, _)| strand.len()).max()?.div_ceil(BASES_PER_SYMBOL);
                let row = |strand: &DnaStrand| {
                    let mut row = pack_bases(strand.bases(), BASES_PER_SYMBOL);
                    row.resize(len, 0);
                    row
                };
                strands.iter().map(|strands| strands.iter().map(|(strand, reads)| (row(strand), *reads)).collect()).collect()
            }
        };
        let len = all.iter().flatten().map(|(row, _)| row.len()).max()?;
        let is_right = |stripes: &[&[Vec<u8>]]| {
            let rows = stripes.concat();
            let bytes = match codec {
                Some(codec) => {
                    let strand = |(i, row): (usize, &Vec<u8>)| Some(DnaStrand::new(unpack_bases(row, BASES_PER_SYMBOL, codec.strand_length(entry.size as usize, i)?)));
                    decode_right(codec, rows.iter().enumerate().map(strand).collect::<Option<_>>()?, true, entry)?
                }
                None if entry.codec == CODEC_YINYANG_SCREENED => ScreenedYinYang::from_rows(&rows).filter(|bytes| is_the_file(bytes, entry))?,
                None => {
                    let mut bytes = rows.concat();
                    bytes.truncate(entry.size as usize);
                    is_the_file(&bytes, entry).then_some(bytes)?
                }
            };
            Some((bytes, rows))
        };
        let mut others = all.clone();
        for (i, rows) in others.iter_mut().enumerate() {
            rows.retain(|(row, _)| !known.contains(&(i, row.clone())));
        }
        for p in parity_per_stripe(entry, data, header_parity).into_iter().filter(|&p| p > 0) {
            let config = RsConfig::new(p);
            let code = ReedSolomon::new(config);
            let per_stripe = code.data_per_stripe();
            let with_parity = |(bytes, rows): (Vec<u8>, Vec<Vec<u8>>)| {
                let parity = code.encode_block(&rows).unwrap_or_default();
                (bytes, [rows, parity].concat())
            };
            // Both, since a strand can be the same in two files.
            for of_number in std::iter::once(&others).chain((!known.is_empty()).then_some(&all)) {
                // With the strands that most reads are of, parity can make up
                // for more that are missing.
                let most: Vec<Option<Vec<u8>>> = of_number.iter().map(|rows| rows.first().map(|(row, _)| row.clone())).collect();
                let rows: Option<Vec<Vec<u8>>> = rs_decode_rows(&most[..data], &most[data..], config).0.into_iter().collect();
                if let Some(file) = rows.and_then(|rows| is_right(&[&rows])) {
                    return Some(with_parity(file));
                }
                let stripe = |(s, first): (usize, usize)| {
                    let rows = per_stripe.min(data - first);
                    let numbers = (first..first + rows).chain((0..p).map(|j| data + s * p + j));
                    let contents: Vec<Vec<(&[u8], usize)>> = numbers.map(|i| of_number.get(i).into_iter().flatten().take(MOST).map(|(row, reads)| (row.as_slice(), *reads)).collect()).collect();
                    consistent(&contents, rows, len)
                };
                let stripes: Vec<_> = (0..data).step_by(per_stripe).enumerate().map(stripe).collect();
                if let Some(file) = every_choice(&stripes, |chosen| is_right(&chosen.iter().map(|(_, rows)| rows.as_slice()).collect::<Vec<_>>())) {
                    return Some(with_parity(file));
                }
            }
        }
        None
    }

    /// Whether the reads of each number of a HEDGES file are of several
    /// strands, about as many of each, in more numbers than parity makes up
    /// for. A vote of them gives no strand, and the search for one that it is
    /// near to takes minutes.
    fn is_no_vote(&self, entry: &FileEntry) -> bool {
        let Some(data) = entry.data_strands_needed().filter(|_| entry.codec == CODEC_HEDGES) else { return false };
        let parity = hedges_parity(entry, data);
        let several = |payloads: &&Vec<(&[u8], usize)>| payloads.len() > 1 && 2 * payloads[1].1 >= payloads[0].1;
        self.payloads(data, parity, Said::ByReads).iter().filter(several).count() > parity
    }

    /// One of the files, if the depth of its strands or the hash tells them
    /// from the others'.
    fn rebuild(&self, entry: &FileEntry, header_parity: usize) -> Option<Vec<u8>> {
        let of_part = |part: &FileReads| rebuild(part, &Tried::new(strand_count(entry)), entry, header_parity, Self::RETRY_WORK).ok();
        // By depth, HEDGES strands with parity were told apart before.
        let by_depth = if entry.codec == CODEC_HEDGES && entry.parity_strands > 0 { &[] } else { self.by_depth() };
        by_depth.iter().find_map(of_part).or_else(|| [Said::ByVotes, Said::ByReads].into_iter().find_map(|said| self.by_choice(entry, header_parity, said)))
    }

    /// A small file from the strands there are of each number, with every
    /// choice of one for each.
    fn by_choice(&self, entry: &FileEntry, header_parity: usize, said: Said) -> Option<Vec<u8>> {
        /// Strands of one number, those with the most reads: in Yin-Yang a
        /// parity strand can start like one of data, in both files.
        const OF_ONE_NUMBER: usize = 4;
        let data = entry.data_strands_needed()?;
        let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
        let yin_yang = YinYangCodec::new(YinYangConfig::default());
        let codec: &dyn DnaCodec = match entry.codec {
            CODEC_HEDGES => {
                let payloads = self.payloads(data, hedges_parity(entry, data), said);
                let choices: Vec<Vec<&[u8]>> = payloads[..data].iter().map(|payloads| payloads.iter().take(OF_ONE_NUMBER).map(|(payload, _)| *payload).collect()).collect();
                return every_choice(&choices, |chosen| {
                    let mut bytes: Vec<u8> = chosen.iter().flat_map(|payload| payload.iter().copied()).collect();
                    bytes.truncate(entry.size as usize);
                    is_the_file(&bytes, entry).then_some(bytes)
                });
            }
            CODEC_TERNARY => &ternary,
            CODEC_YINYANG => &yin_yang,
            _ => return None,
        };
        let strands = self.strands(entry, header_parity, said)?;
        let choices: Vec<Vec<DnaStrand>> = strands[..data].iter().map(|strands| strands.iter().take(OF_ONE_NUMBER).map(|(strand, _)| strand.clone()).collect()).collect();
        every_choice(&choices, |chosen| decode_right(codec, chosen.iter().map(|&strand| strand.clone()).collect(), true, entry))
    }
}

/// What `is_right` makes of the first choice of one of each of `choices` that
/// is, if they are not too many to try.
fn every_choice<T, R>(choices: &[Vec<T>], is_right: impl Fn(&[&T]) -> Option<R>) -> Option<R> {
    const MOST_CHOICES: usize = 1 << 14;
    let count = choices.iter().try_fold(1usize, |count, of_one| count.checked_mul(of_one.len())).filter(|count| (1..=MOST_CHOICES).contains(count))?;
    (0..count).find_map(|mut choice| {
        let pick = |of_one: &'_ Vec<T>| {
            let at = choice % of_one.len();
            choice /= of_one.len();
            at
        };
        let picked: Vec<usize> = choices.iter().map(pick).collect();
        is_right(&choices.iter().zip(picked).map(|(of_one, at)| &of_one[at]).collect::<Vec<_>>())
    })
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

    pub(crate) fn packed(bases: &[Nucleotide]) -> u32 {
        bases.iter().fold(0, |bits, base| bits << 2 | u32::from(base.to_bits()))
    }

    /// Whether a read starts as one of the strands, with one error at most.
    pub(crate) fn fit(&self, read: &DnaStrand) -> bool {
        match self {
            Self::Of { .. } => self.any(read, |_| true),
            Self::Seeds(seeds) => FountainCodec::seed_of(read).is_some_and(|seed| seeds.contains(&seed)),
        }
    }

    /// Whether `is_it` holds for any of the starts, [`Self::packed`], that a
    /// read has with one error at most.
    pub(crate) fn any(&self, read: &DnaStrand, is_it: impl Fn(u32) -> bool) -> bool {
        let Self::Of { len, starts } = self else { return false };
        let len = *len;
        let bases = read.bases();
        if bases.len() <= len {
            return false;
        }
        let has = |start: u32| starts.contains(&start) && is_it(start);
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
                let codec = FountainCodec::default_codec();
                let len = codec.strand_length(entry.size as usize, 0)?;
                (Starts::Seeds(droplet_seeds(&codec, data)), vec![len; strand_count(entry)])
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
fn droplet_seeds(codec: &FountainCodec, droplets: usize) -> std::ops::Range<u64> {
    const SEEDS_PER_DROPLET: u64 = 100_000_000;
    let first = codec.config().seed;
    first..first + SEEDS_PER_DROPLET * (droplets as u64 + 1)
}

/// A file from its reads, if they decode to its hash, or how many of them
/// were looked at. The entry must have passed [`FileEntry::impossible`]: its
/// counts are allocated for. `work` is for decoding it again with other
/// strands left out ([`RetryLimit`]).
fn rebuild(reads: &FileReads, tried: &Tried, entry: &FileEntry, header_parity: usize, work: u64) -> Result<Vec<u8>, usize> {
    rebuild_with(&FountainCodec::default_codec(), reads, tried, entry, header_parity, work)
}

/// The same, for a Fountain file whose droplets were drawn as `fountain`
/// draws them.
fn rebuild_with(fountain: &FountainCodec, reads: &FileReads, tried: &Tried, entry: &FileEntry, header_parity: usize, work: u64) -> Result<Vec<u8>, usize> {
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
            CODEC_FOUNTAIN => rebuild_fountain((reads, sorted), fountain, entry, data, (header_parity, work)),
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
        if some.certain < some.strands.len() && !some.alone {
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
    let place = |by_index: &mut Vec<Vec<usize>>, named: &[Named]| {
        for Named { strand, members } in named {
            if let Some(slot) = strand.as_ref().and_then(|(index, _)| by_index.get_mut(*index as usize)) {
                slot.extend_from_slice(members);
            }
        }
        by_index.iter().filter(|members| !members.is_empty()).count()
    };
    let per_stripe = parity_per_stripe(entry, data, header_parity);
    // `sort` gives the reads of each strand, and is asked once for all files
    // with as many strands.
    let restore = |by: SortedBy, sort: &dyn Fn() -> Option<Vec<Vec<DnaStrand>>>| {
        let mut known = sorted.hedges_strands.borrow_mut();
        let rows = OnceCell::new();
        let more = OnceCell::new();
        per_stripe.iter().find_map(|&p| {
            let strands = known.entry((data, parity, p, by)).or_insert_with(|| {
                let rows: &Option<Vec<Row>> = rows.get_or_init(|| {
                    if by == SortedBy::Start {
                        if let Some(rows) = sorted.hedges_by_start.borrow_mut().take().filter(|rows| rows.len() == data + parity) {
                            return Some(rows);
                        }
                    }
                    let groups = sort()?;
                    Some(hedges_decode_rows(&codec, &groups.iter().map(Vec::as_slice).collect::<Vec<_>>()))
                });
                let rows = rows.as_deref()?;
                hedges_corrected(&codec, rows, data, p).or_else(|| hedges_corrected(&codec, more.get_or_init(|| hedges_filled(reads, &codec, rows)), data, p))
            });
            decode_right(&codec, strands.clone()?, false, entry)
        })
    };
    let by_start = || {
        let sorted = PoolReads { reads: Cow::Borrowed(reads), entry, fountain: FountainConfig::default(), rows: None }.by_start()?;
        Some([sorted.data, sorted.parity].concat()).filter(|groups| groups.len() == data + parity)
    };
    if let Some(bytes) = restore(SortedBy::Start, &by_start) {
        return Ok(bytes);
    }
    let (named, single) = sorted.hedges_named[wide].get_or_init(|| hedges_named(reads, &codec, most_strands));
    let voters = |by_index: &[Vec<usize>]| parallel_map(by_index, |members| reads.voters(members));
    let mut by_index: Vec<Vec<usize>> = vec![Vec::new(); data + parity];
    let mut count = place(&mut by_index, named);
    if let Some(bytes) = (count >= data).then(|| restore(SortedBy::Clusters, &|| Some(voters(&by_index)))).flatten() {
        return Ok(bytes);
    }
    // Not on the first look at which file a pair's reads are.
    if work == 0 {
        return Err(count);
    }
    if let Some(bytes) = restore(SortedBy::Nearest, &|| Some(voters(&hedges_told_apart(reads, named, &codec, data + parity)?))) {
        return Ok(bytes);
    }
    let single = sorted.hedges_single[wide].get_or_init(|| name_clusters(reads, &codec, single.iter().map(|&i| vec![i]).collect(), most_strands));
    count = place(&mut by_index, single);
    if let Some(bytes) = (count >= data).then(|| restore(SortedBy::Single, &|| Some(voters(&by_index)))).flatten() {
        return Ok(bytes);
    }
    Err(count)
}

/// What a HEDGES strand holds, if it could be decoded.
pub(crate) type Row = Option<Vec<u8>>;

/// The `data` strands of a HEDGES file from what these and its parity strands
/// hold, if Reed-Solomon can make up for all that are missing.
fn hedges_corrected(codec: &HedgesCodec, rows: &[Row], data: usize, parity_per_stripe: usize) -> Option<Vec<DnaStrand>> {
    let (rows, parity) = rows.split_at(data);
    let rows = if parity.is_empty() { rows.to_vec() } else { rs_decode_rows(rows, parity, RsConfig::new(parity_per_stripe)).0 };
    (0..).zip(rows).map(|(number, row)| Some(codec.strand_for(number, &row?))).collect()
}

/// `rows` with those that did not decode, as far as they do from reads that
/// are of none of the strands that did.
///
/// What a strand holds says how it was written, base by base, which tells far
/// better whether a read is of it than other reads do. Most strands that did not
/// decode have two to four reads, some of which start as no strand does or were
/// put with strands that are alike. Text that repeats itself has many that hold
/// the same: the other of these is written as the first would be with its
/// number, and a read is of the one it has fewer errors in.
fn hedges_filled(reads: &FileReads, codec: &HedgesCodec, rows: &[Row]) -> Vec<Row> {
    /// Bases of a stretch, and from one to the next. A read with 6 errors in 100
    /// bases has one stretch in three as it was written.
    const STRETCH: usize = 16;
    const STEP: usize = 8;
    /// How far a read's lost and gained bases can shift one.
    const SHIFT: usize = 4;
    /// Strands that are looked at for a read. Where more are alike, they are
    /// for the most part of one kind, and the read is left out.
    const MOST: usize = 512;
    /// The share of its bases that a read can differ in from its strand.
    const UNLIKE: f64 = 0.25;
    /// Errors in the bases of a number, up to which a read that is like no
    /// strand is taken to start with it.
    const MOST_IN_NUMBER: usize = 5;
    let missing: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].is_none()).collect();
    if missing.is_empty() || 2 * missing.len() > rows.len() {
        return rows.to_vec();
    }
    let written: Vec<Option<DnaStrand>> = (0..).zip(rows).map(|(number, row)| Some(codec.strand_for(number, row.as_ref()?))).collect();
    let mut having: HashMap<(usize, &[Nucleotide]), Vec<usize>> = HashMap::new();
    for (i, strand) in written.iter().enumerate() {
        let Some(strand) = strand else { continue };
        for from in (0..(strand.len() + 1).saturating_sub(STRETCH)).step_by(STEP) {
            having.entry((from, &strand.bases()[from..from + STRETCH])).or_default().push(i);
        }
    }
    let number_len = 8 * codec.index_bytes();
    let numbers: Vec<Motif> = parallel_map(&(0..rows.len() as u32).collect::<Vec<_>>(), |&i| {
        let number = DnaStrand::new(codec.strand_for(i, &[]).bases()[..number_len].to_vec());
        Motif::new(&number, number_len)
    });
    // The errors in a number, and how far off the start of the read it is.
    let in_number = |read: &DnaStrand, i: usize| {
        let start = &read.bases()[..read.len().min(number_len + SHIFT)];
        numbers[i].starts(start).map(|(at, errors)| at + errors).min().unwrap_or(number_len)
    };
    let of = parallel_map(&reads.strands, |read| -> Option<usize> {
        let mut alike: Vec<usize> = Vec::new();
        for from in (0..(read.len() + 1).saturating_sub(STRETCH)).step_by(STEP) {
            for at in (from.saturating_sub(SHIFT)..=from + SHIFT).filter(|at| at + STRETCH <= read.len()) {
                let strands = having.get(&(from, &read.bases()[at..at + STRETCH])).map_or(&[][..], Vec::as_slice);
                if strands.len() > MOST {
                    return None;
                }
                alike.extend_from_slice(strands);
            }
        }
        alike.sort_unstable();
        alike.dedup();
        let errors = |strand: &DnaStrand| edit_distance(read.bases(), strand.bases());
        let nearest = alike.into_iter().filter_map(|i| Some((errors(written[i].as_ref()?), i))).min();
        let Some((least, nearest)) = nearest.filter(|&(errors, _)| errors as f64 <= UNLIKE * read.len() as f64) else {
            let mut starts: Vec<(usize, usize)> = missing.iter().map(|&i| (in_number(read, i), i)).collect();
            starts.sort_unstable();
            return match starts[..] {
                [(first, _), (second, _), ..] if first == second => None,
                [(first, i), ..] if first <= MOST_IN_NUMBER => Some(i),
                _ => None,
            };
        };
        let its_own = in_number(read, nearest);
        let row = rows[nearest].as_ref()?;
        let others = missing.iter().filter(|&&i| in_number(read, i) < its_own).map(|&i| (errors(&codec.strand_for(i as u32, row)), i));
        others.min().filter(|&(errors, _)| errors < least).map(|(_, i)| i)
    });
    let mut groups: Vec<Vec<DnaStrand>> = vec![Vec::new(); rows.len()];
    for (read, i) in reads.strands.iter().zip(of) {
        if let Some(i) = i {
            groups[i].push(read.clone());
        }
    }
    let filled = hedges_decode_rows(codec, &groups.iter().map(Vec::as_slice).collect::<Vec<_>>());
    rows.iter().zip(filled).map(|(row, filled)| row.clone().or(filled)).collect()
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
    let mut named = 0;
    let restored = parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
        let (count, restored) = decode_slots((reads, sorted), (&numbers, &lengths, p), codec, entry, work);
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
        let mut restore = |by: PlaceBy, work: u64| {
            let (data_groups, parity_groups) = match &slots {
                None => {
                    let strands = data + if p == 0 { 0 } else { entry.parity_strands as usize };
                    let number = |strand: &DnaStrand| Some(vec![ScreenedYinYang::read(strand)?.0]);
                    sort_by_strand((reads, clusters, by, &sorted.votes), &vec![ScreenedYinYang::STRAND_BASES; strands], data, ScreenedYinYang::START_BASES, number)
                }
                Some(slots) => sort_by_strand((reads, clusters, by, &sorted.votes), &slots.lengths, data, ScreenedTernary::parity_bases(slots.start_len), |strand| {
                    let undone = ScreenedTernary::read_parity(strand)?;
                    let as_data = slots.starting_as(strand).into_iter().flatten().filter(|&slot| slot < data);
                    let as_parity = slots.starting_as(&undone).into_iter().flatten().filter(|&slot| slot >= data);
                    Some(as_data.chain(as_parity).collect())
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
        restore(PlaceBy::Start, 0)
            .or_else(|| restore(PlaceBy::Likeness(sorted.noise(reads)), work))
            .or_else(|| if slots.as_ref().is_some_and(Slots::some_start_alike) { restore(PlaceBy::SharedStart, work) } else { None })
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
    Some(slots.of_ternary())
}
/// Droplets of a file small enough to leave its thinnest out one at a time.
/// Solving one of 1,000 takes milliseconds, and one of 20,000 seconds.
const SMALL_FOUNTAIN: usize = 1_000;

/// Orders of the droplets in which the wrong ones are looked for: 3 to 24, but
/// no more than take a tenth of the work there is. A small file takes no time. Of
/// a large one a single order takes seconds, so that is all it gets, and none if
/// it is more than all the work.
fn orders_tried(codec: &FountainCodec, droplets: usize, size: usize, work: u64) -> usize {
    let wanted = (250_000 / droplets.max(1).pow(2)).clamp(3, 24);
    let of_one = codec.work_of_a_set(droplets, size).max(1);
    let afforded = (work / 10 / of_one).max(u64::from(of_one <= work));
    wanted.min(usize::try_from(afforded).unwrap_or(usize::MAX))
}

/// A Fountain file, whose droplets start with their seed.
fn rebuild_fountain((reads, sorted): (&FileReads, &Sorted), codec: &FountainCodec, entry: &FileEntry, data: usize, (header_parity, work): (usize, u64)) -> Result<Vec<u8>, usize> {
    let (size, seeds) = (entry.size as usize, droplet_seeds(codec, data));
    let len = codec.strand_length(size, 0).ok_or(0usize)?;
    let clusters = sorted.clusters(reads);
    let named = sorted.droplets.get_or_init(|| {
        let name = |cluster: &Vec<usize>| {
            let group = reads.voters(cluster);
            let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?;
            // The chance of a wrong base falls with each read that its vote was
            // won by, to about a fifth.
            let ahead = |share: f64| (2.0 * share - 1.0).max(0.0) * group.len().min(NAMING_READS) as f64;
            let doubt: f64 = consensus.confidence.iter().map(|&share| 0.2f64.powf(ahead(share))).sum();
            let named = (FountainCodec::seed_of(&consensus.sequence)?, consensus.sequence, cluster.iter().any(|&i| i < reads.certain), group.len(), doubt);
            Some(named).filter(|(_, sequence, ..)| sequence.len() == len)
        };
        parallel_map(clusters, name).into_iter().flatten().collect()
    });
    // How many reads each droplet has, and its consensus: of two clusters
    // that give one seed, the one with reads that are certain, or the first.
    let mut droplets: BTreeMap<u64, usize> = BTreeMap::new();
    let mut votes: HashMap<u64, (bool, DnaStrand, f64)> = HashMap::new();
    for (seed, consensus, certain, group, doubt) in named.iter().filter(|(seed, ..)| seeds.contains(seed)).cloned() {
        *droplets.entry(seed).or_default() += group;
        let vote = votes.entry(seed).or_insert((certain, consensus.clone(), doubt));
        if certain && !vote.0 {
            *vote = (certain, consensus, doubt);
        }
    }

    // The droplets were written in the order of their seeds, so with all of
    // them here each one's place is known, and the parity strands' with it.
    if droplets.len() == data {
        let numbers: Vec<Vec<Nucleotide>> = droplets.keys().map(|seed| votes[seed].1.bases()[..32].to_vec()).collect();
        let lengths = vec![len; data];
        let restored = parity_per_stripe(entry, data, header_parity)
            .into_iter()
            .find_map(|p| decode_slots((reads, sorted), (&numbers, &lengths, p), codec, entry, work).1);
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
    let strands: Vec<DnaStrand> = by_support.iter().map(|(seed, _)| votes[*seed].1.clone()).collect();
    let most_left_out = strands.len().saturating_sub(codec.segment_count(size));
    // A large file has hundreds that were read once or twice, dozens of them
    // wrong: leave out all with one read, all with up to two, and so on.
    let thinner = |reads: usize| by_support.iter().filter(|(_, &had)| had <= reads).count();
    let mut left_out: Vec<usize> = (1..=by_support.last().map_or(0, |(_, &fewest)| fewest) + 16).map(thinner).collect();
    if strands.len() <= SMALL_FOUNTAIN {
        left_out.extend(1..=LEFT_OUT);
    }
    left_out.push(0);
    left_out.sort_unstable();
    left_out.dedup();
    // One that was read wrong can have many reads, but they agree less.
    let mut by_doubt: Vec<&u64> = droplets.keys().collect();
    by_doubt.sort_by(|a, b| votes[*a].2.total_cmp(&votes[*b].2));
    let surest_first: Vec<DnaStrand> = by_doubt.iter().map(|seed| votes[*seed].1.clone()).collect();
    if strands.len() >= codec.segment_count(size) {
        for (strands, least) in [(&surest_first, 0), (&strands, 1)] {
            for &left_out in left_out.iter().filter(|&&left_out| (least..=most_left_out).contains(&left_out)) {
                if let Some(bytes) = decode_right(codec, strands[..strands.len() - left_out].to_vec(), true, entry) {
                    return Ok(bytes);
                }
            }
        }
        // Which are wrong is told by the first ones, so another order can tell
        // others: each is moved by up to two fifths of them all.
        let orders = orders_tried(codec, strands.len(), size, work);
        let reach = 0.4 * strands.len() as f64;
        let mut rng = StableRng::seed_from_u64(0);
        for order in 0..orders {
            let mut places: Vec<(f64, &DnaStrand)> = surest_first.iter().enumerate().map(|(i, strand)| (i as f64 + if order == 0 { 0.0 } else { reach * rng.gen_f64() }, strand)).collect();
            places.sort_by(|a, b| a.0.total_cmp(&b.0));
            if let Some(bytes) = decode_right(codec, places.into_iter().map(|(_, strand)| strand.clone()).collect(), false, entry) {
                return Ok(bytes);
            }
        }
    }
    // The parity strands have no seed to be counted by.
    Err(droplets.len() + entry.parity_strands as usize)
}

/// A file's reads by the strand they are of, for the pool's own read path to
/// vote and correct. No parity where its place is not known.
pub(crate) struct StrandReads {
    pub data: Vec<Vec<DnaStrand>>,
    pub parity: Vec<Vec<DnaStrand>>,
    /// How they were told, if by what they hold.
    told: Option<Told>,
}

/// What reads were told by.
struct Told {
    /// Bases of a strand that say its number.
    number: usize,
    /// Data strands that start as another strand does. A parity strand starts
    /// with a sum of numbers, which can be one of them. Its reads are then
    /// with those of the data strand too.
    shared: Vec<bool>,
    /// Reads that start as no strand does, if that was all that was looked at.
    rest: Vec<DnaStrand>,
}

/// Places further along a strand where reads of it are compared, by 16 bases,
/// which may lie up to two off.
const COMPARED: usize = 16;

fn compared_at(number: usize) -> [usize; 3] {
    [number, number + 2 * COMPARED, number + 4 * COMPARED]
}

fn off_by_two(from: usize) -> [usize; 5] {
    [from, from - 1, from + 1, from - 2, from + 2]
}

impl StrandReads {
    pub(crate) fn new(data: Vec<Vec<DnaStrand>>, parity: Vec<Vec<DnaStrand>>) -> Self {
        Self { data, parity, told: None }
    }

    /// Every read of a data strand with the strand it is of, now that these
    /// are known, for what is counted of a file's reads. Those that were told
    /// by what they hold are looked at again. An error in a number makes a
    /// read start as no strand does, or as another. A read is of the strand
    /// that has the same bases further on, and where several do, of its own if
    /// that is one of them. One that is like none is badly read, unless its
    /// strand's start is shared: then it is of the other, a parity strand.
    pub(crate) fn placed<'a>(&'a self, strands: &[Option<&DnaStrand>]) -> Vec<(usize, &'a DnaStrand)> {
        let sorted = self.data.iter().enumerate().flat_map(|(i, group)| group.iter().map(move |read| (i, read)));
        let Some(told) = &self.told else { return sorted.collect() };
        let from = compared_at(told.number);
        // Nothing for bases that several strands have.
        let mut known: [HashMap<&[Nucleotide], Option<usize>>; 3] = Default::default();
        for (i, strand) in strands.iter().enumerate() {
            for (from, known) in from.iter().zip(&mut known) {
                if let Some(bases) = strand.and_then(|strand| strand.bases().get(*from..from + COMPARED)) {
                    known.entry(bases).and_modify(|strand| *strand = None).or_insert(Some(i));
                }
            }
        }
        let is_of = |read: &DnaStrand, strand: &DnaStrand| {
            from.iter().any(|&from| strand.bases().get(from..from + COMPARED).is_some_and(|bases| off_by_two(from).iter().any(|&at| read.bases().get(at..at + COMPARED) == Some(bases))))
        };
        let strand_of = |read: &DnaStrand| {
            from.iter().zip(&known).find_map(|(&from, known)| off_by_two(from).iter().find_map(|&at| *known.get(read.bases().get(at..at + COMPARED)?)?))
        };
        let checked = sorted.filter_map(|(i, read)| match strands.get(i).copied().flatten() {
            Some(strand) if is_of(read, strand) => Some((i, read)),
            _ => Some((strand_of(read).or_else(|| (!told.shared[i]).then_some(i))?, read)),
        });
        checked.chain(told.rest.iter().filter_map(|read| Some((strand_of(read)?, read)))).collect()
    }
}

/// The strands reads are of, from the ones `told` by their start, some of them
/// wrongly: each goes with the strand that most of the reads are told to be of
/// that have a stretch in common with it, at the same place or up to two off.
/// Only those that start as no strand does, unless `all`.
fn by_their_like(reads: &[DnaStrand], told: Vec<Vec<usize>>, number: usize, all: bool) -> Vec<Vec<usize>> {
    /// Bases of a stretch, and from one to the next. Two reads with 6 errors in
    /// 100 bases have one stretch in seven the same.
    const STRETCH: usize = 16;
    const STEP: usize = 8;
    /// Strands kept for one stretch: where more have it, it says little.
    const MOST: usize = 4;
    let stretches = |read: &DnaStrand| (number..read.len().saturating_sub(STRETCH + 1)).step_by(STEP);
    // Of each stretch and place, the strands with it and how many reads told to
    // be of them have it.
    type Having = Vec<(usize, u32)>;
    let mut seen: HashMap<(usize, &[Nucleotide]), Having> = HashMap::new();
    for (read, of) in reads.iter().zip(&told) {
        let &[slot] = &of[..] else { continue };
        for from in stretches(read) {
            let of = seen.entry((from, &read.bases()[from..from + STRETCH])).or_default();
            if let Some((_, count)) = of.iter_mut().find(|(other, _)| *other == slot) {
                *count += 1;
            } else if of.len() <= MOST {
                of.push((slot, 1));
            }
        }
    }
    parallel_map(&(0..reads.len()).collect::<Vec<_>>(), |&i| {
        let (read, of) = (&reads[i], &told[i]);
        if !all && !of.is_empty() {
            return of.clone();
        }
        let mut votes: Having = of.iter().map(|&slot| (slot, 1)).collect();
        for from in stretches(read) {
            for at in off_by_two(from) {
                let Some(others) = read.bases().get(at..at + STRETCH).and_then(|bases| seen.get(&(from, bases))).filter(|others| others.len() <= MOST) else { continue };
                for &(slot, count) in others {
                    // Not its own vote.
                    let count = count - u32::from(at == from && of[..] == [slot]);
                    match votes.iter_mut().find(|(other, _)| *other == slot) {
                        Some((_, votes)) => *votes += count,
                        None => votes.push((slot, count)),
                    }
                }
            }
        }
        let most = votes.iter().map(|&(_, votes)| votes).max().unwrap_or(0);
        // Strands with the same contents have the same stretches. So a read
        // stays with the one it starts as unless that has far less for it, and
        // one that starts as none goes nowhere if two are about as good.
        votes.sort_by_key(|&(_, votes)| std::cmp::Reverse(votes));
        let half = |votes: u32| 2 * votes >= most;
        match votes.first() {
            _ if votes.iter().any(|&(slot, votes)| half(votes) && of.contains(&slot)) => of.clone(),
            Some(&(slot, _)) if !votes.iter().skip(1).any(|&(_, votes)| half(votes)) => vec![slot],
            _ => of.clone(),
        }
    })
}

/// The strand whose start `read` has with one base wrong, lost or gained, if
/// there is only one.
fn one_error_off(starts: &HashMap<Vec<Nucleotide>, Vec<usize>>, len: usize, read: &[Nucleotide]) -> Option<usize> {
    let bases = read.get(..=len)?;
    let mut found = None;
    let mut only = |start: &[Nucleotide]| match (starts.get(start).map(Vec::as_slice), found) {
        (None, _) => true,
        (Some([strand]), None) => {
            found = Some(*strand);
            true
        }
        (Some([strand]), Some(before)) => *strand == before,
        _ => false,
    };
    let mut start = Vec::with_capacity(len);
    for at in 0..len {
        for base in Nucleotide::ALL {
            // As another base, and lost.
            for after in [&bases[at + 1..len], &bases[at..len - 1]] {
                start.clear();
                start.extend(bases[..at].iter().chain([&base]).chain(after));
                if !only(&start) {
                    return None;
                }
            }
        }
        start.clear();
        start.extend(bases[..at].iter().chain(&bases[at + 1..]));
        if !only(&start) {
            return None;
        }
    }
    found
}

/// One file's reads out of all that a sequencer gave of a tube, to be sorted
/// by strand as [`restore_from_reads`] sorts them, with a catalog entry in
/// place of the header.
pub(crate) struct PoolReads<'a> {
    reads: Cow<'a, FileReads>,
    entry: &'a FileEntry,
    /// How its droplets are drawn, if it is a Fountain file.
    fountain: FountainConfig,
    /// What its strands hold if they are told by their numbers, once that was
    /// found out for a HEDGES file.
    rows: Option<Vec<Row>>,
}

impl<'a> PoolReads<'a> {
    /// The reads that `pair`'s primers pick, of a file that is `alone` in the
    /// tube or not.
    pub(crate) fn find(reads: &[impl Borrow<DnaStrand> + Sync], pair: &PrimerPair, entry: &'a FileEntry, fountain: Option<&FountainConfig>, alone: bool) -> Self {
        let fountain = fountain.cloned().unwrap_or_default();
        let lengths = match entry.codec {
            CODEC_FOUNTAIN => FountainCodec::new(fountain.clone()).strand_length(entry.size as usize, 0).into_iter().collect(),
            _ => strand_lengths(entry),
        };
        let found = FileReads { alone, ..reads_by_pair(reads, [pair], vec![lengths]).swap_remove(0) };
        Self { reads: Cow::Owned(found), entry, fountain, rows: None }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.reads.strands.is_empty()
    }

    /// Keeps what the strands [`Self::by_start`] sorted hold for [`Self::rebuilt`].
    pub(crate) fn keep(&mut self, rows: Vec<Row>) {
        self.rows = Some(rows);
    }

    /// The file, as [`restore_from_reads`] rebuilds it, or how many of its reads
    /// were looked at. Every way that has to find it is tried, which takes the
    /// longest where none does.
    pub(crate) fn rebuilt(&self, work: u64) -> Result<Vec<u8>, usize> {
        let parity = usize::from(self.entry.rs_parity.unwrap_or_default());
        let tried = Tried::new(strand_count(self.entry));
        if let Some(rows) = &self.rows {
            *tried.all.hedges_by_start.borrow_mut() = Some(rows.clone());
        }
        rebuild_with(&FountainCodec::new(self.fountain.clone()), &self.reads, &tried, self.entry, parity, work)
    }

    pub(crate) fn len(&self) -> usize {
        self.reads.strands.len()
    }

    /// How the file's strands start and how long they are, and whether a start
    /// that is one base off says as much. HEDGES numbers have a base for each
    /// bit, so few others are that near. The others' numbers lie close
    /// together. Nothing for Fountain, whose droplets start with their seeds,
    /// and for `ternary-screened`, whose parity strands have to be undone first.
    fn slots(&self) -> Option<(Slots, bool)> {
        let (size, data) = (self.entry.size as usize, self.entry.data_strands as usize);
        let numbered = |codec: &dyn DnaCodec, number: &dyn Fn(usize) -> Option<Vec<Nucleotide>>| {
            let lengths: Vec<usize> = (0..data).map(|i| codec.strand_length(size, i)).collect::<Option<_>>()?;
            let numbers: Vec<Vec<Nucleotide>> = (0..data).map(number).collect::<Option<_>>()?;
            Some((Slots::new(&numbers, &lengths, usize::from(self.entry.rs_parity.unwrap_or_default())), false))
        };
        match self.entry.codec {
            CODEC_HEDGES => {
                let strands = strand_count(self.entry);
                let codec = hedges_codec_for(data, strands - data);
                let start_len = 8 * codec.index_bytes();
                let start = |i: usize| Some(codec.strand_for(u32::try_from(i).ok()?, &[]).bases()[..start_len].to_vec());
                let by_start = (0..strands).filter_map(|i| Some((start(i)?, vec![i]))).collect();
                Some((Slots { data, by_start, start_len, lengths: vec![codec.strand_len(); strands], first_copy: strands, without_repeats: false }, true))
            }
            CODEC_TERNARY => {
                let codec = TernaryCodec::new(TernaryConfig::no_overlap());
                let (slots, one_off) = numbered(&codec, &|i| codec.number_bases(i).ok())?;
                Some((slots.of_ternary(), one_off))
            }
            CODEC_YINYANG_SCREENED => {
                let strands = strand_count(self.entry).min(ScreenedYinYang::MAX_STRANDS);
                let by_start = (0..strands).flat_map(|i| ScreenedYinYang::starts(i).map(move |start| (start, vec![i]))).collect();
                let lengths = vec![ScreenedYinYang::STRAND_BASES; strands];
                Some((Slots { data, by_start, start_len: ScreenedYinYang::START_BASES, lengths, first_copy: strands, without_repeats: false }, false))
            }
            CODEC_YINYANG => {
                let codec = YinYangCodec::new(YinYangConfig::default());
                numbered(&codec, &|i| codec.number_bases(i).ok())
            }
            _ => None,
        }
    }

    /// The reads of each strand, told by their first bases alone, if enough
    /// start as one of the strands does. That is a look in a table for each
    /// read. [`Self::rebuilt`] compares the reads with each other, or decodes
    /// them all, and spends most of its time on the few that are no whole
    /// strand.
    pub(crate) fn by_start(&self) -> Option<StrandReads> {
        let (data, reads) = (self.entry.data_strands as usize, &self.reads.strands);
        let (slots, one_off) = self.slots()?;
        let told = parallel_map(reads, |read| {
            let near = |slot: &usize| slots.lengths[*slot].abs_diff(read.len()) <= read.len() / 10 + 4;
            match slots.starting_as(read) {
                Some(alike) => alike.into_iter().filter(near).collect(),
                None if one_off => one_error_off(&slots.by_start, slots.start_len, read.bases()).into_iter().collect(),
                None => Vec::new(),
            }
        });
        let fit = told.iter().filter(|of| !of.is_empty()).count();
        if 5 * fit < 2 * reads.len() {
            return None;
        }
        // Of clean reads, all but a few start right. Of noisy ones many do not,
        // and some start as another strand, so there each read goes where the
        // reads that are like it do.
        let told = if 5 * fit < 4 * reads.len() { by_their_like(reads, told, slots.start_len, !one_off) } else { told };
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); slots.lengths.len()];
        for (i, of) in told.iter().enumerate() {
            of.iter().for_each(|&slot| members[slot].push(i));
        }
        let rest: Vec<usize> = (0..reads.len()).filter(|&i| told[i].is_empty()).collect();
        let shared = slots.shared();
        // Which of two strands that start alike a read is of, the start does not
        // say. The parity makes up for a few. But every parity strand of a
        // Yin-Yang file starts as one of data does.
        if 4 * shared.iter().filter(|&&shared| shared).count() > shared.len() - data {
            return None;
        }
        let mut groups = parallel_map(&(0..members.len()).collect::<Vec<_>>(), |&slot| {
            let group = self.reads.voters(&members[slot]);
            // Of two strands in one group, the reads of each together, as they
            // are when all reads are sorted by likeness.
            if !shared[slot] {
                return group;
            }
            cluster_reads(&group, &ClusterConfig::fitted(&group)).into_iter().flatten().map(|i| group[i].clone()).collect()
        });
        let parity = groups.split_off(data);
        let rest = rest.into_iter().map(|i| reads[i].clone()).collect();
        Some(StrandReads { data: groups, parity, told: Some(Told { number: slots.start_len, shared, rest }) })
    }

    /// The reads of each of the file's data strands, which are `written`, for
    /// what is counted of a file's reads once it is there.
    pub(crate) fn of_written(&self, written: &[DnaStrand]) -> StrandReads {
        let slots = self.slots().map_or_else(|| self.droplet_slots(written), |(slots, _)| slots);
        let mut data = vec![Vec::new(); written.len()];
        let mut rest = Vec::new();
        for read in &self.reads.strands {
            let of = read.bases().get(..slots.start_len).and_then(|start| slots.by_start.get(start)).and_then(|of| of.iter().find(|&&slot| slot < written.len()));
            of.map_or(&mut rest, |&slot| &mut data[slot]).push(read.clone());
        }
        StrandReads { data, parity: Vec::new(), told: Some(Told { number: slots.start_len, shared: slots.shared(), rest }) }
    }

    fn droplet_slots(&self, written: &[DnaStrand]) -> Slots {
        let seeds: Vec<Vec<Nucleotide>> = written.iter().map(|droplet| droplet.bases()[..SEED_BASES.min(droplet.len())].to_vec()).collect();
        let lengths: Vec<usize> = written.iter().map(DnaStrand::len).collect();
        Slots::new(&seeds, &lengths, usize::from(self.entry.rs_parity.unwrap_or_default()))
    }

    /// The reads of each of the data strands that a trial has `written`, as a
    /// read of the pool sorts them: by their start, or else by likeness, each
    /// cluster told by its consensus. If they are to be `decoded`, those of HEDGES
    /// are, which a read comes to if the starts are not enough: it finds the
    /// strands whose number was misread, and takes some four times as long.
    pub(crate) fn as_a_read_sorts(&self, written: &[DnaStrand], decoded: bool) -> Vec<Vec<DnaStrand>> {
        let found = &self.reads;
        let by_start = if decoded && self.entry.codec == CODEC_HEDGES { None } else { self.by_start() };
        if let Some(sorted) = by_start {
            return sorted.data;
        }
        if self.entry.codec == CODEC_HEDGES {
            let strands = strand_count(self.entry);
            let codec = hedges_codec_for(written.len(), strands - written.len());
            let mut members: Vec<Vec<usize>> = vec![Vec::new(); strands];
            for named in hedges_named(found, &codec, strands).0 {
                if let Some(slot) = named.strand.and_then(|(index, _)| members.get_mut(index as usize)) {
                    slot.extend(named.members);
                }
            }
            return parallel_map(&members[..written.len()], |members| found.voters(members));
        }
        let sorted = Sorted::default();
        let slots = self.slots().map(|(slots, _)| slots).filter(|slots| slots.start_len <= MOST_STARTING);
        if let Some(slots) = slots {
            let noise = sorted.noise(found);
            return slots.sort(found, &slots.of_one_start(found, noise).1, PlaceBy::Likeness(noise), &sorted.votes).0;
        }
        self.droplet_slots(written).sort(found, sorted.clusters(found), PlaceBy::Start, &sorted.votes).0
    }
}

/// Bases a strand starts with, up to which reads are told by them.
const MOST_STARTING: usize = 16;

/// Bases of a droplet's seed, which its strand starts with.
const SEED_BASES: usize = 32;

/// Sorts reads by the strands of a file, given by how they start and how long
/// they are, votes and corrects these as a pool's own are, and decodes the
/// file. Also how many of the strands there are reads of. What is found
/// without `work` for retries is kept for other files with such strands.
///
/// Each read by its own number comes first ([`Slots::by_number`]). The other
/// ways go by which reads are alike, and strands can be that too.
fn decode_slots(
    (reads, sorted): (&FileReads, &Sorted),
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
    let slots = if entry.codec == CODEC_TERNARY { slots.of_ternary() } else { slots };
    let decode = |(data_groups, parity_groups): ByStrand, work: u64, accept: &mut dyn FnMut(Vec<DnaStrand>, bool) -> bool| {
        let count = data_groups.iter().chain(&parity_groups).filter(|group| !group.is_empty()).count();
        if count >= lengths.len() {
            let limit = RetryLimit { work, per_check, spare };
            let layout = StrandLayout::new(RsConfig::new(parity_per_stripe).with_bases_per_symbol(BASES_PER_SYMBOL), lengths);
            retry_decode_knowing(&sorted.known, (&data_groups, &parity_groups), layout, limit, |strands, many| {
                accept(strands.iter().flatten().map(|strand| strand.as_ref().clone()).collect(), many)
            });
        }
        count
    };
    let vote = |clusters: &[Vec<usize>], by: PlaceBy, work: u64, accept: &mut dyn FnMut(Vec<DnaStrand>, bool) -> bool| decode(slots.sort(reads, clusters, by, &sorted.votes), work, accept);
    let mut restored = None;
    let count = decode(slots.by_number(reads), 0, &mut |strands, many| {
        restored = decode_right(codec, strands, many, entry);
        restored.is_some()
    });
    if restored.is_some() {
        return (count, restored);
    }
    if work == 0 {
        let mut voted = sorted.voted.borrow_mut();
        let (count, sets) = voted.entry((entry.codec, lengths.to_vec(), parity_per_stripe, spare)).or_insert_with(|| {
            let mut sets = Vec::new();
            let count = vote(sorted.clusters(reads), PlaceBy::Start, 0, &mut |strands, many| {
                sets.push((strands, many));
                false
            });
            (count, sets)
        });
        return (*count, sets.iter().find_map(|(strands, many)| decode_right(codec, strands.clone(), *many, entry)));
    }
    let restore = |clusters: &[Vec<usize>], by: PlaceBy, work: u64| {
        let mut restored = None;
        let count = vote(clusters, by, work, &mut |strands, many| {
            restored = decode_right(codec, strands, many, entry);
            restored.is_some()
        });
        (count, restored)
    };
    // A number is a few bases. Of the 32 a droplet's seed takes, too many reads
    // have one wrong.
    let noise = sorted.noise(reads);
    let by_start = if slots.start_len > MOST_STARTING { None } else { Some(slots.of_one_start(reads, noise)) };
    let mut most = 0;
    let likeness = PlaceBy::Likeness(noise);
    if let Some((by_start, with_others)) = &by_start {
        for clusters in [by_start, with_others] {
            let (count, restored) = restore(clusters, likeness, 0);
            most = most.max(count);
            if restored.is_some() {
                return (most, restored);
            }
        }
    }
    let clusters = sorted.clusters(reads);
    let with_others = by_start.as_ref().map(|(_, with_others)| (with_others.as_slice(), likeness, work));
    for (clusters, by, work) in [Some((clusters, PlaceBy::Start, 0)), Some((clusters, likeness, work)), with_others].into_iter().flatten() {
        let (count, restored) = restore(clusters, by, work);
        most = most.max(count);
        if restored.is_some() {
            return (most, restored);
        }
    }
    let apart = slots.told_apart(reads, clusters);
    if apart.is_none() && !slots.some_start_alike() {
        return (most, None);
    }
    let (count, restored) = restore(apart.as_deref().unwrap_or(clusters), PlaceBy::SharedStart, work);
    (count.max(most), restored)
}

/// How clusters of reads are put to strands.
#[derive(Clone, Copy, PartialEq)]
enum PlaceBy {
    /// What their votes start like. Enough for most files, and right for one
    /// that repeats itself, whose strands are more alike than noisy reads.
    Start,
    /// The same for strands that hold the same, as all do of a file with one
    /// data strand. Those that share a cluster get a part of it each: a wrong
    /// vote of all is wrong in every strand, and of many votes the parity
    /// corrects some.
    SharedStart,
    /// The start, which is a few bases and can be read wrong, and the rest
    /// ([`by_likeness`]). The number is the share of its bases that a read
    /// differs in from another of its strand.
    Likeness(f64),
}

/// The reads of every data strand, and those of every parity strand.
type ByStrand = (Vec<Vec<DnaStrand>>, Vec<Vec<DnaStrand>>);

/// The strands a file was written as: how each starts and how long it is.
struct Slots {
    data: usize,
    /// Data strands, then parity strands, by how they start.
    by_start: HashMap<Vec<Nucleotide>, Vec<usize>>,
    start_len: usize,
    lengths: Vec<usize>,
    /// The first parity strand of a stripe with one data strand, which its
    /// parity repeats.
    first_copy: usize,
    /// Whether the codec never writes one base twice in a row, as ternary.
    /// Parity over several strands does so once in four bases.
    without_repeats: bool,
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
        let strands = starts.len() + parity.len();
        Self {
            first_copy: match rs.data_per_stripe() {
                1 => starts.len(),
                per_stripe if starts.len() % per_stripe == 1 => strands - parity_per_stripe.min(parity.len()),
                _ => strands,
            },
            data: starts.len(),
            by_start,
            start_len: starts.first().map_or(0, Vec::len),
            lengths: lengths.iter().copied().chain(parity_lengths).collect(),
            without_repeats: false,
        }
    }

    fn of_ternary(self) -> Self {
        Self { without_repeats: true, ..self }
    }

    /// Whether several strands start alike and nothing but their length, if
    /// that, tells them apart.
    fn some_start_alike(&self) -> bool {
        self.by_start.values().any(|slots| {
            let one_kind = |repeats: bool| slots.iter().filter(|&&slot| !self.without_repeats || self.can_repeat(slot) == repeats).count() > 1;
            one_kind(false) || one_kind(true)
        })
    }

    /// Whether a strand of ternary can have one base twice in a row.
    fn can_repeat(&self, slot: usize) -> bool {
        slot >= self.data && slot < self.first_copy
    }

    /// Whether another strand of about its length starts as each one does.
    fn shared(&self) -> Vec<bool> {
        let mut shared = vec![false; self.lengths.len()];
        for slots in self.by_start.values().filter(|slots| slots.len() > 1) {
            for &slot in slots {
                shared[slot] = slots.iter().any(|&other| other != slot && (!self.without_repeats || self.can_repeat(slot) == self.can_repeat(other)) && self.lengths[slot].abs_diff(self.lengths[other]) <= self.lengths[slot] / 10 + 4);
            }
        }
        shared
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

    /// The strands that start as this one does and can be it.
    fn starting_as(&self, strand: &DnaStrand) -> Option<Vec<usize>> {
        let slots = self.by_start.get(strand.bases().get(..self.start_len)?)?;
        if !self.without_repeats {
            return Some(slots.clone());
        }
        let has_none = is_without_repeats(strand);
        Some(slots.iter().copied().filter(|&slot| self.can_repeat(slot) != has_none).collect())
    }

    /// The reads of every data strand and of every parity strand, by the number
    /// that each read starts with, of those that are as long as its strand.
    /// What else they hold is not looked at: a file that repeats itself has
    /// strands that differ in the number alone, and other ways take these for
    /// reads of one.
    fn by_number(&self, reads: &FileReads) -> ByStrand {
        let told = parallel_map(&reads.strands, |read| -> Vec<usize> { self.starting_as(read).into_iter().flatten().filter(|&slot| self.lengths[slot] == read.len()).collect() });
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); self.lengths.len()];
        for (read, slots) in told.into_iter().enumerate() {
            slots.into_iter().for_each(|slot| members[slot].push(read));
        }
        let mut groups = parallel_map(&members, |members| reads.voters(members));
        let parity = groups.split_off(self.data);
        (groups, parity)
    }

    /// Clusters of the reads that start with the same number, whatever their
    /// length. Strands that are alike but for the number are not mixed, as they
    /// are when all reads are put together by likeness, and what was read as
    /// another's number is a cluster of its own if it holds something else.
    /// Then the same with the reads that start with no number, each alone: a
    /// few reads of a strand are not enough without them.
    fn of_one_start(&self, reads: &FileReads, noise: f64) -> (Vec<Vec<usize>>, Vec<Vec<usize>>) {
        let mut others: Vec<Vec<usize>> = Vec::new();
        let mut starts: BTreeMap<Vec<u8>, Vec<usize>> = BTreeMap::new();
        for (i, read) in reads.strands.iter().enumerate() {
            if let Some(start) = read.bases().get(..self.start_len).filter(|start| self.by_start.contains_key(*start)) {
                starts.entry(start.iter().map(|base| base.to_bits()).collect()).or_default().push(i);
            } else {
                others.push(vec![i]);
            }
        }
        let mut clusters = parallel_map(&starts.into_values().collect::<Vec<_>>(), |members| -> Vec<Vec<usize>> {
            let strands: Vec<DnaStrand> = members.iter().map(|&i| reads.strands[i].clone()).collect();
            cluster_reads(&strands, &within(noise)).into_iter().map(|cluster| cluster.into_iter().map(|i| members[i]).collect()).collect()
        })
        .concat();
        clusters.sort_by_key(|cluster| std::cmp::Reverse(cluster.len()));
        let with_others = clusters.iter().cloned().chain(others).collect();
        (clusters, with_others)
    }

    /// The reads of every data strand and of every parity strand
    /// ([`sort_by_strand`]).
    fn sort(&self, reads: &FileReads, clusters: &[Vec<usize>], by: PlaceBy, votes: &Votes) -> ByStrand {
        sort_by_strand((reads, clusters, by, votes), &self.lengths, self.data, self.start_len, |strand| self.starting_as(strand))
    }
}

/// The reads of every data strand and of every parity strand, from clusters of
/// reads of one strand each. The strands were written with these `lengths`, the
/// first `data` of them data strands, and `strands_of` says which start as the
/// vote of a cluster does, going by its first `start_len` bases.
fn sort_by_strand(
    (reads, clusters, by, votes): (&FileReads, &[Vec<usize>], PlaceBy, &Votes),
    lengths: &[usize],
    data: usize,
    start_len: usize,
    strands_of: impl Fn(&DnaStrand) -> Option<Vec<usize>> + Sync,
) -> ByStrand {
    /// Reads for each strand that a cluster is worth sharing out with.
    const LEAST_SHARE: usize = 4;
    let mut kinds = lengths.to_vec();
    kinds.sort_unstable();
    kinds.dedup();
    let strands_of = |vote: &DnaStrand| -> Vec<usize> { strands_of(vote).into_iter().flatten().filter(|&strand| strand < lengths.len()).collect() };
    let shares = |cluster: &[usize], strands: &[usize]| by == PlaceBy::SharedStart && cluster.len() >= LEAST_SHARE * strands.len();
    let vote = |cluster: &[usize]| -> Option<Cluster> {
        let group = reads.voters(cluster);
        let mut read_lengths: Vec<usize> = group.iter().map(DnaStrand::len).collect();
        read_lengths.sort_unstable();
        let typical = read_lengths[read_lengths.len() / 2];
        // The length nearest the reads' first: strands of different
        // lengths can start alike.
        let mut kinds: Vec<usize> = kinds.iter().copied().filter(|len| len.abs_diff(typical) <= typical / 10 + 4).collect();
        kinds.sort_by_key(|len| len.abs_diff(typical));
        let mut first = None;
        for len in kinds {
            let vote = votes.of(cluster, len, || Some(build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?.sequence))?;
            let mut strands = strands_of(&vote);
            // Parity is up to three bases longer than the strand it
            // repeats.
            if !shares(cluster, &strands) {
                strands.retain(|&strand| lengths[strand] == len);
            }
            if !strands.is_empty() {
                return Some(Cluster { vote, reads: cluster.to_vec(), starts_as: strands });
            }
            first.get_or_insert(vote);
        }
        Some(Cluster { vote: first?, reads: cluster.to_vec(), starts_as: Vec::new() })
    };
    let clusters = parallel_map(clusters, |cluster| vote(cluster)).into_iter().flatten();
    let members = match by {
        PlaceBy::Likeness(noise) => by_likeness(clusters.collect(), noise, lengths.len(), start_len, (&strands_of, &vote)),
        PlaceBy::Start | PlaceBy::SharedStart => {
            let mut members: Vec<Vec<usize>> = vec![Vec::new(); lengths.len()];
            for Cluster { reads, starts_as, .. } in clusters {
                if shares(&reads, &starts_as) {
                    reads.iter().zip(starts_as.iter().cycle()).for_each(|(&read, &strand)| members[strand].push(read));
                } else {
                    starts_as.into_iter().for_each(|strand| members[strand].extend_from_slice(&reads));
                }
            }
            members
        }
    };
    let mut groups: Vec<Vec<DnaStrand>> = parallel_map(&members, |members| reads.voters(members));
    let parity = groups.split_off(data);
    (groups, parity)
}

/// Reads that are of one strand.
struct Cluster {
    vote: DnaStrand,
    reads: Vec<usize>,
    /// Strands that start as the vote does.
    starts_as: Vec<usize>,
}

/// Clusters in doubt times strands, up to which each is compared with every
/// strand, and clusters like no strand that are compared with each other. A
/// comparison takes about 30 microseconds.
const MOST_VOTES_COMPARED: usize = 1 << 19;
const MOST_UNLIKE: usize = 256;

/// Wrong, lost or gained bases in the start of a vote, up to which the strand
/// it is of is looked for.
const MOST_START_ERRORS: usize = 2;

/// The reads of each of `strands` strands, from clusters, the largest first.
///
/// A start is a few bases and can be read as that of another strand or of none.
/// So a strand gets the largest cluster that starts like it, and what is like
/// that cluster over its whole length. Clusters that are like no strand's are
/// put together with those they are like, and go to the strand without reads
/// that they start most nearly like. Single reads, which are wrong most often,
/// come after all that have a vote.
fn by_likeness(
    clusters: Vec<Cluster>,
    noise: f64,
    strands: usize,
    start_len: usize,
    (strands_of, vote): (&(impl Fn(&DnaStrand) -> Vec<usize> + Sync), &(impl Fn(&[usize]) -> Option<Cluster> + Sync)),
) -> Vec<Vec<usize>> {
    // Two single reads both have errors.
    let within_noise = |errors: usize, vote: &DnaStrand| errors as f64 <= 2.0 * noise * vote.len() as f64;
    let alike = |a: &DnaStrand, b: &DnaStrand| within_noise(edit_distance(a.bases(), b.bases()), a);
    // With too many to compare, a cluster is taken for what it starts like.
    let doubtful = clusters.iter().filter(|cluster| cluster.reads.len() == 1 || cluster.starts_as.is_empty()).count();
    let compare = doubtful.saturating_mul(strands) <= MOST_VOTES_COMPARED;

    let mut members: Vec<Vec<usize>> = vec![Vec::new(); strands];
    // Of each strand, the vote of its largest cluster.
    let mut found: Vec<Option<DnaStrand>> = vec![None; strands];
    let mut left: Vec<Cluster> = Vec::new();
    for cluster in clusters {
        let waits = cluster.reads.len() == 1 && compare;
        let of: Vec<usize> = cluster.starts_as.iter().copied().filter(|&strand| !waits && found[strand].as_ref().is_none_or(|first| alike(first, &cluster.vote))).collect();
        for &strand in &of {
            found[strand].get_or_insert_with(|| cluster.vote.clone());
            members[strand].extend_from_slice(&cluster.reads);
        }
        if of.is_empty() {
            left.push(cluster);
        }
    }
    if !compare {
        return members;
    }

    let like = parallel_map(&left, |Cluster { vote, .. }| {
        let errors = found.iter().enumerate().filter_map(|(i, other)| Some((edit_distance(vote.bases(), other.as_ref()?.bases()), i)));
        errors.min().filter(|&(errors, _)| within_noise(errors, vote)).map(|(_, i)| i)
    });
    let mut unlike: Vec<Vec<Cluster>> = Vec::new();
    for (cluster, like) in left.into_iter().zip(like) {
        if let Some(strand) = like {
            members[strand].extend(cluster.reads);
        } else if let Some(others) = unlike.iter_mut().take(MOST_UNLIKE).find(|others| alike(&others[0].vote, &cluster.vote)) {
            others.push(cluster);
        } else {
            unlike.push(vec![cluster]);
        }
    }
    // Of those put together a vote of all is better than of the largest.
    let mut unlike: Vec<Cluster> = parallel_map(&unlike, |alike| match &alike[..] {
        [one] => Some(Cluster { vote: one.vote.clone(), reads: one.reads.clone(), starts_as: one.starts_as.clone() }),
        many => vote(&many.iter().flat_map(|cluster| cluster.reads.iter().copied()).collect::<Vec<usize>>()),
    })
    .into_iter()
    .flatten()
    .collect();
    unlike.sort_by_key(|cluster| std::cmp::Reverse(cluster.reads.len()));
    // What starts as a strand does first, so that the rest have fewer to
    // choose from. A vote of the wrong length can start right.
    for errors in 0..=MOST_START_ERRORS {
        if errors > 0 {
            unlike.truncate(MOST_UNLIKE);
        }
        unlike.retain_mut(|cluster| {
            if found.iter().all(Option::is_some) {
                return false;
            }
            let free = |strands: &[usize]| strands.iter().copied().filter(|&strand| found[strand].is_none()).collect::<Vec<usize>>();
            let mut near = free(&starts_near(&cluster.vote, start_len, errors, strands_of));
            near.sort_unstable();
            near.dedup();
            // Of two as near, either can be wrong.
            let only = near.first().copied().filter(|_| near.len() == 1);
            let strand = if errors == 0 { free(&cluster.starts_as).first().copied().or(only) } else { only };
            if let Some(strand) = strand {
                found[strand] = Some(cluster.vote.clone());
                members[strand].append(&mut cluster.reads);
            }
            strand.is_none()
        });
    }
    members
}

/// The strands that start like `vote` with this many of its first `start_len`
/// bases read wrong, lost or gained, or fewer.
fn starts_near(vote: &DnaStrand, start_len: usize, errors: usize, strands_of: &impl Fn(&DnaStrand) -> Vec<usize>) -> Vec<usize> {
    let mut starts: Vec<Vec<Nucleotide>> = vec![vote.bases().to_vec()];
    // A longer start is a seed, which two errors do not make another of.
    for _ in 0..if start_len <= 16 { errors } else { 1 } {
        let changed = |bases: &Vec<Nucleotide>| {
            let at_each = |at: usize| {
                let (before, from) = bases.split_at(at);
                let changes = Nucleotide::ALL.into_iter().flat_map(move |base| [[before, &[base], &from[1..]].concat(), [before, &[base], from].concat()]);
                changes.chain([[before, &from[1..]].concat()]).collect::<Vec<_>>()
            };
            (0..start_len.min(bases.len())).flat_map(at_each).collect::<Vec<_>>()
        };
        starts = starts.iter().flat_map(changed).collect();
    }
    starts.into_iter().flat_map(|bases| strands_of(&DnaStrand::new(bases))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscall::{CodecKind, NucleOS};
    use nucle_synth::noise::{NoiseEngine, SimulationConfig};
    use nucle_synth::profiles::HardwareProfile;

    /// `copies` reads of every strand through `profile`'s realistic channel.
    fn reads_of(strands: &[DnaStrand], profile: HardwareProfile, copies: u32, seed: u64) -> Vec<DnaStrand> {
        reads_through(SimulationConfig::realistic(profile, copies, seed), strands)
    }

    /// Reads through the older channel, in which a strand is read about as often
    /// as any other of its pool and each read has errors of its own. For tests of
    /// which reads belong together, and not of how many strands are left wrong.
    fn evenly_read(strands: &[DnaStrand], profile: HardwareProfile, copies: u32, seed: u64) -> Vec<DnaStrand> {
        reads_through(SimulationConfig::independent_copies(profile, copies, seed), strands)
    }

    fn reads_through(channel: SimulationConfig, strands: &[DnaStrand]) -> Vec<DnaStrand> {
        let collection = StrandCollection::from_strands(strands.to_vec(), 0);
        let result = NoiseEngine::new(channel).simulate(&collection);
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

    fn random(len: usize, seed: u64) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(seed);
        (0..len).map(|_| rng.gen_u8()).collect()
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

    /// Reads of a HEDGES file are told by the number they start with, if most
    /// have it right. Those that do not are the ones with errors, and what is
    /// counted of the reads has to have them, each with its own strand.
    #[test]
    fn reads_whose_number_was_misread_are_placed_once_the_strands_are_known() {
        let bytes = data(1600, 4);
        let mut os = NucleOS::new(4);
        os.dna_write_with_codec("f", &bytes, 0, CodecKind::Hedges).unwrap();
        let header = os.archive_header();
        let written: Vec<DnaStrand> = os.pool.get_data_strands(&os.catalog.get_by_name("f").unwrap().file_id).into_iter().cloned().collect();
        let pair = &library(1).primers[0];
        let inner: Vec<DnaStrand> = written.iter().map(|strand| pair.untag_strand(strand).unwrap()).collect();
        let result = NoiseEngine::new(SimulationConfig::realistic(HardwareProfile::ArrayLowFidelity, 12, 9)).simulate(&StrandCollection::from_strands(written, 0));
        let reads: Vec<DnaStrand> = result.pool.strands.iter().map(|read| read.sequence.clone()).collect();

        let found = PoolReads::find(&reads, pair, &header.files[0], None, true);
        let sorted = found.by_start().unwrap();
        let start = |read: &&DnaStrand| inner.iter().any(|strand| read.bases().starts_with(&strand.bases()[..16]));
        let wrong = found.reads.strands.iter().filter(|read| !start(read)).count();
        assert!(10 * wrong > found.reads.strands.len(), "{wrong} of {} reads have an error in the number", found.reads.strands.len());
        let placed = sorted.placed(&inner.iter().map(Some).collect::<Vec<_>>());
        assert!(100 * placed.len() > 98 * found.reads.strands.len(), "{} of {} were placed", placed.len(), found.reads.strands.len());
        // The simulation knows which strand each read is of.
        let from: HashMap<DnaStrand, usize> =
            result.pool.strands.iter().flat_map(|read| PoolReads::find(&[&read.sequence], pair, &header.files[0], None, true).reads.into_owned().strands.into_iter().map(|strand| (strand, read.source))).collect();
        let astray = placed.iter().filter(|(strand, read)| from[*read] != *strand).count();
        assert_eq!(astray, 0, "of {}", placed.len());
    }

    /// Of a large file, many strands are read once or twice, and dozens of
    /// those wrong. With a droplet lost the parity is of no use, and 64 were
    /// left out at most.
    #[test]
    fn a_large_fountain_file_comes_back_with_dozens_of_droplets_read_once_and_wrong() {
        let bytes = data(32_000, 9).iter().zip(0u32..).map(|(byte, i)| byte ^ (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect::<Vec<u8>>();
        let mut os = NucleOS::new(4);
        os.dna_write_with_codec("f", &bytes, 0, CodecKind::Fountain).unwrap();
        let header = os.archive_header();
        let written = os.pool.get_data_strands(&os.catalog.get_by_name("f").unwrap().file_id);
        let mut reads: Vec<DnaStrand> = Vec::new();
        for (i, strand) in written.iter().enumerate() {
            match i % 30 {
                // Lost, and read once, with an error past the seed.
                7 if i < 90 => {}
                11 => {
                    let mut wrong = strand.bases().to_vec();
                    wrong[80] = wrong[80].complement();
                    reads.push(DnaStrand::new(wrong));
                }
                _ => reads.extend([(*strand).clone(), (*strand).clone(), (*strand).clone()]),
            }
        }
        let wrong = written.len() / 30;
        assert!(wrong > 64, "{wrong}");
        let found = PoolReads::find(&reads, &library(1).primers[0], &header.files[0], None, true);
        assert_eq!(found.rebuilt(RETRY_WORK).as_ref(), Ok(&bytes));
    }

    /// Files of 10 KB from 5 Illumina reads per strand lose some 25 of their 960
    /// droplets, and ten or twenty are wrong. With half as many to spare as the
    /// file needs that is little, but the wrong ones have to be told apart: 14
    /// of 40 files came back, and these three did not.
    #[test]
    fn a_fountain_file_comes_back_from_few_reads() {
        for i in 1..4 {
            let mut rng = StableRng::seed_from_u64(90_000 + i);
            let bytes: Vec<u8> = (0..10_240).map(|_| rng.gen_u8()).collect();
            let noise = SimulationConfig::realistic(HardwareProfile::Illumina, 5, 2_000_000 + i);
            let mut os = NucleOS::new(4).with_noise(noise);
            os.dna_write_with_codec("f", &bytes, 4, CodecKind::Fountain).unwrap();
            assert!(os.dna_read("f").is_ok_and(|read| read == bytes), "file {i}");
        }
    }

    /// Files of 1 KB from 10 Nanopore reads per strand. Which droplets are wrong
    /// can be told in more than one way there, and these came back only once
    /// more of them were tried, and more orders of the droplets.
    #[test]
    fn a_small_fountain_file_comes_back_from_noisy_reads() {
        for i in [1_026, 1_041, 1_044] {
            let mut rng = StableRng::seed_from_u64(90_000 + i);
            let bytes: Vec<u8> = (0..1_024).map(|_| rng.gen_u8()).collect();
            let noise = SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 10, 2_000_000 + i);
            let mut os = NucleOS::new(4).with_noise(noise);
            os.dna_write_with_codec("f", &bytes, 4, CodecKind::Fountain).unwrap();
            assert!(os.dna_read("f").is_ok_and(|read| read == bytes), "file {i}");
        }
    }

    /// A set of 16,000 droplets, 3,000 of them another file's, was put in order
    /// three times, and told apart three times in each, for every selection of
    /// its reads: seven minutes to say that it does not come back.
    #[test]
    fn the_search_for_wrong_droplets_has_a_bound() {
        let codec = FountainCodec::default_codec();
        let of = |droplets: usize, work: u64| orders_tried(&codec, droplets, droplets * 32 / 3, work);
        assert_eq!([105, 200, 282, 1_920, 4_800, 9_600, 16_000].map(|droplets| of(droplets, RETRY_WORK)), [22, 6, 3, 3, 3, 1, 1]);
        for droplets in (50..=FountainCodec::CHECKED_DROPLETS).step_by(97) {
            for work in [RETRY_WORK, Mixed::RETRY_WORK, RETRY_WORK / 10_000, 0] {
                assert!(of(droplets, work) as u64 * codec.work_of_a_set(droplets, droplets * 32 / 3) <= work, "{droplets} droplets, {work}");
            }
        }
        // Without the primer pair in the header many pairs are tried, and first
        // with no work at all.
        assert_eq!((of(105, 0), of(105, RETRY_WORK / 640), of(16_000, Mixed::RETRY_WORK)), (0, 3, 0));
    }

    #[test]
    fn a_restore_says_how_many_files_are_left_when_one_does_not_come_back() {
        let mut os = NucleOS::new(4);
        for name in ["a", "b", "c"] {
            os.dna_write_with_codec(name, &data(900, 5), 2, CodecKind::Ternary).unwrap();
        }
        let library = library(3);
        // Of the first two files a third of the strands are lost.
        let lost = |i: usize, strand: &DnaStrand| i.is_multiple_of(3) && library.primers[..2].iter().any(|pair| pair.untag_strand(strand).is_some());
        let reads: Vec<DnaStrand> = os.strands_with_header().unwrap().into_iter().enumerate().filter(|(i, strand)| !lost(*i, strand)).map(|(_, strand)| strand).collect();
        let said = std::cell::RefCell::new(Vec::new());
        let report = restore_and_say(&reads, None, &|what| said.borrow_mut().push(what)).unwrap();
        assert_eq!(report.files.iter().map(|file| file.bytes.is_some()).collect::<Vec<_>>(), [false, false, true]);
        assert_eq!(said.into_inner(), ["'a' could not be rebuilt. Files left to look at: 2.", "'b' could not be rebuilt. Files left to look at: 1."]);
    }

    #[test]
    fn a_start_with_one_error_is_told_if_it_is_near_one_strand_only() {
        let bases = |text: &str| DnaStrand::from_str(text).unwrap().bases().to_vec();
        let starts: HashMap<Vec<Nucleotide>, Vec<usize>> = [("ACGTACGT", vec![0]), ("ACGTACGA", vec![1]), ("TTGGCCAA", vec![2]), ("GGGGTTTT", vec![3, 4])].map(|(start, of)| (bases(start), of)).into();
        let told = |read: &str| one_error_off(&starts, 8, &bases(read));
        // One base read as another, lost, and gained.
        assert_eq!((told("TTGCCCAAG"), told("TTGGCAAGC"), told("TTGGGCCAAG")), (Some(2), Some(2), Some(2)));
        // Between two strands, near one of two that start alike, two errors
        // off, and too short to say.
        assert_eq!((told("ACGTACGCA"), told("GGGCTTTTA"), told("TTCCCCAAG"), told("TTGGCCA")), (None, None, None, None));
    }

    /// Reads of HEDGES strands with one payload are the same past the number
    /// and the few bases it still changes.
    #[test]
    fn reads_of_strands_with_the_same_contents_stay_with_their_numbers() {
        for codec in [CodecKind::Hedges, CodecKind::Ternary] {
            let mut os = NucleOS::new(4);
            os.dna_write_with_codec("f", &[42; 1600], 0, codec).unwrap();
            let header = os.archive_header();
            let written: Vec<DnaStrand> = os.pool.get_data_strands(&os.catalog.get_by_name("f").unwrap().file_id).into_iter().cloned().collect();
            let mut had = vec![0; written.len()];
            let result = NoiseEngine::new(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 12, 9)).simulate(&StrandCollection::from_strands(written, 0));
            result.pool.strands.iter().for_each(|read| had[read.source] += 1);
            let reads: Vec<DnaStrand> = result.pool.strands.iter().map(|read| read.sequence.clone()).collect();
            let sorted = PoolReads::find(&reads, &library(1).primers[0], &header.files[0], None, true).by_start().unwrap();
            let robbed = sorted.data.iter().zip(&had).filter(|(group, &had)| 3 * group.len() < had).count();
            assert!(10 * robbed < had.len(), "{codec:?}: {robbed} of {} strands have less than a third of their reads", had.len());
        }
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

    /// An archive read once by a noisy channel, beside one read many times,
    /// leaves reads that no listed file accounts for. Other DNA does not, with
    /// primers or without.
    #[test]
    fn reads_of_an_archive_that_is_not_listed_are_noticed() {
        let mut rng = StableRng::seed_from_u64(51);
        let mut other = |pair: Option<&PrimerPair>| {
            let strand = DnaStrand::new((0..152).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect());
            pair.map_or(strand.clone(), |pair| pair.tag_strand(&strand))
        };
        let mut os = NucleOS::new(4);
        os.dna_write_with_codec("a", &data(60, 1), 4, CodecKind::Ternary).unwrap();
        let first = evenly_read(&os.strands_with_header().unwrap(), HardwareProfile::OxfordNanopore, 40, 1);
        let restored = |more: Vec<DnaStrand>| {
            let report = restore_from_reads(&[first.clone(), more].concat(), None).unwrap();
            assert!(report.files.len() == 1 && report.files[0].bytes.is_some());
            (report.others, report.header_problems)
        };
        assert_eq!(restored(Vec::new()), Default::default());
        let pairs = [None, Some(library(1).primers[0].clone()), Some(primers())];
        for pair in &pairs {
            assert_eq!(restored((0..3_000).map(|_| other(pair.as_ref())).collect()), Default::default(), "{pair:?}");
        }

        // One of its files has the primers of the first and one has others,
        // and its header has strands of its own. If one of these can be read,
        // the header is known to be incomplete.
        let mut second = NucleOS::new(4);
        for i in 0..2 {
            second.dna_write_with_codec(&format!("another archive's file, {i}"), &data(70, 2 + i), 4, CodecKind::Ternary).unwrap();
        }
        let second = second.strands_with_header().unwrap();
        let mut without_a_strand = 0;
        for seed in 0..6 {
            let (others, problems) = restored(evenly_read(&second, HardwareProfile::OxfordNanopore, 1, seed));
            assert!(others.of_header >= 3 || others.of_files >= 4 || !problems.is_empty(), "{seed}: {others:?}");
            if problems.is_empty() {
                without_a_strand += 1;
                assert!(others.note().unwrap().contains("perhaps another archive"));
            }
        }
        assert!(without_a_strand > 0);
        let both = OtherReads { of_header: 6, of_files: 212, a_file: false }.note().unwrap();
        assert!(both.starts_with("212 reads carry primers that no listed file has, and 6 reads"), "{both}");
        assert_eq!(OtherReads::default().note(), None);
    }

    /// However few and however wrong the reads of an archive are, they are of
    /// files that its header lists.
    #[test]
    fn reads_of_listed_files_are_never_taken_for_anothers() {
        let mut os = NucleOS::new(8);
        for i in 0..8u32 {
            let codec = [CodecKind::Hedges, CodecKind::Ternary, CodecKind::YinYang, CodecKind::Fountain][i as usize % 4];
            os.dna_write_with_codec(&format!("{i}"), &data(20 + 20 * i, i), 6, codec).unwrap();
        }
        let strands = os.strands_with_header().unwrap();
        for (i, profile) in [HardwareProfile::Illumina, HardwareProfile::OxfordNanopore].into_iter().enumerate() {
            for copies in [1, 2, 8] {
                // The header has to be read, whatever becomes of the files.
                let mut reads = reads_of(&strands, profile, copies, 10 * i as u64 + u64::from(copies));
                reads.extend(crate::header::header_strands(&os.archive_header()).unwrap());
                let report = restore_from_reads(&reads, None).unwrap();
                assert_eq!((report.files.len(), report.others), (8, OtherReads::default()), "{profile:?}, {copies}");
            }
        }
    }

    /// So does one that is read often, with molecules that lack a stretch.
    #[test]
    fn an_archive_that_is_read_often_leaves_no_reads_over() {
        for seed in 0..12 {
            let mut os = NucleOS::new(4);
            os.dna_write_with_codec("a file", &random(60, seed), 4, CodecKind::Ternary).unwrap();
            let reads = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::Illumina, 100, seed);
            let report = restore_from_reads(&reads, None).unwrap();
            assert!(report.files[0].bytes.is_some() && report.header_problems.is_empty(), "{seed}: {:?}", report.header_problems);
            assert_eq!(report.others, OtherReads::default(), "{seed}");
        }
    }

    /// Archives in one tube that were all read well account for every read,
    /// though their headers have strands that are alike.
    #[test]
    fn archives_that_are_all_listed_leave_no_reads_over() {
        for (seed, copies) in [(0, &[60, 12][..]), (1, &[12, 60]), (2, &[50, 12, 25]), (3, &[25, 25, 25])] {
            let mut reads = Vec::new();
            for (archive, &copies) in (0u32..).zip(copies) {
                let mut os = NucleOS::new(4);
                os.dna_write_with_codec(&format!("archive {archive}/a file"), &data(60 + 9 * archive, 7 * archive + seed), 4, CodecKind::Ternary).unwrap();
                reads.extend(evenly_read(&os.strands_with_header().unwrap(), HardwareProfile::OxfordNanopore, copies, u64::from(10 * seed + archive)));
            }
            let report = restore_from_reads(&reads, None).unwrap();
            assert!(report.header_problems.is_empty() && report.files.len() == copies.len(), "{seed}: {:?}", report.header_problems);
            assert!(report.files.iter().all(|file| file.bytes.is_some()), "{seed}");
            assert_eq!(report.others, OtherReads::default(), "{seed}");
        }
    }

    /// Reads of two pools in one tube that both began with the first primer
    /// pair, `copies` of each strand.
    fn of_two_pools(codec: CodecKind, sizes: [u32; 2], copies: [u32; 2]) -> (Vec<Vec<u8>>, RestoreReport) {
        let mut reads = Vec::new();
        let mut files = Vec::new();
        for (i, (size, copies)) in sizes.into_iter().zip(copies).enumerate() {
            let mut os = NucleOS::new(4);
            let bytes = data(size, 40 + i as u32);
            // The names make headers of two sizes.
            os.dna_write_with_codec(["a", "the other pool's file, by name"][i], &bytes, 4, codec).unwrap();
            reads.extend(reads_of(&os.strands_with_header().unwrap(), HardwareProfile::Illumina, copies, 60 + i as u64));
            files.push(bytes);
        }
        (files, restore_from_reads(&reads, None).unwrap())
    }

    /// Two files under one primer pair have two strands of each number.
    #[test]
    fn two_files_with_the_same_primers_are_told_apart() {
        for codec in [CodecKind::Hedges, CodecKind::Ternary, CodecKind::YinYang] {
            // By how often each was read, and by the hash.
            for (sizes, copies) in [([700, 650], [60, 12]), ([700, 650], [12, 60]), ([110, 120], [12, 12])] {
                let (files, report) = of_two_pools(codec, sizes, copies);
                for (restored, bytes) in report.files.iter().zip(&files) {
                    assert!(restored.bytes.as_ref() == Some(bytes), "{codec:?}, {sizes:?} bytes at {copies:?}: {} {:?}", restored.name, restored.problem);
                }
            }
        }
    }

    /// Three pools of two files each, read as often through nanopore. The
    /// reads of each number were voted as if they were of one strand, which
    /// took minutes and gave a file or two, and there were too many choices of
    /// strands to try each.
    #[test]
    fn files_with_the_same_primers_are_told_apart_by_their_parity() {
        for (codec, copies) in [(CodecKind::Hedges, 20), (CodecKind::Ternary, 12), (CodecKind::YinYang, 12), (CodecKind::TernaryScreened, 12), (CodecKind::YinYangScreened, 12)] {
            let mut reads = Vec::new();
            let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            for (pool, sizes) in [(1, [400, 150]), (2, [40, 400]), (3, [400, 150])] {
                let mut os = NucleOS::new(4);
                for (file, size) in sizes.into_iter().enumerate() {
                    let (name, bytes) = (format!("{pool}/{file}"), random(size, 100 * pool + file as u64));
                    os.dna_write_with_codec(&name, &bytes, 4, codec).unwrap();
                    files.insert(name, bytes);
                }
                reads.extend(evenly_read(&os.strands_with_header().unwrap(), HardwareProfile::OxfordNanopore, copies, pool));
            }
            let said = RefCell::new(Vec::new());
            let report = restore_and_say(&reads, None, &|what| said.borrow_mut().push(what)).unwrap();
            assert_eq!(report.files.len(), 6);
            for file in &report.files {
                assert!(file.bytes.as_ref() == Some(&files[&file.name]), "{codec:?}, {}: {:?}", file.name, file.problem);
            }
            assert!(said.borrow().len() == 2 && said.borrow()[0].contains("3 files have the same primers"), "{said:?}");
        }
    }

    /// From the strands of two orders as they are, each there as often as the
    /// others, some turned round. What one read alone said was left out as a
    /// misreading, so that no strand was left.
    #[test]
    fn files_with_the_same_primers_are_told_apart_in_clean_strands() {
        let codecs = [CodecKind::Hedges, CodecKind::Ternary, CodecKind::YinYang, CodecKind::TernaryScreened, CodecKind::YinYangScreened];
        let text: Vec<u8> = b"one line of a log, again and again\n".iter().copied().cycle().take(500).collect();
        let pairs = codecs.iter().enumerate().flat_map(|(i, &one)| codecs[i..].iter().map(move |&other| [one, other]));
        for (codecs, copies) in pairs.flat_map(|codecs| [(codecs, [1, 1]), (codecs, [2, 1])]) {
            for files in [[random(700, 1), random(650, 2)], [random(300, 3), text.clone()]] {
                let mut reads = Vec::new();
                for ((name, bytes), (codec, copies)) in ["a", "b"].iter().zip(&files).zip(codecs.iter().zip(copies)) {
                    let mut os = NucleOS::new(4);
                    os.dna_write_with_codec(name, bytes, 4, *codec).unwrap();
                    (0..copies).for_each(|_| reads.extend(os.strands_with_header().unwrap()));
                }
                reads.iter_mut().step_by(2).for_each(|read| *read = read.reverse_complement());
                let report = restore_from_reads(&reads, None).unwrap();
                assert_eq!(report.files.len(), 2);
                for file in &report.files {
                    let bytes = &files[usize::from(file.name == "b")];
                    assert!(file.bytes.as_ref() == Some(bytes), "{codecs:?}, {copies:?} of each strand, {}: {:?}", file.name, file.problem);
                }
            }
        }
    }

    /// Where they cannot be, the error says which two and what to do.
    #[test]
    fn files_with_the_same_primers_that_fail_are_named() {
        let (_, report) = of_two_pools(CodecKind::Fountain, [3_000, 3_100], [12, 12]);
        let problems: Vec<&String> = report.files.iter().filter_map(|file| file.problem.as_ref()).collect();
        assert!(!problems.is_empty());
        for problem in problems {
            assert!(problem.contains("the same primers as ") && problem.contains("`--in-tube`"), "{problem}");
        }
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
        let reads = FileReads { strands: vec![ours.clone(), theirs.clone(), noisy.clone(), theirs.clone(), theirs.clone()], certain: 1, alone: false };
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

    /// Some parity strands of ternary start like a data strand: the sums of the
    /// numbers are numbers too. They were told apart by their lengths, 162
    /// bases and 164, which noisy reads do not have, and each got the other's
    /// reads. Of these files none came back, and 17 do from a pool, which knows
    /// what each read is of.
    #[test]
    fn a_parity_strand_that_starts_like_a_data_strand_is_told_from_it() {
        let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
        let numbers: Vec<Vec<Nucleotide>> = (0..41).map(|i| ternary.number_bases(i).unwrap()).collect();
        for parity in [8, 16] {
            let slots = Slots::new(&numbers, &[162; 41], parity).of_ternary();
            assert!(slots.by_start.values().filter(|slots| slots.len() > 1).count() >= 3 && !slots.some_start_alike());
        }

        let mut back = 0;
        for seed in 0..20 {
            let mut rng = StableRng::seed_from_u64(seed);
            let bytes: Vec<u8> = (0..1_000).map(|_| rng.gen_u8()).collect();
            let mut os = NucleOS::new(4);
            os.dna_write_with_codec("f", &bytes, 16, CodecKind::Ternary).unwrap();
            // A channel that loses no strand and reads each molecule once. With
            // `molecules-1` half the strands are wrong at 4 reads, and no file
            // comes back however its reads are sorted.
            let reads = reads_through(SimulationConfig::independent_copies(HardwareProfile::OxfordNanopore, 4, seed), &os.strands_with_header().unwrap());
            // The header is not what this is about.
            let reads = [reads, crate::header::header_strands(&os.archive_header()).unwrap()].concat();
            back += usize::from(restore_from_reads(&reads, None).unwrap().files[0].bytes.as_ref() == Some(&bytes));
        }
        assert!(back >= 14, "{back} of 20 came back");
    }

    /// Whatever a few noisy reads start with, no file ends the program or comes
    /// back as another, and parity 16 brings most back.
    #[test]
    fn starts_read_wrong_cost_no_more_than_their_strands() {
        for codec in [CodecKind::YinYangScreened, CodecKind::TernaryScreened, CodecKind::YinYang, CodecKind::Ternary] {
            let mut back = 0;
            for seed in 0..12 {
                let mut rng = StableRng::seed_from_u64(seed);
                let bytes: Vec<u8> = (0..1_000).map(|_| rng.gen_u8()).collect();
                let mut os = NucleOS::new(4);
                os.dna_write_with_codec("f", &bytes, 16, codec).unwrap();
                let reads = reads_of(&os.strands_with_header().unwrap(), HardwareProfile::OxfordNanopore, 6, seed);
                // The header is not what this is about.
                let reads = [reads, crate::header::header_strands(&os.archive_header()).unwrap()].concat();
                let restored = restore_from_reads(&reads, None).unwrap().files.swap_remove(0).bytes;
                assert!(restored.is_none() || restored.as_ref() == Some(&bytes), "{codec:?}, {seed}");
                back += usize::from(restored.is_some());
            }
            assert!(back >= 9, "{codec:?}: {back} of 12 came back");
        }
    }

    /// Repeated bases tell the two apart also in a vote of few reads.
    #[test]
    fn a_vote_of_few_noisy_reads_shows_whether_it_is_ternary_data() {
        let mut rng = StableRng::seed_from_u64(31);
        let bytes: Vec<u8> = (0..1_000).map(|_| rng.gen_u8()).collect();
        let mut os = NucleOS::new(4);
        let written = os.dna_write_with_codec("f", &bytes, 40, CodecKind::Ternary).unwrap();
        let pair = library(1).primers[0].clone();
        for (i, id) in os.pool.get_file_strand_ids(&written.file_id).into_iter().enumerate() {
            let strand = pair.untag_strand(&os.pool.get_strand(id).unwrap().strand).unwrap();
            for reads in [1, 3, 5] {
                let group = reads_of(std::slice::from_ref(&strand), HardwareProfile::OxfordNanopore, reads, i as u64);
                let Some(vote) = build_consensus_with_length(&group, strand.len()) else { continue };
                assert_eq!(is_without_repeats(&vote.sequence), i < written.data_strand_count, "strand {i}, {} reads: {}", group.len(), vote.sequence);
            }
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

    /// A tube can have part of a newer header as well as part of an older one.
    #[test]
    fn a_gap_in_an_older_header_does_not_hide_another_header() {
        let mut os = NucleOS::new(4);
        for name in ["one of three", "two of three", "three of three"] {
            os.dna_write_with_codec(name, name.as_bytes(), 2, CodecKind::Hedges).unwrap();
        }
        let mut old = os.archive_header();
        let newer = crate::header::header_strands(&old).unwrap()[0].clone();
        old.files.iter_mut().for_each(|file| (file.primer, file.rs_parity) = (None, None));
        let mut strands: Vec<DnaStrand> = os.pool.all_strands().into_iter().cloned().collect();
        let mut of_header = old.to_strands().unwrap();
        // Within the entry of the last file by name, the second.
        of_header.remove(of_header.len() - 2);
        strands.extend(of_header);
        let restored = |strands: &[DnaStrand]| {
            let report = restore_from_reads(strands, None).unwrap();
            assert!(report.header_gap.as_ref().is_some_and(|gap| gap.contains("1 of its 3 files is not listed")), "{:?}", report.header_gap);
            let names: Vec<&str> = report.files.iter().filter(|file| file.bytes.as_deref() == Some(file.name.as_bytes())).map(|file| file.name.as_str()).collect();
            assert_eq!(names, ["one of three", "three of three"]);
            report.header_problems
        };
        assert_eq!(restored(&strands), Vec::<String>::new());
        strands.push(newer);
        let problems = restored(&strands);
        assert!(problems.len() == 1 && problems[0].contains("incomplete: 1 of "), "{problems:?}");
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
