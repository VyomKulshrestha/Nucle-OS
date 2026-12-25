//! # DNA Fountain Codec (Erlich & Zielinski, 2017)
//!
//! Implements a simplified version of the DNA Fountain encoding scheme,
//! which applies Luby Transform (LT) fountain codes to DNA storage.
//!
//! ## Algorithm
//!
//! 1. Split input data into fixed-size segments
//! 2. For each "droplet" (output strand), use a PRNG seeded by the
//!    droplet index to select a random subset of segments
//! 3. XOR the selected segments together to produce the droplet payload
//! 4. Screen the resulting DNA sequence against biological constraints
//! 5. Keep only droplets that pass screening
//!
//! ## Properties
//!
//! - **Rateless**: Can generate deterministic continuation batches on demand
//! - **Density**: 1.57 bits/nucleotide in the paper, much less here, where
//!   seeds and spare droplets weigh more on short strands and small files
//! - **Erasure resilient**: Any full-rank surviving equation set reconstructs
//! - **Constraint-aware**: Rejects strands violating biological constraints
//!
//! ## Decoding
//!
//! Uses belief propagation (peeling decoder), then GF(2) elimination for
//! whatever that leaves:
//! 1. Find a droplet that XOR'd only one segment → that segment is solved
//! 2. XOR the solved segment out of all other droplets
//! 3. Repeat until all segments are solved
//!
//! ## Reference
//!
//! Erlich, Y., & Zielinski, D. (2017). "DNA Fountain enables a robust
//! and efficient storage architecture." Science, 355(6328), 950-954.

use crate::base::{DnaCodec, DnaError, DnaStrand, Nucleotide, StrandCollection};
use crate::constraints::{ConstraintConfig, ConstraintValidator};
use crate::droplet_rank::{first_enough, surely_survive_two_losses, wrong_droplets, DropletSet, Equation};
use crate::parallel::parallel_map;
use crate::stable_rng::StableRng;
use serde::{Serialize, Deserialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet, VecDeque};
use std::ops::Range;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for the DNA Fountain codec.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FountainConfig {
    /// Size of each data segment in bytes.
    /// Smaller = more segments = more flexible XOR combinations.
    /// Larger = fewer strands needed but less resilient.
    pub segment_size: usize,

    /// Overhead factor: generate this many more droplets than the minimum.
    /// 1.0 = exact minimum (fragile), 1.5 = 50% extra (robust).
    /// Erlich used ~1.07 overhead in ideal conditions. The encoder adds
    /// more where this many would not decode.
    pub overhead: f64,

    /// Maximum number of attempts to generate a valid droplet
    /// (one that passes biological constraint screening).
    pub max_screening_attempts: usize,

    /// Whether to enforce biological constraints during encoding.
    /// Droplets that violate constraints are rejected and regenerated.
    pub screen_constraints: bool,

    /// Constraint configuration for screening.
    pub constraint_config: ConstraintConfig,

    /// PRNG seed for reproducible encoding.
    pub seed: u64,
}

impl Default for FountainConfig {
    fn default() -> Self {
        Self {
            segment_size: 16,  // 16 bytes per segment
            overhead: 1.50,    // 50% overhead — screening rejects some strands
            max_screening_attempts: 10_000,
            screen_constraints: true,  // Enforce biological constraints (per Erlich 2017)
            constraint_config: ConstraintConfig::default(),
            seed: 42,
        }
    }
}

impl FountainConfig {
    /// Configuration optimized for density (low overhead).
    /// Still enforces biological constraints — rateless property handles rejections.
    pub fn high_density() -> Self {
        Self {
            segment_size: 20,
            overhead: 1.20,
            max_screening_attempts: 2000,
            screen_constraints: true,
            constraint_config: ConstraintConfig::default(),
            seed: 42,
        }
    }

    /// Configuration optimized for resilience (high overhead).
    pub fn high_resilience() -> Self {
        Self {
            segment_size: 12,
            overhead: 2.0,
            max_screening_attempts: 500,
            screen_constraints: true,
            constraint_config: ConstraintConfig::default(),
            seed: 42,
        }
    }

    /// Whether a file can be written like this. The numbers can come from a
    /// pool's state.
    fn check(&self) -> Result<(), DnaError> {
        const MOST_OVERHEAD: f64 = 1_000.0;
        if self.segment_size == 0 {
            return Err(DnaError::EncodingError("a fountain file cannot be cut into segments of 0 bytes".into()));
        }
        if !(0.0..=MOST_OVERHEAD).contains(&self.overhead) {
            return Err(DnaError::EncodingError(format!("a fountain overhead is between 0 and {MOST_OVERHEAD}, not {}", self.overhead)));
        }
        Ok(())
    }

