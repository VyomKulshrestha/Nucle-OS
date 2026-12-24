//! # Yin-Yang Codec (Ping et al., 2022)
//!
//! Encodes binary data into DNA sequences using two **complementary mapping
//! rules** ("Yin" and "Yang") that achieve GC balance by construction.
//!
//! ## Algorithm
//!
//! Each nucleotide encodes **2 bits** (one from Segment A, one from Segment B):
//!
//! 1. Split the binary stream into two parallel segments (A and B)
//! 2. **Yang rule**: bit from Segment A selects a GC partition:
//!    `0 → {A, T}` (AT bases), `1 → {C, G}` (GC bases)
//! 3. **Yin rule**: bit from Segment B + previous nucleotide selects within
//!    the partition (context-dependent to reduce homopolymers)
//! 4. The **intersection** of Yang and Yin sets yields exactly one nucleotide
//!
//! ## Properties
//!
//! - **Density**: 2.0 bits/nt theoretical, ~1.7 bits/nt effective (with headers)
//! - **GC balance**: Structural guarantee from Yang rule — GC% mirrors bit
//!   distribution of Segment A (≈50% for most real data)
//! - **Homopolymers**: Reduced by Yin rule's context-dependency (not eliminated)
//!
//! ## Reference
//!
//! Ping, Z., et al. (2022). "Towards practical and robust DNA-based data
//! archiving using the yin-yang codec system." Nature Computational Science,
//! 2, 234–242.

use crate::assemble::{in_order, Numbered};
use crate::base::{DnaCodec, DnaError, DnaStrand, Nucleotide, StrandCollection};
use crate::constraints::{ConstraintConfig, ConstraintValidator};
use crate::ternary::{TernaryCodec, TernaryConfig};
use serde::{Serialize, Deserialize};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for the Yin-Yang codec.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YinYangConfig {
    /// Maximum payload nucleotides per strand (excluding index header).
    /// Typical: 100–200 nt.
    pub strand_length: usize,

    /// Whether to run biological constraint screening on output strands.
    /// Yin-Yang achieves GC balance by construction, but screening catches
    /// edge cases (palindromes, residual homopolymer runs).
    pub screen_constraints: bool,

    /// Constraint configuration for optional screening.
    pub constraint_config: ConstraintConfig,
}

impl Default for YinYangConfig {
    fn default() -> Self {
        Self {
            strand_length: 150,
            screen_constraints: false, // GC balance by construction
            constraint_config: ConstraintConfig::default(),
        }
    }
}

