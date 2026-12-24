//! # Ternary Rotating Cipher Codec (Goldman et al., 2013)
//!
//! Encodes binary data into DNA sequences using a ternary (base-3)
//! intermediate representation with a rotating cipher that
//! **eliminates all homopolymer runs by construction**.
//!
//! ## Algorithm
//!
//! 1. Convert binary data to base-3 (ternary) digits
//! 2. Map each ternary digit to a nucleotide using a rotating rule:
//!    given the previous base, choose from the 3 remaining bases
//! 3. This guarantees no two consecutive bases are the same
//!
//! ## Properties
//!
//! - **Density**: at most 1.33 bits/nucleotide, since each byte takes 6 of
//!   the cipher's trits (log₂(3) = 1.58 bits each)
//! - **Homopolymers**: Impossible by construction
//! - **Overlapping segments**: Optional redundancy via overlapping encoding
//!
//! ## Reference
//!
//! Goldman, N., et al. (2013). "Towards practical, high-capacity,
//! low-maintenance information storage in synthesized DNA."
//! Nature, 494(7435), 77-80.

use crate::assemble::{in_order, Numbered};
use crate::base::{DnaCodec, DnaError, DnaStrand, Nucleotide, StrandCollection};
use serde::{Serialize, Deserialize};

/// Width, in trits, of the per-strand index header prepended to every
/// encoded segment so `decode` can reassemble strands in the right order
/// regardless of what order they're retrieved in. `3^12 = 531,441`
/// possible indices -- comfortably beyond any segment count this project's
/// realistic file sizes produce (at `strand_length: 150` with no overlap,
/// ~25 bytes/segment, that's north of 12 MB of payload before this limit
/// would ever bind again). A fixed-but-generous width, matching the same
/// "pick a size that won't realistically be hit" convention the 4-byte
/// `u32` data-length header already uses elsewhere in this codec.
///
/// This used to be a hardcoded 4 trits (`3^4 = 81`, an explicitly
/// acknowledged limit in an earlier version of this code): any file
/// needing more than 81 segments silently aliased strand indices modulo
/// 81, scrambling reassembly order into corrupted output instead of a
/// clear error -- confirmed as the cause of `decode`'s
/// "trit sequence decodes to value N > 255" failures on files as small as
/// a few tens of KB (e.g. this very README, once it grew past ~2KB of
/// no-overlap-encoded payload).
const STRAND_INDEX_TRITS: usize = 12;

/// Strands that many trits can number.
const MAX_STRANDS: usize = TernaryCodec::MAX_STRANDS;

/// Trits to a byte.
const TRITS_PER_BYTE: usize = 6;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for the ternary rotating cipher codec.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TernaryConfig {
    /// Maximum nucleotides per strand (payload only, excluding primers).
    /// Typical: 100–200 nt.
    pub strand_length: usize,

    /// Number of nucleotides of overlap between consecutive segments.
    /// Higher overlap = more redundancy = better error tolerance.
    /// Goldman et al. used 75% overlap (4× coverage).
    /// Set to 0 for no overlap.
    pub overlap: usize,

    /// Initial "seed" nucleotide for the rotating cipher.
    /// The first trit is mapped relative to this base.
    pub seed_base: Nucleotide,
}

impl Default for TernaryConfig {
    fn default() -> Self {
        Self {
            strand_length: 150,
            overlap: 75, // 50% overlap for 2× redundancy
            seed_base: Nucleotide::A,
        }
    }
}

impl TernaryConfig {
    /// No overlap — each data segment encoded once.
    pub fn no_overlap() -> Self {
        Self {
            strand_length: 150,
            overlap: 0,
            seed_base: Nucleotide::A,
        }
    }

    /// High redundancy — 75% overlap (4× coverage like Goldman).
    pub fn high_redundancy() -> Self {
        Self {
            strand_length: 150,
            overlap: 112, // 75% of 150
            seed_base: Nucleotide::A,
        }
    }
}