    /// Configuration with constraint screening disabled.
    /// Only use for internal testing or when raw throughput matters
    /// more than biological validity.
    pub fn unscreened() -> Self {
        Self {
            screen_constraints: false,
            constraint_config: ConstraintConfig::relaxed(),
            ..Self::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Droplet — a single encoded strand with its metadata
// ---------------------------------------------------------------------------

/// A droplet read from a strand: the XOR of a random subset of the data's
/// segments, and which ones.
#[derive(Debug, Clone)]
struct Droplet {
    data: Vec<u8>,
    segments: Equation,
}

// ---------------------------------------------------------------------------
// Degree Distribution
// ---------------------------------------------------------------------------

/// Robust Soliton distribution for selecting the degree (number of
/// segments to XOR) for each droplet.
///
/// This distribution is key to efficient LT code decoding.
fn sample_degree(rng: &mut StableRng, num_segments: usize) -> usize {
    // Simplified robust soliton: mix ideal soliton with a spike at 1
    let k = num_segments as f64;
    let r = rng.gen_f64();

    if r < 0.4 {
        // Degree 1 — these are the "free" segments that start decoding
        1
    } else if r < 0.7 {
        // Degree 2 — most common in ideal soliton
        2
    } else if r < 0.85 {
        // Degree 3
        3.min(num_segments)
    } else if r < 0.95 {
        // Medium degree
        let d = (k.sqrt()) as usize;
        d.max(2).min(num_segments)
    } else {
        // Higher degree (rare)
        let d = (k / 2.0) as usize;
        d.max(2).min(num_segments)
    }
}

/// Select `degree` random segment indices from `num_segments` total.
fn select_segments(rng: &mut StableRng, num_segments: usize, degree: usize) -> Vec<usize> {
    let mut indices = draw_segments(rng, num_segments, degree);
    indices.sort_unstable();
    indices
}

/// The segments [`select_segments`] selects, in the order they are drawn.
/// Their sum is the same in any order, and the encoder throws away most of
/// the droplets it draws.
fn draw_segments(rng: &mut StableRng, num_segments: usize, degree: usize) -> Vec<usize> {
    // Fisher-Yates partial shuffle of 0..num_segments
    let d = degree.min(num_segments);
    let mut indices: Vec<usize>;
    if d * d > num_segments {
        indices = (0..num_segments).collect();
        for i in 0..d {
            let j = rng.gen_range(i..num_segments);
            indices.swap(i, j);
        }
        indices.truncate(d);
    } else {
        // Most droplets sum a few segments. Only the places a swap wrote
        // to differ from their own number, so those are all that is kept.
        indices = Vec::with_capacity(d);
        let mut moved: Vec<(usize, usize)> = Vec::with_capacity(d);
        for i in 0..d {
            let j = rng.gen_range(i..num_segments);
            let at = |place: usize| moved.iter().rev().find(|&&(p, _)| p == place).map_or(place, |&(_, segment)| segment);
            let (here, picked) = (at(i), at(j));
            indices.push(picked);
            moved.push((j, here));
        }
    }
    indices
}

/// `a ^= b`, for as many of either as both have.
fn xor_into<T: Copy + std::ops::BitXorAssign>(a: &mut [T], b: &[T]) {
    for (a, b) in a.iter_mut().zip(b) {
        *a ^= *b;
    }
}

/// Gaussian elimination over GF(2): the values of `count` unknowns from
/// equations that are each a set of unknowns, as bits, and their sum. Stops
/// reading equations once there are enough. The error is their rank, if
/// they do not determine every unknown.
fn eliminate(count: usize, equations: impl Iterator<Item = (Vec<u64>, Vec<u8>)>) -> Result<Vec<Vec<u8>>, usize> {
    // The equation whose lowest unknown is each one.
    let mut leading: Vec<Option<(Vec<u64>, Vec<u8>)>> = vec![None; count];
    let mut rank = 0;
    for (mut row, mut sum) in equations {
        let mut word = 0;
        while word < row.len() {
            if row[word] == 0 {
                word += 1;
                continue;
            }
            let lowest = word * 64 + row[word].trailing_zeros() as usize;
            match &leading[lowest] {
                Some((other, other_sum)) => {
                    xor_into(&mut row[word..], &other[word..]);
                    xor_into(&mut sum, other_sum);
                }
                None => {
                    leading[lowest] = Some((row, sum));
                    rank += 1;
                    break;
                }
            }
        }
        if rank == count {
            break;
        }
    }

    // From the last unknown back, each equation has one unknown left.
    let mut values: Vec<Vec<u8>> = vec![Vec::new(); count];
    for (lowest, equation) in leading.into_iter().enumerate().rev() {
        let (row, mut value) = equation.ok_or(rank)?;
        for (word, mut bits) in row.into_iter().enumerate() {
            while bits != 0 {
                let unknown = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if unknown != lowest {
                    xor_into(&mut value, &values[unknown]);
                }
            }
        }
        values[lowest] = value;
    }
    Ok(values)
}

// ---------------------------------------------------------------------------
// Fountain Codec
// ---------------------------------------------------------------------------

/// DNA Fountain codec using Luby Transform codes.
pub struct FountainCodec {
    config: FountainConfig,
}

/// A deterministic continuation of a Fountain stream.
///
/// Call [`FountainCodec::encode_batch`] again with `next_seed` to create more
/// independent droplets without changing the data or codec configuration.
#[derive(Debug, Clone)]
pub struct FountainBatch {
    pub strands: StrandCollection,
    pub next_seed: u64,
}

/// One file's segments and the screen its droplets must pass.
struct DropletSource {
    segments: Vec<Vec<u8>>,
    /// The segments again, one after the other in words.
    words: Vec<u64>,
    validator: Option<ConstraintValidator>,
    /// The bases that will stand before each strand, if they are known.
    before: Vec<Nucleotide>,
}

/// Droplets of fewer segments than this are drawn one segment at a time.
const MANY_SEGMENTS: usize = 32;

/// The numbers of a file's segments, for a shuffle to change and put back.
struct Places {
    at: Vec<u32>,
    changed: Vec<u32>,
}

impl Places {
    fn new(num_segments: usize) -> Self {
        Self { at: (0..num_segments as u32).collect(), changed: Vec::new() }
    }

    /// Gives `take` the segments that [`draw_segments`] draws, as they come.
    fn draw(&mut self, mut rng: StableRng, degree: usize, mut take: impl FnMut(usize)) {
        let every_place = degree > self.at.len() / 8;
        for i in 0..degree {
            // Place `i` is not looked at again, so it need not be written.
            let j = rng.gen_range(i..self.at.len());
            take(self.at[j] as usize);
            self.at[j] = self.at[i];
            if !every_place {
                self.changed.push(j as u32);
            }
        }
        if every_place {
            self.at.iter_mut().zip(0..).for_each(|(at, number)| *at = number);
        }
        for number in self.changed.drain(..) {
            self.at[number as usize] = number;
        }
    }
}

impl DropletSource {
    /// The segments droplet `seed` sums, in no order.
    fn segments_of(&self, seed: u64) -> Vec<usize> {
        let mut rng = StableRng::seed_from_u64(seed);
        let degree = sample_degree(&mut rng, self.segments.len());
        draw_segments(&mut rng, self.segments.len(), degree)
    }

    /// Droplet `seed`'s strand, if it passes the screen.
    fn droplet(&self, seed: u64, places: &mut Places) -> Option<DnaStrand> {
        if !self.seed_passes(seed) {
            return None;
        }
        let mut rng = StableRng::seed_from_u64(seed);
        let degree = sample_degree(&mut rng, self.segments.len());
        if degree < MANY_SEGMENTS {
            return self.strand(seed, &draw_segments(&mut rng, self.segments.len(), degree));
        }
        let size = self.segments[0].len();
        let sum = match size.div_ceil(8) {
            2 => self.sum::<2>(rng, degree, places).to_vec(),
            each => {
                let mut sum = vec![0; each];
                places.draw(rng, degree, |segment| xor_into(&mut sum, &self.words[segment * each..]));
                sum
            }
        };
        let sum: Vec<u8> = sum.into_iter().flat_map(u64::to_ne_bytes).take(size).collect();
        self.screened(FountainCodec::droplet_to_strand(seed, &sum))
    }

    /// The sum of droplets of `WORDS` words. One droplet in twenty sums half
    /// of the file, and that is where the time of a large one goes.
    fn sum<const WORDS: usize>(&self, rng: StableRng, degree: usize, places: &mut Places) -> [u64; WORDS] {
        let mut sum = [0; WORDS];
        let (segments, _) = self.words.as_chunks::<WORDS>();
        places.draw(rng, degree, |segment| sum.iter_mut().zip(segments[segment]).for_each(|(sum, word)| *sum ^= word));
        sum
    }

    /// Whether the bases that spell the seed pass the screen, after those
    /// before them. Four seeds in five do not, and need no segments and no
    /// payload to be refused.
    fn seed_passes(&self, seed: u64) -> bool {
        self.validator.as_ref().is_none_or(|v| {
            let bases = FountainCodec::seed_bases(seed);
            v.allows(&bases) && (self.before.is_empty() || v.allows(&[&self.before[..], &bases].concat()))
        })
    }

    /// The strand for droplet `seed`, if it passes the screen.
    fn strand(&self, seed: u64, indices: &[usize]) -> Option<DnaStrand> {
        self.screened(FountainCodec::droplet_to_strand(seed, &FountainCodec::xor_segments(&self.segments, indices)))
    }

    fn screened(&self, strand: DnaStrand) -> Option<DnaStrand> {
        self.validator.as_ref().is_none_or(|v| v.is_valid(&strand)).then_some(strand)
    }

    /// Droplet `seed` as an equation of the file's segments.
    fn equation(&self, seed: u64) -> Equation {
        Equation::new(&self.segments_of(seed), self.segments.len())
    }
}

/// The droplets that pass the codec's own screen, in the order of their
/// seeds. Few do, and whether one does depends on no other, so many seeds are
/// tried at once, on every core.
struct Candidates<'s> {
    source: &'s DropletSource,
    start: u64,
    /// Seeds gone through, counted from the start.
    gone: u64,
    /// Seeds tried, and those of them that passed and are still to come.
    tried: u64,
    ahead: VecDeque<(u64, DnaStrand)>,
    passed: u64,
}

impl<'s> Candidates<'s> {
    /// Seeds a thread tries before it asks for more.
    const AT_ONCE: u64 = 256;
    /// Seeds tried before the ones that passed are looked at.
    const MOST_AHEAD: u64 = 1 << 20;

    fn new(source: &'s DropletSource, start: u64) -> Self {
        Self { source, start, gone: 0, tried: 0, ahead: VecDeque::new(), passed: 0 }
    }

    /// The seed the next droplet is looked for from.
    fn next_seed(&self) -> u64 {
        self.start.wrapping_add(self.gone)
    }

    /// Takes the next seed, whatever its droplet is.
    fn skip(&mut self) -> u64 {
        self.gone += 1;
        self.next_seed().wrapping_sub(1)
    }

    /// The next droplet that passes, with its seed. None if `limit` seeds in
    /// a row do not. `wanted` more are going to be asked for.
    fn next(&mut self, limit: u64, wanted: usize) -> Option<(u64, DnaStrand)> {
        let end = self.gone.saturating_add(limit);
        loop {
            while let Some((number, strand)) = self.ahead.pop_front() {
                if number >= end {
                    self.ahead.push_front((number, strand));
                    self.gone = end;
                    return None;
                }
                // Those before were skipped.
                if number >= self.gone {
                    self.gone = number + 1;
                    return Some((self.start.wrapping_add(number), strand));
                }
            }
            if self.tried >= end {
                self.gone = end;
                return None;
            }
            self.look_ahead(wanted as u64, end);
        }
    }

    fn look_ahead(&mut self, wanted: u64, end: u64) {
        let from = self.tried.max(self.gone);
        // As many as it took so far.
        let seeds = match (self.tried, self.passed) {
            (0, _) => Self::AT_ONCE,
            (tried, 0) => 4 * tried,
            (tried, passed) => wanted.saturating_mul(tried.div_ceil(passed)),
        };
        self.tried = from.saturating_add(seeds.clamp(Self::AT_ONCE, Self::MOST_AHEAD)).min(end);
        let parts: Vec<Range<u64>> = (from..self.tried).step_by(Self::AT_ONCE as usize).map(|at| at..(at + Self::AT_ONCE).min(self.tried)).collect();
        let found = parallel_map(&parts, |part| {
            let mut places = Places::new(self.source.segments.len());
            part.clone().filter_map(|number| Some((number, self.source.droplet(self.start.wrapping_add(number), &mut places)?))).collect::<Vec<_>>()
        });
        for droplet in found.into_iter().flatten() {
            self.passed += 1;
            self.ahead.push_back(droplet);
        }
    }
}

/// Bases of the 8-byte seed each strand starts with.
const SEED_BASES: usize = 32;

/// The segments, out of `num_segments`, that droplet `seed` sums.
fn segments_of(seed: u64, num_segments: usize) -> Vec<usize> {
    let mut rng = StableRng::seed_from_u64(seed);
    let degree = sample_degree(&mut rng, num_segments);
    select_segments(&mut rng, num_segments, degree)
}

impl FountainCodec {
    const WHITENING_KEY: u64 = 0xD1B5_4A32_D192_ED03;

    /// The most lost droplets [`Self::encode_accepted`] can promise a file
    /// survives.
    pub const MOST_LOSSES: usize = DropletSet::MOST_LOSSES;

    /// Files up to this many segments have a candidate's equation checked
    /// before its strand is built and screened; above it the screen is the
    /// cheaper of the two and goes first.
    const EQUATION_FIRST_SEGMENTS: usize = 512;

    /// Droplets that are checked against each other when a file is read. The
    /// checks of more would take longer than reading the file does.
    pub const CHECKED_DROPLETS: usize = 16_384;

    /// Files that are tried where the droplets leave open which are wrong, and
    /// the words that are added up for them.
    const MOST_TRIES: u64 = 300;
    const TRIES_WORK: u64 = 1 << 28;

    /// What telling the wrong ones of so many droplets takes, in words added up.
    fn work_of_telling(&self, droplets: usize, data_len: usize) -> u64 {
        let (droplets, segments) = (droplets as u64, self.segment_count(data_len) as u64);
        (droplets * segments).saturating_mul(droplets + segments) / 128
    }

    /// The most that [`DnaCodec::decode_right`] of one set takes, if it is not
    /// one of many: words added up, ten seconds for as many as there are symbols
    /// in a minute of Reed-Solomon.
    pub fn work_of_a_set(&self, droplets: usize, data_len: usize) -> u64 {
        let telling = self.work_of_telling(droplets, data_len);
        telling.saturating_add(telling.saturating_mul(Self::MOST_TRIES).min(Self::TRIES_WORK))
    }

    /// With this many droplets to spare, or fewer, checking them takes no
    /// longer than decoding.
    const FEW_TO_SPARE: usize = 64;

    /// Files of more segments than this are first asked whether they have the
    /// droplets they need ([`surely_survive_two_losses`]).
    const ACCOUNT_SEGMENTS: usize = 2_048;

    /// How long the encoder looks for a droplet that mends much, as a
    /// multiple of [`FountainConfig::max_screening_attempts`].
    const PATIENCE: usize = 10;

    /// Create a new fountain codec with the given configuration.
    pub fn new(config: FountainConfig) -> Self {
        Self { config }
    }

    /// Create a codec with default settings.
    pub fn default_codec() -> Self {
        Self::new(FountainConfig::default())
    }

    /// Access the configuration.
    pub fn config(&self) -> &FountainConfig {
        &self.config
    }

    /// The seed a droplet's strand starts with: which droplet it is.
    pub fn seed_of(strand: &DnaStrand) -> Option<u64> {
        let bytes = Self::nucleotides_to_bytes(strand.bases().get(..SEED_BASES)?).ok()?;
        Some(Self::unpermute_seed(u64::from_be_bytes(bytes.try_into().ok()?)))
    }

    fn feistel_round(value: u32, round: u32) -> u32 {
        value
            .wrapping_add(0x9E37_79B9u32.wrapping_mul(round + 1))
            .rotate_left(7 + round)
            .wrapping_mul(0x85EB_CA6B)
    }

    /// Reversible scrambling prevents small sequential droplet seeds from
    /// becoming long A-rich prefixes under the 2-bit DNA mapping.
    fn permute_seed(seed: u64) -> u64 {
        let mut left = (seed >> 32) as u32;
        let mut right = seed as u32;
        for round in 0..6 {
            let next = left ^ Self::feistel_round(right, round);
            left = right;
            right = next;
        }
        ((left as u64) << 32) | right as u64
    }

    fn unpermute_seed(encoded: u64) -> u64 {
        let mut left = (encoded >> 32) as u32;
        let mut right = encoded as u32;
        for round in (0..6).rev() {
            let previous_right = left;
            let previous_left = right ^ Self::feistel_round(left, round);
            left = previous_left;
            right = previous_right;
        }
        ((left as u64) << 32) | right as u64
    }

    fn whiten_payload(seed: u64, data: &[u8]) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(seed ^ Self::WHITENING_KEY);
        data.iter().map(|byte| byte ^ rng.gen_u8()).collect()
    }

    /// Split data into fixed-size segments, padding the last one.
    fn segment_data(data: &[u8], segment_size: usize) -> Vec<Vec<u8>> {
        let mut segments = Vec::new();
        for chunk in data.chunks(segment_size) {
            let mut segment = chunk.to_vec();
            // Pad last segment with zeros
            while segment.len() < segment_size {
                segment.push(0);
            }
            segments.push(segment);
        }
        segments
    }

    /// XOR multiple segments together.
    fn xor_segments(segments: &[Vec<u8>], indices: &[usize]) -> Vec<u8> {
        let seg_size = segments[0].len();
        let mut result = vec![0u8; seg_size];

        for &idx in indices {
            for (j, byte) in segments[idx].iter().enumerate() {
                result[j] ^= byte;
            }
        }

        result
    }

    /// Convert nucleotides back to bytes.
    fn nucleotides_to_bytes(nucs: &[Nucleotide]) -> Result<Vec<u8>, DnaError> {
        if !nucs.len().is_multiple_of(4) {
            return Err(DnaError::DecodingError(format!(
                "nucleotide count {} is not a multiple of 4",
                nucs.len()
            )));
        }

        let mut bytes = Vec::new();
        for chunk in nucs.chunks(4) {
            let mut byte: u8 = 0;
            for (i, nuc) in chunk.iter().enumerate() {
                byte |= nuc.to_bits() << (6 - i * 2);
            }
            bytes.push(byte);
        }

        Ok(bytes)
    }

    /// Encode a droplet's seed and data into a DNA strand.
    ///
    /// Strand structure:
    /// [4-byte seed as 16 nt] [payload as N nt]
    fn droplet_to_strand(seed: u64, data: &[u8]) -> DnaStrand {
        // Scramble the seed and payload before the 2-bit mapping. This is
        // reversible, but avoids deterministic A-rich headers and lets the
        // biological screen work for arbitrary binary input.
        let mut nucleotides = Vec::with_capacity(SEED_BASES + 4 * data.len());
        nucleotides.extend(Self::seed_bases(seed));
        for byte in Self::whiten_payload(seed, data) {
            nucleotides.extend(Nucleotide::byte_to_bases(byte));
        }

        DnaStrand::new(nucleotides)
    }

    /// The bases a droplet's strand starts with, which spell its seed.
    fn seed_bases(seed: u64) -> [Nucleotide; SEED_BASES] {
        let bytes = Self::permute_seed(seed).to_be_bytes();
        std::array::from_fn(|i| Nucleotide::byte_to_bases(bytes[i / 4])[i % 4])
    }

    /// Whether droplets are of a file written before v0.1.27, whose seeds and
    /// payloads stand as they are. Seeds are drawn from a small number on, and a
    /// whitened one is any of 64 bits.
    fn without_whitening(strands: &StrandCollection) -> bool {
        let small = strands.strands.iter().filter(|strand| Self::strand_seed(strand, true).is_ok_and(|seed| seed < 1 << 40)).count();
        2 * small > strands.strand_count()
    }

    /// The seed a strand's first bases spell.
    fn strand_seed(strand: &DnaStrand, legacy_raw: bool) -> Result<u64, DnaError> {
        let bases = strand.bases().get(..SEED_BASES).ok_or_else(|| DnaError::DecodingError("strand too short for seed header".into()))?;
        let bytes = Self::nucleotides_to_bytes(bases)?;
        let encoded = u64::from_be_bytes(bytes.try_into().expect("32 bases are 8 bytes"));
        Ok(if legacy_raw { encoded } else { Self::unpermute_seed(encoded) })
    }

    /// Decode a DNA strand back to a droplet.
    fn strand_to_droplet(
        strand: &DnaStrand,
        num_segments: usize,
        segment_size: usize,
        legacy_raw: bool,
    ) -> Result<Droplet, DnaError> {
        let seed = Self::strand_seed(strand, legacy_raw)?;

        // Payload is everything after the seed
        let payload_nucs = &strand.bases()[SEED_BASES..];
        let encoded_data = Self::nucleotides_to_bytes(payload_nucs)?;

        // A noisy channel (deletion/truncation) can shorten the payload
        // below the expected segment size — that's a corrupted strand,
        // not a bug, so report it as a decoding error instead of panicking.
        if encoded_data.len() < segment_size {
            return Err(DnaError::DecodingError(format!(
                "strand payload too short: expected {} bytes, got {}",
                segment_size,
                encoded_data.len()
            )));
        }
        let data = if legacy_raw {
            encoded_data
        } else {
            Self::whiten_payload(seed, &encoded_data)
        };

        // The same generator the encoder drew them from.
        Ok(Droplet { data: data[..segment_size].to_vec(), segments: Equation::new(&segments_of(seed, num_segments), num_segments) })
    }

    /// The segments from their droplets, which are equations over GF(2):
    /// every set of droplets of full rank gives them.
    ///
    /// Peeling comes first, the core of LT decoding. A droplet with only
    /// one segment not yet known is that segment; summing it out of every
    /// other droplet leaves more of them with only one. The droplet with
    /// the lowest number goes first. When none is left, elimination solves
    /// what peeling has not, which is a small part of a large file.
    fn solve<D: std::borrow::Borrow<Droplet>>(droplets: &[D], num_segments: usize, segment_size: usize) -> Result<Vec<Vec<u8>>, DnaError> {
        let droplets: Vec<&Droplet> = droplets.iter().map(std::borrow::Borrow::borrow).collect();
        let mut sums: Vec<Vec<u8>> = droplets.iter().map(|d| d.data[..segment_size].to_vec()).collect();
        let mut unknown: Vec<usize> = droplets.iter().map(|d| d.segments.count()).collect();
        // Droplets of many segments are asked, one by one: a list of all that
        // hold a segment would be as long as they are together.
        let (many, few): (Vec<usize>, Vec<usize>) = (0..droplets.len()).partition(|&i| matches!(droplets[i].segments, Equation::Many(_)));
        let mut found_in: Vec<Vec<usize>> = vec![Vec::new(); num_segments];
        few.iter().for_each(|&i| droplets[i].segments.for_each(|segment| found_in[segment].push(i)));

        let mut segments: Vec<Option<Vec<u8>>> = vec![None; num_segments];
        let mut ready: BinaryHeap<Reverse<usize>> = (0..droplets.len()).filter(|&i| unknown[i] == 1).map(Reverse).collect();
        while let Some(Reverse(i)) = ready.pop() {
            // Another droplet may have given its last segment since.
            let Some(segment) = droplets[i].segments.find(|segment| segments[segment].is_none()) else { continue };
            let value = sums[i].clone();
            for &holder in found_in[segment].iter().chain(many.iter().filter(|&&i| droplets[i].segments.holds(segment))) {
                xor_into(&mut sums[holder], &value);
                unknown[holder] -= 1;
                if unknown[holder] == 1 {
                    ready.push(Reverse(holder));
                }
            }
            segments[segment] = Some(value);
        }

        let left: Vec<usize> = (0..num_segments).filter(|&s| segments[s].is_none()).collect();
        if !left.is_empty() {
            let equations = droplets.iter().zip(sums).zip(&unknown).filter(|(_, &unknown)| unknown > 0).map(|((d, sum), _)| {
                let mut row = vec![0u64; left.len().div_ceil(64)];
                let mut set = |column: usize| row[column / 64] |= 1 << (column % 64);
                match &d.segments {
                    Equation::Few(_) => d.segments.for_each(|segment| left.binary_search(&segment).into_iter().for_each(&mut set)),
                    Equation::Many(_) => (0..left.len()).filter(|&column| d.segments.holds(left[column])).for_each(set),
                }
                (row, sum)
            });
            let values = eliminate(left.len(), equations).map_err(|rank| {
                DnaError::DecodingError(format!(
                    "fountain equations are rank deficient: rank {}/{num_segments}; generate or retain more droplets",
                    num_segments - left.len() + rank
                ))
            })?;
            for (segment, value) in left.into_iter().zip(values) {
                segments[segment] = Some(value);
            }
        }
        Ok(segments.into_iter().flatten().collect())
    }

    fn all_agree(droplets: &[Droplet], segments: &[Vec<u8>]) -> bool {
        droplets.iter().all(|droplet| {
            let mut left = droplet.data.clone();
            droplet.segments.for_each(|segment| xor_into(&mut left, &segments[segment]));
            left.iter().all(|&byte| byte == 0)
        })
    }

    /// The file from its droplets. More of them than it needs show which are
    /// wrong ([`wrong_droplets`]), and with `tell_wrong_ones` those are used
    /// last.
    fn decode_droplets(
        &self,
        strands: &StrandCollection,
        num_segments: usize,
        segment_size: usize,
        legacy_raw: bool,
        tell_wrong_ones: bool,
    ) -> Result<Vec<u8>, DnaError> {
        let droplet = |strand: &DnaStrand| Self::strand_to_droplet(strand, num_segments, segment_size, legacy_raw);
        // A small file is decoded in less time than it takes to start threads.
        let droplets = match strands.strand_count() {
            0..4_096 => strands.strands.iter().map(droplet).collect::<Result<Vec<_>, _>>()?,
            _ => parallel_map(&strands.strands, droplet).into_iter().collect::<Result<_, _>>()?,
        };
        let segments = if tell_wrong_ones && droplets.len() <= Self::CHECKED_DROPLETS {
            let order: Vec<usize> = (0..droplets.len()).collect();
            Self::solve_checked(&droplets, &order, num_segments, segment_size).0?
        } else {
            Self::solve(&droplets, num_segments, segment_size)?
        };
        Self::file_of(segments)
    }

    /// The segments from droplets that are in this order, the likeliest to be
    /// right first, without those that look wrong as far as the others are
    /// enough. Also those that may be wrong in place of one of them.
    fn solve_checked(droplets: &[Droplet], order: &[usize], num_segments: usize, segment_size: usize) -> (Result<Vec<Vec<u8>>, DnaError>, Vec<usize>) {
        let told = wrong_droplets(&order.iter().map(|&i| (&droplets[i].segments, &droplets[i].data[..segment_size])).collect::<Vec<_>>(), num_segments);
        let mut looks_wrong = vec![false; order.len()];
        told.wrong.iter().for_each(|&at| looks_wrong[at] = true);
        let (last, first): (Vec<usize>, Vec<usize>) = (0..order.len()).partition(|&at| looks_wrong[at]);
        let order_then: Vec<&Droplet> = first.into_iter().chain(last).map(|at| &droplets[order[at]]).collect();
        // More can be wrong than are told, and those are rather the last ones.
        let enough = first_enough(&order_then.iter().map(|d| &d.segments).collect::<Vec<_>>(), num_segments);
        let used: Vec<&Droplet> = enough.into_iter().map(|at| order_then[at]).collect();
        (Self::solve(&used, num_segments, segment_size), told.or_these.into_iter().map(|at| order[at]).collect())
    }

    /// The file that `is_right` takes, from droplets of which some are wrong,
    /// the likeliest to be right first.
    ///
    /// The droplets tell most of the wrong ones ([`wrong_droplets`]). Where they
    /// say no more than that one of a few is wrong, the least likely to be right
    /// is left out. If that gives another file, each of the others is in its
    /// place, and what may be in place of others then, on top of that.
    fn decode_told_apart(&self, strands: &StrandCollection, segment_size: usize, many: bool, is_right: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let (most_tries, most_work) = if many { (16, 1 << 24) } else { (Self::MOST_TRIES, Self::TRIES_WORK) };
        let (count, num_segments) = (strands.strand_count(), self.segment_count(strands.original_size));
        if count < num_segments || count > Self::CHECKED_DROPLETS {
            return None;
        }
        let legacy_raw = Self::without_whitening(strands);
        let droplets = strands.strands.iter().map(|strand| Self::strand_to_droplet(strand, num_segments, segment_size, legacy_raw)).collect::<Result<Vec<_>, _>>().ok()?;
        let without = |left_out: &[usize]| {
            let order: Vec<usize> = (0..count).filter(|i| !left_out.contains(i)).chain(left_out.iter().copied()).collect();
            let (segments, or_these) = Self::solve_checked(&droplets, &order, num_segments, segment_size);
            let file = segments.and_then(Self::file_of).and_then(|file| Self::of_size(file, strands.original_size));
            (file.ok().filter(|file| is_right(file)), or_these)
        };
        // From each try to those that leave out one more, few before many.
        let tries = most_tries.min(most_work / self.work_of_telling(count, strands.original_size).max(1)) as usize;
        let mut next = VecDeque::from([Vec::new()]);
        let mut seen: HashSet<Vec<usize>> = HashSet::new();
        for _ in 0..=tries {
            let left_out = next.pop_front()?;
            let (file, or_these) = without(&left_out);
            if file.is_some() {
                return file;
            }
            for one in or_these.into_iter().filter(|one| !left_out.contains(one)) {
                let more = [&left_out[..], &[one]].concat();
                let mut set = more.clone();
                set.sort_unstable();
                if next.len() < tries && seen.insert(set) {
                    next.push_back(more);
                }
            }
        }
        None
    }

    /// The file that the segments hold after its length.
    fn file_of(segments: Vec<Vec<u8>>) -> Result<Vec<u8>, DnaError> {
        let all_data: Vec<u8> = segments.into_iter().flatten().collect();
        if all_data.len() < 4 {
            return Err(DnaError::DecodingError("decoded data has no length header".into()));
        }
        let original_len = u32::from_be_bytes(all_data[..4].try_into().unwrap()) as usize;
        let data_end = 4usize.saturating_add(original_len);
        if data_end > all_data.len() {
            return Err(DnaError::DecodingError("decoded length header exceeds payload".into()));
        }
        Ok(all_data[4..data_end].to_vec())
    }

    /// The bytes of a segment in droplets as long as `strand`.
    fn segment_size_of(&self, strand: &DnaStrand) -> Result<usize, DnaError> {
        let payload = strand.len().checked_sub(32).ok_or_else(|| DnaError::DecodingError("strand too short for seed header".into()))?;
        Ok((payload / 4).min(self.config.segment_size))
    }

    /// The file of the size that is given, from which the segment count
    /// follows.
    fn decode_sized(&self, strands: &StrandCollection, segment_size: usize, tell_wrong_ones: bool) -> Result<Vec<u8>, DnaError> {
        let num_segments = self.segment_count(strands.original_size);
        // Before anything is allocated for that many: the size may come from a
        // header.
        if num_segments > strands.strand_count() {
            return Err(DnaError::DecodingError(format!(
                "fountain equations are rank deficient: {} droplets for {num_segments} segments",
                strands.strand_count()
            )));
        }
        let decoded = |legacy_raw| {
            self.decode_droplets(strands, num_segments, segment_size, legacy_raw, tell_wrong_ones)
                .and_then(|data| Self::of_size(data, strands.original_size))
        };
        // Droplets written before seeds and payloads were whitened are tried as
        // they stand.
        decoded(false).or_else(|e| decoded(true).map_err(|_| e))
    }

    /// `data`, if it has the size the file was stored with. Droplets read
    /// with the wrong layout can still solve, into nonsense whose first four
    /// bytes make some other length.
    fn of_size(data: Vec<u8>, original_size: usize) -> Result<Vec<u8>, DnaError> {
        if data.len() == original_size {
            return Ok(data);
        }
        Err(DnaError::DecodingError(format!("the droplets decode to {} bytes, not the file's {original_size}", data.len())))
    }

    /// Whether every droplet, the spare ones included, is the sum of
    /// `data`'s segments its seed names.
    fn agrees_with_every_droplet(&self, data: &[u8], strands: &StrandCollection, segment_size: usize, legacy_raw: bool) -> bool {
        let Ok(source) = self.source(data) else { return false };
        strands.strands.iter().all(|strand| {
            Self::strand_to_droplet(strand, source.segments.len(), segment_size, legacy_raw)
                .is_ok_and(|droplet| Self::all_agree(&[droplet], &source.segments))
        })
    }

    fn source(&self, data: &[u8]) -> Result<DropletSource, DnaError> {
        if data.is_empty() {
            return Err(DnaError::EncodingError("empty input data".into()));
        }
        self.config.check()?;
        let length = u32::try_from(data.len()).map_err(|_| {
            DnaError::EncodingError(format!(
                "a fountain file carries its length in 32 bits, so it can be at most {} bytes; this one is {}. Split it into parts",
                u32::MAX,
                data.len()
            ))
        })?;
        let mut payload = Vec::with_capacity(4 + data.len());
        payload.extend_from_slice(&length.to_be_bytes());
        payload.extend_from_slice(data);
        let segments = Self::segment_data(&payload, self.config.segment_size);
        let words = |segment: &Vec<u8>| -> Vec<u64> {
            segment
                .chunks(8)
                .map(|bytes| {
                    let mut word = [0; 8];
                    word[..bytes.len()].copy_from_slice(bytes);
                    u64::from_ne_bytes(word)
                })
                .collect()
        };
        Ok(DropletSource {
            words: segments.iter().flat_map(words).collect(),
            segments,
            before: Vec::new(),
            validator: self.config.screen_constraints.then(|| ConstraintValidator::new(self.config.constraint_config.clone())),
        })
    }

    /// Segments a file of `data_len` bytes is cut into, its 4-byte length
    /// included.
    pub fn segment_count(&self, data_len: usize) -> usize {
        data_len.saturating_add(4).div_ceil(self.config.segment_size.max(1))
    }

    /// Droplets the configured overhead asks for, before
    /// [`Self::encode_accepted`] adds any the file needs to decode.
    pub fn base_droplets(&self, data_len: usize) -> usize {
        let segments = self.segment_count(data_len);
        ((segments as f64 * self.config.overhead).ceil() as usize).max(segments + 1)
    }

    /// Generate an exact screened batch beginning at `start_seed`.
    ///
    /// Persist `next_seed` and pass it to a later call to extend the same
    /// rateless stream. Failure is atomic: this never reports a partial batch
    /// as a successful encoding. A batch is only part of a stream: whether
    /// the file decodes from it is up to its equations, which this does not
    /// check. [`Self::encode_accepted`] does.
    pub fn encode_batch(
        &self,
        data: &[u8],
        start_seed: u64,
        droplet_count: usize,
    ) -> Result<FountainBatch, DnaError> {
        let source = self.source(data)?;
        if droplet_count == 0 {
            return Err(DnaError::EncodingError("droplet count must be positive".into()));
        }

        let mut strands = StrandCollection::new(data.len());
        let mut candidates = Candidates::new(&source, start_seed);
        let max_attempts = droplet_count.saturating_mul(self.config.max_screening_attempts);

        while let Some((_, strand)) = candidates.next(max_attempts as u64 - candidates.gone, droplet_count - strands.strand_count()) {
            strands.push(strand);
            if strands.strand_count() == droplet_count {
                return Ok(FountainBatch { strands, next_seed: candidates.next_seed() });
            }
        }

        Err(DnaError::EncodingError(format!(
            "constraint screening produced only {}/{} droplets after {} attempts",
            strands.strand_count(), droplet_count, max_attempts
        )))
    }

    /// Encode a file into at least `at_least` droplets that decode with any
    /// `losses` of them missing (at most [`Self::MOST_LOSSES`]). `accept`
    /// is a second screen: the VFS checks the primer-tagged molecule, which
    /// this codec never sees.
    ///
    /// The first [`Self::base_droplets`] come in seed order, as many as the
    /// overhead asks for. How many of those equations are independent is a
    /// matter of luck, and for a small file the luck is poor: 3 droplets
    /// over 2 segments are often three sums of the same one. So the encoder
    /// checks the equations it has and goes on through the seeds, taking
    /// only droplets that improve them, until the promise holds. It is
    /// checked on the droplets chosen, so it is exact, not an average.
    pub fn encode_accepted(
        &self,
        data: &[u8],
        at_least: usize,
        losses: usize,
        accept: impl FnMut(&DnaStrand) -> bool,
    ) -> Result<StrandCollection, DnaError> {
        self.encode_after(&[], data, at_least, losses, accept)
    }

    /// [`Self::encode_accepted`] for strands that will stand between `before`
    /// and `after`, which must pass the screen as a whole.
    pub fn encode_between(&self, before: &DnaStrand, after: &DnaStrand, data: &[u8], at_least: usize, losses: usize) -> Result<StrandCollection, DnaError> {
        let validator = ConstraintValidator::new(self.config.constraint_config.clone());
        let whole = |strand: &DnaStrand| DnaStrand::new([before.bases(), strand.bases(), after.bases()].concat());
        self.encode_after(before.bases(), data, at_least, losses, |strand| validator.is_valid(&whole(strand)))
    }

    /// `accept` must refuse every strand that breaks the limits on a stretch
    /// of bases together with those `before` it.
    fn encode_after(
        &self,
        before: &[Nucleotide],
        data: &[u8],
        at_least: usize,
        losses: usize,
        mut accept: impl FnMut(&DnaStrand) -> bool,
    ) -> Result<StrandCollection, DnaError> {
        if losses > Self::MOST_LOSSES {
            return Err(DnaError::EncodingError(format!(
                "a fountain file can be made to survive any {} lost droplets, not any {losses}",
                Self::MOST_LOSSES
            )));
        }
        let source = DropletSource { before: before.to_vec(), ..self.source(data)? };
        let base = self.base_droplets(data.len());
        let segments = source.segments.len();
        let mut strands = StrandCollection::new(data.len());
        let mut candidates = Candidates::new(&source, self.config.seed);
        let mut seeds = Vec::with_capacity(base);
        let exhausted = |what: String, attempts: usize| Err(DnaError::TooFewWithinLimits(format!("{what} after {attempts} attempts")));

        // Candidates the codec's own screen refuses in a row, and those
        // `accept` refuses, are counted apart: a primer pair that few
        // strands suit does not use up the attempts the screen needs.
        let budget = base.saturating_mul(self.config.max_screening_attempts);
        let mut refused = 0;
        while strands.strand_count() < base {
            let next = (refused < budget).then(|| candidates.next(budget as u64, base - strands.strand_count())).flatten();
            let Some((seed, strand)) = next else {
                return exhausted(format!("constraint screening produced only {}/{base} droplets", strands.strand_count()), budget);
            };
            if !accept(&strand) {
                refused += 1;
                continue;
            }
            seeds.push(seed);
            strands.push(strand);
        }

        // From here on each droplet has a budget of its own, large enough
        // for the one in many that covers a given segment, passes the
        // screen and suits the primers.
        let budget = self.config.max_screening_attempts.saturating_mul(1_000 + 10 * segments);
        let equation_first = segments <= Self::EQUATION_FIRST_SEGMENTS;
        let patience = self.config.max_screening_attempts.saturating_mul(Self::PATIENCE);
        // A large file nearly always has all the droplets it needs, and there
        // is a faster way to see it than to keep account of them.
        let enough_as_it_is = segments > Self::ACCOUNT_SEGMENTS && surely_survive_two_losses(&parallel_map(&seeds, |&seed| source.equation(seed)), segments);
        if !enough_as_it_is {
            let mut equations = DropletSet::new(segments);
            seeds.iter().for_each(|&seed| equations.take(&source.segments_of(seed)));
            let mut attempts = 0;
            // The most the next droplet could mend; none is left when the
            // promise holds.
            let mut wanted = equations.wanted(losses);
            while wanted > 0 {
                // Every droplet is a strand to synthesize, so hold out for one
                // that mends half of that before taking any that helps.
                let enough = if attempts < patience { wanted.div_ceil(2) } else { 1 };
                if attempts == budget {
                    return exhausted(
                        format!(
                            "no droplet that lets the file survive {losses} losses was found (rank {} of {segments} segments)",
                            equations.rank()
                        ),
                        budget,
                    );
                }
                attempts += 1;
                let candidate = candidates.skip();
                if !source.seed_passes(candidate) {
                    continue;
                }
                let indices = source.segments_of(candidate);
                if equation_first && equations.help(losses, &indices) < enough {
                    continue;
                }
                let Some(strand) = source.strand(candidate, &indices).filter(|s| accept(s)) else { continue };
                if equation_first || equations.help(losses, &indices) >= enough {
                    equations.take(&indices);
                    strands.push(strand);
                    wanted = equations.wanted(losses);
                    attempts = 0;
                }
            }
        }

        let mut left = budget as u64;
        while strands.strand_count() < at_least {
            let from = candidates.gone;
            let Some((_, strand)) = candidates.next(left, at_least - strands.strand_count()) else {
                return exhausted(format!("constraint screening produced only {}/{at_least} droplets", strands.strand_count()), budget);
            };
            left -= candidates.gone - from;
            if accept(&strand) {
                strands.push(strand);
                left = budget as u64;
            }
        }
        Ok(strands)
    }
}

impl DnaCodec for FountainCodec {
    fn name(&self) -> &str {
        "dna-fountain"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        self.encode_accepted(data, 0, 0, |_| true)
    }

