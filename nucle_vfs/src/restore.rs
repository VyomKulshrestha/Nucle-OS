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
//! - A Fountain droplet starts with its seed. Its place among the droplets
//!   follows only if every one of them was read, so the parity of a Fountain
//!   file helps against wrong strands and not against lost ones. Against
//!   those it has its spare droplets.

use crate::header::{merged, read_headers};
use crate::syscall::{PRIMER_LENGTH, PRIMER_SEED};
use nucle_codec::base::{DnaCodec, DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::bootstrap::{codec_name, ArchiveHeader, FileEntry, CODEC_FOUNTAIN, CODEC_HEDGES, CODEC_TERNARY, CODEC_YINYANG};
use nucle_codec::fountain::FountainCodec;
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::cluster::{cluster_reads, ClusterConfig};
use nucle_ecc::consensus::build_consensus_with_length;
use nucle_ecc::hedges_strands::{hedges_rebuild_data_strands, HEDGES_PER_READ_EXPANSIONS};
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::pipeline::{pack_bases, retry_decode_within, RetryLimit, StrandLayout, RETRY_WORK};
use nucle_ecc::realdata::edit_distance;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, MAX_PARITY};
use nucle_index::locate::{Located, PrimerSearch};
use nucle_index::primer::{PrimerLibrary, PrimerPair};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

/// Reads tried one by one before deciding whether single reads decode.
const HEDGES_TRIAL_READS: usize = 8;

/// Reads of a cluster that take part in naming its strand.
const NAMING_READS: usize = 64;

/// Bases to each Reed-Solomon symbol in files written now.
const BASES_PER_SYMBOL: usize = 4;