// ---------------------------------------------------------------------------
// Ternary Codec
// ---------------------------------------------------------------------------

/// Ternary rotating cipher codec.
///
/// Implements Goldman et al.'s encoding scheme:
/// binary → ternary → DNA (with rotating cipher to avoid homopolymers).
pub struct TernaryCodec {
    config: TernaryConfig,
}

impl TernaryCodec {
    /// Strands the 12-trit number can tell apart.
    pub const MAX_STRANDS: usize = 3usize.pow(STRAND_INDEX_TRITS as u32);

    /// Create a new ternary codec with the given configuration.
    pub fn new(config: TernaryConfig) -> Self {
        Self { config }
    }

    /// Create a codec with default settings.
    pub fn default_codec() -> Self {
        Self::new(TernaryConfig::default())
    }

    /// Access the configuration.
    pub fn config(&self) -> &TernaryConfig {
        &self.config
    }

    /// Trits from the start of one strand to the start of the next.
    fn step(&self) -> usize {
        if self.config.overlap >= self.config.strand_length {
            1 // Prevent zero or negative step
        } else {
            self.config.strand_length - self.config.overlap
        }
    }

    /// Bases in every strand, its number included.
    pub fn strand_len(&self) -> usize {
        STRAND_INDEX_TRITS + self.config.strand_length
    }

    /// The bases strand `number` of any file starts with, which spell the
    /// number.
    pub fn number_bases(&self, number: usize) -> Result<Vec<Nucleotide>, DnaError> {
        let mut trits = [0u8; STRAND_INDEX_TRITS];
        let mut left = number;
        for trit in trits.iter_mut().rev() {
            *trit = (left % 3) as u8;
            left /= 3;
        }
        Self::trits_to_nucleotides(&trits, self.config.seed_base)
    }

    /// Strands a file of `len` bytes takes.
    pub fn strands_for(&self, len: usize) -> usize {
        let trits = len.saturating_add(4).saturating_mul(TRITS_PER_BYTE);
        1 + trits.saturating_sub(self.config.strand_length).div_ceil(self.step())
    }

    /// The largest file this codec can number the strands of. The payload
    /// is the file after its 4-byte length, 6 trits to a byte.
    pub fn max_bytes(&self) -> usize {
        ((MAX_STRANDS - 1) * self.step() + self.config.strand_length) / TRITS_PER_BYTE - 4
    }

    /// The payload trits of strand `number`.
    fn payload_trits(&self, number: usize, payload: &[Nucleotide]) -> Result<Vec<u8>, DnaError> {
        let mut trits = Self::nucleotides_to_trits(payload, self.config.seed_base)?;
        // Reverse the whitening `encode` applied, using this strand's own
        // number for its absolute position -- see `whiten_segment`'s doc
        // comment for why this is done strand by strand.
        Self::whiten_segment(&mut trits, number * self.step(), true);
        Ok(trits)
    }