    /// With the file's size known, as it is for every stored file, the
    /// segment count follows from it. Without it (`original_size` 0) every
    /// count the droplets could determine is tried, and one is accepted only
    /// if the file it gives has that many segments and every spare droplet
    /// agrees with it.
    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        if strands.strands.is_empty() {
            return Err(DnaError::DecodingError("no strands to decode".into()));
        }

        let segment_size = self.segment_size_of(&strands.strands[0])?;
        if strands.original_size > 0 {
            return self.decode_sized(strands, segment_size, true);
        }

        for num_segments in 1..=strands.strand_count() {
            for legacy_raw in [false, true] {
                let Ok(data) = self.decode_droplets(strands, num_segments, segment_size, legacy_raw, false) else { continue };
                if self.segment_count(data.len()) == num_segments
                    && self.agrees_with_every_droplet(&data, strands, segment_size, legacy_raw)
                {
                    return Ok(data);
                }
            }
        }

        Err(DnaError::DecodingError(
            "fountain decoder failed: could not reconstruct data with any segment count".into(),
        ))
    }

    /// The droplets as they are, and without those the others show to be
    /// wrong. Where half of them are, the right ones look wrong.
    fn decode_right(&self, strands: &StrandCollection, many: bool, is_right: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        if strands.original_size == 0 {
            return self.decode(strands).ok().filter(|file| is_right(file));
        }
        let segment_size = self.segment_size_of(strands.strands.first()?).ok()?;
        let as_they_are = self.decode_sized(strands, segment_size, false).ok().filter(|file| is_right(file));
        let to_spare = strands.strand_count().saturating_sub(self.segment_count(strands.original_size));
        as_they_are.or_else(|| if many && to_spare > Self::FEW_TO_SPARE { None } else { self.decode_told_apart(strands, segment_size, many, is_right) })
    }