/// Primer pairs tried for a header that does not name its files' pairs, in
/// turns. A pool uses a new pair for every store and never one again, so its
/// files can have any that its number of stores has reached.
const PAIRS_TRIED: [usize; 3] = [64, 512, MOST_PAIRS_TRIED];
const MOST_PAIRS_TRIED: usize = 4_096;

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
                None if entry.primer.is_some_and(|pair| pair >= MOST_PAIRS_NAMED) => {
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
            for &i in of_pair {
                files[i].reads = group.strands.len();
                files[i].bytes = rebuild(group, &header.files[i], header.rs_parity as usize, RETRY_WORK);
                if files[i].bytes.is_none() {
                    files[i].problem = Some(not_rebuilt(group.strands.len(), &header.files[i]));
                }
            }
        }
    }

    // Older headers do not. The pair the writing pool gave a file is one of
    // the library's; the hash says which.
    let mut left: Vec<usize> = (0..files.len()).filter(|&i| files[i].problem.is_none() && files[i].bytes.is_none()).collect();
    let mut tried = 0;
    for pairs in PAIRS_TRIED {
        if left.is_empty() {
            break;
        }
        let library = library(pairs);
        let lengths: Vec<usize> = left.iter().flat_map(|&i| strand_lengths(&header.files[i])).collect();
        let mut groups = reads_by_pair(&inner, &library.primers[tried..], vec![lengths; pairs - tried]);
        groups.retain(|group| !group.strands.is_empty());
        groups.sort_by_key(|group| std::cmp::Reverse(group.strands.len()));
        tried = pairs;
        // Any file against any pair: retries are for what is left after that.
        for retries in [false, true] {
            groups.retain(|group| {
                let work = if retries { RETRY_WORK / (left.len().max(1) * tried) as u64 } else { 0 };
                let found = left.iter().find_map(|&i| Some((i, rebuild(group, &header.files[i], header.rs_parity as usize, work)?)));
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

/// Generating this many pairs takes minutes, and the time grows with their
/// square. No header is worth more.
const MOST_PAIRS_NAMED: u32 = 65_536;

fn library(pairs: usize) -> PrimerLibrary {
    PrimerLibrary::generate(pairs, PRIMER_LENGTH, PRIMER_SEED)
}

fn not_rebuilt(reads: usize, entry: &FileEntry) -> String {
    match reads {
        0 => "no read has its primers".to_string(),
        reads => format!(
            "its {reads} reads do not decode to the header's hash; it was written as {} data and {} parity strands",
            entry.data_strands, entry.parity_strands
        ),
    }
}

/// The lengths a file's strands were written with, or near enough to tell a
/// whole one by.
fn strand_lengths(entry: &FileEntry) -> Vec<usize> {
    let size = entry.size as usize;
    let last = entry.data_strands_needed().unwrap_or(1).saturating_sub(1);
    let of = |codec: &dyn DnaCodec| [0, last].into_iter().filter_map(|i| codec.strand_length(size, i)).collect();
    match entry.codec {
        CODEC_HEDGES => vec![HedgesCodec::new(HedgesConfig::default()).strand_len()],
        CODEC_TERNARY => of(&TernaryCodec::new(TernaryConfig::no_overlap())),
        CODEC_YINYANG => of(&YinYangCodec::new(YinYangConfig::default())),
        CODEC_FOUNTAIN => FountainCodec::default_codec().strand_length(size, 0).into_iter().collect(),
        _ => Vec::new(),
    }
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

/// A file from its reads, if they decode to its hash. The entry must have
/// passed [`FileEntry::impossible`]: its counts are allocated for. `work` is
/// for decoding it again with other strands left out ([`RetryLimit`]).
fn rebuild(reads: &FileReads, entry: &FileEntry, header_parity: usize, work: u64) -> Option<Vec<u8>> {
    // The size gives the data strands; a header that kept 16 bits can have
    // cut the count itself by one. Only Fountain's is open.
    let data = match entry.codec {
        CODEC_FOUNTAIN => entry.data_strands as usize,
        _ => entry.data_strands_needed()?,
    };
    let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
    let yin_yang = YinYangCodec::new(YinYangConfig::default());
    let from = |reads: &FileReads| {
        if reads.strands.is_empty() {
            return None;
        }
        match entry.codec {
            CODEC_HEDGES => rebuild_hedges(reads, entry, data, header_parity),
            CODEC_TERNARY => rebuild_numbered(reads, entry, data, (header_parity, work), &ternary, |i| ternary.number_bases(i).ok()),
            CODEC_YINYANG => rebuild_numbered(reads, entry, data, (header_parity, work), &yin_yang, |i| yin_yang.number_bases(i).ok()),
            CODEC_FOUNTAIN => rebuild_fountain(reads, entry, data, header_parity, work),
            _ => None,
        }
    };
    from(reads).or_else(|| if reads.certain < reads.strands.len() { from(&reads.only_certain()) } else { None })
}

fn has_hash(bytes: &[u8], entry: &FileEntry) -> bool {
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

/// A HEDGES file. Every read names its strand's index; reads are sorted by
/// it, voted as the pool's own read path votes them, and Reed-Solomon fills
/// the gaps.
fn rebuild_hedges(reads: &FileReads, entry: &FileEntry, data: usize, header_parity: usize) -> Option<Vec<u8>> {
    let parity = entry.parity_strands as usize;
    let codec = HedgesCodec::new(HedgesConfig::default());
    let indexer = HedgesCodec::new(HedgesConfig { max_expansions: HEDGES_PER_READ_EXPANSIONS, ..HedgesConfig::default() });
    let mut by_index: Vec<Vec<usize>> = vec![Vec::new(); data + parity];
    let mut place = |index: u16, members: &[usize]| {
        if let Some(slot) = by_index.get_mut(index as usize) {
            slot.extend_from_slice(members);
        }
    };
    // Single reads name their index when the channel is clean enough; a
    // trial of the first few says whether it is. Otherwise, and for any
    // read that does not decode, reads are clustered and each cluster's
    // consensus names the index for all its reads.
    let strands = &reads.strands;
    let trial = strands.len().min(HEDGES_TRIAL_READS);
    let decoded_in_trial = strands[..trial].iter().filter(|r| indexer.decode_read(r).is_some()).count();
    let mut unplaced: Vec<usize> = Vec::new();
    if decoded_in_trial * 4 >= trial {
        for (i, decoded) in parallel_map(strands, |r| indexer.decode_read(r)).into_iter().enumerate() {
            match decoded {
                Some((index, _)) => place(index, &[i]),
                None => unplaced.push(i),
            }
        }
    } else {
        unplaced = (0..strands.len()).collect();
    }
    if !unplaced.is_empty() {
        let left: Vec<DnaStrand> = unplaced.iter().map(|&i| strands[i].clone()).collect();
        let clusters = cluster_reads(&left, &ClusterConfig::fitted(&left));
        let named = parallel_map(&clusters, |cluster| {
            let members: Vec<usize> = cluster.iter().map(|&i| unplaced[i]).collect();
            let group = reads.voters(&members);
            let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], codec.strand_len())?;
            let (index, _) = codec.decode_consensus(&consensus.sequence, &consensus.confidence)?;
            Some((index, members))
        });
        for (index, members) in named.into_iter().flatten() {
            place(index, &members);
        }
    }
    let by_index: Vec<Vec<DnaStrand>> = parallel_map(&by_index, |members| reads.voters(members));
    let (data_groups, parity_groups) = by_index.split_at(data);
    parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
        let strands: Vec<DnaStrand> = hedges_rebuild_data_strands(data_groups, parity_groups, p).strands.into_iter().collect::<Option<_>>()?;
        let bytes = codec.decode(&StrandCollection::from_strands(strands, entry.size as usize)).ok()?;
        has_hash(&bytes, entry).then_some(bytes)
    })
}

/// A file whose data strands start with their number, as `number_bases`
/// gives it.
fn rebuild_numbered(
    reads: &FileReads,
    entry: &FileEntry,
    data: usize,
    (header_parity, work): (usize, u64),
    codec: &dyn DnaCodec,
    number_bases: impl Fn(usize) -> Option<Vec<Nucleotide>>,
) -> Option<Vec<u8>> {
    let size = entry.size as usize;
    let lengths: Vec<usize> = (0..data).map(|i| codec.strand_length(size, i)).collect::<Option<_>>()?;
    let numbers: Vec<Vec<Nucleotide>> = (0..data).map(number_bases).collect::<Option<_>>()?;
    let clusters = cluster_reads(&reads.strands, &ClusterConfig::fitted(&reads.strands));
    parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
        let slots = Slots::new(&numbers, &lengths, p);
        let (data_groups, parity_groups) = slots.sort(reads, &clusters);
        decode_sorted(&data_groups, &parity_groups, &lengths, p, codec, entry, work)
    })
}

