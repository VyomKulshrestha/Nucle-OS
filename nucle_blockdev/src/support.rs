//! Shared encode+ECC / decode+ECC / noise-injection helpers used by both
//! backends.
//!
//! A block is written as HEDGES strands with Reed-Solomon parity over their
//! bytes, the layout `nucle_vfs` gives a HEDGES file, minus primer tagging,
//! since blocks are addressed by index and not found by searching for
//! primer-tagged strands. Both `TwistBioscience` and `OxfordNanopore` (the
//! profiles the two backends use) are indel-heavy by design (see their doc
//! comments in `nucle_synth::profiles`), and a HEDGES strand decodes through
//! insertions and deletions, from one read when it is clean enough and from
//! the consensus of several when it is not. Its CRC-8 rejects a wrong decode,
//! which the parity then replaces.
//!
//! Blocks used to be ternary strands with parity over their bases, one base
//! to a symbol, so each parity strand was 648 bases to a data strand's 162
//! and seldom came through nanopore reads. Blocks in older images are still
//! read that way ([`BlockLayout::Ternary`]).
//!
//! Each block carries four bytes of its SHA-256. A read that does not match
//! them is an error, never other bytes.

use nucle_codec::base::{DnaCodec, DnaStrand, StrandCollection};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_codec::ternary::TernaryCodec;
use nucle_ecc::hedges_strands::{hedges_parity_strands, hedges_rebuild_data_strands};
use nucle_ecc::pipeline::{consensus_then_rs_decode, StrandLayout};
use nucle_ecc::reed_solomon::RsConfig;
use nucle_synth::noise::{NoiseEngine, SimulationConfig};
use nucle_synth::profiles::HardwareProfile;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How a block's bytes became strands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlockLayout {
    /// Ternary strands, parity over their bases. What a block without a
    /// layout is: one written before there was another.
    #[default]
    Ternary,
    /// HEDGES strands, parity over their bytes.
    Hedges,
}

/// A block as strands, before any copy of it is made: the data strands plus
/// (if any redundancy was configured) Reed-Solomon parity strands.
#[derive(Clone)]
pub struct EncodedBlock {
    pub data_strands: Vec<DnaStrand>,
    pub parity_strands: Vec<DnaStrand>,
    checksum: Vec<u8>,
    original_size: usize,
}

impl EncodedBlock {
    /// The block as a backend keeps it: its strands' copies, by strand.
    pub fn stored(&self, data_groups: Vec<Vec<DnaStrand>>, parity_groups: Vec<Vec<DnaStrand>>) -> StoredGroups {
        StoredGroups {
            data_groups,
            parity_groups,
            original_size: self.original_size,
            layout: BlockLayout::Hedges,
            checksum: self.checksum.clone(),
        }
    }
}

/// What a backend actually stores per block: one group of
/// (independently-noised, per [`noisy_copies`]) coverage copies per
/// logical data/parity strand, to be decoded at read time.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredGroups {
    pub data_groups: Vec<Vec<DnaStrand>>,
    pub parity_groups: Vec<Vec<DnaStrand>>,
    pub original_size: usize,
    #[serde(default)]
    pub layout: BlockLayout,
    /// The first four bytes of the block's SHA-256; none in older images.
    #[serde(default)]
    pub checksum: Vec<u8>,
}

fn checksum(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data)[..4].to_vec()
}

/// Encodes `data` as HEDGES strands with `parity_count` parity strands per
/// Reed-Solomon stripe (none if 0).
pub fn encode(data: &[u8], parity_count: usize) -> Result<EncodedBlock, String> {
    let codec = HedgesCodec::new(HedgesConfig::default());
    let data_strands = codec.encode(data).map_err(|e| format!("codec encode failed: {e}"))?.strands;
    let parity_strands = match parity_count {
        0 => Vec::new(),
        n => hedges_parity_strands(data, data_strands.len(), n)?,
    };
    Ok(EncodedBlock { data_strands, parity_strands, checksum: checksum(data), original_size: data.len() })
}

/// Runs `strands` through one noise profile, producing `coverage_depth`
/// independently-noised copies of *each* logical strand -- grouped one
/// `Vec` per original strand (zero to `coverage_depth` entries, since
/// any individual copy may be dropped entirely), exactly what
/// [`nucle_ecc::pipeline::consensus_then_rs_decode`] expects to vote
/// across. Reuses `nucle_synth::NoiseEngine` (the same engine
/// `nucle_vfs` applies at the file level) rather than reimplementing
/// error injection.
pub fn noisy_copies(strands: &[DnaStrand], profile: HardwareProfile, coverage_depth: u32, seed: u64) -> Vec<Vec<DnaStrand>> {
    if strands.is_empty() {
        return Vec::new();
    }
    if matches!(profile, HardwareProfile::Pristine) {
        return strands.iter().map(|s| vec![s.clone(); coverage_depth.max(1) as usize]).collect();
    }

    let collection = StrandCollection::from_strands(strands.to_vec(), 0);
    let config = SimulationConfig {
        seed,
        coverage_depth: coverage_depth.max(1),
        synthesis_profile: profile,
        sequencing_profile: HardwareProfile::Pristine,
        simulate_decay: false,
        decay_rate: 0.0,
        storage_time: 0.0,
        coverage_log_sigma: 0.0,
    };
    let result = NoiseEngine::new(config).simulate(&collection);

    // `simulate` emits copies grouped strand-major, copy-minor (strand 0's
    // N copies, then strand 1's N copies, ...) -- see its own
    // implementation -- so chunking the flat output back into
    // fixed-size groups recovers per-strand grouping without needing
    // `simulate` to expose that structure itself.
    result
        .pool
        .strands
        .chunks(coverage_depth.max(1) as usize)
        .map(|chunk| chunk.iter().filter(|s| s.is_intact).map(|s| s.sequence.clone()).collect())
        .collect()
}