    /// Every droplet is an 8-byte seed and one segment, 4 bases to a byte.
    fn strand_length(&self, _data_len: usize, _number: usize) -> Option<usize> {
        Some(4 * (8 + self.config.segment_size))
    }

    /// Any droplets that together hold every segment will do.
    fn strands_needed(&self, data_len: usize, written: usize) -> usize {
        self.segment_count(data_len).min(written)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes_to_nucleotides(data: &[u8]) -> Vec<Nucleotide> {
        DnaStrand::from_packed_bytes(data).bases().to_vec()
    }

    /// Gauss-Jordan elimination over every segment, one flag to a
    /// coefficient: what [`FountainCodec::solve`] replaced.
    fn plain_elimination(
        droplets: &[Droplet],
        num_segments: usize,
        segment_size: usize,
    ) -> Result<Vec<Vec<u8>>, DnaError> {
        let mut rows: Vec<(Vec<bool>, Vec<u8>)> = droplets
            .iter()
            .map(|droplet| {
                let mut coefficients = vec![false; num_segments];
                droplet.segments.for_each(|index| coefficients[index] = true);
                (coefficients, droplet.data[..segment_size].to_vec())
            })
            .collect();
        let mut pivot_rows = vec![None; num_segments];
        let mut next_row = 0;

        for (column, pivot_row) in pivot_rows.iter_mut().enumerate() {
            let Some(pivot) = (next_row..rows.len()).find(|&row| rows[row].0[column]) else {
                continue;
            };
            rows.swap(next_row, pivot);

            for row in 0..rows.len() {
                if row == next_row || !rows[row].0[column] {
                    continue;
                }
                let pivot_coefficients = rows[next_row].0.clone();
                let pivot_data = rows[next_row].1.clone();
                for (coefficient, pivot_coefficient) in rows[row].0[column..]
                    .iter_mut()
                    .zip(&pivot_coefficients[column..])
                {
                    *coefficient ^= *pivot_coefficient;
                }
                for (value, pivot_value) in rows[row].1.iter_mut().zip(&pivot_data) {
                    *value ^= *pivot_value;
                }
            }

            *pivot_row = Some(next_row);
            next_row += 1;
        }

        if pivot_rows.iter().any(Option::is_none) {
            return Err(DnaError::DecodingError(format!(
                "fountain equations are rank deficient: rank {}/{}; generate or retain more droplets",
                next_row, num_segments
            )));
        }

        Ok(pivot_rows
            .into_iter()
            .map(|row| rows[row.unwrap()].1.clone())
            .collect())
    }

    /// Droplets with and without enough equations, for one segment up to
    /// files where peeling leaves more than 64 to elimination.
    #[test]
    fn peeling_then_elimination_solves_what_plain_elimination_does() {
        let mut rng = StableRng::seed_from_u64(12);
        let (mut solved, mut deficient) = (0, 0);
        for case in 0..300 {
            let num_segments = if case % 30 == 0 { 400 } else { rng.gen_range(1..40) };
            let segments: Vec<Vec<u8>> = (0..num_segments).map(|_| (0..3).map(|_| rng.gen_u8()).collect()).collect();
            let count = num_segments * rng.gen_range(10..18) / 10 + 1;
            // Every other set has no droplet of one segment, so that
            // peeling cannot begin.
            let droplets: Vec<Droplet> = (0u64..)
                .map(|k| k + 10_000 * case)
                .map(|seed| (seed, segments_of(seed, num_segments)))
                .filter(|(_, indices)| case % 2 == 0 || num_segments < 3 || indices.len() > 1)
                .map(|(_, indices)| Droplet { data: FountainCodec::xor_segments(&segments, &indices), segments: Equation::new(&indices, num_segments) })
                .take(count)
                .collect();
            let result = FountainCodec::solve(&droplets, num_segments, 3);
            assert_eq!(result, plain_elimination(&droplets, num_segments, 3), "case {case}");
            match result {
                Ok(values) => {
                    assert_eq!(values, segments);
                    solved += 1;
                }
                Err(_) => deficient += 1,
            }
        }
        assert!(solved > 50 && deficient > 50, "{solved} solved, {deficient} deficient");
    }

    /// Segments are drawn by a partial shuffle that keeps only the places
    /// it wrote to; the shuffle of the whole list picks the same ones.
    #[test]
    fn segments_are_those_of_a_full_shuffle() {
        for num_segments in [1usize, 2, 5, 100, 3_000] {
            for degree in [1, 2, 3, 10, 54, 55, 1_500, 4_000] {
                for seed in 0..20 {
                    let (mut a, mut b) = (StableRng::seed_from_u64(seed), StableRng::seed_from_u64(seed));
                    let mut all: Vec<usize> = (0..num_segments).collect();
                    let d = degree.min(num_segments);
                    for i in 0..d {
                        let j = a.gen_range(i..num_segments);
                        all.swap(i, j);
                    }
                    all.truncate(d);
                    assert_eq!(draw_segments(&mut b, num_segments, degree), all);
                    assert_eq!(a.next_u64(), b.next_u64());
                }
            }
        }
    }

    /// FNV-1a over `bytes`, folded into `hash`.
    fn fnv(hash: u64, bytes: &[u8]) -> u64 {
        bytes.iter().fold(hash, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
    }
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

    fn strands_digest(strands: &[DnaStrand]) -> u64 {
        strands.iter().fold(FNV_OFFSET, |h, s| {
            fnv(fnv(h, &s.bases().iter().map(|n| n.to_bits()).collect::<Vec<u8>>()), b"|")
        })
    }

    /// The droplets a seed makes are rebuilt from it when a file is read, so
    /// they must never change: these digests were recorded from the rand 0.8
    /// encoder that wrote the archives in existing pools.
    #[test]
    fn encoding_is_pinned_to_what_existing_archives_hold() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8).collect();
        let codec = FountainCodec::new(FountainConfig::default());
        let strands = codec.encode(&data).unwrap().strands;
        assert_eq!(strands.len(), 95);
        assert_eq!(strands_digest(&strands), 0x163c_5da2_e465_3aed);
        let batch = codec.encode_batch(&data, 7, 40).unwrap();
        assert_eq!(batch.next_seed, 18_226);
        assert_eq!(strands_digest(&batch.strands.strands), 0xe644_45b6_e944_43c3);
    }

