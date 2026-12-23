//! # Scoring Decoders on Public Reads
//!
//! The rules of the read benchmark (docs/benchmark.md), kept apart from the
//! data so they can be tested without it. Given reads already assigned to
//! their reference strands, [`score`] runs every [`Decoder`] on every strand,
//! with all of its reads or with at most a fixed number of them, and counts
//! what came back.
//!
//! Three choices decide what the numbers mean:
//!
//! - A strand counts as recovered only if the reconstruction equals the
//!   reference base for base.
//! - Recovery is given over the strands that have at least one read, as the
//!   trace-reconstruction papers do, and over every strand designed, as
//!   someone who wants the file back must count.
//! - A cap keeps a seeded random subset of each strand's reads, in file
//!   order. Subsets nest: the reads kept at a cap of 5 are among those kept
//!   at 10. A strand with fewer reads than the cap keeps them all.

use crate::consensus::build_consensus;
use crate::polish::polish;
use crate::realdata::{edit_distance, ReadCluster, RealDataError};
use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::stable_rng::StableRng;
use serde::{Deserialize, Serialize};
use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Reads-per-strand caps every dataset is scored at, besides all reads.
pub const CAPS: [usize; 6] = [1, 2, 3, 5, 10, 20];

/// Seed for choosing which reads a cap keeps.
pub const SAMPLE_SEED: u64 = 2021;

/// Window length for [`shared_kmer_share`].
pub const SHARED_K: usize = 16;

/// A decoder of this workspace, as the README scores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoder {
    /// Partial-order vote.
    Vote,
    /// Partial-order vote, then median polish to the strand length:
    /// [`build_consensus_with_length`](crate::consensus::build_consensus_with_length).
    VoteAndPolish,
}

impl Decoder {
    pub const ALL: [Decoder; 2] = [Decoder::Vote, Decoder::VoteAndPolish];

    /// Its name in [`Score::decoder`].
    pub fn name(self) -> &'static str {
        match self {
            Decoder::Vote => "vote",
            Decoder::VoteAndPolish => "vote_and_polish",
        }
    }
}

/// Rebuild one strand of `length` bases with every [`Decoder`], in the order
/// of [`Decoder::ALL`], and say how long each took from the reads. They
/// share the vote, which is most of the work.
fn decode(reads: &[DnaStrand], length: usize) -> [(Option<DnaStrand>, Duration); 2] {
    let start = Instant::now();
    let voted = build_consensus(reads).map(|r| r.sequence);
    let vote_time = start.elapsed();
    let polished = voted.as_ref().map(|v| polish(v, reads, Some(length)));
    [(voted, vote_time), (polished, start.elapsed())]
}

/// What one decoder recovered at one cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    /// [`Decoder::name`], or the name given to [`score_answers`].
    pub decoder: String,
    /// The commit the decoder was built from; for whoever keeps the score to
    /// fill in.
    #[serde(default)]
    pub version: String,
    /// Most reads used per strand; `None` for all of them.
    pub cap: Option<usize>,
    /// Strands designed.
    pub strands: usize,
    /// Strands with at least one read.
    pub strands_with_reads: usize,
    /// Reads used.
    pub reads: usize,
    /// Strands rebuilt without an error.
    pub exact: usize,
    /// Summed edit distance from reconstruction to reference, over the
    /// strands with at least one read.
    pub edits: usize,
    /// Summed length of those references.
    pub bases: usize,
    /// Decoding time by the clock, added up over strands and threads. Only
    /// worth quoting from a machine with nothing else to do.
    pub decode_seconds: f64,
}

/// Everything [`score`] counts.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// Edit distance from read to reference, summed over all reads.
    pub raw_edits: usize,
    /// One reference length per read.
    pub raw_bases: usize,
    /// For each cap in the order asked for, one score per [`Decoder`].
    pub scores: Vec<Score>,
    /// For each score, what became of every strand, in order.
    pub fates: Vec<Vec<Fate>>,
}

/// What a decoder made of one strand. Two decoders scored on the same reads
/// can be compared strand by strand with these, which tells a real
/// difference from chance far better than their two totals do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// There was nothing to decode.
    NoReads,
    Wrong,
    Exact,
}

impl Fate {
    /// One character for each fate: `-`, `0` and `1`.
    pub fn symbol(self) -> char {
        match self {
            Fate::NoReads => '-',
            Fate::Wrong => '0',
            Fate::Exact => '1',
        }
    }

