//! # Reed-Solomon Error Correction for DNA Storage
//!
//! Implements Reed-Solomon codes over GF(256) as the **outer code** layer
//! for DNA storage. RS codes operate across strands, adding parity strands
//! that can recover from strand-level erasures (dropout) and corruptions.
//!
//! ## How it works
//!
//! 1. Organize data strands into blocks
//! 2. For each byte position across strands, compute RS parity symbols
//! 3. Store parity as additional strands
//! 4. On decode, use parity to recover missing/corrupted strands
//!
//! ## Capabilities
//!
//! With `t` parity strands per block, decoding is combined error and
//! erasure decoding (see `decode_stripe`):
//! - Can recover up to `t` erased (known-missing) strands
//! - Can correct up to `t/2` errors at each byte position, blindly -- the
//!   caller never has to say which strands are wrong
//! - The two combine: `2 * errors + erasures <= t`
//! - Can mostly correct up to `t - erasures - 1` strands that are wrong
//!   throughout, because the same ones are then wrong at every position.
//!   Mostly, because it takes errors that are independent of each other, and
//!   those of strands that changed places are not

use nucle_codec::base::DnaError;
use nucle_codec::stable_rng::StableRng;
use thiserror::Error;

/// Errors specific to Reed-Solomon encoding/decoding.
#[derive(Debug, Error)]
pub enum RsError {
    #[error("too many errors to correct: {errors} errors with {parity} parity symbols")]
    TooManyErrors { errors: usize, parity: usize },

    #[error("block size mismatch: expected {expected}, got {actual}")]
    BlockSizeMismatch { expected: usize, actual: usize },

    #[error("a Reed-Solomon stripe holds {MAX_BLOCK_SYMBOLS} strands, so it can have at most {MAX_PARITY} parity strands, not {0}")]
    TooMuchParity(usize),

    #[error("codec error: {0}")]
    CodecError(#[from] DnaError),
}

// ---------------------------------------------------------------------------
// GF(256) Arithmetic — the finite field underlying Reed-Solomon
// ---------------------------------------------------------------------------

/// Powers of the field's generator, 2, twice over so that the sum of two
/// logarithms needs no reduction, and each element's logarithm (0 has none).
struct Tables {
    exp: [u8; 510],
    log: [u8; 256],
}

static TABLES: Tables = Tables::new();

impl Tables {
    const fn new() -> Self {
        let mut tables = Self { exp: [0; 510], log: [0; 256] };
        let mut power = 1u16;
        let mut i = 0;
        while i < 255 {
            tables.exp[i] = power as u8;
            tables.exp[i + 255] = power as u8;
            tables.log[power as usize] = i as u8;
            power <<= 1;
            if power & 0x100 != 0 {
                power ^= GF256::PRIMITIVE_POLY;
            }
            i += 1;
        }
        tables
    }
}

/// Galois Field GF(256) arithmetic.
///
/// All RS operations happen in this field. The irreducible polynomial
/// is x^8 + x^4 + x^3 + x^2 + 1 (0x11D), which is standard for
/// RS codes used in QR codes, DVDs, and now DNA storage.
pub struct GF256;

impl GF256 {
    /// Irreducible polynomial for GF(256): x^8 + x^4 + x^3 + x^2 + 1
    const PRIMITIVE_POLY: u16 = 0x11D;

    /// Addition in GF(256) is XOR.
    pub fn add(a: u8, b: u8) -> u8 {
        a ^ b
    }

    /// Subtraction in GF(256) is also XOR (same as addition).
    pub fn sub(a: u8, b: u8) -> u8 {
        a ^ b
    }

    /// Multiplication in GF(256), by adding logarithms.
    pub fn mul(a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            return 0;
        }
        TABLES.exp[Self::log(a) + Self::log(b)]
    }

    /// The power of 2 that nonzero `a` is.
    fn log(a: u8) -> usize {
        usize::from(TABLES.log[usize::from(a)])
    }

    /// Multiplicative inverse in GF(256).
    /// Returns 0 for input 0 (undefined, but safe default).
    pub fn inv(a: u8) -> u8 {
        if a == 0 {
            return 0;
        }
        TABLES.exp[255 - Self::log(a)]
    }

    /// Division in GF(256): a / b = a * b^(-1).
    pub fn div(a: u8, b: u8) -> u8 {
        if b == 0 {
            panic!("division by zero in GF(256)");
        }
        Self::mul(a, Self::inv(b))
    }

    /// Exponentiation in GF(256) using square-and-multiply.
    pub fn pow(base: u8, exp: u32) -> u8 {
        if exp == 0 {
            return 1;
        }
        let mut result: u8 = 1;
        let mut b = base;
        let mut e = exp;
        while e > 0 {
            if e & 1 != 0 {
                result = Self::mul(result, b);
            }
            b = Self::mul(b, b);
            e >>= 1;
        }
        result
    }

    /// `row += factor * other`, symbol by symbol; `other` counts as zeros
    /// past its end.
    fn add_scaled(row: &mut [u8], factor: u8, other: &[u8]) {
        if factor == 0 {
            return;
        }
        let log = Self::log(factor);
        for (r, &v) in row.iter_mut().zip(other) {
            if v != 0 {
                *r ^= TABLES.exp[log + Self::log(v)];
            }
        }
    }

