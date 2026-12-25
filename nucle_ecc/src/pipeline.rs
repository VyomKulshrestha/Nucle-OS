//! # Full Error Correction Pipeline
//!
//! Orchestrates the multi-stage error correction flow:
//!
//! ```text
//! Noisy reads → [Consensus] → [Inner decode] → [Outer RS decode] → Clean data
//! ```
//!
//! The pipeline is configurable — each stage can be enabled/disabled
//! independently depending on the error channel characteristics.

use crate::reed_solomon::{Corrected, ReedSolomon, RsConfig, RsError, TRUSTED_SPARE};
use crate::consensus::{self, ConsensusResult};
use crate::parallel::parallel_map;
use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::stable_rng::StableRng;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Mutex;

/// Configuration for the repair pipeline.
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Whether to run consensus sequencing (requires multiple copies).
    pub enable_consensus: bool,
    /// Minimum confidence threshold for consensus. Positions below this
    /// are flagged as uncertain.
    pub consensus_threshold: f64,
    /// Whether to apply Reed-Solomon outer code recovery.
    pub enable_reed_solomon: bool,
    /// Reed-Solomon configuration.
    pub rs_config: RsConfig,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            enable_consensus: true,
            consensus_threshold: 0.8,
            enable_reed_solomon: true,
            rs_config: RsConfig::default(),
        }
    }
}

/// A recovery manifest tracking ECC and consensus details.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "SavedManifest")]
pub struct RecoveryManifest {
    /// Errors per base of the reads, counted against the strands they were
    /// corrected to.
    pub observed_error_rate: f64,
    pub consensus_method: String,
    pub sequencing_profile: String,
    pub recovered_strands: usize,
    pub ecc_success: bool,
    /// What correction changed. A pool keeps this for every file that was
    /// read, so it is a few numbers and not one for each strand.
    pub observed_errors: ObservedErrors,
    /// How the strand of each simulated read was told: "primers and
    /// contents", or "labels" that the simulation left on them and no
    /// sequencer gives. It is only said, never read by. Nothing for a file
    /// that was not simulated, or was read before this was noted.
    #[serde(default)]
    pub reads_sorted_by: Option<String>,
}

/// Strands as they were read, compared with what correction made of them.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct ObservedErrors {
    /// Strands compared: those that were read and are in the result.
    pub strands: usize,
    /// Those of them that differ.
    pub strands_with_errors: usize,
    /// The share of a strand's bases that differ, on average over all of
    /// them.
    pub mismatch_rate: f64,
}

/// A manifest as pools have it. Releases up to v0.1.98 kept a number for
/// each strand.
#[derive(Deserialize)]
struct SavedManifest {
    observed_error_rate: f64,
    consensus_method: String,
    sequencing_profile: String,
    recovered_strands: usize,
    ecc_success: bool,
    #[serde(default)]
    observed_error_distribution: Vec<(usize, f64)>,
    #[serde(default)]
    observed_errors: Option<ObservedErrors>,
    #[serde(default)]
    reads_sorted_by: Option<String>,
}

impl From<SavedManifest> for RecoveryManifest {
    fn from(saved: SavedManifest) -> Self {
        Self {
            observed_error_rate: saved.observed_error_rate,
            consensus_method: saved.consensus_method,
            sequencing_profile: saved.sequencing_profile,
            recovered_strands: saved.recovered_strands,
            ecc_success: saved.ecc_success,
            observed_errors: saved
                .observed_errors
                .unwrap_or_else(|| ObservedErrors::of(saved.observed_error_distribution.into_iter().map(|(_, rate)| rate))),
            reads_sorted_by: saved.reads_sorted_by,
        }
    }
}

impl ObservedErrors {
    /// From the share of bases that differ in each strand compared.
    fn of(rates: impl Iterator<Item = f64>) -> Self {
        let (mut strands, mut strands_with_errors, mut sum) = (0, 0, 0.0);
        for rate in rates {
            strands += 1;
            strands_with_errors += usize::from(rate > 0.0);
            sum += rate;
        }
        Self { strands, strands_with_errors, mismatch_rate: if strands > 0 { sum / strands as f64 } else { 0.0 } }
    }

    /// Compares strands before and after correction, base by base: a real
    /// observation and not an estimate. A strand that is missing before or
    /// after has nothing to be compared with and is passed over.
    pub fn between<'a>(before: impl IntoIterator<Item = Option<&'a DnaStrand>>, after: impl IntoIterator<Item = Option<&'a DnaStrand>>) -> Self {
        Self::of(before.into_iter().zip(after).filter_map(|(before, after)| {
            let (before, after) = (before?.bases(), after?.bases());
            let compared = before.len().min(after.len());
            let mismatches = before.iter().zip(after).filter(|(before, after)| before != after).count();
            (compared > 0).then(|| mismatches as f64 / compared as f64)
        }))
    }
}

/// How a file's strands were laid out, as far as its reader knows: the
/// Reed-Solomon configuration, and the length of each data strand, which
/// the codec and the file's size usually give
/// (`nucle_codec::base::DnaCodec::strand_length`).
///
/// Without the lengths they are guessed from the strands that arrived, and
/// that guess has limits: when every full-length strand of a file is lost,
/// nothing shows how long they were. A plain [`RsConfig`] converts into a
/// layout without them.
#[derive(Debug, Clone, Copy)]
pub struct StrandLayout<'a> {
    pub rs_config: RsConfig,
    pub data_lengths: Option<&'a [usize]>,
}

impl From<RsConfig> for StrandLayout<'_> {
    fn from(rs_config: RsConfig) -> Self {
        Self { rs_config, data_lengths: None }
    }
}

impl<'a> StrandLayout<'a> {
    pub fn new(rs_config: RsConfig, data_lengths: &'a [usize]) -> Self {
        Self { rs_config, data_lengths: Some(data_lengths) }
    }

    /// Symbols in each row of every stripe: as many as its longest data
    /// strand packs into. The last stripe's rows can be shorter.
    fn stripe_symbols(&self) -> Option<Vec<usize>> {
        let longest = |stripe: &[usize]| stripe.iter().max().map_or(0, |len| len.div_ceil(self.rs_config.bases_per_symbol.max(1)));
        Some(self.data_lengths?.chunks(ReedSolomon::new(self.rs_config).data_per_stripe()).map(longest).collect())
    }

    /// The length of every parity strand, at 4 bases to a symbol.
    pub fn parity_lengths(&self) -> Option<Vec<usize>> {
        Some(self.stripe_symbols()?.into_iter().flat_map(|symbols| std::iter::repeat_n(4 * symbols, self.rs_config.parity_count)).collect())
    }
}

/// A Reed-Solomon stripe with more damage than its parity can correct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedStripe {
    /// Which stripe, from 0, and of how many.
    pub stripe: usize,
    pub of: usize,
    /// The data strands it covers.
    pub strands: Range<usize>,
    /// Those of them that no read gave.
    pub missing: Vec<usize>,
    /// Parity strands it was written with, and those that no read gave.
    pub parity: usize,
    pub missing_parity: usize,
}

impl fmt::Display for FailedStripe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const LISTED: usize = 8;
        let (first, last) = (self.strands.start, self.strands.end.saturating_sub(1));
        write!(f, "Reed-Solomon stripe {} of {} (data strands {first} to {last}, from 0) could not be corrected: ", self.stripe + 1, self.of)?;
        let missing = self.missing.len() + self.missing_parity;
        if missing > 0 {
            write!(f, "{missing} of its strands are missing (")?;
            for (i, strand) in self.missing.iter().take(LISTED).enumerate() {
                write!(f, "{}{strand}", if i == 0 { "data " } else { ", " })?;
            }
            if self.missing.len() > LISTED {
                write!(f, " and {} more", self.missing.len() - LISTED)?;
            }
            if self.missing_parity > 0 {
                write!(f, "{}{} of parity", if self.missing.is_empty() { "" } else { "; " }, self.missing_parity)?;
            }
            write!(f, ") ")?;
        }
        if missing <= self.parity {
            let (and, which) = if missing > 0 { ("and ", "others") } else { ("", "strands") };
            write!(f, "{and}more than {} of the {which} are wrong ", (self.parity - missing) / 2)?;
        }
        write!(f, "with {} parity strands", self.parity)
    }
}

impl FailedStripe {
    /// Stripe `stripe` of `of`, which covers these strands: `true` for each
    /// that arrived.
    fn new(stripe: usize, of: usize, first: usize, data: impl Iterator<Item = bool>, parity_count: usize, parity: impl Iterator<Item = bool>) -> Self {
        let arrived: Vec<bool> = data.collect();
        Self {
            stripe,
            of,
            strands: first..first + arrived.len(),
            missing: (0..arrived.len()).filter(|&i| !arrived[i]).map(|i| first + i).collect(),
            parity: parity_count,
            missing_parity: parity_count.saturating_sub(parity.filter(|here| *here).count()),
        }
    }
}

/// Rows of symbols, one per strand, with every stripe corrected that can
/// be. The strands of the others stay as they arrived, and the second value
/// says which those are.
pub fn rs_decode_rows(
    data: &[Option<Vec<u8>>],
    parity: &[Option<Vec<u8>>],
    rs_config: RsConfig,
) -> (Vec<Option<Vec<u8>>>, Vec<FailedStripe>) {
    let rs = ReedSolomon::new(rs_config);
    let (per_stripe, n) = (rs.data_per_stripe(), rs_config.parity_count);
    let stripes = rs.decode_stripes(data, parity);
    let (mut rows, mut failed) = (Vec::with_capacity(data.len()), Vec::new());
    let of = stripes.len();
    for (stripe, (result, arrived)) in stripes.into_iter().zip(data.chunks(per_stripe)).enumerate() {
        match result {
            Ok(corrected) => rows.extend(corrected.into_iter().map(Some)),
            Err(_) => {
                rows.extend_from_slice(arrived);
                let parity = parity.iter().skip(stripe * n).take(n);
                failed.push(FailedStripe::new(stripe, of, stripe * per_stripe, arrived.iter().map(Option::is_some), n, parity.map(Option::is_some)));
            }
        }
    }
    (rows, failed)
}