    fn of(edits: usize) -> Self {
        if edits == 0 { Fate::Exact } else { Fate::Wrong }
    }
}

impl Outcome {
    /// The raw channel: errors per reference base before decoding.
    pub fn raw_error(&self) -> f64 {
        ratio(self.raw_edits, self.raw_bases)
    }
}

fn ratio(a: usize, b: usize) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}

impl Score {
    /// Exact recovery over the strands that have a read.
    pub fn recovered_of_read(&self) -> f64 {
        ratio(self.exact, self.strands_with_reads)
    }

    /// Exact recovery over every strand designed.
    pub fn recovered_of_all(&self) -> f64 {
        ratio(self.exact, self.strands)
    }

    /// Errors left per reference base, over the strands that have a read.
    pub fn residual_error(&self) -> f64 {
        ratio(self.edits, self.bases)
    }

    /// Strands with no read at all, which no decoder can return.
    pub fn missing(&self) -> usize {
        self.strands - self.strands_with_reads
    }
}

/// Which of a strand's `count` reads a cap keeps, in ascending order.
///
/// The choice depends only on the seed, the strand's position in the
/// dataset and its read count, so it is the same for every decoder and
/// does not move when other strands change.
pub fn sample(count: usize, cap: usize, seed: u64, strand: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..count).collect();
    if count <= cap {
        return order;
    }
    // Odd multiplier: distinct strands get distinct streams.
    let mut rng = StableRng::seed_from_u64(seed ^ (strand as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    for i in 0..cap {
        let j = rng.gen_range(i..count);
        order.swap(i, j);
    }
    order.truncate(cap);
    order.sort_unstable();
    order
}

/// Decode every strand with every decoder, at each of `caps` (`None` for
/// all reads), and compare the results with its reference.
///
/// Strands are taken from the iterator as threads come free, so a dataset
/// does not have to fit in memory. The counts do not depend on `threads`.
/// The first error the iterator gives ends the run.
pub fn score<E: Send>(
    clusters: impl Iterator<Item = Result<ReadCluster, E>> + Send,
    caps: &[Option<usize>],
    seed: u64,
    threads: usize,
) -> Result<Outcome, E> {
    #[derive(Default, Clone, Copy)]
    struct Tally {
        exact: usize,
        edits: usize,
        time: Duration,
    }
    #[derive(Clone)]
    struct Total {
        strands: usize,
        with_reads: usize,
        bases: usize,
        raw_edits: usize,
        raw_bases: usize,
        // Per cap: the reads used, and what each decoder made of them.
        caps: Vec<(usize, [Tally; 2])>,
        // The strands with reads: number, then per cap and decoder its fate.
        fates: Vec<(usize, Vec<Fate>)>,
    }
    let empty = Total { strands: 0, with_reads: 0, bases: 0, raw_edits: 0, raw_bases: 0, caps: vec![(0, [Tally::default(); 2]); caps.len()], fates: Vec::new() };

    let measure = |reads: &[DnaStrand], reference: &[Nucleotide]| {
        decode(reads, reference.len()).map(|(decoded, time)| {
            let edits = decoded.map_or(reference.len(), |s| edit_distance(s.bases(), reference));
            Tally { exact: usize::from(edits == 0), edits, time }
        })
    };
    let source = Mutex::new(clusters.enumerate().fuse());
    let failed = AtomicBool::new(false);
    let work = || -> Result<Total, E> {
        let mut total = empty.clone();
        while !failed.load(Ordering::Relaxed) {
            let Some((i, cluster)) = source.lock().expect("a reading thread panicked").next() else { break };
            let cluster = cluster.inspect_err(|_| failed.store(true, Ordering::Relaxed))?;
            total.strands += 1;
            if cluster.reads.is_empty() {
                continue;
            }
            let reference = cluster.reference.bases();
            total.with_reads += 1;
            total.bases += reference.len();
            total.raw_edits += cluster.reads.iter().map(|r| edit_distance(r.bases(), reference)).sum::<usize>();
            total.raw_bases += cluster.reads.len() * reference.len();
            // Caps the strand does not reach all give the same result.
            let mut all: Option<[Tally; 2]> = None;
            let mut fates = Vec::with_capacity(2 * caps.len());
            for (cap, (reads, tallies)) in caps.iter().zip(&mut total.caps) {
                let found = match *cap {
                    Some(cap) if cap < cluster.reads.len() => {
                        *reads += cap;
                        measure(&kept_reads(&cluster, Some(cap), seed, i).cloned().collect::<Vec<_>>(), reference)
                    }
                    _ => {
                        *reads += cluster.reads.len();
                        *all.get_or_insert_with(|| measure(&cluster.reads, reference))
                    }
                };
                for (sum, one) in tallies.iter_mut().zip(found) {
                    sum.exact += one.exact;
                    sum.edits += one.edits;
                    sum.time += one.time;
                    fates.push(Fate::of(one.edits));
                }
            }
            total.fates.push((i, fates));
        }
        Ok(total)
    };
    let totals: Vec<Total> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.max(1)).map(|_| scope.spawn(work)).collect();
        workers.into_iter().map(|w| w.join().expect("a decoding thread panicked")).collect::<Result<_, E>>()
    })?;

    let sum = |count: &dyn Fn(&Total) -> usize| totals.iter().map(count).sum::<usize>();
    let mut scores = Vec::new();
    for (c, &cap) in caps.iter().enumerate() {
        for (d, decoder) in Decoder::ALL.into_iter().enumerate() {
            scores.push(Score {
                decoder: decoder.name().to_string(),
                version: String::new(),
                cap,
                strands: sum(&|t| t.strands),
                strands_with_reads: sum(&|t| t.with_reads),
                reads: sum(&|t| t.caps[c].0),
                exact: sum(&|t| t.caps[c].1[d].exact),
                edits: sum(&|t| t.caps[c].1[d].edits),
                bases: sum(&|t| t.bases),
                decode_seconds: totals.iter().map(|t| t.caps[c].1[d].time).sum::<Duration>().as_secs_f64(),
            });
        }
    }
    let mut fates = vec![vec![Fate::NoReads; sum(&|t| t.strands)]; scores.len()];
    for (strand, of_strand) in totals.iter().flat_map(|t| &t.fates) {
        for (row, &fate) in fates.iter_mut().zip(of_strand) {
            row[*strand] = fate;
        }
    }
    Ok(Outcome { raw_edits: sum(&|t| t.raw_edits), raw_bases: sum(&|t| t.raw_bases), scores, fates })
}