impl YinYangConfig {
    /// Strict configuration with constraint screening enabled.
    pub fn strict() -> Self {
        Self {
            screen_constraints: true,
            ..Self::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Yin-Yang Mapping Rules
// ---------------------------------------------------------------------------

/// Yang rule: maps one bit → a pair of nucleotides partitioned by GC content.
/// `0 → {A, T}` (weak/AT bases), `1 → {C, G}` (strong/GC bases).
///
/// This is the GC-balancing mechanism: for roughly balanced input bits,
/// the output is roughly 50% GC by construction.
fn yang_set(bit: u8) -> [Nucleotide; 2] {
    if bit == 0 {
        [Nucleotide::A, Nucleotide::T]
    } else {
        [Nucleotide::C, Nucleotide::G]
    }
}

/// Yin rule: maps one bit + previous nucleotide → a pair of nucleotides.
///
/// The context-dependency on the previous base helps break homopolymer runs.
/// Each Yin set **must** contain exactly 1 AT base and 1 GC base so that
/// the intersection with any Yang set ({A,T} or {C,G}) yields exactly 1
/// nucleotide.
///
/// Rule table (designed so that bit=0 maps away from prev, reducing homopolymers):
///
/// | Prev | bit=0         | bit=1         |
/// |------|---------------|---------------|
/// | A    | {T, G}        | {A, C}        |
/// | T    | {A, C}        | {T, G}        |
/// | C    | {T, G}        | {A, C}        |
/// | G    | {A, C}        | {T, G}        |
fn yin_set(bit: u8, prev: Nucleotide) -> [Nucleotide; 2] {
    match prev {
        Nucleotide::A => {
            if bit == 0 { [Nucleotide::T, Nucleotide::G] }
            else        { [Nucleotide::A, Nucleotide::C] }
        }
        Nucleotide::T => {
            if bit == 0 { [Nucleotide::A, Nucleotide::C] }
            else        { [Nucleotide::T, Nucleotide::G] }
        }
        Nucleotide::C => {
            if bit == 0 { [Nucleotide::T, Nucleotide::G] }
            else        { [Nucleotide::A, Nucleotide::C] }
        }
        Nucleotide::G => {
            if bit == 0 { [Nucleotide::A, Nucleotide::C] }
            else        { [Nucleotide::T, Nucleotide::G] }
        }
    }
}

/// Intersect Yang and Yin sets to get exactly one nucleotide.
///
/// By construction, the Yang set (2 elements) and Yin set (2 elements)
/// always share exactly 1 element from {A, T, C, G}.
fn intersect(yang: &[Nucleotide; 2], yin: &[Nucleotide; 2]) -> Result<Nucleotide, DnaError> {
    for &y in yang {
        for &x in yin {
            if y == x {
                return Ok(y);
            }
        }
    }
    Err(DnaError::EncodingError(
        "yin-yang intersection empty (rule inconsistency)".into(),
    ))
}

/// Reverse Yang rule: given a nucleotide, recover bit_a.
/// If the nucleotide is A or T → 0, if C or G → 1.
fn yang_decode(nt: Nucleotide) -> u8 {
    if nt.is_gc() { 1 } else { 0 }
}

/// Reverse Yin rule: given a nucleotide and previous base, recover bit_b.
fn yin_decode(nt: Nucleotide, prev: Nucleotide) -> u8 {
    let set0 = yin_set(0, prev);
    if set0.contains(&nt) { 0 } else { 1 }
}

// ---------------------------------------------------------------------------
// Codec
// ---------------------------------------------------------------------------

/// Yin-Yang dual-rule codec.
///
/// Achieves GC balance by construction using the Yang rule's AT/GC partition.
/// Context-dependent Yin rule reduces homopolymer formation.
/// Encodes 2 bits per nucleotide.
pub struct YinYangCodec {
    config: YinYangConfig,
}

impl YinYangCodec {
    /// Create a new Yin-Yang codec with the given configuration.
    pub fn new(config: YinYangConfig) -> Self {
        Self { config }
    }

    /// Create a codec with default settings.
    pub fn default_codec() -> Self {
        Self::new(YinYangConfig::default())
    }

    /// Access the configuration.
    pub fn config(&self) -> &YinYangConfig {
        &self.config
    }

    /// Encode a data buffer into nucleotides using the Yin-Yang rules.
    ///
    /// The data is treated as a bitstream. We split it into two parallel
    /// streams: bits at even positions → Segment A, odd positions → Segment B.
    /// Each (bit_a, bit_b) pair encodes one nucleotide.
    pub(crate) fn encode_bits(data: &[u8], prev_base: Nucleotide) -> Result<Vec<Nucleotide>, DnaError> {
        let mut nucleotides = Vec::with_capacity(data.len() * 4);
        let mut prev = prev_base;

        for &byte in data {
            // Each byte = 8 bits = 4 nucleotides (2 bits each)
            for shift in (0..8).step_by(2) {
                let pair = (byte >> (6 - shift)) & 0b11;
                let bit_a = (pair >> 1) & 1; // high bit → Yang (GC selection)
                let bit_b = pair & 1;        // low bit → Yin (context selection)

                let y_set = yang_set(bit_a);
                let x_set = yin_set(bit_b, prev);
                let nt = intersect(&y_set, &x_set)?;

                nucleotides.push(nt);
                prev = nt;
            }
        }

        Ok(nucleotides)
    }

    /// Decode nucleotides back to data bytes.
    pub(crate) fn decode_bits(
        nucleotides: &[Nucleotide],
        prev_base: Nucleotide,
    ) -> Result<Vec<u8>, DnaError> {
        if !nucleotides.len().is_multiple_of(4) {
            return Err(DnaError::DecodingError(format!(
                "nucleotide count {} not a multiple of 4",
                nucleotides.len()
            )));
        }

        let mut bytes = Vec::with_capacity(nucleotides.len() / 4);
        let mut prev = prev_base;

        for chunk in nucleotides.chunks(4) {
            let mut byte: u8 = 0;
            for (i, &nt) in chunk.iter().enumerate() {
                let bit_a = yang_decode(nt);
                let bit_b = yin_decode(nt, prev);
                let pair = (bit_a << 1) | bit_b;
                byte |= pair << (6 - i * 2);
                prev = nt;
            }
            bytes.push(byte);
        }

        Ok(bytes)
    }
}

/// The virtual initial base used for the Yin rule's context.
const VIRTUAL_BASE: Nucleotide = Nucleotide::A;

/// Bases of the 2-byte strand number each strand starts with.
const INDEX_BASES: usize = 8;

/// Strands a 2-byte number can tell apart.
const MAX_STRANDS: usize = YinYangCodec::MAX_STRANDS;

impl YinYangCodec {
    /// Strands the 2-byte number can tell apart.
    pub const MAX_STRANDS: usize = 1 << 16;

    /// Payload bases per strand, after its number.
    fn payload_bases(&self) -> usize {
        if self.config.strand_length > INDEX_BASES {
            self.config.strand_length - INDEX_BASES
        } else {
            4 // minimum
        }
    }

    /// The largest file this codec can number the strands of. The payload
    /// is the file after its 4-byte length, 4 bases to a byte.
    pub fn max_bytes(&self) -> usize {
        MAX_STRANDS * self.payload_bases() / 4 - 4
    }

    /// The bases strand `number` of any file starts with, which spell the
    /// number: 2 bytes as 8 bases.
    pub fn number_bases(&self, number: usize) -> Result<Vec<Nucleotide>, DnaError> {
        let bytes = u16::try_from(number)
            .map_err(|_| DnaError::EncodingError(format!("strand {number} is past the 16-bit strand number")))?
            .to_be_bytes();
        Self::encode_bits(&bytes, VIRTUAL_BASE)
    }

    /// Strands a file of `len` bytes takes.
    pub fn strands_for(&self, len: usize) -> usize {
        len.saturating_add(4).saturating_mul(4).div_ceil(self.payload_bases())
    }

    /// The file's length, which its first 16 payload bases hold.
    fn length_in<'a>(&self, strand: &dyn Fn(usize) -> Option<&'a [Nucleotide]>) -> Option<usize> {
        let payload_bases = self.payload_bases();
        let mut head: Vec<Nucleotide> = Vec::new();
        for k in 0..16usize.div_ceil(payload_bases) {
            head.extend(strand(k)?.iter().take(payload_bases));
        }
        let length = Self::decode_bits(head.get(..16)?, VIRTUAL_BASE).ok()?;
        usize::try_from(u32::from_be_bytes(length.try_into().ok()?)).ok()
    }
}

impl DnaCodec for YinYangCodec {
    fn name(&self) -> &str {
        "yin-yang"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        if data.is_empty() {
            return Err(DnaError::EncodingError("empty input data".into()));
        }

        // The 2-byte strand number runs out long before the 4-byte length.
        // It used to wrap, and the file came back scrambled.
        let length = u32::try_from(data.len()).ok().filter(|_| data.len() <= self.max_bytes()).ok_or_else(|| {
            DnaError::EncodingError(format!(
                "yin-yang numbers its strands with 16 bits, so it takes files up to {} bytes ({MAX_STRANDS} strands); this one is {}. \
                 The ternary codec takes files up to {} bytes",
                self.max_bytes(),
                data.len(),
                TernaryCodec::new(TernaryConfig::no_overlap()).max_bytes()
            ))
        })?;

        // Step 1: Prepend a 4-byte (u32) length header
        let mut payload = length.to_be_bytes().to_vec();
        payload.extend_from_slice(data);

        // Step 2: Encode the entire payload to nucleotides
        let all_nucs = Self::encode_bits(&payload, VIRTUAL_BASE)?;

        // Step 3: Segment into strands with index headers
        // Strand structure: [2-byte index → 8 nt (direct 2-bit map)] [payload nucleotides]
        let strand_payload_len = self.payload_bases();

        let validator = if self.config.screen_constraints {
            Some(ConstraintValidator::new(self.config.constraint_config.clone()))
        } else {
            None
        };

        let mut collection = StrandCollection::new(data.len());

        for (idx, chunk) in all_nucs.chunks(strand_payload_len).enumerate() {
            let idx_nucs = self.number_bases(idx)?;

            // Assemble strand: [index nt][payload nt]
            let mut strand_nucs = Vec::with_capacity(8 + chunk.len());
            strand_nucs.extend(&idx_nucs);
            strand_nucs.extend_from_slice(chunk);

            let strand = DnaStrand::new(strand_nucs);

            // Optional constraint screening (advisory — include strand regardless)
            if let Some(ref v) = validator {
                let _ = v.is_valid(&strand);
            }

            collection.push(strand);
        }

        Ok(collection)
    }

    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        if strands.strands.is_empty() {
            return Err(DnaError::DecodingError("no strands to decode".into()));
        }

        // Step 1: Split each strand into its number and its payload. A last
        // strand can carry as little as two bases.
        let mut arrived: Vec<Numbered> = strands
            .strands
            .iter()
            .map(|strand| match strand.bases().split_at_checked(INDEX_BASES) {
                Some((number, payload)) if !payload.is_empty() => {
                    let number = Self::decode_bits(number, VIRTUAL_BASE).ok();
                    (number.map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))), payload)
                }
                _ => (None, &[][..]),
            })
            .collect();
        if self.strands_for(strands.original_size) > MAX_STRANDS {
            unwrap_numbers(&mut arrived);
        }

        // Step 2: Put the payloads in order. The file starts with its
        // length, which says how many strands there should be.
        let placed = in_order(&arrived, |strand| self.length_in(strand).map(|len| self.strands_for(len)))?;
        let length = self
            .length_in(&|k| placed.get(k).copied())
            .ok_or_else(|| DnaError::DecodingError("the first strands do not hold the file's length".into()))?;
        if strands.original_size > 0 && length != strands.original_size {
            return Err(DnaError::DecodingError(format!(
                "the strands say the file is {length} bytes, not {}",
                strands.original_size
            )));
        }

        // Step 3: Join them. Every strand but the last is full, and the last
        // may come out of error correction padded to the others' length.
        let payload_bases = self.payload_bases();
        let total = 4 * (4 + length);
        let mut all_nucs: Vec<Nucleotide> = Vec::with_capacity(total);
        for (number, payload) in placed.iter().enumerate() {
            let expected = payload_bases.min(total - all_nucs.len());
            let last = number + 1 == placed.len();
            if payload.len() < expected || (!last && payload.len() > expected) {
                return Err(DnaError::DecodingError(format!(
                    "strand {number} of {} (from 0) carries {} bases where {expected} belong",
                    placed.len(),
                    payload.len()
                )));
            }
            all_nucs.extend_from_slice(&payload[..expected]);
        }
        Ok(Self::decode_bits(&all_nucs, VIRTUAL_BASE)?.split_off(4))
    }

    /// Every strand is full but the last, which carries what is left.
    fn strand_length(&self, data_len: usize, number: usize) -> Option<usize> {
        let left = data_len.checked_add(4)?.checked_mul(4)?.checked_sub(number.checked_mul(self.payload_bases())?)?;
        Some(INDEX_BASES + left.min(self.payload_bases())).filter(|_| left > 0)
    }
}