/// A Fountain file, whose droplets start with their seed.
fn rebuild_fountain(reads: &FileReads, entry: &FileEntry, data: usize, header_parity: usize, work: u64) -> Option<Vec<u8>> {
    /// Seeds tried for each droplet kept, at the very most. A strand of
    /// parity, or one that was read wrong, starts with a number far past it.
    const SEEDS_PER_DROPLET: u64 = 100_000_000;
    let codec = FountainCodec::default_codec();
    let (size, first) = (entry.size as usize, codec.config().seed);
    let last = first + SEEDS_PER_DROPLET * (data as u64 + 1);
    let len = codec.strand_length(size, 0)?;
    let clusters = cluster_reads(&reads.strands, &ClusterConfig::fitted(&reads.strands));
    let named = parallel_map(&clusters, |cluster| {
        let group = reads.voters(cluster);
        let consensus = build_consensus_with_length(&group[..group.len().min(NAMING_READS)], len)?;
        let seed = FountainCodec::seed_of(&consensus.sequence).filter(|seed| (first..last).contains(seed))?;
        Some((seed, consensus.sequence, cluster.iter().any(|&i| i < reads.certain), group.len()))
    });
    // How many reads each droplet has, and its consensus: of two clusters
    // that give one seed, the one with reads that are certain, or the first.
    let mut droplets: BTreeMap<u64, usize> = BTreeMap::new();
    let mut votes: HashMap<u64, (bool, DnaStrand)> = HashMap::new();
    for (seed, consensus, certain, group) in named.into_iter().flatten() {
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
        let restored = parity_per_stripe(entry, data, header_parity).into_iter().find_map(|p| {
            let (data_groups, parity_groups) = Slots::new(&numbers, &lengths, p).sort(reads, &clusters);
            decode_sorted(&data_groups, &parity_groups, &lengths, p, &codec, entry, work)
        });
        if restored.is_some() {
            return restored;
        }
    }

    // Without some, the rest are enough if they are right. Solving takes the
    // droplets in order, so those with the most reads go first, and those
    // with the fewest are left out one after the other.
    const LEFT_OUT: usize = 64;
    let mut by_support: Vec<(&u64, &usize)> = droplets.iter().collect();
    by_support.sort_by_key(|&(_, reads)| std::cmp::Reverse(reads));
    let mut strands: Vec<DnaStrand> = by_support.iter().map(|(seed, _)| votes[*seed].1.clone()).collect();
    for _ in 0..=LEFT_OUT {
        if strands.len() < codec.segment_count(size) {
            return None;
        }
        if let Some(bytes) = codec.decode(&StrandCollection::from_strands(strands.clone(), size)).ok().filter(|bytes| has_hash(bytes, entry)) {
            return Some(bytes);
        }
        strands.pop();
    }
    None
}

