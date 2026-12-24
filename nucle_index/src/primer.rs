//! # Primer-Based Addressing System
//!
//! In DNA storage, primers serve as molecular addresses. Each file
//! gets a unique pair of forward + reverse primers that are:
//!
//! - **Orthogonal**: No cross-reactivity between primer pairs
//! - **GC-balanced**: 40–60% GC for reliable hybridization
//! - **No self-complementarity**: Avoids hairpin formation
//! - **Distinct Tm**: Melting temperatures within a narrow range
//!
//! Strands are physically tagged with their primer pair, enabling
//! selective PCR amplification (random access) of specific files.

use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::constraints::{ConstraintConfig, ConstraintValidator};
use nucle_codec::stable_rng::StableRng;
use serde::{Serialize, Deserialize};
use std::collections::HashMap;
use std::fmt;

/// Standard primer length in nucleotides (20 nt is typical for PCR).
pub const DEFAULT_PRIMER_LENGTH: usize = 20;

/// Maximum edit-distance fraction (relative to primer length) tolerated when
/// locating a primer inside a physically synthesized/sequenced strand.
/// `PrimerLibrary::is_orthogonal` guarantees every pair of primers in a
/// library differs by a Hamming distance of at least 30% of their length, so
/// staying comfortably under that (20%) still tells different files' primers
/// apart while tolerating Nanopore-grade noise (~2-3% substitution + ~2%
/// insertion + ~2% deletion per base, so ~1-2 expected errors over a 20nt
/// primer).
pub(crate) const MAX_PRIMER_ERROR_FRACTION: f64 = 0.2;

/// How many bases of net insertion/deletion inside a primer to search for
/// when its exact boundary has been shifted by indel noise.
const MAX_PRIMER_SHIFT: usize = 4;

// ---------------------------------------------------------------------------
// Primer Pair
// ---------------------------------------------------------------------------

/// A pair of forward and reverse primers that uniquely address a file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PrimerPair {
    /// Unique identifier for this primer pair.
    pub id: String,
    /// Forward primer (5' → 3'), prepended to each strand.
    pub forward: DnaStrand,
    /// Reverse primer (5' → 3'), appended as reverse complement.
    pub reverse: DnaStrand,
}

impl PrimerPair {
    /// Create a new primer pair.
    pub fn new(id: &str, forward: DnaStrand, reverse: DnaStrand) -> Self {
        Self {
            id: id.to_string(),
            forward,
            reverse,
        }
    }

    /// Tag a data strand with this primer pair.
    ///
    /// Result: `[forward_primer][data][reverse_complement_of_reverse]`
    pub fn tag_strand(&self, data: &DnaStrand) -> DnaStrand {
        let mut tagged = Vec::with_capacity(
            self.forward.len() + data.len() + self.reverse.len(),
        );
        tagged.extend(self.forward.bases());
        tagged.extend(data.bases());
        tagged.extend(self.reverse.reverse_complement().bases());
        DnaStrand::new(tagged)
    }

    /// Extract the data portion from a tagged strand.
    ///
    /// Returns None if the strand doesn't match this primer pair. Primer
    /// boundaries are located by approximate (edit-distance-tolerant)
    /// matching rather than an exact-position slice, because an insertion or
    /// deletion inside either primer -- routine under Nanopore-grade noise --
    /// shifts exactly where the primer ends without changing that it's still
    /// recognizably the same primer.
    pub fn untag_strand(&self, tagged: &DnaStrand) -> Option<DnaStrand> {
        let fwd_end = Self::find_primer_end(tagged.bases(), self.forward.bases())?;
        let rev_complement = self.reverse.reverse_complement();
        let rev_start = Self::find_primer_start_from_end(tagged.bases(), rev_complement.bases())?;

        if rev_start <= fwd_end {
            return None;
        }

        Some(DnaStrand::new(tagged.bases()[fwd_end..rev_start].to_vec()))
    }

    /// Check if a strand starts with this primer pair's forward primer
    /// (tolerant of the same primer-boundary noise as [`Self::untag_strand`]).
    pub fn matches_forward(&self, strand: &DnaStrand) -> bool {
        Self::find_primer_end(strand.bases(), self.forward.bases()).is_some()
    }