    /// For each point `x_i`, one over the product of `x_i - x_m` over every
    /// other point. The points must be distinct.
    fn inverse_gaps(points: &[u8]) -> Vec<u8> {
        points
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let log: usize = points.iter().enumerate().filter(|&(m, _)| m != i).map(|(_, &y)| Self::log(x ^ y)).sum();
                Self::inv(TABLES.exp[log % 255])
            })
            .collect()
    }

    /// How much the value at each of `points` counts for in the value at
    /// each of `targets`, for polynomials of degree below `points.len()`:
    /// Lagrange interpolation, once for a whole strand. No target may be
    /// one of the points.
    fn interpolation_weights(points: &[u8], targets: &[u8]) -> Vec<Vec<u8>> {
        if targets.is_empty() {
            return Vec::new();
        }
        let gaps = Self::inverse_gaps(points);
        targets
            .iter()
            .map(|&t| {
                let log: usize = points.iter().map(|&x| Self::log(t ^ x)).sum();
                let all = TABLES.exp[log % 255];
                points.iter().zip(&gaps).map(|(&x, &gap)| Self::mul(gap, Self::div(all, t ^ x))).collect()
            })
            .collect()
    }

    /// Solve the linear system `matrix * x = rhs` over GF(256) via
    /// Gauss-Jordan elimination with partial pivoting. `matrix` is `dim`
    /// square rows; returns `None` if the system is singular.
    pub fn solve_linear_system(mut matrix: Vec<Vec<u8>>, mut rhs: Vec<u8>) -> Option<Vec<u8>> {
        let dim = rhs.len();
        for col in 0..dim {
            let pivot = (col..dim).find(|&r| matrix[r][col] != 0)?;
            matrix.swap(col, pivot);
            rhs.swap(col, pivot);

            let inv = Self::inv(matrix[col][col]);
            for value in matrix[col].iter_mut().skip(col) {
                *value = Self::mul(*value, inv);
            }
            rhs[col] = Self::mul(rhs[col], inv);

            let pivot_row = matrix[col].clone();
            for r in 0..dim {
                if r != col && matrix[r][col] != 0 {
                    let factor = matrix[r][col];
                    for (value, pivot_value) in
                        matrix[r].iter_mut().zip(pivot_row.iter()).skip(col)
                    {
                        *value = Self::sub(*value, Self::mul(factor, *pivot_value));
                    }
                    rhs[r] = Self::sub(rhs[r], Self::mul(factor, rhs[col]));
                }
            }
        }
        Some(rhs)
    }
}

// ---------------------------------------------------------------------------
// Reed-Solomon Encoder
// ---------------------------------------------------------------------------

/// Configuration for the Reed-Solomon codec.
#[derive(Debug, Clone, Copy)]
pub struct RsConfig {
    /// Number of parity symbols (strands) per block.
    /// Higher = more redundancy = more error tolerance.
    pub parity_count: usize,
    /// Bases of a data strand packed into each GF(256) symbol when a
    /// strand's bases are the codeword (`crate::pipeline`). 1, one base per
    /// symbol, makes each parity strand four times the data strands'
    /// length, since a parity symbol takes 4 bases to write; 4 makes them
    /// the same length. Not used by [`ReedSolomon`] itself, which sees
    /// only bytes.
    pub bases_per_symbol: usize,
}

impl Default for RsConfig {
    fn default() -> Self {
        Self { parity_count: 4, bases_per_symbol: 1 }
    }
}

impl RsConfig {
    /// Create with specified parity count, one base per symbol.
    pub fn new(parity_count: usize) -> Self {
        Self { parity_count, bases_per_symbol: 1 }
    }

    /// The same parity, `bases` data-strand bases per symbol.
    pub fn with_bases_per_symbol(self, bases: usize) -> Self {
        Self { bases_per_symbol: bases.clamp(1, 4), ..self }
    }

    /// Maximum erasures this configuration can recover.
    pub fn max_erasures(&self) -> usize {
        self.parity_count
    }

    /// Maximum errors (unknown positions) this can correct.
    pub fn max_errors(&self) -> usize {
        self.parity_count / 2
    }
}

/// GF(256) has only 256 distinct field elements, so a single Reed-Solomon
/// block can address at most this many codeword positions (data + parity
/// strands combined) before the `x`-coordinates used for interpolation wrap
/// around and collide. Beyond this size, `encode_block`/`decode_block` split
/// the input into independent stripes, each within this limit.
const MAX_BLOCK_SYMBOLS: usize = 256;

/// The most parity strands a stripe can have beside its one data strand.
/// Past this the positions of the last ones wrap around to the first, and
/// what was encoded could not be decoded.
pub const MAX_PARITY: usize = MAX_BLOCK_SYMBOLS - 1;

/// Reed-Solomon encoder/decoder for DNA strand-level error correction.
pub struct ReedSolomon {
    config: RsConfig,
}

impl ReedSolomon {
    /// Create a new RS codec with the given configuration.
    pub fn new(config: RsConfig) -> Self {
        Self { config }
    }

    /// Create with default settings (4 parity symbols).
    pub fn default_codec() -> Self {
        Self::new(RsConfig::default())
    }

    /// Access configuration.
    pub fn config(&self) -> &RsConfig {
        &self.config
    }

    fn check_parity(&self) -> Result<(), RsError> {
        match self.config.parity_count {
            n if n > MAX_PARITY => Err(RsError::TooMuchParity(n)),
            _ => Ok(()),
        }
    }

    /// Parity strands [`Self::encode_block`] makes for that many data
    /// strands: a full set for every stripe.
    pub fn parity_strands_for(&self, data_strands: usize) -> usize {
        data_strands.div_ceil(self.data_per_stripe()) * self.config.parity_count
    }

