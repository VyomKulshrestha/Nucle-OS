//! # DNA File Handle
//!
//! The `DnaFile` struct represents a file stored in DNA,
//! carrying all metadata needed for retrieval, verification,
//! and management.

use nucle_ecc::pipeline::RecoveryManifest;
use nucle_codec::fountain::FountainConfig;
use nucle_ecc::reed_solomon::MAX_PARITY;
use serde::{Serialize, Deserialize};
use std::fmt;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SimulationAssumptions {
    pub seed: u64,
    /// The channel's name ([`nucle_synth::noise::Channel::name`]).
    #[serde(default = "channel_before_molecules")]
    pub channel: String,
    /// Reads per strand.
    pub coverage_depth: u32,
    /// Molecules of each strand taken from the tube, on average. The
    /// channel of older files has none.
    #[serde(default)]
    pub copies: Option<f64>,
    /// Whether the pool holds the reads as a sequencer gives them. If not,
    /// each has the number of the strand it is of. A read of the file starts
    /// with the one or the other and goes by what gives its hash.
    #[serde(default)]
    pub as_sequenced: bool,
    pub synthesis_profile: String,
    pub sequencing_profile: String,
}

fn channel_before_molecules() -> String {
    nucle_synth::noise::Channel::IndependentCopies.name().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StorageManifest {
    pub archive_id: String,
    pub codec: String,
    pub profile: String,
    pub redundancy: usize,
    pub primer_set: String,
    pub index_strategy: String,
    pub simulation_assumptions: Option<SimulationAssumptions>,
    pub created_at: i64,
    /// Exact Fountain parameters used for this representation. Older state
    /// files and non-Fountain codecs deserialize with `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fountain_config: Option<FountainConfig>,
    /// Manifest from the most recent successful `dna_read` of this object,
    /// stored per-object (keyed by this file's archive_id) rather than as
    /// session-global state, so retrieving a different file never overwrites it.
    #[serde(default)]
    pub recovery_manifest: Option<RecoveryManifest>,
}

/// Metadata for a single file stored in DNA.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnaFile {
    /// Unique file identifier.
    pub file_id: String,
    /// Original filename.
    pub filename: String,
    /// Original file size in bytes.
    pub size: usize,
    /// SHA-256 hash of the original content (first 8 bytes).
    pub content_hash: Vec<u8>,
    /// Timestamp when the file was stored (Unix epoch seconds).
    pub created_at: u64,
    /// Primer pair ID used for this file.
    pub primer_id: String,
    /// Number of data strands.
    pub data_strand_count: usize,
    /// Number of parity strands.
    pub parity_strand_count: usize,
    /// The RS parity count each stripe was encoded with (the `redundancy`
    /// argument passed to `dna_write`), distinct from `parity_strand_count`
    /// once large files span multiple GF(256) stripes and accumulate more
    /// total parity strands than any single stripe's parity count. `dna_read`
    /// needs this exact value to reconstruct a matching `RsConfig` for decode.
    #[serde(default)]
    pub rs_parity_per_stripe: usize,
    /// Bases of each data strand per Reed-Solomon symbol for the codecs
    /// whose parity covers strand bases (not HEDGES, whose parity covers
    /// payload bytes): 4 since parity strands were made the data strands'
    /// length; files written before that, and pools saved then, read as 1.
    #[serde(default = "one_base_per_symbol")]
    pub rs_bases_per_symbol: usize,
    /// Codec used for encoding.
    pub codec: String,
    /// Redundancy level (e.g., 2.0 = 2× parity).
    pub redundancy: f64,
    /// Storage manifest containing biological assumptions.
    #[serde(default)]
    pub manifest: Option<StorageManifest>,
    /// History of manifests for audit log.
    #[serde(default)]
    pub manifest_history: Vec<StorageManifest>,
    /// This file's content version: 1 for the first `dna_write` under this
    /// filename, incremented by one on every subsequent write that reuses
    /// the same filename instead of being rejected as a duplicate (see
    /// `Catalog::register`'s versioning behavior and `NucleOS::dna_history`/
    /// `dna_read_version`). Old versions keep their own `file_id`/strands in
    /// the pool untouched -- rewriting never deletes prior physical data,
    /// it just supersedes which one `dna_read`/`dna_list` resolve to.
    #[serde(default = "default_version")]
    pub version: u32,
    /// Words the file was stored with to find it by (`store ... { tag: ... }`
    /// in a program).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

fn default_version() -> u32 {
    1
}

fn one_base_per_symbol() -> usize {
    1
}

impl DnaFile {
    /// Which pair of the primer library the file is under, from 0.
    pub fn primer_number(&self) -> Option<u32> {
        self.primer_id.strip_prefix('P')?.parse().ok()
    }

    /// Total strands (data + parity).
    pub fn total_strands(&self) -> usize {
        self.data_strand_count.saturating_add(self.parity_strand_count)
    }

    /// Why no file could have these numbers, when the pool holds `there`
    /// strands of it, the longest of `longest` bases. They are what a saved
    /// state says, so nothing may be allocated or counted up to on their word
    /// before this has passed. A number that is wrong and could be right passes:
    /// what comes of it is held against the file's hash.
    pub(crate) fn impossible(&self, there: usize, longest: usize) -> Option<String> {
        /// Counts up to this are no trouble whatever is there. Past it a file
        /// that lost all but a sixteenth of its strands is beyond any codec.
        const ANY: usize = 1 << 16;
        const LEFT: usize = 16;
        /// No codec has more than two bits in a base.
        const BASES_PER_BYTE: usize = 4;
        let why = if self.total_strands() > there.saturating_mul(LEFT).max(ANY) {
            format!("it says {} data and {} parity strands, and {there} are there", self.data_strand_count, self.parity_strand_count)
        } else if there > 0 && self.size > self.data_strand_count.saturating_mul(longest / BASES_PER_BYTE) {
            format!("it says {} bytes, and its {} data strands of up to {longest} bases hold less", self.size, self.data_strand_count)
        } else if self.parity_strand_count > 0 && self.rs_parity_per_stripe > self.parity_strand_count.max(MAX_PARITY) {
            format!("it says {} parity strands for each stripe, and {} in all", self.rs_parity_per_stripe, self.parity_strand_count)
        } else {
            let config = self.manifest.as_ref()?.fountain_config.as_ref().filter(|config| there > 0 && !(1..=longest / BASES_PER_BYTE).contains(&config.segment_size))?;
            format!("it says {} bytes for each droplet, and its longest strand has {longest} bases", config.segment_size)
        };
        Some(format!("the pool's entry for version {} of '{}' cannot be right: {why}", self.version, self.filename))
    }

    /// Whether this file has error correction parity.
    pub fn has_ecc(&self) -> bool {
        self.parity_strand_count > 0
    }

    /// Estimated storage efficiency: original bytes per strand.
    pub fn bytes_per_strand(&self) -> f64 {
        if self.data_strand_count == 0 {
            return 0.0;
        }
        self.size as f64 / self.data_strand_count as f64
    }
}

impl fmt::Display for DnaFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({} bytes, {} strands, primer={})",
            self.filename, self.size, self.total_strands(), self.primer_id
        )
    }
}