/// Consensus-vote each group of coverage-copy reads, then Reed-Solomon
/// decode the consensus results.
///
/// `data_groups`/`parity_groups`: dense, one entry per logical strand
/// position (a position with zero surviving reads is an empty `Vec`, which
/// becomes an erasure for RS -- same as a strand that never arrived at
/// all). This is the one real fix for the standard DNA-storage failure
/// mode: RS alone only recovers a strand that's entirely missing, never one
/// that survived corrupted, but majority-voting across independent reads of
/// the SAME strand corrects most substitution errors regardless of which
/// read has them. Requires actual sequencing coverage (multiple reads per
/// group) to have anything to vote across -- a single read per group is
/// consensus voting on nothing, which is still safe (returns that read
/// unchanged) but provides no correction.
///
/// Used by both `nucle_vfs::syscall::dna_read` and the playground's
/// interactive benchmark, so there's one implementation of "how redundancy
/// actually helps under noise," not two that can drift apart.
pub fn consensus_then_rs_decode<'a>(
    data_groups: &[Vec<DnaStrand>],
    parity_groups: &[Vec<DnaStrand>],
    layout: impl Into<StrandLayout<'a>>,
) -> Vec<DnaStrand> {
    let layout = layout.into();
    let (data, parity) = vote_file(data_groups, parity_groups, layout, &KnownVotes::default());
    rs_decode_slots(&strands_of(&data.strands), &strands_of(&parity.strands), layout).strands.into_iter().flatten().map(Cow::into_owned).collect()
}

/// A strand where one was read or could be restored. A read that nothing was
/// changed in stays where it is: a large file is mostly such strands.
pub type Slot<'g> = Option<Cow<'g, DnaStrand>>;

fn strands_of<'s>(slots: &'s [Slot]) -> Vec<Option<&'s DnaStrand>> {
    slots.iter().map(Option::as_deref).collect()
}

/// The votes of some groups, as far as Reed-Solomon and its retries need them.
struct Voted<'g> {
    strands: Vec<Slot<'g>>,
    /// The share of reads that agreed on a strand's least certain base.
    certainty: Vec<f64>,
}

/// The votes of groups of reads, for a file that is tried with its reads sorted
/// in several ways: most groups are the same in all of them, and voting takes
/// longer than the rest.
#[derive(Default)]
pub struct KnownVotes(Mutex<HashMap<GroupId, Option<(DnaStrand, f64)>>>);

/// Two hashes of a group's reads, and the length of its strand.
type GroupId = ([u64; 2], Option<usize>);

impl KnownVotes {
    fn vote(&self, reads: &[DnaStrand], length: Option<usize>) -> Option<(DnaStrand, f64)> {
        let id = [0u8, 1].map(|half| {
            let mut hasher = DefaultHasher::new();
            half.hash(&mut hasher);
            for read in reads {
                hasher.write_usize(read.len());
                read.bases().chunks(32).for_each(|bases| hasher.write_u64(bases.iter().fold(0, |bits, base| bits << 2 | u64::from(base.to_bits()))));
            }
            hasher.finish()
        });
        let key = (id, length);
        if let Some(known) = self.0.lock().ok().and_then(|votes| votes.get(&key).cloned()) {
            return known;
        }
        let vote = vote_of_length(reads, length).map(|vote| {
            let (strand, certainty) = Voted::without_the_bases_votes(vote);
            (strand.into_owned(), certainty)
        });
        if let Ok(mut votes) = self.0.lock() {
            votes.insert(key, vote.clone());
        }
        vote
    }
}

impl<'g> Voted<'g> {
    fn of(votes: Vec<Option<(Cow<'g, DnaStrand>, f64)>>) -> Self {
        let certainty = votes.iter().map(|vote| vote.as_ref().map_or(1.0, |(_, certainty)| *certainty)).collect();
        Self { strands: votes.into_iter().map(|vote| vote.map(|(strand, _)| strand)).collect(), certainty }
    }

    fn without_the_bases_votes(vote: ConsensusResult) -> (Cow<'g, DnaStrand>, f64) {
        let certainty = vote.confidence.iter().copied().fold(1.0, f64::min);
        (Cow::Owned(vote.sequence), certainty)
    }

    /// The votes of groups whose strands were written with these lengths.
    fn to_lengths(groups: &'g [Vec<DnaStrand>], lengths: &[usize], known: &KnownVotes) -> Self {
        Self::of(for_each_group(groups, |i, reads| match reads {
            [read] if !read.is_empty() && lengths.get(i).is_none_or(|&len| len == read.len()) => Some((Cow::Borrowed(read), 1.0)),
            [] => None,
            _ => known.vote(reads, lengths.get(i).copied()).map(|(strand, certainty)| (Cow::Owned(strand), certainty)),
        }))
    }
}

/// Both halves of a file voted, to the lengths its layout gives.
fn vote_file<'g>(data_groups: &'g [Vec<DnaStrand>], parity_groups: &'g [Vec<DnaStrand>], layout: StrandLayout, known: &KnownVotes) -> (Voted<'g>, Voted<'g>) {
    let to_the_usual = |groups| Voted::of(vote_groups(groups).into_iter().map(|vote| vote.map(Voted::without_the_bases_votes)).collect());
    match (layout.data_lengths, layout.parity_lengths()) {
        (Some(data), Some(parity)) => (Voted::to_lengths(data_groups, data, known), Voted::to_lengths(parity_groups, &parity, known)),
        _ => (to_the_usual(data_groups), to_the_usual(parity_groups)),
    }
}

/// A strand's bases as Reed-Solomon symbols, `per_symbol` bases (1 to 4)
/// to each byte, the first in the high bits; a last partial chunk is
/// padded with A.
pub fn pack_bases(bases: &[Nucleotide], per_symbol: usize) -> Vec<u8> {
    bases
        .chunks(per_symbol.max(1))
        .map(|chunk| chunk.iter().enumerate().fold(0u8, |byte, (i, n)| byte | (n.to_bits() << (2 * (per_symbol.max(1) - 1 - i)))))
        .collect()
}

/// [`pack_bases`] undone, cut to `len` bases.
pub fn unpack_bases(bytes: &[u8], per_symbol: usize, len: usize) -> Vec<Nucleotide> {
    let per_symbol = per_symbol.max(1);
    bytes
        .iter()
        .flat_map(|&byte| (0..per_symbol).filter_map(move |i| Nucleotide::from_bits((byte >> (2 * (per_symbol - 1 - i))) & 3).ok()))
        .take(len)
        .collect()
}

/// The Reed-Solomon half of [`consensus_then_rs_decode`], for callers that
/// already ran [`vote_groups`] and want to look at the votes too (a group
/// with no vote is an erasure).
pub fn rs_decode_voted<'a>(
    voted_data: &[Option<ConsensusResult>],
    voted_parity: &[Option<ConsensusResult>],
    layout: impl Into<StrandLayout<'a>>,
) -> Vec<DnaStrand> {
    rs_decode_slots(&sequences(voted_data), &sequences(voted_parity), layout.into()).strands.into_iter().flatten().map(Cow::into_owned).collect()
}

fn sequences(voted: &[Option<ConsensusResult>]) -> Vec<Option<&DnaStrand>> {
    voted.iter().map(|r| r.as_ref().map(|r| &r.sequence)).collect()
}

/// Consensus-vote every group, then length-polish the groups whose vote
/// came out a different length from the rest.
///
/// This is for strands whose lengths are not known; with them,
/// [`vote_groups_of_lengths`] does better. Most codecs here pad every
/// strand to one length, so when a clear majority of a file's consensus
/// strands share one length, that length is what the codec wrote, and a
/// group that voted to anything else almost certainly carries a
/// homopolymer-length or end-junk error shared by most of its reads. Those
/// groups go through [`consensus::build_consensus_with_length`]. With no
/// clear majority (strands that legitimately differ in length, or too few
/// groups to tell), nothing is changed.
///
/// The Yin-Yang codec does not pad: its last strand is as long as what is
/// left of the file. So a last group that votes shorter stays as it voted.
/// Reads alone cannot settle it: a strand two bases short of the others
/// looks much like one most of its reads skipped two bases of.
pub fn vote_groups(groups: &[Vec<DnaStrand>]) -> Vec<Option<ConsensusResult>> {
    let mut voted = for_each_group(groups, |_, reads| consensus::build_consensus(reads));
    let Some(target) = modal_length(&voted) else {
        return voted;
    };
    let off: Vec<usize> = (0..groups.len())
        .filter(|&i| {
            let len = voted[i].as_ref().map_or(target, |r| r.sequence.len());
            len > target || (len < target && i + 1 < groups.len())
        })
        .collect();
    let fitted = parallel_map(&off, |&i| Some(consensus::fit_to_length(voted[i].clone()?, &groups[i], target)));
    for (i, result) in off.into_iter().zip(fitted) {
        voted[i] = result;
    }
    voted
}

/// Consensus-vote every group, then length-polish the groups whose vote is
/// not as long as `lengths` says their strand was written, or has a base
/// that fewer than 7 in 10 of the reads have.
pub fn vote_groups_of_lengths(groups: &[Vec<DnaStrand>], lengths: &[usize]) -> Vec<Option<ConsensusResult>> {
    for_each_group(groups, |i, reads| vote_of_length(reads, lengths.get(i).copied()))
}

fn vote_of_length(reads: &[DnaStrand], length: Option<usize>) -> Option<ConsensusResult> {
    /// On groups of 3 to 30 of the MinION reads in `tests/fixtures/cnr`,
    /// polishing the votes that are surer than this as well restored none of
    /// the 7,104 strands that it did not restore anyway.
    const SURE: f64 = 0.7;
    let voted = consensus::build_consensus(reads)?;
    Some(match length {
        Some(len) if voted.sequence.len() != len || voted.confidence.iter().any(|&c| c < SURE) => {
            consensus::fit_to_length(voted, reads, len)
        }
        _ => voted,
    })
}