    /// A file over [`FountainCodec::ACCOUNT_SEGMENTS`], recorded from the
    /// encoder that tried one seed after another.
    #[test]
    fn the_encoding_of_a_large_file_is_pinned() {
        let codec = FountainCodec::new(FountainConfig::default());
        let encoded = codec.encode_accepted(&random_bytes(40_000, 9), 0, 2, |_| true).unwrap();
        assert_eq!((encoded.strand_count(), strands_digest(&encoded.strands)), (3_752, 0x1d0e_43cf_3661_0fa4));
    }

    /// Every seed tried in turn, each sum taken over all its segments.
    #[test]
    fn droplets_come_in_the_order_of_their_seeds() {
        for (config, size) in [
            (FountainConfig::default(), 9_000),
            (FountainConfig { segment_size: 5, ..FountainConfig::unscreened() }, 7_000),
            (FountainConfig { overhead: 1.05, max_screening_attempts: 10_000, seed: u64::MAX - 1_000, ..FountainConfig::high_density() }, 12_000),
        ] {
            let (codec, data) = (FountainCodec::new(config.clone()), random_bytes(size, 4));
            let source = codec.source(&data).unwrap();
            let validator = ConstraintValidator::new(config.constraint_config.clone());
            let mut seed = config.seed;
            let mut next = || loop {
                let indices = segments_of(seed, source.segments.len());
                let strand = FountainCodec::droplet_to_strand(seed, &FountainCodec::xor_segments(&source.segments, &indices));
                seed = seed.wrapping_add(1);
                if !config.screen_constraints || validator.is_valid(&strand) {
                    return (strand, seed);
                }
            };
            let count = codec.base_droplets(size);
            let expected: Vec<(DnaStrand, u64)> = (0..count + 3).map(|_| next()).collect();
            let encoded = codec.encode_accepted(&data, 0, 0, |_| true).unwrap();
            assert!(encoded.strands[..count].iter().eq(expected[..count].iter().map(|(strand, _)| strand)));
            let first = codec.encode_batch(&data, config.seed, count).unwrap();
            assert_eq!(first.next_seed, expected[count - 1].1);
            let more = codec.encode_batch(&data, first.next_seed, 3).unwrap();
            assert!(more.strands.strands.iter().eq(expected[count..].iter().map(|(strand, _)| strand)));
        }
    }