/// The reads of strand number `strand` that a cap keeps, as [`score`] gives
/// them to its decoders.
pub fn kept_reads(cluster: &ReadCluster, cap: Option<usize>, seed: u64, strand: usize) -> impl Iterator<Item = &DnaStrand> {
    sample(cluster.reads.len(), cap.unwrap_or(usize::MAX), seed, strand).into_iter().map(|r| &cluster.reads[r])
}

/// Score strands that some other program rebuilt from the [`kept_reads`]:
/// one answer per strand, in order, `None` where it gave none. A strand
/// with reads but no answer counts as wrong in every base. The answer for a
/// strand without a read is not looked at.
pub fn score_answers<E>(
    clusters: impl Iterator<Item = Result<ReadCluster, E>>,
    mut answers: impl Iterator<Item = Option<DnaStrand>>,
    decoder: &str,
    cap: Option<usize>,
    decode_seconds: f64,
) -> Result<(Score, Vec<Fate>), E> {
    let mut fates = Vec::new();
    let mut score = Score {
        decoder: decoder.to_string(),
        version: String::new(),
        cap,
        strands: 0,
        strands_with_reads: 0,
        reads: 0,
        exact: 0,
        edits: 0,
        bases: 0,
        decode_seconds,
    };
    for cluster in clusters {
        let cluster = cluster?;
        let answer = answers.next().flatten();
        score.strands += 1;
        if cluster.reads.is_empty() {
            fates.push(Fate::NoReads);
            continue;
        }
        let reference = cluster.reference.bases();
        let edits = answer.map_or(reference.len(), |a| edit_distance(a.bases(), reference));
        score.strands_with_reads += 1;
        score.reads += cluster.reads.len().min(cap.unwrap_or(usize::MAX));
        score.exact += usize::from(edits == 0);
        score.edits += edits;
        score.bases += reference.len();
        fates.push(Fate::of(edits));
    }
    Ok((score, fates))
}

/// Reads a `Centers.txt` / `Clusters.txt` pair one strand at a time, for
/// datasets too large to hold: the strands
/// [`parse_cnr`](crate::realdata::parse_cnr) gives, in the same order.
pub struct ClusterReader<C, R> {
    centers: C,
    clusters: R,
    strands: usize,
    center_line: usize,
    cluster_line: usize,
    // Whether the separator of the next block has been read already.
    in_block: bool,
    done: bool,
}