    /// The file's length, which its first 24 trits hold.
    fn length_in<'a>(&self, strand: &dyn Fn(usize) -> Option<&'a [Nucleotide]>) -> Option<usize> {
        const LENGTH_TRITS: usize = 4 * TRITS_PER_BYTE;
        let mut head = Vec::new();
        let mut number = 0;
        while head.len() < LENGTH_TRITS {
            let trits = self.payload_trits(number, strand(number)?).ok()?;
            head.extend(trits.into_iter().take(self.step()));
            number += 1;
        }
        let length = Self::trits_to_bytes(&head[..LENGTH_TRITS]).ok()?;
        usize::try_from(u32::from_be_bytes(length.try_into().ok()?)).ok().filter(|&len| self.strands_for(len) <= MAX_STRANDS)
    }

    /// Convert a byte slice to a vector of ternary (base-3) digits.
    ///
    /// Each byte (0–255) is converted to base-3 representation.
    /// A byte requires ceil(log₃(256)) = 6 ternary digits.
    ///
    /// We prepend the original data length as a 4-byte (u32) header
    /// so decoding knows where the real data ends.
    fn bytes_to_trits(length: u32, data: &[u8]) -> Vec<u8> {
        let mut trits = Vec::new();

        // Encode data length as a 4-byte header (u32 big-endian)
        for &byte in &length.to_be_bytes() {
            Self::byte_to_trits(byte, &mut trits);
        }

        // Encode each data byte
        for &byte in data {
            Self::byte_to_trits(byte, &mut trits);
        }

        trits
    }

    /// Convert a single byte to 6 ternary digits (base-3).
    /// 3^6 = 729 > 256, so 6 trits can represent any byte.
    fn byte_to_trits(byte: u8, trits: &mut Vec<u8>) {
        let mut value = byte as u16;
        let mut trit_buf = [0u8; 6];
        for i in (0..6).rev() {
            trit_buf[i] = (value % 3) as u8;
            value /= 3;
        }
        trits.extend_from_slice(&trit_buf);
    }

    /// Convert ternary digits back to bytes.
    /// Every 6 trits = 1 byte.
    fn trits_to_bytes(trits: &[u8]) -> Result<Vec<u8>, DnaError> {
        if !trits.len().is_multiple_of(6) {
            return Err(DnaError::DecodingError(format!(
                "trit count {} is not a multiple of 6",
                trits.len()
            )));
        }

        let mut bytes = Vec::new();
        for chunk in trits.chunks(6) {
            let mut value: u16 = 0;
            for &trit in chunk {
                if trit > 2 {
                    return Err(DnaError::DecodingError(format!(
                        "invalid ternary digit: {}",
                        trit
                    )));
                }
                value = value * 3 + trit as u16;
            }
            if value > 255 {
                return Err(DnaError::DecodingError(format!(
                    "trit sequence decodes to value {} > 255",
                    value
                )));
            }
            bytes.push(value as u8);
        }

        Ok(bytes)
    }

    /// Encode ternary digits into nucleotides using the rotating cipher.
    ///
    /// Given the previous nucleotide, each trit (0, 1, 2) maps to one
    /// of the three remaining nucleotides. This guarantees no two
    /// consecutive nucleotides are the same.
    fn trits_to_nucleotides(
        trits: &[u8],
        seed: Nucleotide,
    ) -> Result<Vec<Nucleotide>, DnaError> {
        let mut nucleotides = Vec::with_capacity(trits.len());
        let mut prev = seed;

        for &trit in trits {
            let nt = Nucleotide::from_trit(trit, prev)?;
            nucleotides.push(nt);
            prev = nt;
        }

        Ok(nucleotides)
    }

    /// Decode nucleotides back to ternary digits using the rotating cipher.
    fn nucleotides_to_trits(
        nucleotides: &[Nucleotide],
        seed: Nucleotide,
    ) -> Result<Vec<u8>, DnaError> {
        let mut trits = Vec::with_capacity(nucleotides.len());
        let mut prev = seed;

        for &nt in nucleotides {
            let trit = nt.to_trit(prev)?;
            trits.push(trit);
            prev = nt;
        }

        Ok(trits)
    }

    /// Split ternary data into overlapping segments for strand encoding.
    fn segment_trits(&self, trits: &[u8]) -> Vec<Vec<u8>> {
        let strand_len = self.config.strand_length;
        let step = self.step();

        let mut segments = Vec::new();

        if trits.is_empty() {
            return segments;
        }

        let mut start = 0;
        while start < trits.len() {
            let end = (start + strand_len).min(trits.len());
            let mut segment = trits[start..end].to_vec();

            // Pad the last segment to full strand length. This filler is
            // discarded on decode (only the length-prefixed real data
            // survives), so its *value* doesn't matter -- but a constant
            // trit here is a real bug, not a harmless simplification: the
            // rotating cipher maps a fixed trit to a fixed rotation
            // relative to whatever base precedes it, and a fixed rotation
            // applied repeatedly cycles through a short, fixed set of
            // bases (e.g. trit 0 degenerates into a "TATATATA..." repeat
            // once the cipher's running state lands on T or A). That
            // self-inflicted tandem repeat is exactly the kind of region
            // that's hardest for any downstream consensus/alignment
            // scheme to recover correctly under indel noise, for reasons
            // that have nothing to do with the real data -- confirmed as
            // the actual cause of residual Nanopore consensus errors that
            // looked, at first, like a fundamental alignment limitation.
            //
            // A cheap deterministic PRNG (xorshift32, fixed seed so
            // encoding stays fully reproducible) breaks the periodicity.
            // It has to fill in whole `byte_to_trits`-shaped groups of 6,
            // not raw random trits one at a time: `trits_to_bytes` insists
            // every 6-trit group decode to a valid byte (<=255) and only
            // ~256 of the 3^6=729 possible 6-trit combinations qualify, a
            // constraint the old constant-zero filler satisfied by luck
            // (0 always decodes to byte 0) that a per-trit random filler
            // would violate most of the time.
            let mut filler_state: u32 = 0x9e37_79b9;
            while segment.len() < strand_len {
                filler_state ^= filler_state << 13;
                filler_state ^= filler_state >> 17;
                filler_state ^= filler_state << 5;
                let mut filler_trits = Vec::new();
                Self::byte_to_trits((filler_state % 256) as u8, &mut filler_trits);
                let remaining = strand_len - segment.len();
                segment.extend(filler_trits.into_iter().take(remaining));
            }

            segments.push(segment);

            if end >= trits.len() {
                break;
            }
            start += step;
        }

        segments
    }

    /// A deterministic, position-addressable pseudo-random trit: the same
    /// `position` always yields the same value, computed independently of
    /// any other position (no sequential state to advance). That's the
    /// property whitening needs here: overlapping segments each contain
    /// the *same* absolute trit position more than once, and a strand's
    /// own position range is only known (from its index header) one
    /// strand at a time during decode, in whatever order retrieval
    /// happens to return them -- a stateful "advance once per trit"
    /// generator can't be replayed correctly under either condition, only
    /// one addressed purely by position can. (A splitmix64-style mixing
    /// round; not cryptographic, just a cheap decorrelator.)
    fn whiten_value_at(position: usize) -> u8 {
        let mut x = (position as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        (x % 3) as u8
    }

    /// XOR-add (mod 3) the position-addressable whitening stream onto
    /// `trits`, starting at absolute position `base_pos`, in place.
    ///
    /// The rotating cipher maps a constant trit value to a constant
    /// rotation relative to whatever base precedes it, so any long run of
    /// a single trit value degenerates into a short, fixed-period base
    /// cycle once fed through it (e.g. a run of trit `0` becomes a
    /// "TATATATA..." repeat) -- a self-inflicted tandem repeat with
    /// nothing to do with the real data, and exactly the kind of region
    /// that's hardest for any downstream consensus/alignment scheme to
    /// recover under indel noise. Such runs aren't a corner case: the
    /// 4-byte big-endian length header this codec prepends to every
    /// payload has at least one, usually several, leading zero *bytes*
    /// for any file under 16MB, and a zero byte is 6 trits of value 0 --
    /// so every encoded file starts with a real (if short) instance of
    /// this bug, not just unlucky inputs.
    ///
    /// This is applied to a whole segment -- padding included, not just
    /// the real data before it -- and reversed the same way per-strand at
    /// decode (using that strand's own known index to recover its
    /// `base_pos`), rather than applied once globally before segmentation
    /// and reversed once after reassembly: decode doesn't know where any
    /// given strand's real-data/padding boundary falls until *after*
    /// decoding the length header, so unwhitening has to work without
    /// needing that boundary, which per-segment/per-strand positioning
    /// gives for free.
    fn whiten_segment(segment: &mut [u8], base_pos: usize, reverse: bool) {
        for (j, t) in segment.iter_mut().enumerate() {
            let r = Self::whiten_value_at(base_pos + j);
            *t = if reverse { (*t + 3 - r) % 3 } else { (*t + r) % 3 };
        }
    }
}