/// `vote` of every group, on several threads if there is anything to vote
/// on: a clean pool has one read of each strand.
fn for_each_group<'g, R: Send>(groups: &'g [Vec<DnaStrand>], vote: impl Fn(usize, &'g [DnaStrand]) -> R + Sync) -> Vec<R> {
    if groups.iter().all(|g| g.len() < 2) {
        return groups.iter().enumerate().map(|(i, g)| vote(i, g)).collect();
    }
    let numbered: Vec<(usize, &'g Vec<DnaStrand>)> = groups.iter().enumerate().collect();
    parallel_map(&numbered, |&(i, g)| vote(i, g))
}

/// The length shared by more than half of the voted strands, if any (and
/// only when there are at least three to compare).
fn modal_length(voted: &[Option<ConsensusResult>]) -> Option<usize> {
    let lens: Vec<usize> = voted.iter().flatten().map(|r| r.sequence.len()).collect();
    if lens.len() < 3 {
        return None;
    }
    commonest(lens.iter().copied()).filter(|&(_, n)| n * 2 > lens.len()).map(|(l, _)| l)
}

/// The value that comes up most, the largest of equals, and how often.
fn commonest(values: impl Iterator<Item = usize>) -> Option<(usize, usize)> {
    let mut counts = std::collections::BTreeMap::new();
    for v in values {
        *counts.entry(v).or_insert(0usize) += 1;
    }
    counts.into_iter().max_by_key(|&(_, n)| n)
}

/// Core RS step shared by `consensus_then_rs_decode` and
/// `consensus_then_rs_decode_with_retry`: given *already-voted* consensus
/// sequences (one slot per logical strand -- `None` for a strand with no
/// surviving reads, or one a retry treats as such), run Reed-Solomon.
///
/// The result has the data's slots. Those of a stripe with damage past what
/// its parity can correct, or of a file with no parity, come back as they
/// are.
///
/// Split out from consensus voting specifically so the retry loop can
/// try many different forced-erasure combinations without re-running POA
/// consensus (expensive: multi-round polishing, fold-order ensemble) on
/// every single trial -- consensus only needs to happen once, since it
/// doesn't depend on which erasures the retry loop is currently trying.
fn rs_decode_slots<'g>(data: &[Option<&'g DnaStrand>], parity: &[Option<&DnaStrand>], layout: StrandLayout) -> Recovered<'g> {
    let read: Vec<Slot> = data.iter().map(|s| s.map(Cow::Borrowed)).collect();
    if parity.is_empty() {
        return Recovered { strands: read, failed: Vec::new() };
    }
    let packed = Packed::new(data, parity, layout);
    let mut strands = read.clone();
    let failed = packed.correct_stripes(&read, &mut strands);
    Recovered { strands, failed }
}

/// What error correction made of a file's data strands.
#[derive(Debug, Clone)]
pub struct Recovered<'g> {
    /// One slot per data strand, `None` for one that was not read and could
    /// not be restored.
    pub strands: Vec<Slot<'g>>,
    /// Stripes that could not be corrected, whose strands are as they were
    /// read. Every other strand is right as far as its parity can tell.
    pub failed: Vec<FailedStripe>,
}

impl Recovered<'_> {
    /// The failed stripes, to go after the error of a file that did not come
    /// back; empty if there are none.
    pub fn failures(&self) -> String {
        const LISTED: usize = 3;
        let mut text: String = self.failed.iter().take(LISTED).map(|stripe| format!("; {stripe}")).collect();
        if self.failed.len() > LISTED {
            text += &format!("; and {} more stripes", self.failed.len() - LISTED);
        }
        text
    }
}

/// A file's strands as Reed-Solomon symbols, a row for each.
struct Packed<'a> {
    rs: ReedSolomon,
    layout: StrandLayout<'a>,
    data: Vec<Option<Vec<u8>>>,
    parity: Vec<Option<Vec<u8>>>,
    /// The length of a data strand whose length is not known.
    usual: usize,
}

impl<'a> Packed<'a> {
    fn new(data: &[Option<&DnaStrand>], parity: &[Option<&DnaStrand>], layout: StrandLayout<'a>) -> Self {
        let rs = ReedSolomon::new(layout.rs_config);
        let per_symbol = layout.rs_config.bases_per_symbol.max(1);
        let per_stripe = rs.data_per_stripe();
        let mut data_rows: Vec<Option<Vec<u8>>> = data.iter().map(|s| s.map(|s| pack_bases(s.bases(), per_symbol))).collect();
        // One slot per configured parity strand (not a dense list of whichever
        // ones happened to survive consensus) -- a missing slot must stay at
        // its true codeword position `k + j`, or RS evaluates every later
        // parity strand at the wrong point and corrupts the whole stripe
        // regardless of how many strands are actually wrong. Parity strands
        // pack 4 bases per byte (see `DnaStrand::from_packed_bytes` at encode
        // time) since parity symbols span the full 0-255 range.
        let mut parity_rows: Vec<Option<Vec<u8>>> = parity.iter().map(|s| s.map(DnaStrand::unpack_bytes)).collect();

        // Every row of a stripe has the length of its longest data strand. A
        // strand that voted longer has symbols the parity says nothing about,
        // and one that voted shorter ends in symbols that are wrong.
        let known = layout.stripe_symbols();
        let mut parity_stripes = parity_rows.chunks_mut(layout.rs_config.parity_count.max(1));
        let mut symbols = Vec::new();
        for (stripe, rows) in data_rows.chunks_mut(per_stripe).enumerate() {
            let parity = parity_stripes.next().unwrap_or(&mut []);
            let arrived = rows.iter().chain(&*parity).flatten().map(Vec::len);
            let len = known.as_ref().and_then(|k| k.get(stripe).copied()).or_else(|| Some(commonest(arrived)?.0)).unwrap_or(0);
            for row in rows.iter_mut().chain(parity).flatten() {
                row.resize(len, 0);
            }
            symbols.push(len);
        }

        // Packing rounds a strand up to whole symbols. Where its length is not
        // known, it is taken to be that of most strands with as many symbols.
        let full = |i: usize, len: usize| len.div_ceil(per_symbol) == symbols[i / per_stripe];
        let usual = commonest(data.iter().enumerate().filter_map(|(i, s)| Some(s.as_ref()?.len()).filter(|&len| full(i, len))));
        Self { rs, layout, data: data_rows, parity: parity_rows, usual: usual.map_or(usize::MAX, |(len, _)| len) }
    }

    /// Data strand `i` from its corrected row. `read` is the strand as it was
    /// read, and is given back if it needed no correction and has the length
    /// it should. If it needed none and is as long as another strand of the
    /// file, it is another one in this one's place, and stays whole for the
    /// codec to put it where it belongs.
    fn unpack<'g>(&self, i: usize, row: &[u8], read: &Slot<'g>) -> Cow<'g, DnaStrand> {
        let lengths = self.layout.data_lengths.unwrap_or(&[]);
        let len = lengths.get(i).copied().unwrap_or(self.usual);
        let per_symbol = self.layout.rs_config.bases_per_symbol.max(1);
        if let Some(read) = read.as_ref().filter(|_| self.data[i].as_deref() == Some(row)) {
            let whole = read.len() == len && len <= row.len() * per_symbol;
            if whole || (read.len() != len && lengths.contains(&read.len())) {
                return read.clone();
            }
        }
        Cow::Owned(DnaStrand::new(unpack_bases(row, per_symbol, len)))
    }

    /// Corrects every stripe that can be in `strands`, which has the data
    /// strands as they were `read`, and says which cannot. A stripe that is
    /// past correction says nothing about the others.
    fn correct_stripes<'g>(&self, read: &[Slot<'g>], strands: &mut [Slot<'g>]) -> Vec<FailedStripe> {
        let stripes = self.stripes();
        let mut failed = Vec::new();
        for (stripe, (data, parity)) in stripes.iter().enumerate() {
            match self.rs.decode_block(&self.data[data.clone()], &self.parity[parity.clone()]) {
                Ok(rows) => rows.iter().zip(data.clone()).for_each(|(row, i)| strands[i] = Some(self.unpack(i, row, &read[i]))),
                Err(_) => {
                    let here = |rows: &[Option<Vec<u8>>]| rows.iter().map(Option::is_some).collect::<Vec<bool>>();
                    let (data_here, parity_here) = (here(&self.data[data.clone()]), here(&self.parity[parity.clone()]));
                    let parity_count = self.layout.rs_config.parity_count;
                    failed.push(FailedStripe::new(stripe, stripes.len(), data.start, data_here.into_iter(), parity_count, parity_here.into_iter()));
                }
            }
        }
        failed
    }

    /// The data and the parity strands of each stripe.
    fn stripes(&self) -> Vec<(Range<usize>, Range<usize>)> {
        let (per_stripe, parity) = (self.rs.data_per_stripe(), self.layout.rs_config.parity_count);
        let within = |start: usize, len: usize, all: usize| start.min(all)..(start + len).min(all);
        (0..self.data.len().div_ceil(per_stripe))
            .map(|i| (within(i * per_stripe, per_stripe, self.data.len()), within(i * parity, parity, self.parity.len())))
            .collect()
    }
}

/// Like `consensus_then_rs_decode`, but when the straightforward result
/// doesn't validate (per the caller-supplied `is_valid` check -- e.g.
/// "does the content hash match" or "does this equal the known
/// original"), decodes the stripes that could not be corrected again and
/// again, with one more of their least certain strands taken for lost each
/// time, up to the erasures Reed-Solomon can recover from.
///
/// This is what a static confidence threshold can't do: at real
/// Nanopore-grade noise it's normal for nearly *every* strand to have
/// some position without a clean majority, so "is any position below X%
/// confidence" can't tell a strand that's still right (just not
/// unanimous) from one whose consensus is actually wrong -- verified
/// directly, treating every such strand as an erasure blew straight
/// through the parity budget and failed decode outright, worse than
/// keeping the occasional wrong guess. Checking the *actual outcome*
/// after each retry can discriminate where an internal confidence signal
/// alone can't, because it's not guessing -- it's verifying.
///
/// `is_valid` sees, and the result has, one slot per data strand; one that
/// is `None` was not read and could not be restored.
///
/// Gives up at [`RETRY_WORK`]; [`retry_decode_within`] sets the limit and
/// says how far the search got.
pub fn consensus_then_rs_decode_with_retry<'a>(
    data_groups: &[Vec<DnaStrand>],
    parity_groups: &[Vec<DnaStrand>],
    layout: impl Into<StrandLayout<'a>>,
    mut is_valid: impl FnMut(&[Slot]) -> bool,
) -> Vec<Option<DnaStrand>> {
    let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 };
    retry_decode_within(data_groups, parity_groups, layout, limit, |strands, _| is_valid(strands))
        .recovered
        .strands
        .into_iter()
        .map(|slot| slot.map(Cow::into_owned))
        .collect()
}