/// Why a dataset could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Data(#[from] RealDataError),
    #[error("Centers.txt and Clusters.txt stop matching after {strands} strands")]
    Mismatch { strands: usize },
}

/// The next line that holds anything, trimmed, or `None` at the end.
fn next_line(from: &mut impl BufRead, number: &mut usize) -> Result<Option<String>, ReadError> {
    let mut line = String::new();
    loop {
        line.clear();
        if from.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        *number += 1;
        if !line.trim().is_empty() {
            return Ok(Some(line.trim().to_string()));
        }
    }
}

fn strand(line: &str, number: usize) -> Result<DnaStrand, ReadError> {
    Ok(DnaStrand::from_str(line).map_err(|source| RealDataError::BadBase { line: number, source })?)
}

impl<C: BufRead, R: BufRead> ClusterReader<C, R> {
    pub fn new(centers: C, clusters: R) -> Self {
        Self { centers, clusters, strands: 0, center_line: 0, cluster_line: 0, in_block: false, done: false }
    }

    fn read(&mut self) -> Result<Option<ReadCluster>, ReadError> {
        let center = next_line(&mut self.centers, &mut self.center_line)?;
        if !self.in_block {
            match next_line(&mut self.clusters, &mut self.cluster_line)? {
                Some(line) if line.starts_with('=') => self.in_block = true,
                Some(_) => return Err(RealDataError::ReadBeforeSeparator { line: self.cluster_line }.into()),
                None => {}
            }
        }
        let reference = match (center, self.in_block) {
            (Some(line), true) => strand(&line, self.center_line)?,
            (None, false) => return Ok(None),
            _ => return Err(ReadError::Mismatch { strands: self.strands }),
        };
        let mut reads = Vec::new();
        self.in_block = loop {
            match next_line(&mut self.clusters, &mut self.cluster_line)? {
                Some(line) if line.starts_with('=') => break true,
                Some(line) => reads.push(strand(&line, self.cluster_line)?),
                None => break false,
            }
        };
        self.strands += 1;
        Ok(Some(ReadCluster { reference, reads }))
    }
}

impl<C: BufRead, R: BufRead> Iterator for ClusterReader<C, R> {
    type Item = Result<ReadCluster, ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let item = self.read().transpose();
        self.done = !matches!(item, Some(Ok(_)));
        item
    }
}