    /// Find where `primer` ends inside `haystack`, assuming it starts at
    /// position 0 (true for a forward primer, which is always prepended).
    /// A net insertion or deletion inside the primer shifts where it ends
    /// without shifting where it starts, so this checks candidate end
    /// positions near the primer's nominal length and keeps whichever has
    /// the lowest edit distance, rejecting anything over
    /// `MAX_PRIMER_ERROR_FRACTION`.
    fn find_primer_end(haystack: &[Nucleotide], primer: &[Nucleotide]) -> Option<usize> {
        let nominal = primer.len();
        // Nothing else is as near as the primer itself.
        if haystack.starts_with(primer) {
            return Some(nominal);
        }
        let max_errors = (nominal as f64 * MAX_PRIMER_ERROR_FRACTION).ceil() as usize;

        let lo = nominal.saturating_sub(MAX_PRIMER_SHIFT);
        let hi = (nominal + MAX_PRIMER_SHIFT).min(haystack.len());

        // Levenshtein distances (substitution, insertion and deletion each
        // cost 1) from every start of the primer to `haystack[..end]`. The
        // last of them, end by end, is the distance to each candidate.
        let mut distances: Vec<usize> = (0..=nominal).collect();
        let mut best = (lo == 0).then_some((0, nominal)); // (end position, edit distance)
        for end in 1..=hi {
            let mut shorter_both = std::mem::replace(&mut distances[0], end);
            for i in 1..=nominal {
                let distance = if primer[i - 1] == haystack[end - 1] {
                    shorter_both
                } else {
                    1 + shorter_both.min(distances[i - 1]).min(distances[i])
                };
                shorter_both = std::mem::replace(&mut distances[i], distance);
            }
            if end >= lo && best.is_none_or(|(_, best_dist)| distances[nominal] < best_dist) {
                best = Some((end, distances[nominal]));
            }
        }

        best.filter(|&(_, dist)| dist <= max_errors).map(|(end, _)| end)
    }

    /// Mirror of [`Self::find_primer_end`] for a primer anchored to the
    /// *end* of `haystack` (the reverse-complement of the reverse primer,
    /// which is appended). Returns the start index of that occurrence in
    /// `haystack`'s own orientation.
    fn find_primer_start_from_end(haystack: &[Nucleotide], primer: &[Nucleotide]) -> Option<usize> {
        let reversed_haystack: Vec<Nucleotide> = haystack.iter().rev().take(primer.len() + MAX_PRIMER_SHIFT).copied().collect();
        let reversed_primer: Vec<Nucleotide> = primer.iter().rev().copied().collect();
        let end_from_reversed = Self::find_primer_end(&reversed_haystack, &reversed_primer)?;
        Some(haystack.len() - end_from_reversed)
    }

    /// Estimated melting temperature (Tm) using the Wallace rule.
    /// Tm = 2°C × (A+T count) + 4°C × (G+C count)
    pub fn forward_tm(&self) -> f64 {
        Self::wallace_tm(&self.forward)
    }

    /// Estimated Tm for the reverse primer.
    pub fn reverse_tm(&self) -> f64 {
        Self::wallace_tm(&self.reverse)
    }

    fn wallace_tm(strand: &DnaStrand) -> f64 {
        let gc = strand.bases().iter().filter(|n| n.is_gc()).count();
        let at = strand.len() - gc;
        2.0 * at as f64 + 4.0 * gc as f64
    }
}

/// Levenshtein edit distance between two nucleotide sequences (substitution,
/// insertion, and deletion each cost 1).
pub(crate) fn edit_distance(a: &[Nucleotide], b: &[Nucleotide]) -> usize {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, value) in dp[0].iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            dp[i][j] = if a[i - 1] == b[j - 1] {
                dp[i - 1][j - 1]
            } else {
                1 + dp[i - 1][j - 1].min(dp[i - 1][j]).min(dp[i][j - 1])
            };
        }
    }
    dp[n][m]
}

impl fmt::Display for PrimerPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Primer[{}] fwd={} rev={} Tm={:.0}°C/{:.0}°C",
            self.id,
            self.forward,
            self.reverse,
            self.forward_tm(),
            self.reverse_tm()
        )
    }
}

// ---------------------------------------------------------------------------
// Primer Library
// ---------------------------------------------------------------------------