    /// Maximum number of data strands a single stripe can hold for this
    /// codec's parity count, while staying within GF(256)'s 256 positions.
    pub fn data_per_stripe(&self) -> usize {
        MAX_BLOCK_SYMBOLS.saturating_sub(self.config.parity_count).max(1)
    }

    /// Encode a block of data strands, producing parity strands.
    ///
    /// Model: treat each byte position as an independent GF(256) polynomial.
    /// Data strands are evaluations of P(x) at x = 0, 1, ..., k-1.
    /// Parity strands are evaluations of P(x) at x = k, k+1, ..., k+n-1.
    ///
    /// Inputs larger than `MAX_BLOCK_SYMBOLS` minus the parity count are
    /// split into independent stripes, each producing its own full set of
    /// parity strands — otherwise `x`-coordinates beyond 255 would wrap
    /// around a `u8` and collide with earlier ones.
    pub fn encode_block(&self, data_strands: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, RsError> {
        if data_strands.is_empty() {
            return Ok(Vec::new());
        }
        self.check_parity()?;

        Ok(data_strands.chunks(self.data_per_stripe()).flat_map(|chunk| self.encode_stripe(chunk)).collect())
    }

    /// Every parity strand is a weighted sum of the data strands, with
    /// weights that depend only on how many strands there are, so they are
    /// worked out once and applied strand by strand. Shorter strands count
    /// as if padded with zeros to the longest.
    fn encode_stripe(&self, data_strands: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let strand_len = data_strands.iter().map(Vec::len).max().unwrap_or(0);
        let k = data_strands.len();
        let positions: Vec<u8> = (0..k + self.config.parity_count).map(|x| x as u8).collect();
        let (data, parity) = positions.split_at(k);
        GF256::interpolation_weights(data, parity)
            .iter()
            .map(|weights| {
                let mut row = vec![0u8; strand_len];
                for (&weight, strand) in weights.iter().zip(data_strands) {
                    GF256::add_scaled(&mut row, weight, strand);
                }
                row
            })
            .collect()
    }

    /// Decode a block, recovering missing strands from parity and
    /// correcting strands that arrived but are silently wrong.
    ///
    /// `parity` is `Option`-per-slot (not a dense, possibly-shorter list)
    /// so that a parity strand which failed to arrive keeps its true
    /// codeword position `k + j` -- collapsing it out of the list would
    /// shift every later parity strand onto the wrong evaluation point
    /// and corrupt the whole stripe's math, independent of how many
    /// strands are actually wrong.
    ///
    /// Mirrors the striping `encode_block` performs: `received` is split
    /// into the same-sized stripes, `parity` into groups of this codec's
    /// parity count per stripe, and each stripe is decoded independently.
    pub fn decode_block(
        &self,
        received: &[Option<Vec<u8>>],
        parity: &[Option<Vec<u8>>],
    ) -> Result<Vec<Vec<u8>>, RsError> {
        let mut result = Vec::with_capacity(received.len());
        for stripe in self.decode_stripes(received, parity) {
            result.extend(stripe?);
        }
        Ok(result)
    }

    /// [`Self::decode_block`] for each stripe on its own: one that cannot be
    /// corrected says nothing about the others.
    pub fn decode_stripes(&self, received: &[Option<Vec<u8>>], parity: &[Option<Vec<u8>>]) -> Vec<Result<Vec<Vec<u8>>, RsError>> {
        let n = self.config.parity_count;
        let mut parity_chunks = parity.chunks(n.max(1));
        received
            .chunks(self.data_per_stripe())
            .map(|data| {
                self.check_parity()?;
                if n == 0 {
                    let missing = data.iter().filter(|s| s.is_none()).count();
                    return data.iter().cloned().collect::<Option<_>>().ok_or(RsError::TooManyErrors { errors: missing, parity: 0 });
                }
                self.decode_stripe(data, parity_chunks.next().unwrap_or(&[]))
            })
            .collect()
    }

    /// Decode one stripe using combined error-and-erasure Reed-Solomon
    /// decoding: strands marked `None` are known erasures at their true
    /// codeword position; strands that are `Some` but silently wrong are
    /// corrected blindly (their position is never known in advance) -- this
    /// is what lets a strand whose consensus vote landed on a
    /// confident-but-wrong answer get fixed automatically, without a caller
    /// having to guess which strand that was.
    ///
    /// Every byte position is corrected on its own first, as long as
    /// `2*errors + erasures <= parity_count` there. If one is past that, the
    /// strands that are wrong at many positions are looked for at all of
    /// them together ([`wrong_strands`]) and taken for erasures: that finds
    /// up to `parity_count - erasures - 1` of them, near twice as many, if
    /// their errors are independent. If not, the result can be another
    /// codeword. The caller has to hold it to a hash, as it has to past half
    /// the parity in any case.
    pub(crate) fn decode_stripe(&self, received: &[Option<Vec<u8>>], parity: &[Option<Vec<u8>>]) -> Result<Vec<Vec<u8>>, RsError> {
        let word = Word::new(received, parity, self.config.parity_count)?;
        let failure = match word.correct() {
            Ok(corrected) => return Ok(corrected.strands),
            Err(e) => e,
        };
        let damaged = word.damaged_positions();
        let k = received.len();
        for wrong in wrong_strands(&word.syndromes, &word.points, &damaged) {
            let (mut received, mut parity) = (received.to_vec(), parity.to_vec());
            for &point in &wrong {
                let i = usize::from(point);
                *if i < k { &mut received[i] } else { &mut parity[i - k] } = None;
            }
            let Ok(word) = Word::new(&received, &parity, self.config.parity_count) else { continue };
            // What the word says beyond what it took to find the strands
            // must be more than chance would have it.
            match word.correct() {
                Ok(corrected) if corrected.spare_at(&damaged) >= wrong.len() + TRUSTED_SPARE => return Ok(corrected.strands),
                _ => {}
            }
        }
        Err(failure)
    }

    /// One stripe with every byte position corrected on its own, or `None` if
    /// one of them is past correction. For a caller that tries which strands
    /// to leave out.
    pub(crate) fn correct_stripe(&self, received: &[Option<Vec<u8>>], parity: &[Option<Vec<u8>>]) -> Option<Corrected> {
        Word::new(received, parity, self.config.parity_count).ok()?.correct().ok()
    }
}

/// Unused syndromes that make a correction trusted: a wrong one would pass by
/// chance once in 256 to this power.
pub(crate) const TRUSTED_SPARE: usize = 4;

/// A stripe that was corrected.
pub(crate) struct Corrected {
    /// The data strands.
    pub strands: Vec<Vec<u8>>,
    /// For each byte position, the syndromes that were not needed to find
    /// its errors, and that agree with them.
    spare: Vec<usize>,
}

impl Corrected {
    /// How many syndromes speak for this correction and could have spoken
    /// against it, at these positions.
    fn spare_at(&self, positions: &[usize]) -> usize {
        positions.iter().map(|&pos| self.spare[pos]).sum()
    }