/// The work a failed read may spend on retries: about a minute on one core
/// of a desktop PC. A stripe has at most 256 strands, and all its retries at
/// 16 parity strands, some 4,000, take under two seconds, so this is enough
/// for dozens of failed stripes, however large the file is.
pub const RETRY_WORK: u64 = 60_000_000_000;

/// Sets of strands tried for a codec that can spare some, when leaving out the
/// doubtful ones was not enough. Of 49 droplets with 17 to spare, one set in a
/// few hundred leaves out the three that are wrong.
const RANDOM_SETS: usize = 1_000;

/// The work they may take: about three seconds. From some 4 KB on that is not
/// all of them. A large file has a smaller part to spare, and a set is less
/// likely to be the right one.
const RANDOM_SETS_WORK: u64 = 500_000_000;

/// Stripes left out in turn to find the one that is wrong and does not show
/// it, if the work allows as many.
const STRIPES_LEFT_OUT: usize = 64;

/// Parity strands that have to be left of a stripe to look for its wrong
/// strands together with one more left out: one for a wrong strand, one to find
/// it by, and the one.
const LEAST_LEFT_TO_FIND: usize = 3;

/// What that look takes, in corrections place by place.
const FOUND_TOGETHER: u64 = 30;

/// Retries made for a file whatever they cost, if there are as many.
pub const MIN_RETRIES: usize = 8;

/// How long [`retry_decode_within`] goes on. Work is counted, not timed, so
/// a file that can be read on one machine can be read on every machine. The
/// unit is one symbol of one strand added to one syndrome, which takes about
/// a nanosecond.
#[derive(Debug, Clone, Copy)]
pub struct RetryLimit {
    pub work: u64,
    /// What one call of `is_valid` costs, in the same unit.
    pub per_check: u64,
    /// Strands the codec wrote beyond the fewest it needs (see
    /// `nucle_codec::base::DnaCodec::strands_needed`). If there are any,
    /// `is_valid` can say yes with strands missing, and a stripe past
    /// correction is tried as it was read, without the strands that are taken
    /// as lost.
    pub spare: usize,
}

/// What [`retry_decode_within`] came to.
#[derive(Debug, Clone)]
pub struct Retried<'g> {
    /// The strands that validated or, if none did, the ones decoded without
    /// a retry, and the stripes that could not be corrected at first.
    pub recovered: Recovered<'g>,
    pub valid: bool,
    /// How many stripes the file has.
    pub stripes: usize,
    /// Retries made, each with other strands of a stripe marked as lost.
    pub tried: usize,
    /// Retries there were to make.
    pub possible: usize,
}

impl<'g> Retried<'g> {
    /// The same after `tried` retries, with the strands that validated.
    fn with(self, strands: Vec<Slot<'g>>, tried: usize) -> Self {
        Self { recovered: Recovered { strands, ..self.recovered }, valid: true, tried, ..self }
    }
}

impl std::fmt::Display for Retried<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.stripes, self.recovered.failed.len()) {
            (0, _) if self.possible == 0 => return write!(f, "there is no parity to correct it with"),
            (0, _) => write!(f, "there is no parity to correct it with")?,
            (_, 0) => write!(f, "no stripe had more damage than its parity can correct")?,
            (stripes, failed) => write!(f, "{failed} of {stripes} stripes had more damage than their parity can correct")?,
        }
        match (self.possible, self.tried) {
            (0, _) => write!(f, ", and there is no parity left to retry with"),
            (possible, tried) if tried == possible => {
                write!(f, "; decoded {possible} more times with other strands taken as lost, which is every retry there is")
            }
            (possible, tried) => write!(
                f,
                "; decoded {tried} more times with other strands taken as lost, of {possible} possible retries, which is as far as the limit on work goes"
            ),
        }
    }
}

/// [`consensus_then_rs_decode_with_retry`] up to `limit`. The second argument
/// of `is_valid` says whether many sets of strands are being tried. It is
/// false for the first few, which are worth more time (see
/// `nucle_codec::base::DnaCodec::decode_right`).
pub fn retry_decode_within<'a, 'g>(
    data_groups: &'g [Vec<DnaStrand>],
    parity_groups: &'g [Vec<DnaStrand>],
    layout: impl Into<StrandLayout<'a>>,
    limit: RetryLimit,
    is_valid: impl FnMut(&[Slot], bool) -> bool,
) -> Retried<'g> {
    retry_decode_knowing(&KnownVotes::default(), (data_groups, parity_groups), layout, limit, is_valid)
}

/// The same with the votes that are known from earlier tries.
pub fn retry_decode_knowing<'a, 'g>(
    known: &KnownVotes,
    (data_groups, parity_groups): (&'g [Vec<DnaStrand>], &'g [Vec<DnaStrand>]),
    layout: impl Into<StrandLayout<'a>>,
    limit: RetryLimit,
    is_valid: impl FnMut(&[Slot], bool) -> bool,
) -> Retried<'g> {
    let layout = layout.into();
    let (data, parity) = vote_file(data_groups, parity_groups, layout, known);
    retry_voted(data, parity, layout, limit, is_valid)
}

/// [`retry_decode_within`] for strands that are not written as what their
/// parity is over. They are voted at the lengths they were `written` with, data
/// and parity, and `holds` says what a vote stands for, or `None` if it cannot
/// be the strand of its place. `layout`, `is_valid` and the result are about
/// what the strands hold.
pub fn retry_decode_written<'a, 'g>(
    (data_groups, parity_groups): (&'g [Vec<DnaStrand>], &'g [Vec<DnaStrand>]),
    written: (&[usize], &[usize]),
    holds: impl Fn(Place, Cow<'g, DnaStrand>) -> Option<Cow<'g, DnaStrand>>,
    layout: impl Into<StrandLayout<'a>>,
    limit: RetryLimit,
    is_valid: impl FnMut(&[Slot], bool) -> bool,
) -> Retried<'g> {
    let of = |groups: &'g [Vec<DnaStrand>], lengths: &[usize], place: fn(usize) -> Place| {
        let voted = Voted::to_lengths(groups, lengths, &KnownVotes::default());
        let strands = voted.strands.into_iter().enumerate().map(|(i, vote)| holds(place(i), vote?)).collect();
        Voted { strands, ..voted }
    };
    retry_voted(of(data_groups, written.0, Place::Data), of(parity_groups, written.1, Place::Parity), layout.into(), limit, is_valid)
}