/// A library of orthogonal primer pairs for addressing files.
///
/// Guarantees all primer pairs are:
/// - Unique (no duplicate sequences)
/// - Orthogonal (no cross-reactivity)
/// - Biologically valid (GC content, no hairpins)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrimerLibrary {
    /// All generated primer pairs.
    pub primers: Vec<PrimerPair>,
    /// Map from primer ID to index in the primers vec.
    id_map: HashMap<String, usize>,
    /// Primer length.
    pub primer_length: usize,
    /// Where [`Self::generate`] stopped; none in a library made otherwise.
    #[serde(skip)]
    search: Option<PrimerSearch>,
}

/// A search for primer pairs that can go on from where it stopped.
#[derive(Debug, Clone)]
struct PrimerSearch {
    rng: StableRng,
    attempts: usize,
    /// Every primer taken so far, forward and reverse, packed.
    taken: Vec<u64>,
}

impl PrimerLibrary {
    /// Create an empty primer library.
    pub fn new(primer_length: usize) -> Self {
        Self {
            primers: Vec::new(),
            id_map: HashMap::new(),
            primer_length,
            search: None,
        }
    }

    /// Number of primer pairs in the library.
    pub fn len(&self) -> usize {
        self.primers.len()
    }

    /// Whether the library is empty.
    pub fn is_empty(&self) -> bool {
        self.primers.is_empty()
    }

    /// Get a primer pair by ID.
    pub fn get(&self, id: &str) -> Option<&PrimerPair> {
        self.id_map.get(id).map(|&idx| &self.primers[idx])
    }

    /// Generate a library of `count` orthogonal primer pairs.
    pub fn generate(count: usize, primer_length: usize, seed: u64) -> Self {
        let mut library = Self::new(primer_length);
        library.search = Some(PrimerSearch { rng: StableRng::seed_from_u64(seed), attempts: 0, taken: Vec::new() });
        library.grow(count);
        library
    }

    /// Goes on generating until there are `count` pairs: the ones
    /// [`Self::generate`] gives for that count, without making those that are
    /// there again.
    pub fn grow(&mut self, count: usize) {
        let Some(search) = &mut self.search else { return };
        let primer_length = self.primer_length;
        let validator = ConstraintValidator::new(ConstraintConfig {
            gc_min: 0.40,
            gc_max: 0.60,
            max_homopolymer: 3,
            max_palindrome: 6,
            min_strand_length: 1,     // Primers are short
            max_strand_length: 1000,
            gc_window_size: primer_length,
        });
        let min_distance = (primer_length as f64 * 0.3).ceil() as u32;
        let max_attempts = count * 1000;

        while self.primers.len() < count && search.attempts < max_attempts {
            search.attempts += 1;

            // Generate random forward and reverse primers
            let forward = Self::random_primer(&mut search.rng, primer_length);
            let reverse = Self::random_primer(&mut search.rng, primer_length);

            // Validate biological constraints
            if !validator.is_valid(&forward) || !validator.is_valid(&reverse) {
                continue;
            }

            // Orthogonality: the Hamming distance to every primer there is,
            // forward or reverse, must be at least 30% of the primer length
            // (no cross-hybridization).
            let packed = [pack(&forward), pack(&reverse)];
            if packed.iter().any(|new| nearest(new, &search.taken) < min_distance) {
                continue;
            }
            let id = format!("P{:04}", self.primers.len());
            self.id_map.insert(id.clone(), self.primers.len());
            self.primers.push(PrimerPair::new(&id, forward, reverse));
            search.taken.extend(packed.concat());
        }
    }

    /// Generate a random primer sequence.
    fn random_primer(rng: &mut StableRng, length: usize) -> DnaStrand {
        let bases: Vec<Nucleotide> = (0..length)
            .map(|_| Nucleotide::ALL[rng.gen_range(0..4)])
            .collect();
        DnaStrand::new(bases)
    }

    /// Find which primer pair matches a tagged strand.
    pub fn identify_strand(&self, strand: &DnaStrand) -> Option<&PrimerPair> {
        self.primers.iter().find(|p| p.matches_forward(strand))
    }

    /// Assign a primer pair to a file by name.
    /// Returns the next available primer pair, or None if exhausted.
    pub fn assign_next(&self, used_count: usize) -> Option<&PrimerPair> {
        self.primers.get(used_count)
    }
}