    /// [`Self::spare_at`] every position.
    pub fn spare(&self) -> usize {
        self.spare.iter().sum()
    }
}

/// The strands of a stripe that arrived, and what they say about each other.
///
/// The syndromes are sums that are zero wherever those strands agree.
/// Undamaged strands need nothing more, and only the byte positions with a
/// nonzero syndrome go through [`find_errors`].
struct Word<'a> {
    received: &'a [Option<Vec<u8>>],
    parity_count: usize,
    points: Vec<u8>,
    gaps: Vec<u8>,
    rows: Vec<Vec<u8>>,
    /// By syndrome, then by position.
    syndromes: Vec<Vec<u8>>,
}

impl<'a> Word<'a> {
    fn new(received: &'a [Option<Vec<u8>>], parity: &[Option<Vec<u8>>], parity_count: usize) -> Result<Self, RsError> {
        let k = received.len();
        let mut points: Vec<u8> = Vec::with_capacity(k + parity_count);
        let mut strands: Vec<&Vec<u8>> = Vec::with_capacity(k + parity_count);
        for (x, strand) in received.iter().chain(parity).enumerate() {
            if let Some(strand) = strand {
                points.push(x as u8);
                strands.push(strand);
            }
        }
        if strands.len() < k {
            return Err(RsError::TooManyErrors { errors: k + parity_count - strands.len(), parity: parity_count });
        }

        let strand_len = strands.iter().map(|s| s.len()).max().unwrap_or(0);
        let rows: Vec<Vec<u8>> = strands
            .iter()
            .map(|&s| {
                let mut row = s.clone();
                row.resize(strand_len, 0);
                row
            })
            .collect();

        let gaps = GF256::inverse_gaps(&points);
        let mut syndromes = vec![vec![0u8; strand_len]; rows.len() - k];
        for ((&x, &gap), row) in points.iter().zip(&gaps).zip(&rows) {
            let mut factor = gap;
            for syndrome in &mut syndromes {
                GF256::add_scaled(syndrome, factor, row);
                factor = GF256::mul(factor, x);
            }
        }
        Ok(Self { received, parity_count, points, gaps, rows, syndromes })
    }

    fn damaged_positions(&self) -> Vec<usize> {
        let len = self.rows.first().map_or(0, Vec::len);
        (0..len).filter(|&pos| self.syndromes.iter().any(|s| s[pos] != 0)).collect()
    }

    /// Every position corrected on its own.
    fn correct(&self) -> Result<Corrected, RsError> {
        let k = self.received.len();
        let checks = self.syndromes.len();
        let mut rows = self.rows.clone();
        let mut spare = vec![checks; rows.first().map_or(0, Vec::len)];
        for pos in self.damaged_positions() {
            let here: Vec<u8> = self.syndromes.iter().map(|s| s[pos]).collect();
            let erasures = k + self.parity_count - rows.len();
            let errors = find_errors(&here, &self.points)
                .ok_or(RsError::TooManyErrors { errors: erasures.max(checks / 2 + 1), parity: self.parity_count })?;
            spare[pos] -= 2 * errors.len();
            for (i, value) in errors {
                rows[i][pos] ^= GF256::div(value, self.gaps[i]);
            }
        }

        // Any k strands give the missing ones.
        let missing: Vec<u8> = (0..k).filter(|&i| self.received[i].is_none()).map(|i| i as u8).collect();
        let restored: Vec<Vec<u8>> = GF256::interpolation_weights(&self.points[..k], &missing)
            .iter()
            .map(|weights| {
                let mut strand = vec![0u8; spare.len()];
                for (&weight, row) in weights.iter().zip(&rows) {
                    GF256::add_scaled(&mut strand, weight, row);
                }
                strand
            })
            .collect();

        let (mut present, mut restored) = (rows.into_iter(), restored.into_iter());
        let strands = self.received.iter().filter_map(|s| if s.is_some() { present.next() } else { restored.next() }).collect();
        Ok(Corrected { strands, spare })
    }
}