fn retry_voted<'g>(voted_data: Voted<'g>, voted_parity: Voted<'g>, layout: StrandLayout, limit: RetryLimit, mut is_valid: impl FnMut(&[Slot], bool) -> bool) -> Retried<'g> {
    // Consensus voting (POA, multi-round polishing, fold-order ensemble)
    // is expensive and, crucially, doesn't depend on which erasure
    // combination this search is currently trying -- so it is done once,
    // before.
    let (data, parity) = (strands_of(&voted_data.strands), strands_of(&voted_parity.strands));
    // A strand that is too short is wrong, and is left out if it can be spared.
    let too_short = |i: usize, strand: &DnaStrand| limit.spare > 0 && layout.data_lengths.is_some_and(|l| l.get(i).is_some_and(|&len| strand.len() < len));
    let as_read: Vec<Slot> = voted_data.strands.iter().enumerate().map(|(i, s)| s.clone().filter(|s| !too_short(i, s))).collect();
    let no_parity = parity.iter().all(Option::is_none);
    if no_parity && limit.spare == 0 {
        let valid = is_valid(&as_read, false);
        let recovered = Recovered { strands: as_read, failed: Vec::new() };
        return Retried { recovered, valid, stripes: 0, tried: 0, possible: 0 };
    }

    // A stripe that is past correction says nothing about the others.
    let mut packed = Packed::new(&data, &parity, layout);
    let stripes = packed.stripes();
    let mut strands = as_read.clone();
    let failed_stripes = packed.correct_stripes(&as_read, &mut strands);
    let failed: Vec<usize> = failed_stripes.iter().map(|failed| failed.stripe).collect();
    let stripes_with_parity = if no_parity { 0 } else { stripes.len() };
    let recovered = Recovered { strands, failed: failed_stripes };
    let mut retried = Retried { recovered, valid: false, stripes: stripes_with_parity, tried: 0, possible: 0 };
    if is_valid(&retried.recovered.strands, false) {
        return Retried { valid: true, ..retried };
    }
    // A stripe whose strands changed places can come out as another codeword,
    // while a codec that finds their order in them needs no correction.
    if as_read != retried.recovered.strands && is_valid(&as_read, false) {
        return retried.with(as_read, 0);
    }

    // The strands of the other stripes can be enough. Without those that are
    // past correction, or if none is, without each in turn: one of them came
    // out as another codeword.
    if limit.spare > 0 {
        let to_leave_out: Vec<Vec<usize>> = match failed.is_empty() {
            true => (0..stripes.len().min(STRIPES_LEFT_OUT)).map(|stripe| vec![stripe]).collect(),
            false => vec![failed.clone()],
        };
        let needed = data.len().saturating_sub(limit.spare);
        let mut budget = Budget { tried: 0, spent: 0, limit: limit.work };
        for out in to_leave_out {
            let mut others = retried.recovered.strands.clone();
            out.into_iter().for_each(|stripe| others[stripes[stripe].0.clone()].fill(None));
            if others.iter().flatten().count() < needed || budget.is_spent() {
                continue;
            }
            retried.possible += 1;
            budget.tried += 1;
            budget.spent += limit.per_check;
            if is_valid(&others, false) {
                return retried.with(others, budget.tried);
            }
        }
        retried.tried = budget.tried;
    }

    // The least certain strands of each stripe first.
    let certainty = |place: Place| {
        let (voted, i) = match place {
            Place::Data(i) => (&voted_data, i),
            Place::Parity(i) => (&voted_parity, i),
        };
        voted.strands[i].as_ref().map(|_| voted.certainty[i])
    };
    let search_of = |chosen: &[usize]| -> StripeSearch {
        let mut slots: Vec<(Doubted, f64)> = Vec::new();
        // What the codec can always do without (`encode_accepted` leaves two
        // spare droplets), and what the parity of a stripe can restore.
        let mut rounds = limit.spare.min(2);
        for (at, &stripe) in chosen.iter().enumerate() {
            let (data, parity) = stripes[stripe].clone();
            let of_stripe = data.clone().map(Place::Data).chain(parity.clone().map(Place::Parity));
            let arrived = slots.len();
            slots.extend(of_stripe.filter_map(|slot| Some((Doubted { at, slot }, certainty(slot)?))));
            let missing = data.len() + parity.len() - (slots.len() - arrived);
            rounds = rounds.max(parity.len().saturating_sub(missing));
        }
        slots.sort_by(|a, b| a.1.total_cmp(&b.1));
        StripeSearch {
            stripes: chosen.iter().map(|&stripe| stripes[stripe].clone()).collect(),
            rounds: rounds.min(slots.len()),
            slots: slots.into_iter().map(|(doubted, _)| doubted).collect(),
        }
    };

    // Each failed stripe on its own, as long as there are several: enough of
    // its parity has to agree with the result.
    let mut found = retried.recovered.strands.clone();
    let mut budget = Budget { tried: 0, spent: 0, limit: limit.work };
    let earlier = retried.tried;
    let mut open = failed.clone();
    if failed.len() > 1 {
        open.retain(|&stripe| {
            let search = search_of(&[stripe]);
            retried.possible += search.retries();
            !search.run(&mut packed, &mut budget, |corrected, packed| {
                let trusted = corrected[0].as_ref().is_some_and(|corrected| corrected.spare() >= TRUSTED_SPARE);
                if trusted {
                    search.place(corrected, packed, &as_read, &mut found);
                }
                (trusted, 0)
            })
        });
        if open.is_empty() {
            if is_valid(&found, true) {
                return retried.with(found, earlier + budget.tried);
            }
            open = failed;
        }
    } else if failed.is_empty() {
        // Nothing was past correction, and yet the file is wrong: a stripe
        // with as much damage as its parity can correct has nothing left to
        // check the result by. Any of them can be the one.
        open = (0..stripes.len()).collect();
    }

    // The stripes that are left, together: only the whole file can tell.
    let search = search_of(&open);
    retried.possible += search.retries();
    let before = found.clone();
    let valid = search.run(&mut packed, &mut budget, |corrected, packed| {
        if limit.spare == 0 && corrected.iter().any(Option::is_none) {
            return (false, 0);
        }
        search.place(corrected, packed, &as_read, &mut found);
        // Leaving out a strand that is right can change nothing.
        if search.stripes.iter().all(|(data, _)| found[data.clone()] == before[data.clone()]) {
            return (false, 0);
        }
        (is_valid(&found, true), limit.per_check)
    });
    if valid {
        return retried.with(found, earlier + budget.tried);
    }

    // So far each place was corrected by itself. The strands that are wrong all
    // along can be found together, which the first decoding did, and that
    // fails, or finds one that is right, where two others have an error in the
    // same place. Without one of the two it does not.
    for &stripe in &open {
        let (of_data, of_parity) = stripes[stripe].clone();
        let slots = search_of(&[stripe]).slots;
        let missing = of_data.len() + of_parity.len() - slots.len();
        if of_parity.len() < missing + LEAST_LEFT_TO_FIND {
            continue;
        }
        retried.possible += slots.len();
        let cost = FOUND_TOGETHER * packed.cost(&stripes[stripe]);
        for Doubted { slot, .. } in slots {
            if budget.is_spent() {
                break;
            }
            budget.tried += 1;
            budget.spent += cost;
            let row = packed.row_mut(slot).take();
            let corrected = packed.rs.decode_stripe(&packed.data[of_data.clone()], &packed.parity[of_parity.clone()]);
            *packed.row_mut(slot) = row;
            let Ok(rows) = corrected else { continue };
            let mut strands = retried.recovered.strands.clone();
            rows.iter().zip(of_data.clone()).for_each(|(row, i)| strands[i] = Some(packed.unpack(i, row, &as_read[i])));
            if strands[of_data.clone()] == retried.recovered.strands[of_data.clone()] {
                continue;
            }
            budget.spent += limit.per_check;
            if is_valid(&strands, true) {
                return retried.with(strands, earlier + budget.tried);
            }
        }
    }

    // More strands are wrong than were left out, or neither the reads nor the
    // other strands show which. Any set without them will do if it is large
    // enough.
    let all = if retried.recovered.failed.is_empty() { &as_read } else { &retried.recovered.strands };
    let mut arrived: Vec<usize> = (0..all.len()).filter(|&i| all[i].is_some()).collect();
    let most = (arrived.len() + limit.spare).saturating_sub(all.len());
    if most >= 2 {
        let sets = RANDOM_SETS.min((RANDOM_SETS_WORK / limit.per_check.max(1)) as usize);
        retried.possible += sets;
        let mut rng = StableRng::seed_from_u64(0);
        for _ in 0..sets {
            if budget.is_spent() {
                break;
            }
            budget.tried += 1;
            budget.spent += limit.per_check;
            let mut some = all.clone();
            for at in 0..rng.gen_range(2..most + 1) {
                let other = rng.gen_range(at..arrived.len());
                arrived.swap(at, other);
                some[arrived[at]] = None;
            }
            if is_valid(&some, true) {
                return retried.with(some, earlier + budget.tried);
            }
        }
    }
    Retried { tried: earlier + budget.tried, ..retried }
}

/// A strand of a file, by its place among the data or the parity strands.
#[derive(Debug, Clone, Copy)]
pub enum Place {
    Data(usize),
    Parity(usize),
}

struct Budget {
    tried: usize,
    spent: u64,
    limit: u64,
}

impl Budget {
    fn is_spent(&self) -> bool {
        self.tried >= MIN_RETRIES && self.spent >= self.limit
    }
}

/// A strand that a search can leave out, and which of its stripes it is in.
#[derive(Debug, Clone, Copy)]
struct Doubted {
    at: usize,
    slot: Place,
}

/// Stripes to decode again with some of their strands left out.
struct StripeSearch {
    /// The data and the parity strands of each.
    stripes: Vec<(Range<usize>, Range<usize>)>,
    /// The strands that arrived, the least certain first.
    slots: Vec<Doubted>,
    /// Strands that can be left out at once.
    rounds: usize,
}

impl StripeSearch {
    fn retries(&self) -> usize {
        (0..self.rounds).map(|round| self.slots.len() - round).sum()
    }

    /// Decodes the stripes without one strand after another until `accept`
    /// takes the result: each stripe corrected, or `None` for one that is past
    /// correction all the same. `accept` also says what it cost.
    ///
    /// Confidence doesn't reliably rank *which* strand is actually wrong, so
    /// trying only the confidence-sorted prefix (erase the single worst, then
    /// the two worst, ...) can walk right past a combination that would have
    /// worked, if the genuinely wrong strand isn't among the "worst-looking"
    /// few. Instead, at each step, *every* strand still there is left out on
    /// top of those already left out, and then the worst-looking one is left
    /// out for good.
    fn run(&self, packed: &mut Packed, budget: &mut Budget, mut accept: impl FnMut(&[Option<Corrected>], &Packed) -> (bool, u64)) -> bool {
        let correct = |packed: &Packed, at: usize| {
            let (data, parity) = self.stripes[at].clone();
            packed.rs.correct_stripe(&packed.data[data], &packed.parity[parity])
        };
        let costs: Vec<u64> = self.stripes.iter().map(|stripe| packed.cost(stripe)).collect();
        let mut corrected: Vec<Option<Corrected>> = (0..self.stripes.len()).map(|at| correct(packed, at)).collect();
        let mut left_out: Vec<(Place, Option<Vec<u8>>)> = Vec::new();
        let mut accepted = false;
        'search: for round in 0..self.rounds {
            for &Doubted { at, slot } in &self.slots[round..] {
                if budget.is_spent() {
                    break 'search;
                }
                budget.tried += 1;
                let row = packed.row_mut(slot).take();
                let with_it = std::mem::replace(&mut corrected[at], correct(packed, at));
                let more;
                (accepted, more) = accept(&corrected, packed);
                budget.spent += costs[at] + more;
                *packed.row_mut(slot) = row;
                if accepted {
                    break 'search;
                }
                corrected[at] = with_it;
            }
            let Doubted { at, slot } = self.slots[round];
            left_out.push((slot, packed.row_mut(slot).take()));
            corrected[at] = correct(packed, at);
        }
        for (slot, row) in left_out {
            *packed.row_mut(slot) = row;
        }
        accepted
    }

    /// Puts the strands of these stripes in their places in the file: the
    /// corrected ones, or those that were read and not left out.
    fn place<'g>(&self, corrected: &[Option<Corrected>], packed: &Packed, as_read: &[Slot<'g>], strands: &mut [Slot<'g>]) {
        for ((data, _), corrected) in self.stripes.iter().zip(corrected) {
            for (row, i) in data.clone().enumerate() {
                strands[i] = match corrected {
                    Some(corrected) => Some(packed.unpack(i, &corrected.strands[row], &as_read[i])),
                    None => packed.data[i].as_ref().and(as_read[i].clone()),
                };
            }
        }
    }
}

impl Packed<'_> {
    /// What correcting a stripe place by place takes. Every strand is added to
    /// every syndrome, and packing it into symbols and back costs about as much
    /// as eight more.
    fn cost(&self, (data, parity): &(Range<usize>, Range<usize>)) -> u64 {
        let symbols = self.data[data.clone()].iter().flatten().map(Vec::len).max().unwrap_or(0);
        ((data.len() + parity.len()) * symbols * (self.layout.rs_config.parity_count + 8)) as u64
    }

    fn row_mut(&mut self, slot: Place) -> &mut Option<Vec<u8>> {
        match slot {
            Place::Data(i) => &mut self.data[i],
            Place::Parity(i) => &mut self.parity[i],
        }
    }
}