/// A primer at 2 bits a base, 32 bases to a word. Every primer of a library is
/// compared with every other one.
fn pack(primer: &DnaStrand) -> Vec<u64> {
    primer.bases().chunks(32).map(|bases| bases.iter().fold(0, |word, base| word << 2 | u64::from(base.to_bits()))).collect()
}

/// The Hamming distance from a packed primer to the nearest of those in
/// `taken`, which are as long as it.
fn nearest(primer: &[u64], taken: &[u64]) -> u32 {
    let distance = |a: u64, b: u64| ((a ^ b | (a ^ b) >> 1) & 0x5555_5555_5555_5555).count_ones();
    match primer {
        &[word] => taken.iter().map(|&other| distance(word, other)).min(),
        _ => taken.chunks_exact(primer.len().max(1)).map(|other| primer.iter().zip(other).map(|(&a, &b)| distance(a, b)).sum()).min(),
    }
    .unwrap_or(u32::MAX)
}

impl fmt::Display for PrimerLibrary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Primer Library ({} pairs, {} nt each):", self.len(), self.primer_length)?;
        for pair in &self.primers {
            writeln!(f, "  {}", pair)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a over `bytes`, folded into `hash`.
    fn fnv(hash: u64, bytes: &[u8]) -> u64 {
        bytes.iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
    }
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

    /// A pool rebuilds its primer library from a fixed seed when it opens,
    /// so the library must never change: recorded from the rand 0.8
    /// generator that addressed the files in existing pools.
    #[test]
    fn the_library_a_seed_makes_is_pinned() {
        let library = PrimerLibrary::generate(64, 20, 42);
        assert_eq!(library.len(), 64);
        let digest = (0..library.len()).fold(FNV_OFFSET, |h, i| {
            let pair = library.assign_next(i).unwrap();
            let h = fnv(h, pair.id.as_bytes());
            let h = fnv(h, &pair.forward.bases().iter().map(|n| n.to_bits()).collect::<Vec<u8>>());
            fnv(h, &pair.reverse.bases().iter().map(|n| n.to_bits()).collect::<Vec<u8>>())
        });
        assert_eq!(digest, 0x53a3_bbe1_9aeb_b6ef);
    }

    /// A primer ends where it did when each candidate end had a table of its
    /// own, whatever edits are in it.
    #[test]
    fn a_primer_is_found_where_it_was() {
        let end_of = |haystack: &[Nucleotide], primer: &[Nucleotide]| {
            let nominal = primer.len();
            let most = (nominal as f64 * MAX_PRIMER_ERROR_FRACTION).ceil() as usize;
            let ends = nominal.saturating_sub(MAX_PRIMER_SHIFT)..=(nominal + MAX_PRIMER_SHIFT).min(haystack.len());
            let best = ends.map(|end| (edit_distance(primer, &haystack[..end]), end)).min();
            best.filter(|&(distance, _)| distance <= most).map(|(_, end)| end)
        };
        let mut rng = StableRng::seed_from_u64(5);
        let (mut found, mut lost) = (0, 0);
        for case in 0..4_000 {
            let length = [20, 20, 3, 0, 33][case % 5];
            let primer = PrimerLibrary::random_primer(&mut rng, length).bases().to_vec();
            let mut haystack = primer.clone();
            haystack.extend_from_slice(PrimerLibrary::random_primer(&mut rng, 30).bases());
            for _ in 0..rng.gen_range(0..8) {
                let (at, base) = (rng.gen_range(0..haystack.len().min(length + 1)), Nucleotide::ALL[rng.gen_range(0..4)]);
                match rng.gen_range(0..3) {
                    0 => haystack[at] = base,
                    1 => haystack.insert(at, base),
                    _ => drop(haystack.remove(at)),
                }
            }
            haystack.truncate(rng.gen_range(0..haystack.len() + 1).max(case % 40));
            let expected = end_of(&haystack, &primer);
            assert_eq!(PrimerPair::find_primer_end(&haystack, &primer), expected, "{primer:?} in {haystack:?}");
            let (mut from_the_end, mut reversed) = (haystack.clone(), primer.clone());
            from_the_end.reverse();
            reversed.reverse();
            assert_eq!(PrimerPair::find_primer_start_from_end(&from_the_end, &reversed), expected.map(|end| haystack.len() - end));
            if expected.is_some() { found += 1 } else { lost += 1 }
        }
        assert!(found > 500 && lost > 500, "{found} found, {lost} not");
    }

    #[test]
    fn test_primer_pair_tag_untag() {
        let fwd = DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap();
        let rev = DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap();
        let pair = PrimerPair::new("test", fwd, rev);

        let data = DnaStrand::from_str("AAACCCGGGTTT").unwrap();
        let tagged = pair.tag_strand(&data);

        // Tagged should be longer
        assert_eq!(tagged.len(), 20 + 12 + 20);

        // Untag should recover original data
        let recovered = pair.untag_strand(&tagged).unwrap();
        assert_eq!(recovered, data);
    }

    #[test]
    fn test_untag_tolerates_single_insertion_in_forward_primer() {
        let fwd = DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap();
        let rev = DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap();
        let pair = PrimerPair::new("test", fwd, rev);
        let data = DnaStrand::from_str("AAACCCGGGTTT").unwrap();
        let tagged = pair.tag_strand(&data);

        // Insert an extra base into the forward primer region (index 5),
        // simulating a Nanopore insertion error -- this shifts every base
        // after it, so the old exact-slice-at-fwd_len approach would grab
        // the wrong window entirely.
        let mut noisy = tagged.bases().to_vec();
        noisy.insert(5, Nucleotide::T);
        let noisy = DnaStrand::new(noisy);

        assert!(pair.matches_forward(&noisy));
        let recovered = pair.untag_strand(&noisy).expect("should recover despite the insertion");
        assert_eq!(recovered, data);
    }

    #[test]
    fn test_untag_tolerates_single_deletion_in_reverse_primer() {
        let fwd = DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap();
        let rev = DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap();
        let pair = PrimerPair::new("test", fwd, rev);
        let data = DnaStrand::from_str("AAACCCGGGTTT").unwrap();
        let tagged = pair.tag_strand(&data);

        // Delete a base from inside the appended reverse-complement region
        // (near the very end), simulating a Nanopore deletion error.
        let mut noisy = tagged.bases().to_vec();
        let last = noisy.len() - 1;
        noisy.remove(last - 3);
        let noisy = DnaStrand::new(noisy);

        let recovered = pair.untag_strand(&noisy).expect("should recover despite the deletion");
        assert_eq!(recovered, data);
    }

    #[test]
    fn test_untag_tolerates_substitution_in_both_primers() {
        let fwd = DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap();
        let rev = DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap();
        let pair = PrimerPair::new("test", fwd, rev);
        let data = DnaStrand::from_str("AAACCCGGGTTT").unwrap();
        let tagged = pair.tag_strand(&data);

        let mut noisy = tagged.bases().to_vec();
        noisy[2] = Nucleotide::G; // corrupt a base inside the forward primer
        let last = noisy.len() - 1;
        noisy[last - 2] = Nucleotide::A; // corrupt a base inside the reverse-complement region
        let noisy = DnaStrand::new(noisy);

        let recovered = pair.untag_strand(&noisy).expect("should recover despite substitutions");
        assert_eq!(recovered, data);
    }

    #[test]
    fn test_primer_mismatch() {
        let pair = PrimerPair::new(
            "test",
            DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap(),
            DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap(),
        );

        // Strand with wrong primer
        let wrong = DnaStrand::from_str("TTTTTTTTTTTTTTTTTTTTAAAA").unwrap();
        assert!(pair.untag_strand(&wrong).is_none());
    }

    fn distance(a: &DnaStrand, b: &DnaStrand) -> usize {
        a.bases().iter().zip(b.bases()).filter(|(x, y)| x != y).count()
    }

    /// The pairs as they were found before, each new one compared base by
    /// base with all that are there.
    fn compared_base_by_base(count: usize, length: usize, seed: u64) -> Vec<(DnaStrand, DnaStrand)> {
        let mut rng = StableRng::seed_from_u64(seed);
        let validator = ConstraintValidator::new(ConstraintConfig {
            gc_min: 0.40,
            gc_max: 0.60,
            max_homopolymer: 3,
            max_palindrome: 6,
            min_strand_length: 1,
            max_strand_length: 1000,
            gc_window_size: length,
        });
        let least = (length as f64 * 0.3).ceil() as usize;
        let mut pairs: Vec<(DnaStrand, DnaStrand)> = Vec::new();
        for _ in 0..count * 1000 {
            if pairs.len() == count {
                break;
            }
            let new = (PrimerLibrary::random_primer(&mut rng, length), PrimerLibrary::random_primer(&mut rng, length));
            let apart = |(f, r): &(DnaStrand, DnaStrand)| [f, r].iter().all(|old| distance(&new.0, old) >= least && distance(&new.1, old) >= least);
            if validator.is_valid(&new.0) && validator.is_valid(&new.1) && pairs.iter().all(apart) {
                pairs.push(new);
            }
        }
        pairs
    }

    /// Short primers run out: there are few that are far enough apart.
    #[test]
    fn a_library_grows_into_the_one_generated_at_once() {
        for (count, length, seed) in [(600, 20, 42), (200, 7, 7), (40, 33, 1), (40, 70, 1)] {
            let expected = compared_base_by_base(count, length, seed);
            let pairs = |library: &PrimerLibrary| library.primers.iter().map(|p| (p.forward.clone(), p.reverse.clone())).collect::<Vec<_>>();
            assert_eq!(pairs(&PrimerLibrary::generate(count, length, seed)), expected, "{length} bases");
            let mut library = PrimerLibrary::generate(1, length, seed);
            for step in [1, 2, count / 3, count / 2, count] {
                library.grow(step);
            }
            assert_eq!(pairs(&library), expected, "{length} bases, grown");
            assert!((0..library.len()).all(|i| library.get(&format!("P{i:04}")) == library.assign_next(i)));
        }
        assert!(PrimerLibrary::generate(200, 7, 7).len() < 200);
    }

    #[test]
    fn test_primer_library_generation() {
        let library = PrimerLibrary::generate(5, 20, 42);

        assert_eq!(library.len(), 5);

        // All primers should be 20 nt
        for pair in &library.primers {
            assert_eq!(pair.forward.len(), 20);
            assert_eq!(pair.reverse.len(), 20);
        }

        // All IDs should be unique
        let ids: Vec<&str> = library.primers.iter().map(|p| p.id.as_str()).collect();
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                assert_ne!(ids[i], ids[j]);
            }
        }
    }

    #[test]
    fn test_primer_orthogonality() {
        let library = PrimerLibrary::generate(10, 20, 42);

        // Verify all pairs are orthogonal (Hamming distance check)
        let min_dist = (20.0_f64 * 0.3).ceil() as usize;
        for i in 0..library.len() {
            for j in (i + 1)..library.len() {
                let dist = distance(&library.primers[i].forward, &library.primers[j].forward);
                assert!(
                    dist >= min_dist,
                    "primers {} and {} too similar (dist {})",
                    i, j, dist
                );
            }
        }
    }

    #[test]
    fn test_identify_strand() {
        let library = PrimerLibrary::generate(3, 20, 42);
        let data = DnaStrand::from_str("AAACCCGGGTTT").unwrap();

        let tagged = library.primers[1].tag_strand(&data);
        let identified = library.identify_strand(&tagged);

        assert!(identified.is_some());
        assert_eq!(identified.unwrap().id, library.primers[1].id);
    }

    #[test]
    fn test_primer_tm() {
        let pair = PrimerPair::new(
            "test",
            DnaStrand::from_str("ATCGATCGATCGATCGATCG").unwrap(), // 10 GC, 10 AT
            DnaStrand::from_str("GCTAGCTAGCTAGCTAGCTA").unwrap(), // 10 GC, 10 AT
        );

        // Wallace rule: 2*AT + 4*GC = 2*10 + 4*10 = 60°C
        assert!((pair.forward_tm() - 60.0).abs() < 0.01);
        assert!((pair.reverse_tm() - 60.0).abs() < 0.01);
    }

    #[test]
    fn test_get_by_id() {
        let library = PrimerLibrary::generate(3, 20, 42);

        assert!(library.get("P0000").is_some());
        assert!(library.get("P0001").is_some());
        assert!(library.get("P0002").is_some());
        assert!(library.get("nonexistent").is_none());
    }
}