/// Sets of strands that can be wrong at the damaged positions, the smallest
/// first, by their points.
///
/// A strand that got a wrong vote, or another strand's reads, is wrong at
/// most of its positions, and so the same few strands are wrong at every
/// position of the stripe. One polynomial whose roots are their points then
/// makes a recurrence of the syndromes of every position: with `count` wrong
/// strands and `n` syndromes a position gives `n - count` equations for its
/// `count` coefficients, and a few positions together have enough up to
/// `count = n - 1`. That takes errors that are independent from strand to
/// strand: if one is made of the others, as when strands changed places, the
/// equations have fewer solutions to tell apart, and a smaller set can fit
/// that is not the wrong one. This is the decoding of interleaved Reed-Solomon codes
/// (Bleichenbacher, Kiayias and Yung 2003; Schmidt, Sidorenko and Bossert
/// 2009). Correcting a position on its own takes two syndromes for each wrong
/// strand, one to find it and one for its value.
///
/// Other strands can be wrong here and there as well, and a position where
/// one is fits no such polynomial. So after all the positions together, small
/// samples of them are tried, for up to `MOST_SAMPLED` strands.
fn wrong_strands<'a>(syndromes: &'a [Vec<u8>], points: &'a [u8], damaged: &'a [usize]) -> impl Iterator<Item = Vec<u8>> + 'a {
    const SAMPLES: usize = 32;
    /// A sample costs the cube of the number of strands. At parity 200 a
    /// stripe past correction would take ten seconds without a limit.
    const MOST_SAMPLED: usize = 32;
    let mut rng = StableRng::seed_from_u64(damaged.len() as u64);
    let together = (1..syndromes.len()).filter_map(move |count| shared_errors(syndromes, points, damaged, count));
    let sampled = (1..syndromes.len()).take(MOST_SAMPLED).flat_map(move |count| {
        let size = (count + TRUSTED_SPARE).div_ceil(syndromes.len() - count);
        let samples = if size < damaged.len() { SAMPLES } else { 0 };
        let sets: Vec<Vec<u8>> = (0..samples)
            .filter_map(|_| {
                let mut positions = damaged.to_vec();
                for i in 0..size {
                    positions.swap(i, rng.gen_range(i..damaged.len()));
                }
                shared_errors(syndromes, points, &positions[..size], count)
            })
            .collect();
        sets
    });
    together.chain(sampled)
}

/// The one set of `count` strands whose errors explain the syndromes at all
/// of `positions`, if there is one.
fn shared_errors(syndromes: &[Vec<u8>], points: &[u8], positions: &[usize], count: usize) -> Option<Vec<u8>> {
    // For p_0 + p_1 x + ... + x^count with the wrong points as its roots, the
    // sum of p_j * S_(s+j) is zero for every s. Each such equation, less what
    // the ones before it say, gives one more coefficient, nothing, or a
    // contradiction. (pivot, equation with a 1 there)
    let mut equations: Vec<(usize, Vec<u8>)> = Vec::with_capacity(count);
    for &pos in positions {
        for s in 0..syndromes.len() - count {
            let mut equation: Vec<u8> = syndromes[s..=s + count].iter().map(|syndrome| syndrome[pos]).collect();
            for (pivot, known) in &equations {
                let factor = equation[*pivot];
                GF256::add_scaled(&mut equation, factor, known);
            }
            match equation[..count].iter().position(|&c| c != 0) {
                Some(pivot) => {
                    let inverse = GF256::inv(equation[pivot]);
                    equation.iter_mut().for_each(|c| *c = GF256::mul(*c, inverse));
                    for (_, known) in &mut equations {
                        let factor = known[pivot];
                        GF256::add_scaled(known, factor, &equation);
                    }
                    equations.push((pivot, equation));
                }
                None if equation[count] != 0 => return None,
                None => {}
            }
        }
    }
    if equations.len() < count {
        return None;
    }
    let mut polynomial = vec![1u8; count + 1];
    for (pivot, equation) in &equations {
        polynomial[*pivot] = equation[count];
    }
    let at = |x: u8| polynomial.iter().rev().fold(0, |sum, &c| GF256::mul(sum, x) ^ c);
    let wrong: Vec<u8> = points.iter().copied().filter(|&x| at(x) == 0).collect();
    (wrong.len() == count).then_some(wrong)
}