/// Statistics from running the repair pipeline.
#[derive(Debug, Clone, Serialize)]
pub struct PipelineStats {
    /// Number of input read groups (or strands).
    pub input_count: usize,
    /// Number of strands after consensus.
    pub post_consensus_count: usize,
    /// Average consensus confidence.
    pub avg_confidence: f64,
    /// Number of strands recovered by RS.
    pub rs_recovered_count: usize,
    /// Number of low-confidence positions flagged.
    pub low_confidence_positions: usize,
    /// Whether the pipeline completed successfully.
    pub success: bool,
}

impl fmt::Display for PipelineStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "┌─ Repair Pipeline Stats ─────────────")?;
        writeln!(f, "│ Input groups:     {}", self.input_count)?;
        writeln!(f, "│ Post-consensus:   {}", self.post_consensus_count)?;
        writeln!(f, "│ Avg confidence:   {:.1}%", self.avg_confidence * 100.0)?;
        writeln!(f, "│ RS recovered:     {}", self.rs_recovered_count)?;
        writeln!(f, "│ Low-conf pos:     {}", self.low_confidence_positions)?;
        writeln!(f, "│ Status:           {}", if self.success { "✓ OK" } else { "✗ FAILED" })?;
        write!(f, "└──────────────────────────────────────")
    }
}

/// The full error correction pipeline.
pub struct RepairPipeline {
    config: PipelineConfig,
}

impl RepairPipeline {
    /// Create a new pipeline with the given configuration.
    pub fn new(config: PipelineConfig) -> Self {
        Self { config }
    }

    /// Create with default settings.
    pub fn default_pipeline() -> Self {
        Self::new(PipelineConfig::default())
    }

    /// Run the consensus stage on grouped reads.
    ///
    /// Input: groups of reads, where each group = multiple copies of one strand.
    /// Output: one consensus strand per group, plus results with confidence.
    pub fn run_consensus(
        &self,
        read_groups: &[Vec<DnaStrand>],
    ) -> (Vec<DnaStrand>, Vec<ConsensusResult>, PipelineStats) {
        let (voted, stats) = self.vote(read_groups);
        let results: Vec<ConsensusResult> = voted.into_iter().flatten().collect();
        (results.iter().map(|r| r.sequence.clone()).collect(), results, stats)
    }

    /// [`Self::run_consensus`] with the groups' slots kept, `None` for one
    /// with no reads.
    fn vote(&self, read_groups: &[Vec<DnaStrand>]) -> (Vec<Option<ConsensusResult>>, PipelineStats) {
        let voted = vote_groups(read_groups);
        let count = voted.iter().flatten().count();
        let confidence: f64 = voted.iter().flatten().map(|r| r.avg_confidence).sum();
        let stats = PipelineStats {
            input_count: read_groups.len(),
            post_consensus_count: count,
            avg_confidence: if count == 0 { 0.0 } else { confidence / count as f64 },
            rs_recovered_count: 0,
            low_confidence_positions: voted
                .iter()
                .flatten()
                .map(|r| consensus::low_confidence_positions(r, self.config.consensus_threshold).len())
                .sum(),
            success: count > 0,
        };
        (voted, stats)
    }

    /// Run Reed-Solomon recovery on strand data.
    ///
    /// `strand_data`: Some(bytes) for present strands, None for missing.
    /// `parity_data`: the parity strands.
    ///
    /// Returns recovered data strands.
    pub fn run_rs_recovery(
        &self,
        strand_data: &[Option<Vec<u8>>],
        parity_data: &[Vec<u8>],
    ) -> Result<(Vec<Vec<u8>>, usize), RsError> {
        let rs = ReedSolomon::new(self.config.rs_config);

        let erased_count = strand_data.iter().filter(|s| s.is_none()).count();
        let parity_opt: Vec<Option<Vec<u8>>> = parity_data.iter().map(|p| Some(p.clone())).collect();
        let recovered = rs.decode_block(strand_data, &parity_opt)?;

        Ok((recovered, erased_count))
    }

    /// Run the full pipeline: consensus → RS recovery.
    ///
    /// `read_groups`: grouped reads (multiple copies per strand).
    /// `parity_data`: RS parity strands (if RS is enabled).
    /// `expected_count`: expected number of data strands.
    pub fn run_full(
        &self,
        read_groups: &[Vec<DnaStrand>],
        parity_data: Option<&[Vec<u8>]>,
    ) -> (Vec<DnaStrand>, PipelineStats) {
        // Stage 1: Consensus. A group with no reads keeps its slot: it is an
        // erasure, and the strands after it do not move up.
        let (strands, mut stats): (Vec<Option<DnaStrand>>, _) = if self.config.enable_consensus {
            let (voted, stats) = self.vote(read_groups);
            (voted.into_iter().map(|r| r.map(|r| r.sequence)).collect(), stats)
        } else {
            // No consensus — take first read from each group
            let strands: Vec<Option<DnaStrand>> = read_groups.iter().map(|g| g.first().cloned()).collect();
            let count = strands.iter().flatten().count();
            let stats = PipelineStats {
                input_count: read_groups.len(),
                post_consensus_count: count,
                avg_confidence: 1.0,
                rs_recovered_count: 0,
                low_confidence_positions: 0,
                success: count > 0,
            };
            (strands, stats)
        };

        // Stage 2: RS recovery (if enabled and parity available)
        let Some(parity) = parity_data.filter(|_| self.config.enable_reed_solomon) else {
            return (strands.into_iter().flatten().collect(), stats);
        };
        let parity: Vec<DnaStrand> = parity.iter().map(|p| DnaStrand::from_packed_bytes(p)).collect();
        let slots: Vec<Option<&DnaStrand>> = strands.iter().map(Option::as_ref).collect();
        let parity_slots: Vec<Option<&DnaStrand>> = parity.iter().map(Some).collect();
        let recovered: Vec<DnaStrand> =
            rs_decode_slots(&slots, &parity_slots, self.config.rs_config.into()).strands.into_iter().flatten().map(Cow::into_owned).collect();
        stats.rs_recovered_count = recovered.len() - stats.post_consensus_count;
        (recovered, stats)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;

    /// `count` strands of 40 bases, one read of each.
    fn strands(count: usize) -> Vec<Vec<DnaStrand>> {
        let bases = [Nucleotide::A, Nucleotide::C, Nucleotide::G, Nucleotide::T];
        (0..count).map(|i| vec![DnaStrand::new((0..40).map(|j| bases[(i * 7 + j * j + i * j) % 4]).collect())]).collect()
    }

    /// There are parity times strands of them, and each takes a decode.
    #[test]
    fn retries_stop_at_the_limit_and_say_so() {
        let config = RsConfig::new(4).with_bases_per_symbol(4);
        let (data, parity) = (strands(30), strands(4));
        let run = |work, per_check| retry_decode_within(&data, &parity, config, RetryLimit { work, per_check, spare: 0 }, |_, _| false);
        // 34 strands of 10 symbols, added up 4 + 8 times: 4,080 a retry. Then
        // each strand once more, to find the wrong ones together without it.
        let all = run(u64::MAX, 0);
        assert_eq!((all.tried, all.possible, all.valid), (164, 34 + 33 + 32 + 31 + 34, false));
        assert!(all.to_string().contains("1 of 1 stripes") && all.to_string().contains("every retry"), "{all}");
        let some = run(4_080 * 17, 0);
        assert_eq!((some.tried, some.possible), (17, 164));
        assert!(some.to_string().contains("decoded 17 more times") && some.to_string().contains("of 164 possible"), "{some}");
        assert_eq!(some.recovered.strands, all.recovered.strands);
        // Without four strands nothing is left to disagree, and only the
        // whole file can tell. That check is work too.
        let costly = run(4_080 * 130 + 5_000_000, 1_000_000).tried;
        assert!((34 + 33..130).contains(&costly), "{costly}");
        let none = retry_decode_within(&data, &[], RsConfig::new(0), RetryLimit { work: u64::MAX, per_check: 0, spare: 0 }, |_, _| false);
        assert_eq!((none.tried, none.possible), (0, 0));
        assert!(none.to_string().contains("no parity"), "{none}");
    }

    /// A file so large that one retry is past the limit still gets some.
    #[test]
    fn every_file_gets_a_few_retries() {
        let config = RsConfig::new(4).with_bases_per_symbol(4);
        let limit = RetryLimit { work: 0, per_check: 1, spare: 0 };
        let (data, parity) = (strands(30), strands(4));
        let retried = retry_decode_within(&data, &parity, config, limit, |_, _| false);
        assert_eq!((retried.tried, retried.possible), (MIN_RETRIES, 164));
        // Fewer where there are fewer to make.
        let retried = retry_decode_within(&data[..3], &parity[..1], RsConfig::new(1), limit, |_, _| false);
        assert_eq!((retried.tried, retried.possible), (4, 4));
    }

    /// `strands` with parity, one read of each.
    fn stored(strands: &[DnaStrand], config: RsConfig) -> (Vec<Vec<DnaStrand>>, Vec<Vec<DnaStrand>>) {
        let one = |s: &DnaStrand| vec![s.clone()];
        (strands.iter().map(one).collect(), parity_of(strands, config).iter().map(one).collect())
    }

    /// Three reads, two of them wrong: the vote takes those, and is not sure.
    fn doubt(group: &mut Vec<DnaStrand>, wrong: DnaStrand) {
        *group = vec![wrong.clone(), wrong, group[0].clone()];
    }

    /// Four wrong strands in one stripe of 13, with parity 4: only without
    /// all four of them does it decode. Retries used to go through the
    /// strands of the whole file, and there were none at all when the file
    /// had lost as many strands as a stripe has parity.
    #[test]
    fn a_stripe_past_correction_is_retried_on_its_own() {
        let mut rng = StableRng::seed_from_u64(40);
        let strands: Vec<DnaStrand> = (0..3_200).map(|_| random_strand(&mut rng, 24)).collect();
        let config = RsConfig::new(4).with_bases_per_symbol(4);
        let (mut data, parity) = stored(&strands, config);
        for lost in [10, 600, 900, 1_300, 2_000] {
            data[lost].clear();
        }
        for wrong in [2_600, 2_640, 2_700, 2_750] {
            doubt(&mut data[wrong], random_strand(&mut rng, 24));
        }
        let mut checks = 0;
        let retried = retry_decode_within(&data, &parity, config, RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 }, |got, _| {
            checks += 1;
            got.iter().zip(&strands).all(|(got, strand)| got.as_deref() == Some(strand))
        });
        assert!(retried.valid, "{retried}");
        assert_eq!((retried.recovered.failed.len(), retried.stripes), (1, 13));
        assert!(retried.tried <= 4 * 256 && checks <= 256, "{} retries, {checks} checks", retried.tried);
    }