/// Share of the references' `k`-mers (`k` up to 16) that also occur in
/// another reference.
///
/// Near zero for strands designed independently. When it is high, a decoder
/// that carries statistics from one cluster to the next, or a model trained
/// on some strands and tested on others, has seen parts of the answer.
pub fn shared_kmer_share<'a>(references: impl Iterator<Item = &'a DnaStrand>, k: usize) -> f64 {
    assert!((1..=16).contains(&k), "k-mers are packed into 32 bits");
    let mask = if k == 16 { u32::MAX } else { (1 << (2 * k)) - 1 };
    let mut kmers: Vec<(u32, u32)> = Vec::new();
    for (i, reference) in references.enumerate() {
        let mut packed = 0u32;
        for (j, &base) in reference.bases().iter().enumerate() {
            let code = match base {
                Nucleotide::A => 0,
                Nucleotide::C => 1,
                Nucleotide::G => 2,
                Nucleotide::T => 3,
            };
            packed = ((packed << 2) | code) & mask;
            if j + 1 >= k {
                kmers.push((packed, i as u32));
            }
        }
    }
    kmers.sort_unstable();
    let shared: usize = kmers
        .chunk_by(|a, b| a.0 == b.0)
        .filter(|group| group[0].1 != group[group.len() - 1].1)
        .map(<[_]>::len)
        .sum();
    ratio(shared, kmers.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realdata::parse_cnr;

    fn s(x: &str) -> DnaStrand {
        DnaStrand::from_str(x).unwrap()
    }

    // Three strands: read three times with one error, never read, and read
    // once with one error.
    fn tiny() -> Vec<ReadCluster> {
        parse_cnr(
            "ACGTTGCAAC\nTTGGCCAATT\nGGATCCTTAA\n",
            "=====\nACGTTGCAAC\nACGATGCAAC\nACGTTGCAAC\n=====\n=====\nGGATCCTTA\n",
        )
        .unwrap()
    }

    fn run(clusters: Vec<ReadCluster>, caps: &[Option<usize>], seed: u64, threads: usize) -> Outcome {
        score(clusters.into_iter().map(Ok::<_, ()>), caps, seed, threads).unwrap()
    }

    #[test]
    fn counts_recovery_over_read_strands_and_over_all_strands() {
        let outcome = run(tiny(), &[None], SAMPLE_SEED, 1);
        let score = &outcome.scores[0];
        assert_eq!((score.decoder.as_str(), score.cap), ("vote", None));
        assert_eq!((score.strands, score.strands_with_reads, score.missing(), score.reads), (3, 2, 1, 4));
        assert_eq!((score.exact, score.edits, score.bases), (1, 1, 20));
        assert_eq!(score.recovered_of_read(), 0.5);
        assert_eq!(score.recovered_of_all(), 1.0 / 3.0);
        assert_eq!(score.residual_error(), 0.05);
        assert_eq!(outcome.raw_error(), 2.0 / 40.0);
        assert_eq!(outcome.fates[0], [Fate::Exact, Fate::NoReads, Fate::Wrong]);
        assert_eq!(outcome.fates[0].iter().map(|f| f.symbol()).collect::<String>(), "1-0");
    }

    #[test]
    fn counts_do_not_depend_on_threads_or_on_the_other_caps() {
        let caps = [None, Some(1), Some(2), Some(3)];
        let without_time = |mut o: Outcome| {
            o.scores.iter_mut().for_each(|s| s.decode_seconds = 0.0);
            o
        };
        let together = without_time(run(tiny(), &caps, 7, 1));
        assert_eq!(together, without_time(run(tiny(), &caps, 7, 5)));
        for (c, cap) in caps.into_iter().enumerate() {
            let alone = without_time(run(tiny(), &[cap], 7, 2));
            assert_eq!(together.scores[2 * c..2 * c + 2], alone.scores);
            assert_eq!(together.fates[2 * c..2 * c + 2], alone.fates);
        }
        // Three reads are all the reads.
        assert_eq!(together.scores[0].edits, together.scores[6].edits);
    }

    #[test]
    fn another_programs_answers_are_scored_as_our_own_are() {
        for cap in [None, Some(1), Some(2)] {
            let answers: Vec<_> = tiny()
                .iter()
                .enumerate()
                .map(|(i, c)| build_consensus(&kept_reads(c, cap, SAMPLE_SEED, i).cloned().collect::<Vec<_>>()).map(|r| r.sequence))
                .collect();
            let ours = run(tiny(), &[cap], SAMPLE_SEED, 1);
            let theirs = score_answers(tiny().into_iter().map(Ok::<_, ()>), answers.into_iter(), "vote", cap, ours.scores[0].decode_seconds).unwrap();
            assert_eq!((&ours.scores[0], &ours.fates[0]), (&theirs.0, &theirs.1));
        }
        // No answers at all: every base of the strands with reads is wrong.
        let silent = score_answers(tiny().into_iter().map(Ok::<_, ()>), std::iter::empty(), "silent", None, 0.0).unwrap().0;
        assert_eq!((silent.strands, silent.strands_with_reads, silent.exact, silent.edits, silent.bases), (3, 2, 0, 20, 20));
    }

    #[test]
    fn an_unreadable_strand_ends_the_run() {
        let clusters = tiny().into_iter().map(Ok).chain([Err("broken")]).chain(tiny().into_iter().map(Ok));
        assert_eq!(score(clusters, &[None], SAMPLE_SEED, 2), Err("broken"));
    }

    #[test]
    fn reading_strand_by_strand_gives_what_reading_whole_files_does() {
        let (centers, clusters) = (include_str!("../tests/fixtures/cnr/Centers.txt"), include_str!("../tests/fixtures/cnr/Clusters.txt"));
        let whole = parse_cnr(centers, clusters).unwrap();
        let streamed: Vec<ReadCluster> = ClusterReader::new(centers.as_bytes(), clusters.as_bytes()).collect::<Result<_, _>>().unwrap();
        assert_eq!(whole.len(), streamed.len());
        for (a, b) in whole.iter().zip(&streamed) {
            assert_eq!((&a.reference, &a.reads), (&b.reference, &b.reads));
        }
        let read = |centers: &str, clusters: &str| ClusterReader::new(centers.as_bytes(), clusters.as_bytes()).map(|c| c.map(|c| c.reads.len())).collect::<Result<Vec<_>, _>>();
        assert_eq!(read("ACGT\n\nCCCC\n", "==\nACG\n\n==\n").unwrap(), [1, 0]);
        assert_eq!(read("", "").unwrap(), []);
        assert!(matches!(read("ACGT\nCCCC\n", "==\nACG\n"), Err(ReadError::Mismatch { strands: 1 })));
        assert!(matches!(read("ACGT\n", "==\nACG\n==\n"), Err(ReadError::Mismatch { strands: 1 })));
        assert!(matches!(read("ACGT\n", "ACG\n"), Err(ReadError::Data(RealDataError::ReadBeforeSeparator { line: 1 }))));
        assert!(matches!(read("ACGT\n", "==\nACN\n"), Err(ReadError::Data(RealDataError::BadBase { line: 2, .. }))));
    }

    #[test]
    fn samples_nest_repeat_and_keep_file_order() {
        for strand in 0..50 {
            let five = sample(30, 5, SAMPLE_SEED, strand);
            let ten = sample(30, 10, SAMPLE_SEED, strand);
            assert_eq!(five.len(), 5);
            assert!(ten.windows(2).all(|w| w[0] < w[1]));
            assert!(five.iter().all(|r| ten.contains(r)), "{five:?} is not within {ten:?}");
            assert_eq!(ten, sample(30, 10, SAMPLE_SEED, strand));
        }
        assert_eq!(sample(3, 5, SAMPLE_SEED, 0), vec![0, 1, 2]);
        assert_ne!(sample(1000, 5, SAMPLE_SEED, 0), sample(1000, 5, SAMPLE_SEED, 1));
        assert_ne!(sample(1000, 5, SAMPLE_SEED, 0), sample(1000, 5, SAMPLE_SEED + 1, 0));
        // Pinned: a changed sampler would silently change every published row.
        assert_eq!(sample(30, 5, SAMPLE_SEED, 0), vec![2, 4, 8, 15, 28]);
    }

    #[test]
    fn samples_every_read_equally_often() {
        let mut hits = [0usize; 10];
        for strand in 0..4000 {
            for r in sample(10, 3, SAMPLE_SEED, strand) {
                hits[r] += 1;
            }
        }
        // Expected 1,200 each, standard deviation 29.
        assert!(hits.iter().all(|&h| (1050..1350).contains(&h)), "{hits:?}");
    }

    #[test]
    fn a_cap_uses_at_most_that_many_reads() {
        let score = &run(tiny(), &[Some(2)], SAMPLE_SEED, 1).scores[0];
        assert_eq!((score.reads, score.strands_with_reads), (3, 2));
    }

    #[test]
    fn shared_kmers_show_references_cut_from_one_sequence() {
        let one = "ACGTTGCAACTTGACCATGGATCCTTAAGCGT";
        let windows = [s(&one[..24]), s(&one[4..28]), s(&one[8..])];
        assert_eq!(shared_kmer_share(windows.iter(), 16), 1.0 - 8.0 / 27.0);
        let apart = [s("ACGTTGCAACTTGACCATGG"), s("GGATCCTTAAGCGTCCATAT")];
        assert_eq!(shared_kmer_share(apart.iter(), 16), 0.0);
        // A repeat within one strand is not shared with another.
        assert_eq!(shared_kmer_share([s("ACACACACACACACACACAC")].iter(), 16), 0.0);
        assert_eq!(shared_kmer_share([s("ACGT")].iter(), 16), 0.0);
    }

    fn shipped_sample() -> Vec<ReadCluster> {
        parse_cnr(include_str!("../tests/fixtures/cnr/Centers.txt"), include_str!("../tests/fixtures/cnr/Clusters.txt")).unwrap()
    }

    #[test]
    fn the_decoders_are_the_ones_the_crate_exports() {
        for c in shipped_sample().iter().filter(|c| !c.reads.is_empty()).take(10) {
            let [vote, polished] = decode(&c.reads, c.reference.len()).map(|(s, _)| s.unwrap());
            assert_eq!(vote, build_consensus(&c.reads).unwrap().sequence);
            assert_eq!(polished, crate::consensus::build_consensus_with_length(&c.reads, c.reference.len()).unwrap().sequence);
        }
    }

    #[test]
    fn the_shipped_nanopore_sample_scores_as_the_readme_says() {
        let scores = run(shipped_sample(), &[None], SAMPLE_SEED, 2).scores;
        assert_eq!((scores[1].decoder.as_str(), scores[1].exact, scores[1].strands), ("vote_and_polish", 46, 50));
    }
}