    /// Wrong droplets cost a file hardly more than lost ones, without any
    /// parity and without a hash to go by.
    #[test]
    fn a_file_is_read_although_some_droplets_are_wrong() {
        let codec = FountainCodec::new(FountainConfig::default());
        let mut rng = StableRng::seed_from_u64(31);
        for (size, most_wrong) in [(300, 5), (1_000, 12), (5_000, 40), (20_000, 120)] {
            let data = random_bytes(size, 6);
            let encoded = codec.encode_accepted(&data, 0, 2, |_| true).unwrap();
            let (mut without, mut read) = (0, 0);
            for case in 0..40 {
                let mut wrong: Vec<usize> = (0..rng.gen_range(1..most_wrong)).map(|_| rng.gen_range(0..encoded.strand_count())).collect();
                wrong.sort_unstable();
                wrong.dedup();
                let (mut lost, mut damaged) = (encoded.clone(), encoded.clone());
                for &i in wrong.iter().rev() {
                    lost.strands.remove(i);
                    // Its seed, a few bases of its payload, or all of it.
                    let few = rng.gen_range(32..90);
                    let places = [0..32, few..few + 6, 32..96][(case + i) % 3].clone();
                    let mut bases = damaged.strands[i].bases().to_vec();
                    bases[places].iter_mut().for_each(|base| *base = Nucleotide::ALL[rng.gen_range(0..4)]);
                    damaged.strands[i] = DnaStrand::new(bases);
                }
                let right = |strands: &StrandCollection| codec.decode(strands).is_ok_and(|read| read == data);
                without += usize::from(right(&lost));
                read += usize::from(right(&damaged));
            }
            println!("{size} bytes: {read} read of the {without} that decode without the wrong droplets");
            assert!(without > 20 && read * 10 >= without * 8, "{size} bytes: {read} of {without}");
        }
    }