    /// Five strands wrong at one position, where parity 8 corrects four, in
    /// each of two stripes. Each stripe settles itself.
    #[test]
    fn two_stripes_past_correction_are_both_retried() {
        let mut rng = StableRng::seed_from_u64(41);
        let strands: Vec<DnaStrand> = (0..700).map(|_| random_strand(&mut rng, 40)).collect();
        let config = RsConfig::new(8).with_bases_per_symbol(4);
        let (mut data, parity) = stored(&strands, config);
        for stripe in [0, 2] {
            for i in 0..5 {
                let wrong = stripe * 248 + 20 + 30 * i;
                let mut bases = strands[wrong].bases().to_vec();
                bases[13] = if bases[13] == Nucleotide::A { Nucleotide::C } else { Nucleotide::A };
                doubt(&mut data[wrong], DnaStrand::new(bases));
            }
        }
        let mut checks = 0;
        let retried = retry_decode_within(&data, &parity, config, RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 }, |got, _| {
            checks += 1;
            got.iter().zip(&strands).all(|(got, strand)| got.as_deref() == Some(strand))
        });
        assert!(retried.valid, "{retried}");
        assert_eq!((retried.recovered.failed.len(), retried.stripes, checks), (2, 3, 2));
    }

    /// Of 700 files of 1 KB through a nanopore channel one was lost at 16
    /// parity strands: 5 of its strands were missing and 8 wrong all along, and
    /// two had an error in the same place, which takes 17. Without one of the
    /// two, the others are found and corrected.
    #[test]
    fn two_errors_in_one_place_beside_strands_that_are_wrong_all_along() {
        let mut rng = StableRng::seed_from_u64(42);
        let config = RsConfig::new(16).with_bases_per_symbol(4);
        for _ in 0..5 {
            let strands: Vec<DnaStrand> = (0..42).map(|_| random_strand(&mut rng, 164)).collect();
            let (mut data, mut parity) = stored(&strands, config);
            for lost in [16, 22, 29] {
                data[lost].clear();
            }
            parity[4].clear();
            parity[15].clear();
            for wrong in [2, 12, 35, 36] {
                data[wrong] = vec![random_strand(&mut rng, 164)];
            }
            for wrong in [3, 7, 10, 14] {
                let len = parity[wrong][0].len();
                parity[wrong] = vec![random_strand(&mut rng, len)];
            }
            let change = |group: &mut Vec<DnaStrand>, at: usize| {
                let mut bases = group[0].bases().to_vec();
                bases[at] = bases[at].complement();
                *group = vec![DnaStrand::new(bases)];
            };
            change(&mut data[13], 81);
            change(&mut parity[8], 82);
            change(&mut data[10], 20);
            let retried = retry_decode_within(&data, &parity, config, RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 }, |got, _| {
                got.iter().zip(&strands).all(|(got, strand)| got.as_deref() == Some(strand))
            });
            assert!(retried.valid, "{retried}");
        }
    }

    #[test]
    fn strands_that_correction_changed_are_counted() {
        let strands = |all: &[&str]| all.iter().map(|s| DnaStrand::from_str(s).ok()).collect::<Vec<_>>();
        let between = |before: &[&str], after: &[&str]| {
            let (before, after) = (strands(before), strands(after));
            ObservedErrors::between(before.iter().map(Option::as_ref), after.iter().map(Option::as_ref))
        };
        // One of four bases in one of two strands.
        let errors = between(&["ATCG", "GGGG"], &["ATCC", "GGGG"]);
        assert_eq!(errors, ObservedErrors { strands: 2, strands_with_errors: 1, mismatch_rate: 0.125 });
        // One that was not read, and one that could not be restored.
        let errors = between(&["", "GGGG", "ATCG"], &["ATCC", "", "TTCG"]);
        assert_eq!(errors, ObservedErrors { strands: 1, strands_with_errors: 1, mismatch_rate: 0.25 });
        assert_eq!(between(&[], &["ATCG"]), ObservedErrors::default());
    }

    #[test]
    fn test_consensus_pipeline() {
        let pipeline = RepairPipeline::default_pipeline();

        let groups = vec![
            vec![
                DnaStrand::from_str("ATCG").unwrap(),
                DnaStrand::from_str("ATCG").unwrap(),
                DnaStrand::from_str("ATCG").unwrap(),
            ],
            vec![
                DnaStrand::from_str("GCTA").unwrap(),
                DnaStrand::from_str("GCTA").unwrap(),
            ],
        ];

        let (strands, _results, stats) = pipeline.run_consensus(&groups);

        assert_eq!(strands.len(), 2);
        assert_eq!(strands[0].to_string(), "ATCG");
        assert_eq!(strands[1].to_string(), "GCTA");
        assert!(stats.success);
        assert_eq!(stats.avg_confidence, 1.0);
    }

    #[test]
    fn test_full_pipeline_no_rs() {
        let config = PipelineConfig {
            enable_consensus: true,
            enable_reed_solomon: false,
            ..PipelineConfig::default()
        };
        let pipeline = RepairPipeline::new(config);

        let groups = vec![
            vec![DnaStrand::from_str("AAAA").unwrap()],
            vec![DnaStrand::from_str("TTTT").unwrap()],
        ];

        let (strands, stats) = pipeline.run_full(&groups, None);

        assert_eq!(strands.len(), 2);
        assert!(stats.success);
    }

    #[test]
    fn test_pipeline_stats_display() {
        let stats = PipelineStats {
            input_count: 10,
            post_consensus_count: 10,
            avg_confidence: 0.95,
            rs_recovered_count: 2,
            low_confidence_positions: 5,
            success: true,
        };
        let display = format!("{}", stats);
        assert!(display.contains("Repair Pipeline"));
        assert!(display.contains("95.0%"));
    }

    #[test]
    fn test_rs_recovery_stage() {
        let pipeline = RepairPipeline::default_pipeline();

        // Create data and encode with RS
        let rs = ReedSolomon::new(RsConfig::new(2));
        let data = vec![vec![1, 2, 3], vec![4, 5, 6], vec![7, 8, 9]];
        let parity = rs.encode_block(&data).unwrap();

        // Erase one strand
        let received = vec![
            Some(vec![1, 2, 3]),
            None, // Missing!
            Some(vec![7, 8, 9]),
        ];

        let (recovered, count) = pipeline.run_rs_recovery(&received, &parity).unwrap();
        assert_eq!(count, 1); // One erasure
        assert_eq!(recovered[1], vec![4, 5, 6]); // Recovered!
    }

    fn as_slots(strands: &[DnaStrand]) -> Vec<Slot<'_>> {
        strands.iter().map(|strand| Some(Cow::Borrowed(strand))).collect()
    }

    fn random_strand(rng: &mut StableRng, len: usize) -> DnaStrand {
        DnaStrand::new((0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect())
    }

    fn parity_of(strands: &[DnaStrand], config: RsConfig) -> Vec<DnaStrand> {
        let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), config.bases_per_symbol)).collect();
        ReedSolomon::new(config).encode_block(&rows).unwrap().iter().map(|p| DnaStrand::from_packed_bytes(p)).collect()
    }

    /// Two strands of 150 bases and a last one of 10, as the Yin-Yang codec
    /// writes them. 150 bases round up to 152 in symbols of four, so with
    /// both long strands gone nothing that arrived says 150.
    #[test]
    fn known_lengths_restore_strands_no_survivor_is_as_long_as() {
        let mut rng = StableRng::seed_from_u64(4);
        let lengths = [150, 150, 10];
        let strands: Vec<DnaStrand> = lengths.iter().map(|&len| random_strand(&mut rng, len)).collect();
        let config = RsConfig::new(2).with_bases_per_symbol(4);
        let parity = parity_of(&strands, config);
        let parity = as_slots(&parity);
        for lost in [vec![], vec![0], vec![2], vec![0, 1], vec![1, 2]] {
            let mut data = as_slots(&strands);
            lost.iter().for_each(|&i| data[i] = None);
            let layout = StrandLayout::new(config, &lengths);
            assert_eq!(rs_decode_slots(&strands_of(&data), &strands_of(&parity), layout).strands, as_slots(&strands), "without {lost:?}");
        }
    }

    /// 509 strands at parity 2 are two stripes of 254 and one of a single
    /// short strand, whose parity strands are as short. Six parity strands
    /// of which four are long have a clear common length, and the two short
    /// ones used to be stretched to it, along with the strand they protect.
    #[test]
    fn a_last_stripe_of_one_short_strand_keeps_its_length() {
        let mut rng = StableRng::seed_from_u64(5);
        let mut lengths = vec![30; 508];
        lengths.push(10);
        let strands: Vec<DnaStrand> = lengths.iter().map(|&len| random_strand(&mut rng, len)).collect();
        let config = RsConfig::new(2).with_bases_per_symbol(4);
        let parity = parity_of(&strands, config);
        assert_eq!(parity.iter().map(DnaStrand::len).collect::<Vec<_>>(), [32, 32, 32, 32, 12, 12]);
        let layout = StrandLayout::new(config, &lengths);
        assert_eq!(layout.parity_lengths().unwrap(), [32, 32, 32, 32, 12, 12]);

        // Three reads of each strand, one of them with its last base gone.
        let reads = |s: &DnaStrand| vec![s.clone(), s.clone(), s.slice(0, s.len() - 1)];
        let mut data_groups: Vec<Vec<DnaStrand>> = strands.iter().map(reads).collect();
        let parity_groups: Vec<Vec<DnaStrand>> = parity.iter().map(reads).collect();
        for lost in [None, Some(508), Some(3)] {
            if let Some(i) = lost {
                data_groups[i].clear();
            }
            assert_eq!(consensus_then_rs_decode(&data_groups, &parity_groups, layout), strands, "without {lost:?}");
        }
    }

    /// One strand whose vote is a base too long used to add a symbol to
    /// every strand of its stripe.
    #[test]
    fn one_strand_too_long_does_not_lengthen_the_others() {
        let mut rng = StableRng::seed_from_u64(6);
        let strands: Vec<DnaStrand> = (0..5).map(|_| random_strand(&mut rng, 12)).collect();
        for config in [RsConfig::new(4), RsConfig::new(4).with_bases_per_symbol(4)] {
            let parity = parity_of(&strands, config);
        let parity = as_slots(&parity);
            let mut data = as_slots(&strands);
            let longer: Vec<Nucleotide> = strands[2].bases().iter().copied().chain([Nucleotide::T]).collect();
            data[2] = Some(Cow::Owned(DnaStrand::new(longer)));
            assert_eq!(rs_decode_slots(&strands_of(&data), &strands_of(&parity), config.into()).strands, as_slots(&strands));
        }
    }

    /// Four stripes of 252 strands and one of 12, at parity 4. One stripe
    /// lost 5 strands, and the damage in the others is within their parity.
    /// All of it used to be given up.
    #[test]
    fn one_stripe_past_correction_does_not_undo_the_others() {
        let mut rng = StableRng::seed_from_u64(8);
        let strands: Vec<DnaStrand> = (0..1_020).map(|_| random_strand(&mut rng, 24)).collect();
        let config = RsConfig::new(4).with_bases_per_symbol(4);
        let parity = parity_of(&strands, config);
        let mut parity = as_slots(&parity);
        let mut data = as_slots(&strands);
        for lost in [3, 100, 251, 252, 300, 301, 302, 600, 1_019] {
            data[lost] = None;
        }
        parity[4] = None;
        data[700] = Some(Cow::Owned(random_strand(&mut rng, 24)));
        let recovered = rs_decode_slots(&strands_of(&data), &strands_of(&parity), config.into());
        for (i, strand) in recovered.strands.iter().enumerate() {
            let expected = if (252..504).contains(&i) { data[i].as_deref() } else { Some(&strands[i]) };
            assert_eq!(strand.as_deref(), expected, "strand {i}");
        }
        let stripe = FailedStripe { stripe: 1, of: 5, strands: 252..504, missing: vec![252, 300, 301, 302], parity: 4, missing_parity: 1 };
        assert_eq!(recovered.failed, [stripe]);
        assert_eq!(
            recovered.failures(),
            "; Reed-Solomon stripe 2 of 5 (data strands 252 to 503, from 0) could not be corrected: \
             5 of its strands are missing (data 252, 300, 301, 302; 1 of parity) with 4 parity strands"
        );
    }

    #[test]
    fn a_failed_stripe_says_what_is_wrong_with_it() {
        let stripe = FailedStripe { stripe: 0, of: 1, strands: 0..40, missing: vec![], parity: 4, missing_parity: 0 };
        assert!(stripe.to_string().ends_with("corrected: more than 2 of the strands are wrong with 4 parity strands"), "{stripe}");
        let stripe = FailedStripe { missing: vec![7], ..stripe };
        assert!(stripe.to_string().ends_with("1 of its strands are missing (data 7) and more than 1 of the others are wrong with 4 parity strands"), "{stripe}");
        let stripe = FailedStripe { missing: (0..12).collect(), ..stripe };
        assert!(stripe.to_string().contains("(data 0, 1, 2, 3, 4, 5, 6, 7 and 4 more) with 4"), "{stripe}");
        // All the parity lost, and one strand it was needed for.
        let strand = random_strand(&mut StableRng::seed_from_u64(1), 8);
        let data = [Some(&strand), None, Some(&strand)];
        let recovered = rs_decode_slots(&data, &[None, None], RsConfig::new(2).into());
        assert_eq!((strands_of(&recovered.strands), recovered.failed.len()), (data.to_vec(), 1));
        assert_eq!((&recovered.failed[0].missing[..], recovered.failed[0].missing_parity), (&[1][..], 2));
    }

    /// Without the lengths, a last strand shorter than the rest stays as it
    /// voted; it used to be stretched to their length. Any other group is
    /// still taken for a wrong vote.
    #[test]
    fn a_short_last_group_is_not_stretched() {
        let mut rng = StableRng::seed_from_u64(7);
        let long: Vec<DnaStrand> = (0..4).map(|_| random_strand(&mut rng, 60)).collect();
        for short_len in [10, 40, 58] {
            let last = random_strand(&mut rng, short_len);
            let mut groups: Vec<Vec<DnaStrand>> = long.iter().map(|s| vec![s.clone(); 5]).collect();
            groups.push(vec![last.clone(); 5]);
            let lengths = [60, 60, 60, 60, short_len];
            for voted in [vote_groups(&groups), vote_groups_of_lengths(&groups, &lengths)] {
                assert_eq!(voted[4].as_ref().unwrap().sequence, last, "{short_len} bases");
            }
            groups.swap(1, 4);
            let voted = vote_groups(&groups);
            assert!(voted[1].as_ref().unwrap().sequence.len() > short_len);
        }
    }

    /// A group no read arrived for is an erasure at its own place. It used
    /// to be dropped, which moved every later strand and all the parity.
    #[test]
    fn the_full_pipeline_restores_a_strand_no_read_arrived_for() {
        let strands: Vec<DnaStrand> = ["ATCG", "GCTA", "TTAC", "CGGA"].iter().map(|s| DnaStrand::from_str(s).unwrap()).collect();
        let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 1)).collect();
        let parity = ReedSolomon::new(RsConfig::new(2)).encode_block(&rows).unwrap();
        let mut groups: Vec<Vec<DnaStrand>> = strands.iter().map(|s| vec![s.clone(); 3]).collect();
        groups[1].clear();
        for enable_consensus in [true, false] {
            let config = PipelineConfig { enable_consensus, rs_config: RsConfig::new(2), ..PipelineConfig::default() };
            let (recovered, stats) = RepairPipeline::new(config).run_full(&groups, Some(&parity));
            assert_eq!(recovered, strands, "consensus: {enable_consensus}");
            assert_eq!(stats.rs_recovered_count, 1);
        }
    }

    #[test]
    fn packed_symbols_make_parity_strands_the_data_strands_length() {
        let strands: Vec<DnaStrand> = ["ACGTACGTTGCA", "TTGCAACGTGCA", "GGATCCATGCAT", "CATGGATCCAGT"]
            .iter()
            .map(|s| DnaStrand::from_str(s).unwrap())
            .collect();
        for s in &strands {
            assert_eq!(unpack_bases(&pack_bases(s.bases(), 4), 4, s.len()), s.bases());
        }
        let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
        let parity: Vec<DnaStrand> =
            ReedSolomon::new(RsConfig::new(4)).encode_block(&rows).unwrap().iter().map(|p| DnaStrand::from_packed_bytes(p)).collect();
        assert_eq!(parity[0].len(), strands[0].len());

        // One strand missing and one read wrong: 2 * 1 + 1 <= 4.
        let mut data = as_slots(&strands);
        data[1] = None;
        data[3] = Some(Cow::Owned(DnaStrand::from_str("CATGGATCCAGA").unwrap()));
        let parity = as_slots(&parity);
        let config = RsConfig::new(4).with_bases_per_symbol(4);
        assert_eq!(rs_decode_slots(&strands_of(&data), &strands_of(&parity), config.into()).strands, as_slots(&strands));
    }

    #[test]
    fn test_consensus_then_rs_decode_corrects_substitution_with_no_rs_needed() {
        // Two logical strands, each read 3 times; one read of the first
        // strand has a single substitution error. No parity involved --
        // consensus alone should out-vote the corrupted copy.
        let data_groups = vec![
            vec![
                DnaStrand::from_str("ATCG").unwrap(),
                DnaStrand::from_str("ATCG").unwrap(),
                DnaStrand::from_str("ATCC").unwrap(), // last base flipped
            ],
            vec![
                DnaStrand::from_str("GCTA").unwrap(),
                DnaStrand::from_str("GCTA").unwrap(),
            ],
        ];
        let recovered = consensus_then_rs_decode(&data_groups, &[], RsConfig::new(0));
        assert_eq!(recovered[0].to_string(), "ATCG", "majority vote should out-vote the single corrupted read");
        assert_eq!(recovered[1].to_string(), "GCTA");
    }

    #[test]
    fn test_consensus_then_rs_decode_recovers_full_erasure_via_rs() {
        // Strand 1 has zero surviving reads (fully dropped) -- consensus
        // has nothing to vote on, so RS must reconstruct it from parity.
        let rs = ReedSolomon::new(RsConfig::new(2));
        let strands = [
            DnaStrand::from_str("AAAA").unwrap(),
            DnaStrand::from_str("CCCC").unwrap(),
            DnaStrand::from_str("GGGG").unwrap(),
        ];
        let strand_bytes: Vec<Vec<u8>> = strands.iter()
            .map(|s| s.bases().iter().map(|n| n.to_bits()).collect())
            .collect();
        let parity_bytes = rs.encode_block(&strand_bytes).unwrap();
        let parity_strands: Vec<DnaStrand> = parity_bytes.iter()
            .map(|p| DnaStrand::from_packed_bytes(p))
            .collect();

        let data_groups = vec![
            vec![strands[0].clone()],
            vec![], // dropped entirely
            vec![strands[2].clone()],
        ];
        let parity_groups: Vec<Vec<DnaStrand>> = parity_strands.iter().map(|p| vec![p.clone()]).collect();

        let recovered = consensus_then_rs_decode(&data_groups, &parity_groups, RsConfig::new(2));
        assert_eq!(recovered.len(), 3);
        assert_eq!(recovered[1].to_string(), "CCCC", "RS should reconstruct the fully-dropped strand");
    }
}