/// A file handle for open operations (future extension).
#[derive(Debug, Clone)]
pub struct FileHandle {
    /// The file this handle refers to.
    pub file: DnaFile,
    /// Current read cursor position.
    pub cursor: usize,
}

impl FileHandle {
    /// Open a file handle.
    pub fn open(file: DnaFile) -> Self {
        Self { file, cursor: 0 }
    }

    /// Reset cursor to beginning.
    pub fn rewind(&mut self) {
        self.cursor = 0;
    }

    /// Seek to a position.
    pub fn seek(&mut self, pos: usize) {
        self.cursor = pos.min(self.file.size);
    }

    /// Remaining bytes from cursor.
    pub fn remaining(&self) -> usize {
        self.file.size.saturating_sub(self.cursor)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_saved_before_packed_parity_read_as_one_base_per_symbol() {
        let mut saved = serde_json::to_value(make_file()).unwrap();
        saved.as_object_mut().unwrap().remove("rs_bases_per_symbol");
        let file: DnaFile = serde_json::from_value(saved).unwrap();
        assert_eq!(file.rs_bases_per_symbol, 1);
    }

    fn make_file() -> DnaFile {
        DnaFile {
            file_id: "f1".into(),
            filename: "readme.txt".into(),
            size: 1024,
            content_hash: vec![0xAB; 8],
            created_at: 1700000000,
            primer_id: "P0000".into(),
            data_strand_count: 10,
            parity_strand_count: 4,
            rs_parity_per_stripe: 4,
            rs_bases_per_symbol: 4,
            codec: "ternary".into(),
            redundancy: 1.4,
            manifest: None,
            manifest_history: Vec::new(),
            version: 1,
            tags: Vec::new(),
        }
    }

    #[test]
    fn test_total_strands() {
        let file = make_file();
        assert_eq!(file.total_strands(), 14);
    }

    #[test]
    fn test_has_ecc() {
        let file = make_file();
        assert!(file.has_ecc());

        let mut no_ecc = make_file();
        no_ecc.parity_strand_count = 0;
        assert!(!no_ecc.has_ecc());
    }

    #[test]
    fn test_bytes_per_strand() {
        let file = make_file();
        assert!((file.bytes_per_strand() - 102.4).abs() < 0.01);
    }

    #[test]
    fn test_display() {
        let file = make_file();
        let s = format!("{}", file);
        assert!(s.contains("readme.txt"));
        assert!(s.contains("1024 bytes"));
    }

    #[test]
    fn test_file_handle() {
        let file = make_file();
        let mut handle = FileHandle::open(file);

        assert_eq!(handle.cursor, 0);
        assert_eq!(handle.remaining(), 1024);

        handle.seek(500);
        assert_eq!(handle.cursor, 500);
        assert_eq!(handle.remaining(), 524);

        handle.rewind();
        assert_eq!(handle.cursor, 0);
    }
}