    /// The errors of a droplet have 128 bits, so no more wrong ones than that
    /// can be told at once. They can a portion at a time, if the first droplets
    /// are the likeliest to be right: a file of 20 KB with 160 of them, a
    /// quarter wrong in one base, where two are often wrong in the same.
    #[test]
    fn more_wrong_droplets_than_a_droplet_has_bits_are_told() {
        let codec = FountainCodec::new(FountainConfig::default());
        let mut rng = StableRng::seed_from_u64(32);
        let data = random_bytes(20_000, 7);
        let encoded = codec.encode_accepted(&data, 0, 2, |_| true).unwrap();
        let count = encoded.strand_count();
        let mut read = 0;
        for _ in 0..10 {
            let mut strands = encoded.clone();
            for wrong in 0..160 {
                // One in fifteen among the first two thirds.
                let place = if wrong % 15 == 0 { rng.gen_range(0..2 * count / 3) } else { rng.gen_range(2 * count / 3..count) };
                let mut bases = strands.strands[place].bases().to_vec();
                let one = rng.gen_range(32..96);
                let places = if wrong % 4 == 0 { one..one + 1 } else { 32..96 };
                bases[places].iter_mut().for_each(|base| *base = Nucleotide::ALL[rng.gen_range(0..4)]);
                strands.strands[place] = DnaStrand::new(bases);
            }
            read += usize::from(codec.decode_right(&strands, false, &|read| read == data).is_some());
        }
        assert!(read >= 9, "{read} of 10");
    }

    /// Where most of the droplets a check is made of are wrong, the right ones
    /// look wrong. What the droplets give as they are is tried as well.
    #[test]
    fn a_file_is_read_although_its_right_droplets_look_wrong() {
        let codec = FountainCodec::new(FountainConfig::default());
        let mut rng = StableRng::seed_from_u64(8);
        let (mut read, mut only_as_they_are, mut only_told_apart) = ([0, 0], 0, 0);
        for case in 0..600 {
            let size = rng.gen_range(30..301);
            let (data, other) = (random_bytes(size, case), random_bytes(size, case + 1_000));
            let mut strands = codec.encode_accepted(&data, 0, 2, |_| true).unwrap();
            // Some droplets are of another file or random: the last ones, which
            // are used last, or the first.
            let of_other = codec.encode_accepted(&other, 0, 2, |_| true).unwrap().strands;
            let (count, wrong) = (strands.strand_count(), rng.gen_range(1..strands.strand_count() / 2));
            let places = if case % 4 < 2 { count - wrong..count } else { 0..wrong };
            for (i, strand) in strands.strands.iter_mut().enumerate().filter(|(i, _)| places.contains(i)) {
                match of_other.get(i) {
                    Some(other) if case % 2 == 0 => *strand = other.clone(),
                    _ => *strand = DnaStrand::new((0..strand.len()).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect()),
                }
            }
            let is_right = |tell_wrong_ones| codec.decode_sized(&strands, 16, tell_wrong_ones).is_ok_and(|read| read == data);
            let (as_they_are, told_apart) = (is_right(false), is_right(true));
            for many in [false, true] {
                let found = codec.decode_right(&strands, many, &|read| read == data).is_some();
                assert!(found || !(as_they_are || told_apart), "case {case}: {size} bytes");
                read[usize::from(many)] += usize::from(found);
            }
            only_as_they_are += usize::from(as_they_are && !told_apart);
            only_told_apart += usize::from(told_apart && !as_they_are);
        }
        // Where half of them are wrong, the wrong ones can be the majority and
        // agree. The files that were read before are.
        println!("{read:?} files are read, {only_as_they_are} only from the droplets as they are, {only_told_apart} only without those that look wrong");
        assert!(read[0] >= 263 && read[1] >= 263 && only_told_apart > 0, "{read:?} read, {only_told_apart} say little");
    }

    /// Looking at the bases before a strand early leaves out only droplets
    /// that are refused with them.
    #[test]
    fn a_strand_between_primers_is_the_first_that_passes_with_them() {
        let codec = FountainCodec::new(FountainConfig::default());
        let (before, after) = (DnaStrand::from_str("GGACAGGAGACGATCCGAGA").unwrap(), DnaStrand::from_str("TTCAAGTCGCTCATCCGGCG").unwrap());
        let validator = ConstraintValidator::new(ConstraintConfig::default());
        for size in [1, 300, 4_000] {
            let data = random_bytes(size, 5);
            let whole = |strand: &DnaStrand| DnaStrand::new([before.bases(), strand.bases(), after.bases()].concat());
            let expected = codec.encode_accepted(&data, 40, 2, |strand| validator.is_valid(&whole(strand))).unwrap();
            assert_eq!(codec.encode_between(&before, &after, &data, 40, 2).unwrap(), expected);
        }
    }

    #[test]
    fn places_are_drawn_as_a_shuffle_draws_them() {
        for num_segments in [40, 1_000, 5_000] {
            let mut places = Places::new(num_segments);
            for (seed, degree) in [MANY_SEGMENTS, num_segments / 9, num_segments / 2, num_segments].into_iter().enumerate() {
                let rng = StableRng::seed_from_u64(seed as u64);
                let mut drawn = Vec::new();
                places.draw(rng.clone(), degree, |segment| drawn.push(segment));
                assert_eq!(drawn, draw_segments(&mut rng.clone(), num_segments, degree));
                assert!(places.at.iter().zip(0..).all(|(&at, number)| at == number), "put back after {degree} of {num_segments}");
            }
        }
    }