/// Votes, corrects and decodes reads sorted by strand, as a pool's own are.
fn decode_sorted(
    data_groups: &[Vec<DnaStrand>],
    parity_groups: &[Vec<DnaStrand>],
    lengths: &[usize],
    parity_per_stripe: usize,
    codec: &dyn DnaCodec,
    entry: &FileEntry,
    work: u64,
) -> Option<Vec<u8>> {
    let strands = lengths.len() as u64;
    // What decoding and hashing the file takes, as for the pool's own reads.
    let per_check = if entry.codec == CODEC_FOUNTAIN { 1_500 * strands + strands * strands } else { 1_000 * strands };
    let spare = lengths.len() - codec.strands_needed(entry.size as usize, lengths.len());
    let limit = RetryLimit { work, per_check, spare };
    let layout = StrandLayout::new(RsConfig::new(parity_per_stripe).with_bases_per_symbol(BASES_PER_SYMBOL), lengths);
    let mut restored = None;
    retry_decode_within(data_groups, parity_groups, layout, limit, |strands| {
        let strands: Vec<DnaStrand> = strands.iter().flatten().cloned().collect();
        restored = codec.decode(&StrandCollection::from_strands(strands, entry.size as usize)).ok().filter(|bytes| has_hash(bytes, entry));
        restored.is_some()
    });
    restored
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

    /// The reads of every data strand and of every parity strand, from
    /// clusters of reads of one strand each.
    fn sort(&self, reads: &FileReads, clusters: &[Vec<usize>]) -> (Vec<Vec<DnaStrand>>, Vec<Vec<DnaStrand>>) {
        let mut kinds = self.lengths.clone();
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
                let start = consensus.sequence.bases().get(..self.start_len)?;
                let slots: Vec<usize> = self.by_start.get(start)?.iter().copied().filter(|&slot| self.lengths[slot] == len).collect();
                (!slots.is_empty()).then_some(slots)
            })
        });
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); self.lengths.len()];
        for (slots, cluster) in named.into_iter().zip(clusters) {
            for slot in slots.into_iter().flatten() {
                members[slot].extend_from_slice(cluster);
            }
        }
        let mut groups: Vec<Vec<DnaStrand>> = parallel_map(&members, |members| reads.voters(members));
        let parity = groups.split_off(self.data);
        (groups, parity)
    }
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
            (300, 19, 19 * 65_536),
            (300, 20, 4),
            (300, 0, 0),
            (u32::MAX, 268_435_456, 0),
            (1_048_576, 65_536, 2),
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
        let codecs = [CodecKind::Hedges, CodecKind::Ternary, CodecKind::YinYang, CodecKind::Fountain];
        let files: Vec<Vec<u8>> = (0..4).map(|i| data(210 + 37 * i, i)).collect();
        for (i, (codec, file)) in codecs.into_iter().zip(&files).enumerate() {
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
        let codecs = [CodecKind::Hedges, CodecKind::Ternary, CodecKind::YinYang, CodecKind::Fountain];
        let files: Vec<Vec<u8>> = (0..4).map(|i| data(210 + 37 * i, i)).collect();
        for (i, (codec, file)) in codecs.into_iter().zip(&files).enumerate() {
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
        for (codec, size) in [(CodecKind::Ternary, 6_600), (CodecKind::Ternary, 90), (CodecKind::YinYang, 90), (CodecKind::YinYang, 640)] {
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
        far.files[0].primer = Some(MOST_PAIRS_NAMED);
        assert!(problem(&os, &far).contains("primer pair 65536"));
        far.files[0].primer = Some(7);
        assert!(problem(&os, &far).contains("no read has its primers"));
        far.files[0].codec = 9;
        assert!(problem(&os, &far).contains("codec 9"));
    }
}
