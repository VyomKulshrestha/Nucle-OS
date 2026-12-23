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
use crate::realdata::{edit_distance, ReadCluster};
use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::stable_rng::StableRng;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Reads-per-strand caps every dataset is scored at, besides all reads.
pub const CAPS: [usize; 6] = [1, 2, 3, 5, 10, 20];

/// Seed for choosing which reads a cap keeps.
pub const SAMPLE_SEED: u64 = 2021;

/// Window length for [`shared_kmer_share`].
pub const SHARED_K: usize = 16;

/// A decoder of this workspace, as the README scores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decoder {
    /// Partial-order vote.
    Vote,
    /// Partial-order vote, then median polish to the strand length:
    /// [`build_consensus_with_length`](crate::consensus::build_consensus_with_length).
    VoteAndPolish,
}

impl Decoder {
    pub const ALL: [Decoder; 2] = [Decoder::Vote, Decoder::VoteAndPolish];

    pub fn label(self) -> &'static str {
        match self {
            Decoder::Vote => "vote",
            Decoder::VoteAndPolish => "vote + length-aware polish",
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
    pub decoder: Decoder,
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
    /// Decoding time added up over all strands and threads.
    pub decode_seconds: f64,
    /// Time from start to finish, for all decoders together, scoring
    /// included.
    pub wall_seconds: f64,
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

/// Decode every strand with every decoder and compare the results with its
/// reference. The counts do not depend on `threads`; the times do.
pub fn score(clusters: &[ReadCluster], cap: Option<usize>, seed: u64, threads: usize) -> Vec<Score> {
    #[derive(Default, Clone, Copy)]
    struct Tally {
        with_reads: usize,
        reads: usize,
        bases: usize,
        exact: [usize; 2],
        edits: [usize; 2],
        time: [Duration; 2],
    }

    let start = Instant::now();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut t = Tally::default();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(cluster) = clusters.get(i) else { break t };
            if cluster.reads.is_empty() {
                continue;
            }
            let reference = cluster.reference.bases();
            let sampled: Vec<DnaStrand>;
            let reads = match cap {
                Some(cap) if cap < cluster.reads.len() => {
                    sampled = sample(cluster.reads.len(), cap, seed, i).into_iter().map(|r| cluster.reads[r].clone()).collect();
                    &sampled
                }
                _ => &cluster.reads,
            };
            t.with_reads += 1;
            t.reads += reads.len();
            t.bases += reference.len();
            for (d, (decoded, time)) in decode(reads, reference.len()).into_iter().enumerate() {
                let edits = decoded.map_or(reference.len(), |s| edit_distance(s.bases(), reference));
                t.exact[d] += usize::from(edits == 0);
                t.edits[d] += edits;
                t.time[d] += time;
            }
        }
    };
    let tallies: Vec<Tally> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.max(1)).map(|_| scope.spawn(work)).collect();
        workers.into_iter().map(|w| w.join().expect("a decoding thread panicked")).collect()
    });
    let wall_seconds = start.elapsed().as_secs_f64();

    let sum = |count: fn(&Tally) -> usize| tallies.iter().map(count).sum::<usize>();
    Decoder::ALL
        .into_iter()
        .enumerate()
        .map(|(d, decoder)| Score {
            decoder,
            cap,
            strands: clusters.len(),
            strands_with_reads: sum(|t| t.with_reads),
            reads: sum(|t| t.reads),
            exact: tallies.iter().map(|t| t.exact[d]).sum(),
            edits: tallies.iter().map(|t| t.edits[d]).sum(),
            bases: sum(|t| t.bases),
            decode_seconds: tallies.iter().map(|t| t.time[d]).sum::<Duration>().as_secs_f64(),
            wall_seconds,
        })
        .collect()
}

/// Mean edit distance from read to reference, per reference base: the raw
/// channel, counting one reference length per read.
pub fn raw_error(clusters: &[ReadCluster], threads: usize) -> f64 {
    let next = AtomicUsize::new(0);
    let work = || {
        let (mut edits, mut bases) = (0, 0);
        while let Some(c) = clusters.get(next.fetch_add(1, Ordering::Relaxed)) {
            edits += c.reads.iter().map(|r| edit_distance(r.bases(), c.reference.bases())).sum::<usize>();
            bases += c.reads.len() * c.reference.len();
        }
        (edits, bases)
    };
    let (edits, bases) = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.max(1)).map(|_| scope.spawn(work)).collect();
        workers.into_iter().map(|w| w.join().expect("a scoring thread panicked")).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
    });
    ratio(edits, bases)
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

    #[test]
    fn counts_recovery_over_read_strands_and_over_all_strands() {
        let score = &score(&tiny(), None, SAMPLE_SEED, 1)[0];
        assert_eq!(score.decoder, Decoder::Vote);
        assert_eq!((score.strands, score.strands_with_reads, score.missing(), score.reads), (3, 2, 1, 4));
        assert_eq!((score.exact, score.edits, score.bases), (1, 1, 20));
        assert_eq!(score.recovered_of_read(), 0.5);
        assert_eq!(score.recovered_of_all(), 1.0 / 3.0);
        assert_eq!(score.residual_error(), 0.05);
    }

    #[test]
    fn counts_do_not_depend_on_the_number_of_threads() {
        for cap in [None, Some(1), Some(2)] {
            for (one, many) in score(&tiny(), cap, 7, 1).iter().zip(score(&tiny(), cap, 7, 5)) {
                assert_eq!((one.reads, one.exact, one.edits, one.bases), (many.reads, many.exact, many.edits, many.bases));
            }
        }
        assert_eq!(raw_error(&tiny(), 1), 2.0 / 40.0);
        assert_eq!(raw_error(&tiny(), 1), raw_error(&tiny(), 4));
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
        let score = &score(&tiny(), Some(2), SAMPLE_SEED, 1)[0];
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
        let scores = score(&shipped_sample(), None, SAMPLE_SEED, 2);
        assert_eq!((scores[1].decoder, scores[1].exact, scores[1].strands), (Decoder::VoteAndPolish, 46, 50));
    }
}