/// The wrong symbols of a word, from its syndromes `S_s = sum of e_i *
/// x_i^s` over the wrong points: which of `points` are wrong and each one's
/// `e_i`. `None` when more than half as many are wrong as there are
/// syndromes; up to there the answer is unique, whatever method finds it.
///
/// Such sums follow a linear recurrence as long as the number of terms, and
/// the wrong points are the roots of its characteristic polynomial. The
/// Berlekamp-Massey algorithm finds the shortest recurrence, and Forney's
/// formula the values. A stripe uses the point 0, which most descriptions
/// leave out because it shortens the recurrence's last coefficient to zero;
/// keeping the recurrence's length apart from its degree covers it.
///
/// This replaced Gao's algorithm, which gives the same answers but
/// interpolates the whole stripe at every byte position.
fn find_errors(syndromes: &[u8], points: &[u8]) -> Option<Vec<(usize, u8)>> {
    // S_i = sum of c_j * S_(i-j) for j = 1..=len, with c_0 = 1.
    let mut c = vec![0u8; syndromes.len() + 1];
    c[0] = 1;
    let mut len = 0;
    // The recurrence before `len` last grew, what it missed by, and how
    // many syndromes ago.
    let (mut before, mut missed_by, mut ago) = (c.clone(), 1u8, 1);
    for i in 0..syndromes.len() {
        let off = (0..=len).fold(0, |sum, j| sum ^ GF256::mul(c[j], syndromes[i - j]));
        if off == 0 {
            ago += 1;
            continue;
        }
        let grown = (2 * len <= i).then(|| c.clone());
        let kept = before.len() - ago;
        GF256::add_scaled(&mut c[ago..], GF256::div(off, missed_by), &before[..kept]);
        match grown {
            Some(shorter) => {
                len = i + 1 - len;
                (before, missed_by, ago) = (shorter, off, 1);
            }
            None => ago += 1,
        }
    }
    if 2 * len > syndromes.len() {
        return None;
    }

    let at = |coefficients: &[u8], x: u8| coefficients.iter().fold(0, |sum, &c| GF256::mul(sum, x) ^ c);
    let wrong: Vec<usize> = (0..points.len()).filter(|&i| at(&c[..=len], points[i]) == 0).collect();
    if wrong.len() != len {
        return None;
    }
    let values: Vec<u8> = (0..len).map(|t| (0..=t).fold(0, |sum, j| sum ^ GF256::mul(c[j], syndromes[t - j]))).collect();
    Some(
        wrong
            .iter()
            .map(|&i| {
                let others = wrong.iter().filter(|&&j| j != i).fold(1, |product, &j| GF256::mul(product, points[i] ^ points[j]));
                (i, GF256::div(at(&values, points[i]), others))
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gf256_add_sub() {
        assert_eq!(GF256::add(0, 0), 0);
        assert_eq!(GF256::add(0xFF, 0xFF), 0); // a + a = 0 in GF(256)
        assert_eq!(GF256::add(0xAB, 0), 0xAB);
        assert_eq!(GF256::sub(0xAB, 0xAB), 0);
    }

    #[test]
    fn test_gf256_mul() {
        assert_eq!(GF256::mul(0, 42), 0);
        assert_eq!(GF256::mul(1, 42), 42);
        assert_eq!(GF256::mul(42, 1), 42);
    }

    #[test]
    fn test_gf256_inverse() {
        // a * a^(-1) = 1 for all nonzero a
        for a in 1..=255u8 {
            let inv = GF256::inv(a);
            assert_eq!(
                GF256::mul(a, inv), 1,
                "inverse failed for a={}: inv={}, product={}",
                a, inv, GF256::mul(a, inv)
            );
        }
    }

    #[test]
    fn test_gf256_div() {
        for a in 1..=255u8 {
            assert_eq!(GF256::div(a, a), 1, "a/a should be 1 for a={}", a);
        }
        assert_eq!(GF256::div(0, 42), 0); // 0/x = 0
    }

    /// At 256 parity strands the last one's position wrapped to 0; writing
    /// went through and reading divided by zero.
    #[test]
    fn parity_past_what_a_stripe_holds_is_refused() {
        let data = vec![vec![1, 2, 3], vec![4, 5, 6]];
        let most = ReedSolomon::new(RsConfig::new(MAX_PARITY));
        let parity: Vec<Option<Vec<u8>>> = most.encode_block(&data).unwrap().into_iter().map(Some).collect();
        assert_eq!(parity.len(), 2 * 255);
        assert_eq!(most.parity_strands_for(2), 2 * 255);
        assert_eq!(ReedSolomon::new(RsConfig::new(2)).parity_strands_for(254), 2);
        assert_eq!(ReedSolomon::new(RsConfig::new(2)).parity_strands_for(255), 4);
        assert_eq!(most.decode_block(&[None, Some(data[1].clone())], &parity).unwrap(), data);
        for n in [256, 257, 300] {
            let rs = ReedSolomon::new(RsConfig::new(n));
            assert!(matches!(rs.encode_block(&data), Err(RsError::TooMuchParity(m)) if m == n));
            let stored = vec![Some(vec![0; 3]); 2 * n];
            assert!(matches!(rs.decode_block(&[None, None], &stored), Err(RsError::TooMuchParity(m)) if m == n));
        }
    }

    #[test]
    fn test_rs_encode_no_erasures() {
        let rs = ReedSolomon::new(RsConfig::new(2));
        let data = vec![
            vec![1, 2, 3, 4],
            vec![5, 6, 7, 8],
            vec![9, 10, 11, 12],
        ];

        let parity = rs.encode_block(&data).unwrap();
        assert_eq!(parity.len(), 2); // 2 parity strands
        assert_eq!(parity[0].len(), 4); // Same length as data strands

        // Decode with no erasures should return original data
        let received: Vec<Option<Vec<u8>>> = data.iter()
            .map(|s| Some(s.clone()))
            .collect();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();
        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_rs_recover_one_erasure() {
        let rs = ReedSolomon::new(RsConfig::new(2));
        let data = vec![
            vec![10, 20, 30],
            vec![40, 50, 60],
            vec![70, 80, 90],
        ];

        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        // Erase strand 1
        let received = vec![
            Some(data[0].clone()),
            None, // Erased!
            Some(data[2].clone()),
        ];

        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded[1], data[1], "failed to recover erased strand");
    }

    #[test]
    fn test_rs_recover_two_erasures() {
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data = vec![
            vec![1, 2],
            vec![3, 4],
            vec![5, 6],
            vec![7, 8],
            vec![9, 10],
        ];

        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        // Erase strands 0 and 3
        let received = vec![
            None,
            Some(data[1].clone()),
            Some(data[2].clone()),
            None,
            Some(data[4].clone()),
        ];

        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded[0], data[0], "failed to recover strand 0");
        assert_eq!(decoded[3], data[3], "failed to recover strand 3");
    }

    #[test]
    fn test_rs_corrects_silent_error_without_knowing_position() {
        // No erasures at all -- one received strand is simply wrong (as if
        // consensus voted confidently on the wrong answer). With 4 parity
        // strands, max_errors() = 2, so a single blind error must be
        // correctable without the caller ever marking it as missing.
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data = vec![
            vec![10, 20, 30],
            vec![40, 50, 60],
            vec![70, 80, 90],
            vec![15, 25, 35],
            vec![99, 1, 2],
        ];
        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        let mut received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        // Corrupt strand 2 without marking it as erased.
        received[2] = Some(vec![71, 80, 90]);

        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded, data, "blind single-strand error should be corrected without an erasure hint");
    }

    #[test]
    fn test_rs_combines_erasure_and_blind_error() {
        // 1 known erasure + 1 unknown error, with 4 parity: 2*1 + 1 = 3 <= 4.
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data = vec![
            vec![10, 20],
            vec![40, 50],
            vec![70, 80],
            vec![15, 25],
            vec![99, 1],
        ];
        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        let mut received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        received[0] = None; // known erasure
        received[3] = Some(vec![16, 25]); // silent error

        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_rs_parity_reindexing_does_not_corrupt_decode() {
        // A parity strand missing from the MIDDLE of the list must not
        // shift the x-coordinates of the parity strands after it -- each
        // parity slot's position is its true codeword index, not its
        // position within whatever subset survived.
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data = vec![
            vec![1, 2],
            vec![3, 4],
            vec![5, 6],
            vec![7, 8],
            vec![9, 10],
        ];
        let parity = rs.encode_block(&data).unwrap();
        let mut parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();
        parity_opt[1] = None; // drop the 2nd parity strand, keep 3rd and 4th at their true slots

        let received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_rs_encode_large_block_does_not_panic() {
        // 300 data strands with 4 parity would put x-coordinates at 300..303,
        // which overflow a u8 and previously collided with earlier indices,
        // causing a division-by-zero panic. Striping must avoid that.
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data: Vec<Vec<u8>> = (0..300u32).map(|i| vec![(i % 256) as u8, ((i * 7) % 256) as u8]).collect();

        let parity = rs.encode_block(&data).unwrap();
        // Two stripes of <=252 data strands each => 2 * 4 parity strands.
        assert_eq!(parity.len(), 8);

        let received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();
        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_rs_corrects_wrong_strands_wherever_they_sit_at_any_parity() {
        // Two wrong strands at the very end of the codeword (the last data
        // strand and the last parity strand), with parity to spare, and with
        // four erasures as well. The decoder this replaced read its equations
        // from the first 2e + k points only, once e came down to the real
        // error count, so wrong strands this late failed it at every parity
        // above 4: more parity strands, more ways to fail.
        let data: Vec<Vec<u8>> = (0..20u8).map(|i| (0..12u8).map(|j| i.wrapping_mul(31) ^ j.wrapping_mul(7)).collect()).collect();
        for parity_count in [4usize, 8, 16, 32, 64] {
            let rs = ReedSolomon::new(RsConfig::new(parity_count));
            let parity = rs.encode_block(&data).unwrap();
            for erasures in [0usize, 4] {
                if 2 * 2 + erasures > parity_count {
                    continue;
                }
                let mut received: Vec<Option<Vec<u8>>> = data.iter().cloned().map(Some).collect();
                let mut parity_rx: Vec<Option<Vec<u8>>> = parity.iter().cloned().map(Some).collect();
                for row in [received[19].as_mut(), parity_rx[parity_count - 1].as_mut()] {
                    for byte in row.unwrap() {
                        *byte ^= 0x5A;
                    }
                }
                for slot in received.iter_mut().take(erasures) {
                    *slot = None;
                }
                let decoded = rs
                    .decode_block(&received, &parity_rx)
                    .unwrap_or_else(|e| panic!("parity {parity_count}, {erasures} erasures: {e}"));
                assert_eq!(decoded, data, "parity {parity_count}, {erasures} erasures");
            }
        }
    }

    #[test]
    fn test_rs_recover_erasures_across_striped_block() {
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data: Vec<Vec<u8>> = (0..300u32).map(|i| vec![(i % 256) as u8]).collect();
        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        // Erase one strand in the first stripe and one in the second.
        let mut received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        received[10] = None;
        received[260] = None;

        let decoded = rs.decode_block(&received, &parity_opt).unwrap();
        assert_eq!(decoded[10], data[10]);
        assert_eq!(decoded[260], data[260]);
    }

    #[test]
    fn test_rs_zero_parity_passthrough() {
        let rs = ReedSolomon::new(RsConfig::new(0));
        let data = vec![vec![1, 2], vec![3, 4]];
        let received: Vec<Option<Vec<u8>>> = data.iter().map(|s| Some(s.clone())).collect();
        let decoded = rs.decode_block(&received, &[]).unwrap();
        assert_eq!(decoded, data);

        let received_with_gap: Vec<Option<Vec<u8>>> = vec![Some(data[0].clone()), None];
        assert!(rs.decode_block(&received_with_gap, &[]).is_err());
    }

    #[test]
    fn test_rs_too_many_erasures() {
        let rs = ReedSolomon::new(RsConfig::new(1));
        let data = vec![vec![1], vec![2], vec![3]];
        let parity = rs.encode_block(&data).unwrap();
        let parity_opt: Vec<Option<Vec<u8>>> = parity.iter().map(|p| Some(p.clone())).collect();

        // Erase 2 strands but only 1 parity
        let received = vec![None, None, Some(data[2].clone())];
        let result = rs.decode_block(&received, &parity_opt);
        assert!(result.is_err());
    }

    /// The parity used to be as long as the first strand of the stripe.
    /// Bytes past it had none, and reading them back undamaged gave zeros.
    #[test]
    fn parity_covers_strands_longer_than_the_first() {
        for parity_count in [1, 2, 4] {
            let rs = ReedSolomon::new(RsConfig::new(parity_count));
            let data = [vec![1], vec![2, 3], vec![4, 5, 6]];
            let padded = vec![vec![1, 0, 0], vec![2, 3, 0], vec![4, 5, 6]];
            let parity: Vec<Option<Vec<u8>>> = rs.encode_block(&data).unwrap().into_iter().map(Some).collect();
            let mut received: Vec<Option<Vec<u8>>> = data.iter().cloned().map(Some).collect();
            assert_eq!(rs.decode_block(&received, &parity).unwrap(), padded, "parity {parity_count}, nothing missing");
            received[2] = None;
            assert_eq!(rs.decode_block(&received, &parity).unwrap(), padded, "parity {parity_count}, the longest missing");
        }
    }

    /// Parity slots left off the end are strands that did not arrive. For
    /// a file of several stripes they used to take the data of the last
    /// stripes with them, without an error.
    #[test]
    fn a_stripe_without_its_parity_keeps_its_data() {
        let rs = ReedSolomon::new(RsConfig::new(4));
        let data: Vec<Vec<u8>> = (0..600u32).map(|i| vec![i as u8, (i >> 8) as u8]).collect();
        let parity: Vec<Option<Vec<u8>>> = rs.encode_block(&data).unwrap().into_iter().map(Some).collect();
        let received: Vec<Option<Vec<u8>>> = data.iter().cloned().map(Some).collect();
        for kept in [12, 9, 8, 4, 0] {
            assert_eq!(rs.decode_block(&received, &parity[..kept]).unwrap(), data, "{kept} parity slots");
        }
    }

    #[test]
    fn test_rs_config() {
        let config = RsConfig::new(6);
        assert_eq!(config.max_erasures(), 6);
        assert_eq!(config.max_errors(), 3);
    }

    /// A stripe of `k` random strands of `len` symbols, with its parity.
    fn stripe(rng: &mut StableRng, k: usize, len: usize, parity: usize) -> Vec<Option<Vec<u8>>> {
        let data: Vec<Vec<u8>> = (0..k).map(|_| (0..len).map(|_| rng.gen_u8()).collect()).collect();
        let parity = ReedSolomon::new(RsConfig::new(parity)).encode_block(&data).unwrap();
        data.into_iter().chain(parity).map(Some).collect()
    }

    /// Makes `count` of the strands other ones, and says which.
    fn replace_strands(rng: &mut StableRng, word: &mut [Option<Vec<u8>>], count: usize) -> Vec<usize> {
        let mut wrong: Vec<usize> = Vec::new();
        while wrong.len() < count {
            let i = rng.gen_range(0..word.len());
            if !wrong.contains(&i) {
                let len = word[i].as_ref().unwrap().len();
                word[i] = Some((0..len).map(|_| rng.gen_u8()).collect());
                wrong.push(i);
            }
        }
        wrong
    }

    /// A strand of random symbols is wrong at every position. Position by
    /// position half as many of them as there is parity can be corrected;
    /// together they give themselves away up to one less than the parity.
    #[test]
    fn strands_that_are_wrong_throughout_are_found_from_all_positions_together() {
        let mut rng = StableRng::seed_from_u64(25);
        for (k, len, parity) in [(248, 41, 8), (60, 41, 8), (30, 38, 16), (100, 20, 4), (10, 41, 3)] {
            let rs = ReedSolomon::new(RsConfig::new(parity));
            for wrong in 0..=parity + 1 {
                let word = stripe(&mut rng, k, len, parity);
                let mut damaged = word.clone();
                replace_strands(&mut rng, &mut damaged, wrong);
                let right: Vec<Vec<u8>> = word[..k].iter().flatten().cloned().collect();
                let got = rs.decode_block(&damaged[..k], &damaged[k..]).ok();
                let expected = (wrong < parity).then_some(right);
                assert!(got == expected, "{wrong} wrong of {k}, parity {parity}: {}", got.is_some());
            }
        }
    }

    /// Lost strands use up a parity strand each, and the others are still
    /// found, with wrong symbols here and there in still others.
    #[test]
    fn wrong_strands_are_found_beside_lost_ones_and_stray_errors() {
        let mut rng = StableRng::seed_from_u64(26);
        let (k, len, parity) = (248, 41, 8);
        let rs = ReedSolomon::new(RsConfig::new(parity));
        for _ in 0..40 {
            let word = stripe(&mut rng, k, len, parity);
            let mut damaged = word.clone();
            let wrong = replace_strands(&mut rng, &mut damaged, 4);
            let lost = (0..).map(|_| rng.gen_range(0..k)).find(|i| !wrong.contains(i)).unwrap();
            damaged[lost] = None;
            // At most one to a position: the 3 syndromes the 4 wrong and the
            // lost one leave correct that and no more.
            for at in (0..len).step_by(3) {
                if let Some(strand) = damaged[rng.gen_range(0..k)].as_mut() {
                    strand[at] ^= rng.gen_range(1..256) as u8;
                }
            }
            let right: Vec<Vec<u8>> = word[..k].iter().flatten().cloned().collect();
            assert!(rs.decode_block(&damaged[..k], &damaged[k..]).ok() == Some(right));
        }
    }
}