    fn random_bytes(size: usize, seed: u64) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(seed);
        (0..size).map(|_| rng.gen_u8()).collect()
    }

    /// `count` droplets chosen at random out of `encoded` left out.
    fn without_random(encoded: &StrandCollection, count: usize, rng: &mut StableRng) -> StrandCollection {
        let mut left = encoded.clone();
        for _ in 0..count {
            left.strands.remove(rng.gen_range(0..left.strands.len()));
        }
        left
    }

    /// Before the encoder checked its equations, the 3 droplets over the 2
    /// segments of a stored 16-byte file did not decode for 227 files in
    /// 1,000, and the 11 of a 100-byte file for 270.
    #[test]
    fn a_clean_read_of_a_small_file_always_decodes() {
        let codec = FountainCodec::default_codec();
        for size in (1..=40).chain([99, 100, 101, 250, 300, 500, 1_000, 2_000]) {
            for seed in 0..4 {
                let data = random_bytes(size, 1_000 * size as u64 + seed);
                let encoded = codec.encode(&data).unwrap();
                assert_eq!(codec.decode(&encoded).as_ref(), Ok(&data), "{size} bytes, seed {seed}");
            }
        }
    }

    #[test]
    fn the_promised_droplets_can_be_lost() {
        let patient = |config| FountainCodec::new(FountainConfig { max_screening_attempts: 10_000, ..config });
        let default = FountainCodec::default_codec();
        let dense = patient(FountainConfig::high_density());
        let resilient = patient(FountainConfig::high_resilience());
        for codec in [&default, &dense, &resilient] {
            for size in [1, 12, 13, 16, 50, 100, 200] {
                let data = random_bytes(size, size as u64);
                let one = codec.encode_accepted(&data, 0, 1, |_| true).unwrap();
                for a in 0..one.strands.len() {
                    let mut left = one.clone();
                    left.strands.remove(a);
                    assert_eq!(codec.decode(&left).as_ref(), Ok(&data), "{size} bytes without droplet {a}");
                }
                let encoded = codec.encode_accepted(&data, 0, 2, |_| true).unwrap();
                for a in 0..encoded.strands.len() {
                    for b in a + 1..encoded.strands.len() {
                        let mut left = encoded.clone();
                        left.strands.remove(b);
                        left.strands.remove(a);
                        assert_eq!(codec.decode(&left).as_ref(), Ok(&data), "{size} bytes without droplets {a} and {b}");
                    }
                }
            }
        }
        let mut rng = StableRng::seed_from_u64(3);
        for size in [500, 1_000, 3_000] {
            let data = random_bytes(size, size as u64);
            let encoded = default.encode_accepted(&data, 0, 2, |_| true).unwrap();
            for _ in 0..200 {
                assert_eq!(default.decode(&without_random(&encoded, 2, &mut rng)).as_ref(), Ok(&data), "{size} bytes");
            }
        }
        assert!(default.encode_accepted(b"x", 0, 3, |_| true).is_err());
    }

    /// Droplets are added after the ones the overhead asks for, which stay
    /// the first screened droplets of the seed stream.
    #[test]
    fn added_droplets_follow_the_ones_the_overhead_asks_for() {
        let codec = FountainCodec::default_codec();
        for size in [1, 30, 100, 400] {
            let data = random_bytes(size, size as u64);
            let base = codec.base_droplets(size);
            let batch = codec.encode_batch(&data, codec.config.seed, base).unwrap();
            for losses in 0..=2 {
                let encoded = codec.encode_accepted(&data, 0, losses, |_| true).unwrap();
                assert_eq!(encoded.strands[..base], batch.strands.strands[..]);
            }
        }
    }

    #[test]
    fn at_least_as_many_droplets_as_asked_for() {
        let codec = FountainCodec::default_codec();
        let data = random_bytes(60, 9);
        let plain = codec.encode(&data).unwrap();
        let more = codec.encode_accepted(&data, plain.strand_count() + 7, 0, |_| true).unwrap();
        assert_eq!(more.strand_count(), plain.strand_count() + 7);
        assert_eq!(more.strands[..plain.strand_count()], plain.strands[..]);
        assert_eq!(codec.encode_accepted(&data, 1, 0, |_| true).unwrap(), plain);
        assert_eq!(codec.decode(&more).unwrap(), data);
    }

    #[test]
    fn an_accept_that_refuses_everything_is_an_error_not_a_short_file() {
        let codec = FountainCodec::new(FountainConfig { max_screening_attempts: 50, ..FountainConfig::unscreened() });
        let err = codec.encode_accepted(b"some data", 0, 0, |_| false).unwrap_err();
        assert!(err.to_string().contains("only 0/2 droplets"), "{err}");
    }

    /// With the size unknown the segment count is found by trying them, and
    /// a count that solves into something else is not taken for the file.
    #[test]
    fn the_file_decodes_without_its_size() {
        let codec = FountainCodec::default_codec();
        for size in [1, 13, 100, 400] {
            let data = random_bytes(size, 70 + size as u64);
            let mut encoded = codec.encode(&data).unwrap();
            encoded.original_size = 0;
            assert_eq!(codec.decode(&encoded).as_ref(), Ok(&data), "{size} bytes");
        }
    }

    #[test]
    fn a_size_the_droplets_could_not_hold_is_refused_at_once() {
        let codec = FountainCodec::default_codec();
        let mut encoded = codec.encode(&random_bytes(100, 1)).unwrap();
        encoded.original_size = 40_000_000;
        let err = codec.decode(&encoded).unwrap_err().to_string();
        assert!(err.contains("droplets for 2500001 segments"), "{err}");
    }

    #[test]
    fn too_few_droplets_are_an_error_not_other_bytes() {
        let codec = FountainCodec::default_codec();
        for size in 13..60 {
            let data = random_bytes(size, 5 + size as u64);
            let mut encoded = codec.encode(&data).unwrap();
            encoded.strands.truncate(codec.segment_count(size) - 1);
            let err = codec.decode(&encoded).unwrap_err().to_string();
            assert!(err.contains("rank deficient"), "{size} bytes: {err}");
        }
    }

    #[test]
    fn test_segment_data() {
        let data = vec![1, 2, 3, 4, 5];
        let segments = FountainCodec::segment_data(&data, 3);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0], vec![1, 2, 3]);
        assert_eq!(segments[1], vec![4, 5, 0]); // Padded
    }

    #[test]
    fn test_xor_segments() {
        let segments = vec![vec![0xFF, 0x00], vec![0x0F, 0xF0], vec![0xAA, 0x55]];

        // XOR first two: 0xFF^0x0F=0xF0, 0x00^0xF0=0xF0
        let result = FountainCodec::xor_segments(&segments, &[0, 1]);
        assert_eq!(result, vec![0xF0, 0xF0]);

        // XOR all three
        let result = FountainCodec::xor_segments(&segments, &[0, 1, 2]);
        assert_eq!(result, vec![0xF0 ^ 0xAA, 0xF0 ^ 0x55]);
    }

    #[test]
    fn test_bytes_nucleotides_roundtrip() {
        let data = vec![0x00, 0xFF, 0xAA, 0x55, 42, 137];
        let nucs = bytes_to_nucleotides(&data);
        let decoded = FountainCodec::nucleotides_to_bytes(&nucs).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_decode_simple() {
        let codec = FountainCodec::new(FountainConfig {
            segment_size: 4,
            overhead: 2.0,  // High overhead for reliable test
            max_screening_attempts: 100,
            screen_constraints: false,
            constraint_config: ConstraintConfig::relaxed(),
            seed: 42,
        });

        let data = b"Hello, DNA Fountain!";
        let encoded = codec.encode(data).unwrap();
        assert!(!encoded.strands.is_empty());

        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data.to_vec());
    }

    #[test]
    fn test_encode_decode_binary() {
        let codec = FountainCodec::new(FountainConfig {
            segment_size: 4,
            overhead: 3.0,  // Higher overhead for larger data
            max_screening_attempts: 100,
            screen_constraints: false,
            constraint_config: ConstraintConfig::relaxed(),
            seed: 42,
        });

        // Binary data with all byte values 0-31
        let data: Vec<u8> = (0..32).collect();
        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_droplet_strand_roundtrip() {
        let data = [0xDE, 0xAD, 0xBE, 0xEF];

        let strand = FountainCodec::droplet_to_strand(12345, &data);
        let recovered =
            FountainCodec::strand_to_droplet(&strand, 10, 4, false).unwrap();

        assert_eq!(FountainCodec::strand_seed(&strand, false).unwrap(), 12345);
        assert_eq!(recovered.data, data);
    }

    #[test]
    fn test_density() {
        let codec = FountainCodec::new(FountainConfig::unscreened());
        let data: Vec<u8> = (0..100).collect(); // varied byte values

        let encoded = codec.encode(&data).unwrap();
        let bpn = encoded.bits_per_nucleotide();

        // Fountain should achieve reasonable density
        assert!(
            bpn > 0.5,
            "bits_per_nucleotide {} too low",
            bpn
        );
    }

    #[test]
    fn test_screened_roundtrip_accepts_arbitrary_binary() {
        let codec = FountainCodec::default_codec();
        let data: Vec<u8> = (0..=255).collect();
        let encoded = codec.encode(&data).unwrap();
        let validator = ConstraintValidator::default_validator();

        assert!(encoded.strands.iter().all(|strand| validator.is_valid(strand)));
        assert_eq!(codec.decode(&encoded).unwrap(), data);
    }

    #[test]
    fn test_rateless_batches_continue_without_repeating_seeds() {
        let codec = FountainCodec::default_codec();
        let data = vec![0xA5; 128];
        let first = codec.encode_batch(&data, codec.config.seed, 12).unwrap();
        let second = codec.encode_batch(&data, first.next_seed, 12).unwrap();
        let first_seeds: Vec<u64> = first
            .strands
            .strands
            .iter()
            .map(|strand| FountainCodec::strand_seed(strand, false).unwrap())
            .collect();
        let second_seeds: Vec<u64> = second
            .strands
            .strands
            .iter()
            .map(|strand| FountainCodec::strand_seed(strand, false).unwrap())
            .collect();
        assert!(first_seeds.iter().all(|seed| !second_seeds.contains(seed)));

        let mut combined = first.strands;
        combined.strands.extend(second.strands.strands);
        assert_eq!(codec.decode(&combined).unwrap(), data);
    }

    #[test]
    fn test_full_rank_subset_recovers_after_droplet_loss() {
        let codec = FountainCodec::new(FountainConfig::high_resilience());
        let data: Vec<u8> = (0..192).map(|value| (value * 37) as u8).collect();
        let mut encoded = codec.encode(&data).unwrap();
        encoded.strands = encoded
            .strands
            .into_iter()
            .enumerate()
            .filter_map(|(index, strand)| (index % 5 != 0).then_some(strand))
            .collect();

        assert_eq!(codec.decode(&encoded).unwrap(), data);
    }

    /// The droplets of a file written before v0.1.27 are looked at for wrong ones
    /// as well, up to as many as those of any other.
    #[test]
    fn wrong_droplets_of_a_file_written_without_whitening_are_told() {
        let codec = FountainCodec::new(FountainConfig::default());
        let data = random_bytes(45_000, 12);
        let mut payload = (data.len() as u32).to_be_bytes().to_vec();
        payload.extend_from_slice(&data);
        let segments = FountainCodec::segment_data(&payload, 16);
        let mut rng = StableRng::seed_from_u64(5);
        let mut strands = StrandCollection::new(data.len());
        for i in 0..2 * segments.len() as u64 {
            let seed = 42 + 1_000 * i;
            let mut draw = StableRng::seed_from_u64(seed);
            let degree = sample_degree(&mut draw, segments.len());
            let mut bytes = seed.to_be_bytes().to_vec();
            bytes.extend(FountainCodec::xor_segments(&segments, &select_segments(&mut draw, segments.len(), degree)));
            // One in a hundred is wrong from some byte on.
            if i % 100 == 7 {
                let from = rng.gen_range(8..20);
                bytes[from..].iter_mut().for_each(|byte| *byte = rng.gen_u8());
            }
            strands.push(DnaStrand::from_packed_bytes(&bytes));
        }
        assert!(strands.strand_count() > 4_096);
        let read = |many| codec.decode_right(&strands, many, &|read| read == data);
        assert!(read(false).is_some());
    }

    #[test]
    fn test_legacy_raw_fountain_strands_still_decode() {
        let config = FountainConfig {
            segment_size: 8,
            overhead: 3.0,
            ..FountainConfig::unscreened()
        };
        let codec = FountainCodec::new(config.clone());
        let data = b"legacy fountain representation".to_vec();
        let mut payload = (data.len() as u32).to_be_bytes().to_vec();
        payload.extend_from_slice(&data);
        let segments = FountainCodec::segment_data(&payload, config.segment_size);
        let mut collection = StrandCollection::new(data.len());

        for seed in config.seed..config.seed + (segments.len() * 3) as u64 {
            let mut rng = StableRng::seed_from_u64(seed);
            let degree = sample_degree(&mut rng, segments.len());
            let indices = select_segments(&mut rng, segments.len(), degree);
            let mut bases = bytes_to_nucleotides(&seed.to_be_bytes());
            bases.extend(bytes_to_nucleotides(
                &FountainCodec::xor_segments(&segments, &indices),
            ));
            collection.push(DnaStrand::new(bases));
        }

        assert_eq!(codec.decode(&collection).unwrap(), data);
    }

    #[test]
    fn test_empty_input_error() {
        let codec = FountainCodec::default_codec();
        assert!(codec.encode(b"").is_err());
    }

    #[test]
    fn test_degree_distribution() {
        // Verify degree distribution produces valid degrees
        let mut rng = StableRng::seed_from_u64(42);
        let num_segments = 10;

        for _ in 0..100 {
            let degree = sample_degree(&mut rng, num_segments);
            assert!(degree >= 1 && degree <= num_segments);
        }
    }

    #[test]
    fn test_select_segments_valid() {
        let mut rng = StableRng::seed_from_u64(42);
        let num_segments = 10;

        for _ in 0..100 {
            let degree = sample_degree(&mut rng, num_segments);
            let indices = select_segments(&mut rng, num_segments, degree);

            assert_eq!(indices.len(), degree);
            // All indices should be in range
            for &idx in &indices {
                assert!(idx < num_segments);
            }
            // No duplicates (sorted, so check adjacent)
            for i in 1..indices.len() {
                assert!(indices[i] > indices[i - 1], "duplicate index");
            }
        }
    }
}
