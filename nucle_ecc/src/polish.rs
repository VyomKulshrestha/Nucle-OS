//! # Length-Aware Median Polishing
//!
//! Partial-order consensus ([`crate::consensus::build_consensus`]) is a
//! per-column majority vote, so it inherits any error a *majority* of reads
//! share. On real nanopore data that error is overwhelmingly a homopolymer
//! length call: scored against the Clustered Nanopore Reads dataset
//! (see [`crate::realdata`]), nearly every residual failure at high coverage
//! was a run like `CCCCCC` called as `CCCCC`, or a few junk bases glued onto
//! one end, both of which change the strand's length.
//!
//! A decoder always knows how long its strands are supposed to be, and the
//! voting stage throws that away. [`polish`] puts it back. It treats the
//! consensus as a candidate *median string* (the sequence minimizing the
//! summed edit distance to every read) and improves it one base edit at a
//! time:
//!
//! 1. While the candidate is the wrong length, apply the single insertion
//!    (if too short) or deletion (if too long) that keeps the summed edit
//!    distance lowest, even if that sum goes up: the length is a hard fact,
//!    the vote is only evidence.
//! 2. Then apply any single edit that strictly lowers the summed distance,
//!    until none does. When a target length is set, step 1's work must not
//!    be undone, so these are substitutions, and where no substitution
//!    helps, moves: the best deletion followed by the best insertion. A
//!    strand of the right length can have a base too many in one run and
//!    one too few in another, which no substitution mends.
//!
//! Candidate edits are scored from forward and backward alignment matrices
//! of each read, all four bases at one place together, rather than by
//! realigning the reads for each. Only the cells near the diagonal are
//! filled in: a read `d` edits from the candidate is at most `d + 1` edits
//! from it after any one edit, and an alignment that strays further from the
//! diagonal than that costs more.

use nucle_codec::base::{DnaStrand, Nucleotide};

const BASES: [Nucleotide; 4] = [Nucleotide::A, Nucleotide::T, Nucleotide::G, Nucleotide::C];

/// Upper bound on accepted edits, so a pathological read set can never
/// make polishing loop for long.
const MAX_EDITS: usize = 24;

/// One read's alignment against the current candidate `c`:
/// `fwd(i, j)` = edit distance of `c[..i]` vs `read[..j]`,
/// `bwd(i, j)` = edit distance of `c[i..]` vs `read[j..]`, or [`FAR`] where
/// no alignment worth looking at passes.
struct Alignment<'a> {
    read: &'a [Nucleotide],
    fwd: Vec<u32>,
    bwd: Vec<u32>,
    /// Between the whole candidate and the whole read.
    distance: u32,
}

/// More than any distance, and small enough to add two of.
const FAR: u32 = u32::MAX / 4;

/// The `j` of row `i` that are at most `reach` from the diagonal.
fn band(i: usize, reach: usize, read_len: usize) -> std::ops::RangeInclusive<usize> {
    i.saturating_sub(reach)..=(i + reach).min(read_len)
}

impl<'a> Alignment<'a> {
    fn new(c: &[Nucleotide], read: &'a [Nucleotide]) -> Self {
        let (n, m) = (c.len(), read.len());
        // Every alignment that costs `reach` or less stays in the band, so a
        // distance up to that is the real one.
        let mut reach = n.abs_diff(m).max(8);
        let fwd = loop {
            let fwd = Self::forward(c, read, reach);
            if fwd[n * (m + 1) + m] as usize <= reach {
                break fwd;
            }
            reach *= 2;
        };
        let distance = fwd[n * (m + 1) + m];
        let mut bwd = vec![FAR; (n + 1) * (m + 1)];
        for i in (0..=n).rev() {
            let (row, below) = (i * (m + 1), (i + 1) * (m + 1));
            for j in band(i, distance as usize + 1, m).rev() {
                bwd[row + j] = match (i == n, j == m) {
                    (true, _) => (m - j) as u32,
                    (_, true) => (n - i) as u32,
                    _ => (bwd[below + j + 1] + u32::from(c[i] != read[j])).min(bwd[below + j] + 1).min(bwd[row + j + 1] + 1),
                };
            }
        }
        Self { read, fwd, bwd, distance }
    }