/// Applies fresh, independent noise to each of `copies` individually --
/// one noisy variant per input copy, not fanned out into more copies --
/// used for read-time noise on an *already*-multi-copy stored group
/// (e.g. the rewritable backend's "every read is a fresh pass through
/// the sensor"), as opposed to [`noisy_copies`]'s write-time fan-out
/// from a single ground-truth strand into several.
pub fn refresh_noise(copies: &[DnaStrand], profile: HardwareProfile, seed: u64) -> Vec<DnaStrand> {
    if copies.is_empty() || matches!(profile, HardwareProfile::Pristine) {
        return copies.to_vec();
    }
    let collection = StrandCollection::from_strands(copies.to_vec(), 0);
    let result = NoiseEngine::simulate_single_profile(&collection, profile, seed);
    result.pool.strands.into_iter().filter(|s| s.is_intact).map(|s| s.sequence).collect()
}

/// The block's bytes from the copies of its strands, `stored`'s own or fresh
/// reads of them, by the layout it was written in.
pub fn decode(
    stored: &StoredGroups,
    data_groups: &[Vec<DnaStrand>],
    parity_groups: &[Vec<DnaStrand>],
    parity_count: usize,
) -> Result<Vec<u8>, String> {
    let (strands, codec): (Vec<DnaStrand>, Box<dyn DnaCodec>) = match stored.layout {
        BlockLayout::Hedges => {
            (hedges_rebuild_data_strands(data_groups, parity_groups, parity_count), Box::new(HedgesCodec::new(HedgesConfig::default())))
        }
        BlockLayout::Ternary => {
            let codec = TernaryCodec::default_codec();
            let lengths: Vec<usize> = (0..data_groups.len()).filter_map(|i| codec.strand_length(stored.original_size, i)).collect();
            let layout = StrandLayout::new(RsConfig::new(parity_count), &lengths);
            (consensus_then_rs_decode(data_groups, parity_groups, layout), Box::new(codec))
        }
    };
    let data = codec
        .decode(&StrandCollection::from_strands(strands, stored.original_size))
        .map_err(|e| format!("codec decode failed: {e}"))?;
    if !stored.checksum.is_empty() && checksum(&data) != stored.checksum {
        return Err("the strands decode to other bytes than were written".into());
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_ecc::reed_solomon::ReedSolomon;

    /// A block as releases up to v0.1.97 stored it: ternary strands, parity
    /// over their bases one to a symbol, no layout and no checksum.
    fn old_block(data: &[u8], parity: usize) -> serde_json::Value {
        let strands = TernaryCodec::default_codec().encode(data).unwrap().strands;
        let symbols: Vec<Vec<u8>> = strands.iter().map(|s| s.bases().iter().map(|n| n.to_bits()).collect()).collect();
        let parity = ReedSolomon::new(RsConfig::new(parity)).encode_block(&symbols).unwrap();
        let copies = |s: DnaStrand| vec![s.clone(), s];
        serde_json::json!({
            "data_groups": strands.into_iter().map(copies).collect::<Vec<_>>(),
            "parity_groups": parity.iter().map(|p| copies(DnaStrand::from_packed_bytes(p))).collect::<Vec<_>>(),
            "original_size": data.len(),
        })
    }

    #[test]
    fn blocks_of_older_images_are_read_as_they_were_written() {
        let data: Vec<u8> = (0..64u8).collect();
        let mut stored: StoredGroups = serde_json::from_value(old_block(&data, 2)).unwrap();
        assert_eq!((stored.layout, stored.checksum.len()), (BlockLayout::Ternary, 0));
        // With a strand gone, so that the parity is read too.
        stored.data_groups[1].clear();
        assert_eq!(decode(&stored, &stored.data_groups, &stored.parity_groups, 2).unwrap(), data);
    }

    /// Strands that decode to another block's bytes are an error.
    #[test]
    fn other_bytes_are_never_returned() {
        let (ours, theirs) = (encode(&[1; 64], 0).unwrap(), encode(&[2; 64], 0).unwrap());
        let groups = |block: &EncodedBlock| -> Vec<Vec<DnaStrand>> { block.data_strands.iter().map(|s| vec![s.clone()]).collect() };
        let stored = ours.stored(groups(&ours), Vec::new());
        assert_eq!(decode(&stored, &stored.data_groups, &[], 0).unwrap(), [1; 64]);
        let mut mixed = groups(&ours);
        mixed[2] = groups(&theirs)[2].clone();
        assert!(decode(&stored, &mixed, &[], 0).unwrap_err().contains("other bytes"));
    }
}