impl DnaCodec for TernaryCodec {
    fn name(&self) -> &str {
        "ternary-rotating-cipher"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        if data.is_empty() {
            return Err(DnaError::EncodingError("empty input data".into()));
        }

        let length = u32::try_from(data.len()).ok().filter(|_| data.len() <= self.max_bytes()).ok_or_else(|| {
            DnaError::EncodingError(format!(
                "the ternary codec numbers its strands with {STRAND_INDEX_TRITS} base-3 digits, so it takes files up to {} bytes \
                 ({MAX_STRANDS} strands); this one is {}. Split it into parts: only the fountain codec has no such limit, and \
                 its encoding time grows too fast for a file this size",
                self.max_bytes(),
                data.len()
            ))
        })?;

        // Step 1: Convert bytes → ternary digits (with length header)
        let trits = Self::bytes_to_trits(length, data);

        // Step 2: Segment the trits into strand-length chunks
        let segments = self.segment_trits(&trits);
        drop(trits);

        // Step 3: Encode each segment into nucleotides, and let go of it.
        // Whiten every segment (including its padding, if any) before the
        // rotating cipher ever sees it -- see `whiten_segment`'s doc
        // comment for why a plain length-header + data trit stream is not
        // safe to feed it directly.
        let step = self.step();
        let mut collection = StrandCollection::new(data.len());

        for (idx, mut segment) in segments.into_iter().enumerate() {
            Self::whiten_segment(&mut segment, idx * step, false);
            let nucleotides =
                Self::trits_to_nucleotides(&segment, self.config.seed_base)?;

            // Prepend a fixed-width strand index header for ordering during decode
            let mut strand_data = Vec::new();
            strand_data.extend(self.number_bases(idx)?);
            strand_data.extend(nucleotides);

            collection.push(DnaStrand::new(strand_data));
        }

        Ok(collection)
    }

    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        if strands.strands.is_empty() {
            return Err(DnaError::DecodingError("no strands to decode".into()));
        }