    fn forward(c: &[Nucleotide], read: &[Nucleotide], reach: usize) -> Vec<u32> {
        let (n, m) = (c.len(), read.len());
        let mut fwd = vec![FAR; (n + 1) * (m + 1)];
        for i in 0..=n {
            let row = i * (m + 1);
            for j in band(i, reach, m) {
                fwd[row + j] = match (i, j) {
                    (0, _) => j as u32,
                    (_, 0) => i as u32,
                    _ => {
                        let above = row - (m + 1);
                        (fwd[above + j - 1] + u32::from(c[i - 1] != read[j - 1])).min(fwd[above + j] + 1).min(fwd[row + j - 1] + 1)
                    }
                };
            }
        }
        fwd
    }

    fn fwd(&self, i: usize, j: usize) -> u32 {
        self.fwd[i * (self.read.len() + 1) + j]
    }

    fn bwd(&self, i: usize, j: usize) -> u32 {
        self.bwd[i * (self.read.len() + 1) + j]
    }

    /// Distance after deleting candidate base `i`.
    fn with_deletion(&self, i: usize) -> u32 {
        band(i, self.distance as usize + 1, self.read.len()).map(|j| self.fwd(i, j) + self.bwd(i + 1, j)).min().unwrap_or(FAR)
    }

    /// Distances after putting each base, by its bits, between `c[..i]` and
    /// `c[rest..]`: before base `i` if `rest` is `i`, and in its place if it
    /// is `i + 1`.
    fn with_base(&self, i: usize, rest: usize) -> [u32; 4] {
        let m = self.read.len();
        // The new base against nothing, and against each base of the read.
        let (mut unmatched, mut matched) = (FAR, [FAR; 4]);
        for j in band(i, self.distance as usize + 1, m) {
            unmatched = unmatched.min(self.fwd(i, j) + self.bwd(rest, j));
            if j < m {
                let with = &mut matched[usize::from(self.read[j].to_bits())];
                *with = (*with).min(self.fwd(i, j) + self.bwd(rest, j + 1));
            }
        }
        let any = matched.iter().copied().fold(unmatched, u32::min) + 1;
        matched.map(|with| with.min(any))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Edit {
    Delete(usize),
    Insert(usize, Nucleotide),
    Substitute(usize, Nucleotide),
}

fn apply(c: &mut Vec<Nucleotide>, edit: Edit) {
    match edit {
        Edit::Delete(i) => {
            c.remove(i);
        }
        Edit::Insert(i, b) => c.insert(i, b),
        Edit::Substitute(i, b) => c[i] = b,
    }
}

/// Every distinct candidate edit of the requested kinds. Inserting `b`
/// next to an identical base yields the same string wherever in the run
/// it lands, so only the run's leading slot is kept; likewise deleting any
/// base of a run is one string, so only its first base is kept.
fn candidates(c: &[Nucleotide], deletions: bool, insertions: bool, substitutions: bool) -> Vec<Edit> {
    let mut out = Vec::new();
    if deletions {
        for i in 0..c.len() {
            if i == 0 || c[i] != c[i - 1] {
                out.push(Edit::Delete(i));
            }
        }
    }
    if insertions {
        for i in 0..=c.len() {
            for &b in &BASES {
                if i > 0 && c[i - 1] == b {
                    continue;
                }
                out.push(Edit::Insert(i, b));
            }
        }
    }
    if substitutions {
        for (i, &cur) in c.iter().enumerate() {
            for &b in BASES.iter().filter(|&&b| b != cur) {
                out.push(Edit::Substitute(i, b));
            }
        }
    }
    out
}

/// The summed distance to the reads after each of `edits`, which come
/// ordered by place.
fn totals_after(aligns: &[Alignment<'_>], edits: &[Edit]) -> Vec<u64> {
    let sum = |distances: &dyn Fn(&Alignment<'_>) -> [u32; 4]| {
        aligns.iter().map(distances).fold([0u64; 4], |total, d| std::array::from_fn(|b| total[b] + u64::from(d[b])))
    };
    // The four bases at one place are scored together.
    let mut last: Option<((usize, usize), [u64; 4])> = None;
    let mut with_base = |i: usize, rest: usize, b: Nucleotide| {
        let totals = match last {
            Some((place, totals)) if place == (i, rest) => totals,
            _ => sum(&|a| a.with_base(i, rest)),
        };
        last = Some(((i, rest), totals));
        totals[usize::from(b.to_bits())]
    };
    edits
        .iter()
        .map(|&edit| match edit {
            Edit::Delete(i) => aligns.iter().map(|a| u64::from(a.with_deletion(i))).sum(),
            Edit::Insert(i, b) => with_base(i, i, b),
            Edit::Substitute(i, b) => with_base(i, i + 1, b),
        })
        .collect()
}

/// The edit to `c` that leaves the smallest summed distance, and that
/// distance. Reads lose bases from long runs of one base most often and
/// seldom gain any there, so of equally good insertions the one into the
/// longest run is taken, and of deletions the one from the shortest.
fn best_of(edits: Vec<Edit>, c: &[Nucleotide], aligns: &[Alignment<'_>]) -> Option<(u64, Edit)> {
    let run_from = |i: usize, b: Nucleotide| c[i..].iter().take_while(|&&x| x == b).count() as i64;
    totals_after(aligns, &edits)
        .into_iter()
        .zip(edits)
        .min_by_key(|&(score, e)| {
            let run = match e {
                // `candidates` puts both at the start of their run.
                Edit::Insert(i, b) => -run_from(i, b),
                Edit::Delete(i) => run_from(i, c[i]),
                Edit::Substitute(..) => 0,
            };
            (score, run)
        })
}

/// Polish `consensus` against `reads` toward an approximate median string,
/// forcing it to `target_len` bases when one is given. See the module docs.
///
/// Returns the input unchanged when there are fewer than two reads (no
/// evidence to polish with).
pub fn polish(consensus: &DnaStrand, reads: &[DnaStrand], target_len: Option<usize>) -> DnaStrand {
    let mut c: Vec<Nucleotide> = consensus.bases().to_vec();
    if reads.len() < 2 || c.is_empty() {
        return consensus.clone();
    }

    let align = |c: &[Nucleotide]| -> Vec<Alignment<'_>> { reads.iter().map(|r| Alignment::new(c, r.bases())).collect() };
    for _ in 0..MAX_EDITS {
        let aligns = align(&c);
        let current: u64 = aligns.iter().map(|a| u64::from(a.distance)).sum();

        let (must_change, pool) = match target_len {
            Some(t) if c.len() > t && c.len() > 1 => (true, candidates(&c, true, false, false)),
            Some(t) if c.len() < t => (true, candidates(&c, false, true, false)),
            Some(_) => (false, candidates(&c, false, false, true)),
            None => (false, candidates(&c, true, true, true)),
        };

        match best_of(pool, &c, &aligns) {
            Some((score, edit)) if must_change || score < current => apply(&mut c, edit),
            _ if target_len.is_some() => {
                let mut moved = c.clone();
                let Some((_, out)) = best_of(candidates(&moved, true, false, false), &moved, &aligns) else { break };
                apply(&mut moved, out);
                match best_of(candidates(&moved, false, true, false), &moved, &align(&moved)) {
                    Some((score, back)) if score < current => apply(&mut moved, back),
                    _ => break,
                }
                c = moved;
            }
            _ => break,
        }
    }

    DnaStrand::new(c)
}

/// Per-position agreement of `reads` with `sequence`: for each base of
/// `sequence`, the fraction of reads that align a matching base to it in an
/// optimal global alignment.
pub fn column_agreement(sequence: &DnaStrand, reads: &[DnaStrand]) -> Vec<f64> {
    let c = sequence.bases();
    let mut hits = vec![0usize; c.len()];
    for read in reads {
        let a = Alignment::new(c, read.bases());
        let (mut i, mut j) = (c.len(), read.len());
        while i > 0 && j > 0 {
            let here = a.fwd(i, j);
            let diag = a.fwd(i - 1, j - 1);
            if c[i - 1] == a.read[j - 1] && here == diag {
                hits[i - 1] += 1;
                i -= 1;
                j -= 1;
            } else if here == diag + 1 {
                i -= 1;
                j -= 1;
            } else if here == a.fwd(i - 1, j) + 1 {
                i -= 1;
            } else {
                j -= 1;
            }
        }
    }
    let n = reads.len().max(1) as f64;
    hits.into_iter().map(|h| h as f64 / n).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;

    fn s(x: &str) -> DnaStrand {
        DnaStrand::from_str(x).unwrap()
    }

    /// Reads close to the candidate and far from it, longer and shorter.
    #[test]
    fn scores_match_realigning_after_every_edit() {
        let mut rng = StableRng::seed_from_u64(17);
        for case in 0..60 {
            let mut bases = |len: usize| -> Vec<Nucleotide> { (0..len).map(|_| BASES[rng.gen_range(0..4)]).collect() };
            let c = bases(1 + case % 30);
            let mut read = if case % 5 == 0 { bases(case % 41) } else { c.clone() };
            for _ in 0..case % 7 {
                let at = rng.gen_range(0..read.len() + 1);
                match rng.gen_range(0..3) {
                    0 => read.insert(at, BASES[rng.gen_range(0..4)]),
                    1 if at < read.len() => drop(read.remove(at)),
                    _ if at < read.len() => read[at] = BASES[rng.gen_range(0..4)],
                    _ => {}
                }
            }
            let brute = |c: &[Nucleotide]| crate::realdata::edit_distance(c, &read) as u32;
            let aligns = [Alignment::new(&c, &read)];
            assert_eq!(aligns[0].distance, brute(&c), "case {case}");
            let edits = candidates(&c, true, true, true);
            for (total, &edit) in totals_after(&aligns, &edits).into_iter().zip(&edits) {
                let mut edited = c.clone();
                apply(&mut edited, edit);
                assert_eq!(total, u64::from(brute(&edited)), "case {case}, {edit:?}");
            }
        }
    }

    #[test]
    fn restores_a_homopolymer_the_majority_under_called() {
        // Truth has CCCCCC; most reads lose one C (the nanopore failure mode),
        // so a plain vote says CCCCC. The known length decides it.
        let truth = "ATGACCCCCCGTAGT";
        let under = "ATGACCCCCGTAGT";
        let reads: Vec<DnaStrand> =
            [under, under, under, truth, truth].iter().map(|r| s(r)).collect();
        let polished = polish(&s(under), &reads, Some(truth.len()));
        assert_eq!(polished.to_string(), truth);
    }

    #[test]
    fn trims_a_junk_tail_back_to_the_known_length() {
        let truth = "GATTACAGATTACAGGT";
        let reads: Vec<DnaStrand> = [truth, truth, "GATTACAGATTACAGGTGAT", truth]
            .iter()
            .map(|r| s(r))
            .collect();
        let polished = polish(&s("GATTACAGATTACAGGTGAT"), &reads, Some(truth.len()));
        assert_eq!(polished.to_string(), truth);
    }

    /// The right length, with a C too many in one run and an A too few in
    /// another. No replacement brings it closer to the reads.
    #[test]
    fn moves_a_base_from_one_run_to_another() {
        let truth = "ATGACCCCGTAGTAAAATCGGT";
        let voted = "ATGACCCCCGTAGTAAATCGGT";
        let reads: Vec<DnaStrand> = [truth, truth, "ATGACCCCGTAGTAAATCGGT", "ATGACCCCCGTAGTAAAATCGGT"].iter().map(|r| s(r)).collect();
        assert_eq!(polish(&s(voted), &reads, Some(truth.len())).to_string(), truth);
    }

    #[test]
    fn leaves_a_correct_consensus_alone() {
        let truth = "ACGTACGGTCAAGT";
        let reads: Vec<DnaStrand> = [truth, "ACGTACGTCAAGT", truth, "ACGTTCGGTCAAGT"].iter().map(|r| s(r)).collect();
        assert_eq!(polish(&s(truth), &reads, Some(truth.len())).to_string(), truth);
        assert_eq!(polish(&s(truth), &reads, None).to_string(), truth);
    }

    #[test]
    fn column_agreement_counts_matching_reads_per_position() {
        let truth = s("ACGTAC");
        let reads = vec![s("ACGTAC"), s("ACGTAC"), s("ACTTAC"), s("ACGAC")];
        let conf = column_agreement(&truth, &reads);
        assert_eq!(conf.len(), 6);
        assert_eq!(conf[0], 1.0);
        // Position 2 (G): the third read has T there.
        assert_eq!(conf[2], 0.75);
        // Position 3 (T): the fourth read deleted it.
        assert_eq!(conf[3], 0.75);
    }

    #[test]
    fn single_read_is_returned_unchanged() {
        let only = s("ACGT");
        assert_eq!(polish(&only, std::slice::from_ref(&only), Some(10)), only);
    }
}