/// Undoes the wrap of 16-bit strand numbers in a file of more than
/// [`MAX_STRANDS`] strands, as written before the encoder refused them. The
/// strands have to come in the order they were written, as a pool keeps
/// them; one whose number does not fit its place loses it, and
/// [`in_order`] goes by the place.
fn unwrap_numbers(arrived: &mut [Numbered]) {
    for (place, (number, _)) in arrived.iter_mut().enumerate() {
        *number = number.filter(|&n| n == place % MAX_STRANDS).map(|_| place);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yang_gc_partition() {
        // Yang bit=0 → AT bases, bit=1 → GC bases
        let at = yang_set(0);
        assert!(at.contains(&Nucleotide::A));
        assert!(at.contains(&Nucleotide::T));

        let gc = yang_set(1);
        assert!(gc.contains(&Nucleotide::C));
        assert!(gc.contains(&Nucleotide::G));
    }

    #[test]
    fn test_intersection_always_unique() {
        // For every combination of (bit_a, bit_b, prev_base),
        // the intersection should yield exactly one nucleotide
        for &prev in &Nucleotide::ALL {
            for bit_a in 0..=1u8 {
                for bit_b in 0..=1u8 {
                    let y = yang_set(bit_a);
                    let x = yin_set(bit_b, prev);
                    let result = intersect(&y, &x);
                    assert!(
                        result.is_ok(),
                        "empty intersection: prev={:?} bit_a={} bit_b={}",
                        prev, bit_a, bit_b
                    );
                }
            }
        }
    }

    #[test]
    fn test_encode_decode_roundtrip_all_bytes() {
        // Every single byte should survive a roundtrip
        for byte in 0..=255u8 {
            let data = vec![byte];
            let nucs = YinYangCodec::encode_bits(&data, VIRTUAL_BASE).unwrap();
            let decoded = YinYangCodec::decode_bits(&nucs, VIRTUAL_BASE).unwrap();
            assert_eq!(decoded, data, "roundtrip failed for byte {}", byte);
        }
    }

    #[test]
    fn test_yang_decode_inverse() {
        // yang_decode should invert yang_set
        for bit_a in 0..=1u8 {
            let set = yang_set(bit_a);
            for &nt in &set {
                assert_eq!(yang_decode(nt), bit_a, "yang_decode mismatch for {:?}", nt);
            }
        }
    }

    #[test]
    fn test_yin_decode_inverse() {
        // yin_decode should invert yin_set
        for &prev in &Nucleotide::ALL {
            for bit_b in 0..=1u8 {
                let set = yin_set(bit_b, prev);
                for &nt in &set {
                    assert_eq!(
                        yin_decode(nt, prev),
                        bit_b,
                        "yin_decode mismatch for {:?} prev={:?}",
                        nt,
                        prev
                    );
                }
            }
        }
    }

    #[test]
    fn test_encode_decode_text() {
        let codec = YinYangCodec::default_codec();
        let data = b"Hello, Yin-Yang DNA codec!";

        let encoded = codec.encode(data).unwrap();
        assert!(!encoded.strands.is_empty());

        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data.to_vec());
    }

    #[test]
    fn test_encode_decode_binary() {
        let codec = YinYangCodec::default_codec();
        let data: Vec<u8> = (0..=255).collect();

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_decode_all_zeros() {
        let codec = YinYangCodec::default_codec();
        let data = vec![0u8; 100];

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_decode_all_ones() {
        let codec = YinYangCodec::default_codec();
        let data = vec![0xFFu8; 100];

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_gc_balance() {
        let codec = YinYangCodec::default_codec();
        // Random-ish data
        let data: Vec<u8> = (0..500).map(|i| (i * 37 + 13) as u8).collect();

        let encoded = codec.encode(&data).unwrap();

        let total_nt: usize = encoded.strands.iter().map(|s| s.len()).sum();
        let weighted_gc: f64 = encoded
            .strands
            .iter()
            .map(|s| s.gc_content() * s.len() as f64)
            .sum();
        let gc_frac = weighted_gc / total_nt as f64;
        // Yin-Yang should achieve GC between 35-65% on varied data
        assert!(
            gc_frac > 0.35 && gc_frac < 0.65,
            "GC content {:.1}% out of expected range",
            gc_frac * 100.0
        );
    }

    #[test]
    fn test_density() {
        let codec = YinYangCodec::default_codec();
        let data: Vec<u8> = (0..500u16).map(|i| i as u8).collect();

        let encoded = codec.encode(&data).unwrap();
        let bpn = encoded.bits_per_nucleotide();

        // Yin-Yang at 2 bits/nt theoretical should achieve >1.5 effective
        assert!(
            bpn > 1.5,
            "bits_per_nucleotide {:.3} too low for yin-yang",
            bpn
        );
    }

    fn random_bytes(size: usize, seed: u64) -> Vec<u8> {
        let mut rng = crate::stable_rng::StableRng::seed_from_u64(seed);
        (0..size).map(|_| rng.gen_u8()).collect()
    }

    /// The last strand of a 32-byte file carries two bases, which the
    /// decoder used to call too short: one size in 71 could not be read.
    #[test]
    fn every_length_of_last_strand_decodes() {
        let codec = YinYangCodec::default_codec();
        for size in 1..=150 {
            let data = random_bytes(size, size as u64);
            assert_eq!(codec.decode(&codec.encode(&data).unwrap()).as_ref(), Ok(&data), "{size} bytes");
        }
    }

    /// Past 65,536 strands the number wrapped and the file came back
    /// scrambled.
    #[test]
    fn a_file_with_more_strands_than_numbers_is_refused() {
        let codec = YinYangCodec::default_codec();
        assert_eq!(codec.max_bytes(), 2_326_524);
        let err = codec.encode(&vec![7; codec.max_bytes() + 1]).unwrap_err().to_string();
        assert!(err.contains("up to 2326524 bytes") && err.contains("ternary codec"), "{err}");

        let data = random_bytes(codec.max_bytes(), 1);
        let encoded = codec.encode(&data).unwrap();
        assert_eq!(encoded.strand_count(), MAX_STRANDS);
        assert!(codec.decode(&encoded).unwrap() == data);
    }

    /// Such files are in existing pools, whose strands are kept in order.
    #[test]
    fn a_file_stored_with_wrapped_numbers_can_still_be_read() {
        let codec = YinYangCodec::default_codec();
        let data = random_bytes(2_400_000, 2);
        let mut payload = (data.len() as u32).to_be_bytes().to_vec();
        payload.extend_from_slice(&data);
        let bases = YinYangCodec::encode_bits(&payload, VIRTUAL_BASE).unwrap();
        let mut stored = StrandCollection::new(data.len());
        for (i, chunk) in bases.chunks(142).enumerate() {
            let mut strand = YinYangCodec::encode_bits(&(i as u16).to_be_bytes(), VIRTUAL_BASE).unwrap();
            strand.extend_from_slice(chunk);
            stored.push(DnaStrand::new(strand));
        }
        assert_eq!(stored.strand_count(), 67_606);
        assert!(codec.decode(&stored).unwrap() == data);
        // One damaged number does not lose the file.
        let mut bases = stored.strands[66_000].bases().to_vec();
        bases[7] = bases[7].complement();
        stored.strands[66_000] = DnaStrand::new(bases);
        assert!(codec.decode(&stored).unwrap() == data);
    }

    #[test]
    fn strands_that_are_missing_or_copied_are_not_run_together() {
        let codec = YinYangCodec::default_codec();
        let data = random_bytes(200, 3);
        let encoded = codec.encode(&data).unwrap();
        let mut copied = encoded.clone();
        copied.strands.push(encoded.strands[1].clone());
        assert_eq!(codec.decode(&copied).unwrap(), data);
        let mut missing = encoded.clone();
        missing.strands.remove(2);
        for strands in [&missing.strands[..], &[&missing.strands[..], &encoded.strands[1..2]].concat()] {
            let err = codec.decode(&StrandCollection::from_strands(strands.to_vec(), data.len())).unwrap_err().to_string();
            assert!(err.contains("1 of 6 strands are missing (numbers from 0: 2)"), "{err}");
        }
    }

    #[test]
    fn test_large_data_roundtrip() {
        let codec = YinYangCodec::default_codec();
        let data: Vec<u8> = (0..2000).map(|i| (i % 256) as u8).collect();

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }
}