        // Step 1: Split each strand into its number and its payload
        let arrived: Vec<Numbered> = strands
            .strands
            .iter()
            .map(|strand| match strand.bases().split_at_checked(STRAND_INDEX_TRITS) {
                Some((number, payload)) if !payload.is_empty() => {
                    let number = Self::nucleotides_to_trits(number, self.config.seed_base).ok();
                    (number.map(|trits| trits.iter().fold(0, |acc, &t| acc * 3 + usize::from(t))), payload)
                }
                _ => (None, &[][..]),
            })
            .collect();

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

        // Step 3: Join them. Strands overlap by the configured length, which
        // is redundancy for error correction: each gives the trits up to
        // where the next one starts, and the last gives all it has.
        let step = self.step();
        let total = (4 + length) * TRITS_PER_BYTE;
        let strand_error = |number: usize, what: String| {
            DnaError::DecodingError(format!("strand {number} of {} (from 0) is damaged: {what}", placed.len()))
        };
        let mut all_trits = Vec::with_capacity(total);
        for (number, payload) in placed.iter().enumerate() {
            let full = self.config.strand_length;
            let take = if number + 1 == placed.len() { full } else { step }.min(total - all_trits.len());
            // An extra or missing base in the part another strand repeats
            // does no harm.
            if payload.len() < take || (step == full && payload.len() != full) {
                return Err(strand_error(number, format!("{} bases where {full} belong", payload.len())));
            }
            let trits = self.payload_trits(number, payload).map_err(|e| strand_error(number, e.to_string()))?;
            all_trits.extend_from_slice(&trits[..take]);
        }

        // Step 4: Turn the trits back into bytes, leaving the filler after
        // them out of it.
        let mut bytes = Vec::with_capacity(4 + length);
        for (i, group) in all_trits.chunks(TRITS_PER_BYTE).enumerate() {
            let number = (i * TRITS_PER_BYTE / step).min(placed.len() - 1);
            bytes.extend(Self::trits_to_bytes(group).map_err(|e| strand_error(number, e.to_string()))?);
        }
        Ok(bytes.split_off(4))
    }

    /// Every strand is full: the last is padded.
    fn strand_length(&self, _data_len: usize, _number: usize) -> Option<usize> {
        Some(STRAND_INDEX_TRITS + self.config.strand_length)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_byte_to_trits_roundtrip() {
        for byte in 0..=255u8 {
            let mut trits = Vec::new();
            TernaryCodec::byte_to_trits(byte, &mut trits);
            assert_eq!(trits.len(), 6);

            // Verify all trits are 0, 1, or 2
            for &t in &trits {
                assert!(t <= 2, "trit {} out of range for byte {}", t, byte);
            }

            // Roundtrip
            let bytes = TernaryCodec::trits_to_bytes(&trits).unwrap();
            assert_eq!(bytes.len(), 1);
            assert_eq!(bytes[0], byte, "roundtrip failed for byte {}", byte);
        }
    }

    #[test]
    fn test_trits_to_nucleotides_no_homopolymers() {
        let trits: Vec<u8> = vec![0, 1, 2, 0, 1, 2, 0, 1, 2, 0];
        let nucs =
            TernaryCodec::trits_to_nucleotides(&trits, Nucleotide::A).unwrap();

        // Verify no two consecutive nucleotides are the same
        for i in 1..nucs.len() {
            assert_ne!(
                nucs[i], nucs[i - 1],
                "homopolymer at position {}: {:?}{:?}",
                i, nucs[i - 1], nucs[i]
            );
        }
    }

    #[test]
    fn test_nucleotide_trit_roundtrip_all_seeds() {
        let trits: Vec<u8> = vec![0, 1, 2, 2, 1, 0, 0, 0, 1, 1, 2, 2];
        for seed in Nucleotide::ALL {
            let nucs =
                TernaryCodec::trits_to_nucleotides(&trits, seed).unwrap();
            let decoded =
                TernaryCodec::nucleotides_to_trits(&nucs, seed).unwrap();
            assert_eq!(trits, decoded, "roundtrip failed with seed {:?}", seed);
        }
    }

    #[test]
    fn test_encode_decode_no_overlap() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let data = b"Hello, DNA!";

        let encoded = codec.encode(data).unwrap();
        assert!(!encoded.strands.is_empty());

        // Verify no homopolymers in any strand
        for strand in &encoded.strands {
            let (_, max_run) = strand.max_homopolymer_run();
            assert!(max_run <= 1, "homopolymer found in encoded strand");
        }

        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(
            decoded, data,
            "decoded data doesn't match original"
        );
    }

    #[test]
    fn test_encode_decode_with_overlap() {
        let codec = TernaryCodec::new(TernaryConfig::default());
        let data = b"DNA storage is the future of data archival.";

        let encoded = codec.encode(data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_decode_binary_data() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        // All possible byte values
        let data: Vec<u8> = (0..=255).collect();

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_encode_decode_single_byte() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let data = vec![42u8];

        let encoded = codec.encode(&data).unwrap();
        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn test_density_metrics() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let data = vec![0u8; 100]; // 100 bytes

        let encoded = codec.encode(&data).unwrap();

        // At most 1.33 bits/nt. With the 4-byte data-length header plus the per-strand
        // STRAND_INDEX_TRITS-wide index header on 100 bytes, density is
        // lower than the theoretical maximum -- and can legitimately dip
        // just under 1.0 for small inputs, since header overhead is a
        // fixed per-strand cost, proportionally larger relative to a small
        // payload.
        let bpn = encoded.bits_per_nucleotide();
        assert!(
            bpn > 0.5 && bpn < 2.0,
            "bits_per_nucleotide {} outside expected range",
            bpn
        );
    }

    /// The strands used to be sorted by number and run together, so a copy
    /// or a gap shifted everything after it into other bytes.
    #[test]
    fn strands_that_are_missing_or_copied_are_not_run_together() {
        for config in [TernaryConfig::no_overlap(), TernaryConfig::default()] {
            let codec = TernaryCodec::new(config);
            let data: Vec<u8> = (0..200u8).map(|i| i.wrapping_mul(37)).collect();
            let encoded = codec.encode(&data).unwrap();
            let n = encoded.strand_count();
            let mut copied = encoded.clone();
            copied.strands.insert(0, encoded.strands[3].clone());
            assert_eq!(codec.decode(&copied).unwrap(), data);
            for lost in 1..n {
                let mut missing = encoded.clone();
                missing.strands.remove(lost);
                missing.strands.push(encoded.strands[lost - 1].clone());
                let err = codec.decode(&missing).unwrap_err().to_string();
                assert!(err.contains(&format!("1 of {n} strands are missing (numbers from 0: {lost})")), "{err}");
            }
        }
    }

    /// Bases that no byte could have been written as name their strand.
    #[test]
    fn a_damaged_strand_is_named() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let encoded = codec.encode(&[9; 100]).unwrap();
        let mut bases = encoded.strands[2].bases().to_vec();
        bases[40] = bases[39];
        let mut damaged = encoded.clone();
        damaged.strands[2] = DnaStrand::new(bases.clone());
        let err = codec.decode(&damaged).unwrap_err().to_string();
        assert!(err.contains("strand 2 of 5 (from 0) is damaged"), "{err}");
        bases.pop();
        damaged.strands[2] = DnaStrand::new(bases);
        let err = codec.decode(&damaged).unwrap_err().to_string();
        assert!(err.contains("strand 2 of 5 (from 0) is damaged: 149 bases where 150 belong"), "{err}");
    }

    /// Only the first half of an overlapped strand is read, so noise that
    /// changes the length of the other half does not lose the file.
    #[test]
    fn an_overlapped_strand_may_be_longer_or_shorter_past_the_part_that_counts() {
        let codec = TernaryCodec::default_codec();
        let data: Vec<u8> = (0..100u8).map(|i| i.wrapping_mul(53)).collect();
        let encoded = codec.encode(&data).unwrap();
        let mut noisy = encoded.clone();
        let mut shorter = encoded.strands[1].bases().to_vec();
        shorter.truncate(150);
        noisy.strands[1] = DnaStrand::new(shorter);
        let mut longer = encoded.strands[2].bases().to_vec();
        let last = *longer.last().unwrap();
        longer.push(if last == Nucleotide::A { Nucleotide::C } else { Nucleotide::A });
        noisy.strands[2] = DnaStrand::new(longer);
        assert_eq!(codec.decode(&noisy).unwrap(), data);
    }

    /// A strand length that is not a whole number of bytes used to encode
    /// into strands that would not decode.
    #[test]
    fn every_strand_length_decodes() {
        for strand_length in [7, 25, 100, 149] {
            for overlap in [0, 3, strand_length / 2] {
                let codec = TernaryCodec::new(TernaryConfig { strand_length, overlap, seed_base: Nucleotide::G });
                for size in [1, 2, 13, 77] {
                    let data: Vec<u8> = (0..size as u8).map(|i| i.wrapping_mul(91)).collect();
                    let encoded = codec.encode(&data).unwrap();
                    assert_eq!(encoded.strand_count(), codec.strands_for(size), "{strand_length}/{overlap}, {size} bytes");
                    assert_eq!(codec.decode(&encoded).as_ref(), Ok(&data), "{strand_length}/{overlap}, {size} bytes");
                }
            }
        }
    }

    #[test]
    fn the_size_limit_is_the_one_the_strand_numbers_give() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        assert_eq!(codec.max_bytes(), 13_286_021);
        assert_eq!(codec.strands_for(codec.max_bytes()), MAX_STRANDS);
        assert_eq!(codec.strands_for(codec.max_bytes() + 1), MAX_STRANDS + 1);
        let err = codec.encode(&vec![0; codec.max_bytes() + 1]).unwrap_err().to_string();
        assert!(err.contains("up to 13286021 bytes"), "{err}");
        let overlapped = TernaryCodec::default_codec();
        assert_eq!(overlapped.strands_for(overlapped.max_bytes() + 1), MAX_STRANDS + 1);
    }

    #[test]
    fn test_empty_input_error() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let result = codec.encode(b"");
        assert!(result.is_err());
    }

    #[test]
    fn test_strand_count_with_overlap() {
        let codec_no_overlap = TernaryCodec::new(TernaryConfig::no_overlap());
        let codec_overlap = TernaryCodec::new(TernaryConfig::default());
        let data = vec![0u8; 200]; // Enough data to require multiple strands

        let enc_no = codec_no_overlap.encode(&data).unwrap();
        let enc_yes = codec_overlap.encode(&data).unwrap();

        // Overlap should produce more strands (redundancy)
        assert!(
            enc_yes.strand_count() >= enc_no.strand_count(),
            "overlap ({}) should produce >= strands than no-overlap ({})",
            enc_yes.strand_count(),
            enc_no.strand_count()
        );
    }

    /// Regression test for the strand-index header capacity bug: this
    /// codec used to prepend a fixed 4-trit index to every strand
    /// (`3^4 = 81` possible values), so any input needing more than 81
    /// no-overlap segments silently aliased strand indices modulo 81 --
    /// scrambling reassembly into corrupted output instead of a decode
    /// error. At `strand_length: 150` (no overlap, ~25 bytes/segment),
    /// ~3KB of input needs well over 81 segments -- this would have
    /// failed with "trit sequence decodes to value N > 255" (or worse,
    /// silently returned wrong bytes) before `STRAND_INDEX_TRITS` was
    /// widened to 12.
    #[test]
    fn test_encode_decode_roundtrip_past_old_81_strand_index_limit() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        // Deterministic but non-trivial content (not all-zero) so a
        // scrambled reassembly order would be very unlikely to
        // accidentally decode back to the same bytes.
        let data: Vec<u8> = (0..3000u32).map(|i| (i % 256) as u8).collect();

        let encoded = codec.encode(&data).unwrap();
        assert!(
            encoded.strand_count() > 81,
            "test payload only produced {} strands, not enough to exercise \
             the old 81-strand index limit -- grow the payload",
            encoded.strand_count()
        );

        let decoded = codec.decode(&encoded).unwrap();
        assert_eq!(decoded, data, "roundtrip corrupted data past the old 81-strand limit");
    }

    /// Confirms the capacity guard actually fires -- turning what would
    /// otherwise be a repeat of the silent-corruption bug (for an even
    /// larger input) into a clear `EncodingError` instead. Deliberately
    /// sized just past `3^STRAND_INDEX_TRITS` segments, not an
    /// astronomically large input -- this still allocates/processes a
    /// genuine multi-megabyte payload, so it's a slower test than most in
    /// this file, but a real exercise of the guard rather than a
    /// re-statement of its own arithmetic.
    #[test]
    fn test_encode_rejects_input_exceeding_index_header_capacity() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let capacity = 3usize.pow(STRAND_INDEX_TRITS as u32);

        // bytes_to_trits adds a 4-byte length header, and no_overlap's
        // default strand_length (150) packs 150/6 = 25 bytes/segment --
        // this is just enough over `capacity` segments' worth of bytes to
        // push the real segment count one past the limit.
        let bytes_per_segment = TernaryConfig::no_overlap().strand_length / 6;
        let data_len = (capacity + 1) * bytes_per_segment;
        let data = vec![0u8; data_len];

        let result = codec.encode(&data);
        assert!(
            result.is_err(),
            "encoding {} bytes ({} segments' worth) should exceed the \
             {}-trit index header's {} capacity",
            data_len,
            capacity + 1,
            STRAND_INDEX_TRITS,
            capacity
        );
    }
}
