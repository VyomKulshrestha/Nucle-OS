//! Shared playground demo logic: the interactive codec benchmark, the
//! encode -> noise -> recovery pipeline visualizer, and the storage
//! shelf-life calculator.
//!
//! This crate has no I/O of its own (no HTTP server, no wasm-bindgen) so the
//! exact same logic backs both the native `nucle_playground` tiny_http
//! server and the `nucle_wasm` in-browser build, instead of the two
//! diverging over time.

use nucle_codec::base::{DnaCodec, DnaStrand, StrandCollection};
use nucle_codec::benchmark::benchmark_codec;
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::pipeline::{consensus_then_rs_decode_with_retry, pack_bases, vote_groups_of_lengths, StrandLayout};
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};
use nucle_synth::molecules::DEFAULT_COPIES;
use nucle_synth::noise::{NoiseEngine, SimulationConfig, SimulationResult};
use nucle_synth::profiles::HardwareProfile;
use nucle_synth::strand::SynthStrand;
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;

// ---------------------------------------------------------------------------
// Feature 2: interactive codec benchmark
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct BenchmarkRequest {
    pub codec: String,
    pub profile: String,
    pub redundancy: usize,
    #[serde(default)]
    pub data: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct BenchmarkResponse {
    pub codec_name: String,
    pub input_size: usize,
    pub strand_count: usize,
    pub total_nucleotides: usize,
    pub bits_per_nucleotide: f64,
    pub avg_gc_content: f64,
    pub max_homopolymer: usize,
    pub homopolymer_violation_count: usize,
    pub constraint_violations: usize,
    pub roundtrip_ok: bool,
    pub gc_distribution: Vec<usize>,
    /// From [`DEFAULT_COPIES`] molecules of each strand, and from 10.
    pub recovery_probability: f64,
    pub recovery_probability_at_10_copies: f64,
    pub estimated_cost_usd: f64,
}

pub fn parse_hw_profile(profile: &str) -> Result<HardwareProfile, String> {
    match profile.to_lowercase().as_str() {
        "illumina" => Ok(HardwareProfile::Illumina),
        "nanopore" => Ok(HardwareProfile::OxfordNanopore),
        "nanopore-sup" => Ok(HardwareProfile::OxfordNanoporeSup),
        "twist" => Ok(HardwareProfile::TwistBioscience),
        "idt" => Ok(HardwareProfile::Idt),
        "column-synthesis" => Ok(HardwareProfile::ColumnSynthesis),
        "pristine" => Ok(HardwareProfile::Pristine),
        "array-hifi" => Ok(HardwareProfile::ArrayHighFidelity),
        "array-lofi" => Ok(HardwareProfile::ArrayLowFidelity),
        other => Err(format!("unknown profile '{}'", other)),
    }
}

/// Same lookup used by `nucle bench`/`nucle benchmark` in the core CLI —
/// a real domain constant (USD per base for that platform), not a guess.
pub fn profile_cost_per_base(profile: HardwareProfile) -> f64 {
    match profile {
        HardwareProfile::TwistBioscience => 0.00015,
        HardwareProfile::Illumina => 0.0001,
        HardwareProfile::OxfordNanopore | HardwareProfile::OxfordNanoporeSup => 0.00005,
        HardwareProfile::Idt => 0.00012,
        HardwareProfile::ColumnSynthesis => 0.00008,
        HardwareProfile::Pristine => 0.00001,
        // Array oligo pools: chip synthesis, priced like Twist.
        HardwareProfile::ArrayHighFidelity | HardwareProfile::ArrayLowFidelity => 0.00015,
    }
}

pub fn make_codec(name: &str) -> Result<Box<dyn DnaCodec>, String> {
    match name.to_lowercase().as_str() {
        "ternary" => Ok(Box::new(TernaryCodec::new(TernaryConfig::no_overlap()))),
        "ternary-overlap" => Ok(Box::new(TernaryCodec::new(TernaryConfig::default()))),
        "yinyang" | "yin-yang" => Ok(Box::new(YinYangCodec::new(YinYangConfig::default()))),
        "fountain" => Ok(Box::new(FountainCodec::new(FountainConfig::default()))),
        other => Err(format!("unknown codec '{}'", other)),
    }
}

/// Reed-Solomon as `dna_write` sets it up: a symbol for every four bases, so
/// that a parity strand is as long as a data strand.
fn rs_config(redundancy: usize) -> RsConfig {
    RsConfig::new(redundancy).with_bases_per_symbol(4)
}

fn parity_strands(data: &[DnaStrand], redundancy: usize) -> Result<Vec<DnaStrand>, String> {
    if redundancy == 0 {
        return Ok(Vec::new());
    }
    let symbols: Vec<Vec<u8>> = data.iter().map(|strand| pack_bases(strand.bases(), 4)).collect();
    let parity = ReedSolomon::new(rs_config(redundancy)).encode_block(&symbols).map_err(|e| e.to_string())?;
    Ok(parity.iter().map(|symbols| DnaStrand::from_packed_bytes(symbols)).collect())
}

/// Real sequencing coverage assumed for the recovery estimate below --
/// matches what `nucle benchmark` and NucleScript's own `simulate under`
/// use elsewhere, so this interactive estimate reflects the real engine's
/// behavior rather than a simplified one-shot read.
const RECOVERY_COVERAGE_DEPTH: u32 = 10;

/// Group a noise-simulation result's reads by the strand each is of. Returns
/// a dense `Vec` of length `input_count`; a strand without a read is an empty
/// group, which Reed-Solomon treats as an erasure.
fn grouped_reads(result: &SimulationResult, input_count: usize) -> Vec<Vec<DnaStrand>> {
    let mut groups: Vec<Vec<DnaStrand>> = vec![Vec::new(); input_count];
    for s in result.pool.strands.iter().filter(|s| s.is_intact && !s.is_truncated) {
        if let Some(group) = groups.get_mut(s.source) {
            group.push(s.sequence.clone());
        }
    }
    groups
}

/// What the Fountain codec calls itself.
const FOUNTAIN: &str = "dna-fountain";

/// Monte-Carlo estimate of how often a file comes back: encoded, given
/// Reed-Solomon parity, sent through the channel with `copies` molecules of
/// each strand and `RECOVERY_COVERAGE_DEPTH` reads per strand, voted and
/// corrected as `dna_read` does it. Parity rebuilds the strands nobody read
/// and those the vote got wrong. Not for Fountain: with a droplet missing nothing
/// says which it was, so its file comes back by its spare droplets alone.
pub fn estimate_recovery_probability(
    codec: &dyn DnaCodec,
    data: &[u8],
    profile: HardwareProfile,
    redundancy: usize,
    copies: f64,
    trials: u64,
) -> f64 {
    if profile == HardwareProfile::Pristine {
        return 1.0;
    }
    let Ok(encoded) = codec.encode(data) else {
        return 0.0;
    };

    let redundancy = if codec.name() == FOUNTAIN { 0 } else { redundancy };
    let Ok(parity_strands) = parity_strands(&encoded.strands, redundancy) else {
        return 0.0;
    };

    // The reader knows the codec and the file's size, so how long each
    // strand is.
    let lengths: Vec<usize> = encoded.strands.iter().map(DnaStrand::len).collect();
    // One simulation of all strands: two with the same seed would give parity
    // strand `i` the losses of data strand `i`.
    let all_strands: Vec<DnaStrand> = encoded.strands.iter().chain(&parity_strands).cloned().collect();
    let strand_count = all_strands.len();
    let collection = StrandCollection::from_strands(all_strands, data.len());

    let mut successes = 0u64;
    for t in 0..trials {
        let config = SimulationConfig::realistic(profile, RECOVERY_COVERAGE_DEPTH, 9000 + t).with_copies(copies);
        let sim = NoiseEngine::new(config).simulate(&collection);
        let groups = grouped_reads(&sim, strand_count);
        let (data_groups, parity_groups) = groups.split_at(encoded.strands.len());
        let comes_back = |strands: Vec<DnaStrand>| {
            codec.decode_right(&StrandCollection::from_strands(strands, data.len()), true, &|decoded| decoded == data).is_some()
        };
        let strands = consensus_then_rs_decode_with_retry(data_groups, parity_groups, StrandLayout::new(rs_config(redundancy), &lengths), |strands| comes_back(those_there(strands)));
        successes += u64::from(comes_back(those_there(&strands)));
    }
    successes as f64 / trials as f64
}

pub fn run_benchmark(req: BenchmarkRequest) -> Result<BenchmarkResponse, String> {
    let profile = parse_hw_profile(&req.profile)?;
    let codec = make_codec(&req.codec)?;
    let data = req.data.unwrap_or_else(|| {
        "The quick brown fox jumps over the lazy dog. NucleOS benchmarks all available DNA codecs.".to_string()
    });
    let data = data.as_bytes();
    if data.is_empty() {
        return Err("input data must not be empty".to_string());
    }

    let bench = benchmark_codec(codec.as_ref(), data).map_err(|e| e.to_string())?;
    let recovery = |copies| estimate_recovery_probability(codec.as_ref(), data, profile, req.redundancy, copies, 20);
    let (recovery_probability, recovery_probability_at_10_copies) = (recovery(DEFAULT_COPIES), recovery(10.0));

    // Redundancy adds parity nucleotides on top of the data strands the
    // codec-only benchmark measured, so cost must account for them too.
    let encoded = codec.encode(data).map_err(|e| e.to_string())?;
    let parity_nucleotides: usize = parity_strands(&encoded.strands, req.redundancy)?.iter().map(DnaStrand::len).sum();
    let total_nucleotides = bench.total_nucleotides + parity_nucleotides;
    let estimated_cost_usd = total_nucleotides as f64 * profile_cost_per_base(profile);

    Ok(BenchmarkResponse {
        codec_name: bench.codec_name,
        input_size: bench.input_size,
        strand_count: bench.strand_count + if req.redundancy > 0 { req.redundancy } else { 0 },
        total_nucleotides,
        bits_per_nucleotide: bench.bits_per_nucleotide,
        avg_gc_content: bench.avg_gc_content,
        max_homopolymer: bench.max_homopolymer,
        homopolymer_violation_count: bench.homopolymer_violation_count,
        constraint_violations: bench.constraint_violations,
        roundtrip_ok: bench.roundtrip_ok,
        gc_distribution: bench.gc_distribution,
        recovery_probability,
        recovery_probability_at_10_copies,
        estimated_cost_usd,
    })
}

// ---------------------------------------------------------------------------
// Feature 3: pipeline visualization
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct PipelineRequest {
    pub data: String,
    pub profile: String,
    #[serde(default = "default_redundancy")]
    pub redundancy: usize,
}

fn default_redundancy() -> usize {
    2
}

/// One logical strand in the visualizer. `after_noise`, `corrupted` and
/// `error_count` describe one sample read of it; `dropped` means none of
/// its reads survived.
#[derive(Debug, Serialize)]
pub struct StrandView {
    pub index: usize,
    pub is_parity: bool,
    pub original: String,
    pub after_noise: String,
    pub corrupted: bool,
    pub dropped: bool,
    pub error_count: usize,
    /// Reads of this strand that survived to sequencing.
    pub reads: usize,
    /// Whether the consensus of those reads equals the written strand.
    pub consensus_exact: bool,
}

#[derive(Debug, Serialize)]
pub struct RecoveryView {
    pub attempted: bool,
    pub success: bool,
    pub recovered_preview: String,
    pub is_text: bool,
}

#[derive(Debug, Serialize)]
pub struct PipelineResponse {
    pub profile: String,
    pub redundancy: usize,
    pub original_size: usize,
    /// Reads sequenced per strand.
    pub coverage: u32,
    /// Molecules of each strand taken from the tube, on average.
    pub copies: f64,
    /// Share of strands that were read at all.
    pub survival_rate: f64,
    /// Per-base error rate of the surviving reads.
    pub avg_error_rate: f64,
    /// Strands whose consensus came out exact, before Reed-Solomon.
    pub consensus_exact: usize,
    pub strands: Vec<StrandView>,
    pub recovery: RecoveryView,
}

/// Noise seed for one pipeline run: the same message and settings always
/// replay the same run, and different messages see different noise.
fn pipeline_seed(data: &[u8], redundancy: usize) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a
    for &b in data.iter().chain(&(redundancy as u64).to_le_bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn run_pipeline_demo(req: PipelineRequest) -> Result<PipelineResponse, String> {
    let profile = parse_hw_profile(&req.profile)?;
    let data = req.data.as_bytes();
    if data.is_empty() {
        return Err("input data must not be empty".to_string());
    }
    if data.len() > 2000 {
        return Err("input capped at 2000 bytes for the visualizer -- try a smaller sample".to_string());
    }

    let codec = TernaryCodec::new(TernaryConfig::no_overlap());
    let encoded: StrandCollection = codec.encode(data).map_err(|e| e.to_string())?;
    let data_strand_count = encoded.strands.len();

    // Reed-Solomon parity strands, same construction nucle_vfs::dna_write uses.
    let mut all_strands: Vec<DnaStrand> = encoded.strands.clone();
    let parity_start = all_strands.len();
    all_strands.extend(parity_strands(&encoded.strands, req.redundancy)?);

    let combined = StrandCollection::from_strands(all_strands.clone(), data.len());

    // Sequence every strand at real coverage and vote, the way dna_read and
    // the benchmark tab do. A single read per strand leaves Reed-Solomon to
    // correct every read error as a whole wrong strand, which Illumina- and
    // Nanopore-grade noise exceeds on nearly every run.
    let coverage = RECOVERY_COVERAGE_DEPTH;
    let config = SimulationConfig::realistic(profile, coverage, pipeline_seed(data, req.redundancy));
    let sim_result = NoiseEngine::new(config).simulate(&combined);
    let groups = grouped_reads(&sim_result, all_strands.len());
    let lengths: Vec<usize> = all_strands.iter().map(DnaStrand::len).collect();
    let (data_lengths, parity_lengths) = lengths.split_at(data_strand_count);
    let voted_data = vote_groups_of_lengths(&groups[..data_strand_count], data_lengths);
    let voted_parity = vote_groups_of_lengths(&groups[data_strand_count..], parity_lengths);
    let exact: Vec<bool> = voted_data
        .iter()
        .chain(&voted_parity)
        .zip(&all_strands)
        .map(|(vote, written)| vote.as_ref().is_some_and(|v| &v.sequence == written))
        .collect();

    // One sample read per strand for the noise stage: the first that
    // survived, else the first copy.
    let survived = |x: &SynthStrand| x.is_intact && !x.is_truncated;
    let mut samples: Vec<Option<&SynthStrand>> = vec![None; all_strands.len()];
    for s in &sim_result.pool.strands {
        if let Some(slot) = samples.get_mut(s.source) {
            if slot.is_none_or(|kept| !survived(kept) && survived(s)) {
                *slot = Some(s);
            }
        }
    }
    let strands: Vec<StrandView> = samples
        .iter()
        .enumerate()
        .map(|(i, sample)| StrandView {
            index: i,
            is_parity: i >= parity_start,
            original: all_strands[i].to_string(),
            after_noise: sample.map(|s| s.sequence.to_string()).unwrap_or_default(),
            corrupted: sample.is_some_and(|s| s.has_errors()),
            dropped: groups[i].is_empty(),
            error_count: sample.map_or(0, |s| s.error_count.total()),
            reads: groups[i].len(),
            consensus_exact: exact[i],
        })
        .collect();

    let recovery = read_back(&codec, data, &groups, StrandLayout::new(rs_config(req.redundancy), data_lengths));

    Ok(PipelineResponse {
        profile: req.profile,
        redundancy: req.redundancy,
        original_size: data.len(),
        coverage,
        copies: sim_result.config.copies,
        survival_rate: sim_result.survival_rate(),
        avg_error_rate: sim_result.avg_error_rate(),
        consensus_exact: exact.iter().filter(|&&e| e).count(),
        strands,
        recovery,
    })
}

/// The strands that could be restored.
fn those_there(strands: &[Option<impl Borrow<DnaStrand>>]) -> Vec<DnaStrand> {
    strands.iter().flatten().map(|strand| strand.borrow().clone()).collect()
}

/// Reads the message back as `dna_read` does: vote, Reed-Solomon, decode, and
/// if the bytes are not the ones that were stored, decode again with other
/// strands taken as lost. `dna_read` compares a hash; the bytes are at hand
/// here.
fn read_back(codec: &TernaryCodec, stored: &[u8], groups: &[Vec<DnaStrand>], layout: StrandLayout) -> RecoveryView {
    let decode = |strands: Vec<DnaStrand>| codec.decode(&StrandCollection::from_strands(strands, stored.len())).ok();
    let (data_groups, parity_groups) = groups.split_at(layout.data_lengths.map_or(groups.len(), <[usize]>::len));
    let strands = consensus_then_rs_decode_with_retry(data_groups, parity_groups, layout, |strands| decode(those_there(strands)).as_deref() == Some(stored));
    let bytes = decode(those_there(&strands)).unwrap_or_default();
    let success = bytes == stored;
    match String::from_utf8(bytes) {
        Ok(text) => RecoveryView { attempted: true, success, recovered_preview: text, is_text: true },
        Err(e) => {
            let hex = e.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
            RecoveryView { attempted: true, success, recovered_preview: hex, is_text: false }
        }
    }
}

// ---------------------------------------------------------------------------
// Storage shelf life
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ShelfLifeRequest {
    /// `encapsulated`, `bone` or `silica`.
    pub medium: String,
    pub celsius: f64,
    #[serde(default = "default_strand_len")]
    pub strand_len: usize,
    #[serde(default = "default_data_strands")]
    pub data_strands: usize,
    #[serde(default = "default_parity_strands")]
    pub parity_strands: usize,
    #[serde(default = "default_copies")]
    pub copies_per_strand: u32,
    #[serde(default = "default_target")]
    pub target_percent: f64,
}

fn default_strand_len() -> usize { 150 }
fn default_data_strands() -> usize { 100 }
fn default_parity_strands() -> usize { 20 }
fn default_copies() -> u32 { 10 }
fn default_target() -> f64 { 99.9 }

#[derive(Debug, Serialize)]
pub struct ShelfLifePoint {
    pub years: f64,
    pub recovery_probability: f64,
}

#[derive(Debug, Serialize)]
pub struct TemperatureRow {
    pub celsius: f64,
    pub strand_half_life_years: Option<f64>,
    pub shelf_life_years: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct ShelfLifeResponse {
    pub medium: String,
    pub citation: String,
    pub activation_energy_kj_mol: f64,
    pub break_rate_per_nt_year: f64,
    pub strand_half_life_years: Option<f64>,
    /// `None` when recovery stays above target beyond 10^15 years.
    pub shelf_life_years: Option<f64>,
    /// Whole-file recovery probability against age, log-spaced, for a chart.
    pub curve: Vec<ShelfLifePoint>,
    pub by_temperature: Vec<TemperatureRow>,
}

fn finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

/// How long an archive stays readable under Arrhenius strand decay (see
/// `nucle_synth::decay`), plus the recovery curve around that point and a
/// freezer/fridge/cellar/room comparison.
pub fn run_shelf_life(req: ShelfLifeRequest) -> Result<ShelfLifeResponse, String> {
    use nucle_synth::decay::{strand_half_life_years, ShelfLifeQuery, StorageMedium};
    let medium = StorageMedium::parse(&req.medium)
        .ok_or_else(|| format!("unknown storage medium '{}' (expected encapsulated, bone or silica)", req.medium))?;
    if !(req.target_percent > 0.0 && req.target_percent < 100.0) {
        return Err("target_percent must be between 0 and 100".to_string());
    }
    if req.strand_len == 0 || req.data_strands == 0 || req.copies_per_strand == 0 {
        return Err("strand_len, data_strands and copies_per_strand must be at least 1".to_string());
    }
    if !(-80.0..=100.0).contains(&req.celsius) {
        return Err("celsius must be between -80 and 100".to_string());
    }
    let query = |celsius: f64| ShelfLifeQuery {
        medium,
        celsius,
        strand_len: req.strand_len,
        data_strands: req.data_strands,
        parity_strands: req.parity_strands,
        copies_per_strand: req.copies_per_strand,
        target_recovery: req.target_percent / 100.0,
    };
    let q = query(req.celsius);
    let rate = medium.break_rate_per_nt_year(req.celsius);
    let life = q.shelf_life_years();

    // Log-spaced from a hundredth to ten times the shelf life (or a fixed
    // span when it is effectively unbounded), 48 points.
    let (lo, hi) = if life.is_finite() && life > 0.0 { (life / 100.0, life * 10.0) } else { (1.0, 1e12) };
    let curve = (0..48)
        .map(|i| {
            let years = lo * (hi / lo).powf(i as f64 / 47.0);
            ShelfLifePoint { years, recovery_probability: q.recovery_probability(years) }
        })
        .collect();
    let by_temperature = [-20.0, 4.0, 10.0, 25.0]
        .iter()
        .map(|&c| TemperatureRow {
            celsius: c,
            strand_half_life_years: finite(strand_half_life_years(medium.break_rate_per_nt_year(c), req.strand_len)),
            shelf_life_years: finite(query(c).shelf_life_years()),
        })
        .collect();

    Ok(ShelfLifeResponse {
        medium: medium.name().to_string(),
        citation: medium.citation().to_string(),
        activation_energy_kj_mol: medium.kinetics().activation_energy_kj_mol,
        break_rate_per_nt_year: rate,
        strand_half_life_years: finite(strand_half_life_years(rate, req.strand_len)),
        shelf_life_years: finite(life),
        curve,
        by_temperature,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_runs_end_to_end_for_default_input() {
        let result = run_benchmark(BenchmarkRequest {
            codec: "ternary".into(),
            profile: "pristine".into(),
            redundancy: 2,
            data: None,
        })
        .unwrap();
        assert!(result.roundtrip_ok);
        assert_eq!(result.recovery_probability, 1.0);
    }

    /// The interactive Benchmark Explorer's recovery estimate should reflect
    /// the real engine's fixed behavior under Illumina noise: consensus
    /// voting across simulated sequencing coverage corrects substitution
    /// errors that Reed-Solomon alone cannot, so recovery is now reliably
    /// high instead of near-zero (which is what it was before consensus was
    /// wired in -- a corrupted-but-present strand used to fail the codec's
    /// decode outright, redundancy or not).
    #[test]
    fn benchmark_recovery_is_reliably_high_under_illumina_noise_with_consensus() {
        let codec = make_codec("ternary").unwrap();
        let data = b"Consensus voting across simulated sequencing coverage \
            corrects substitution errors that Reed-Solomon alone cannot.";

        let recovery = estimate_recovery_probability(codec.as_ref(), data, HardwareProfile::Illumina, 2, DEFAULT_COPIES, 3);
        assert!(recovery > 0.5, "with real coverage + consensus + RS, recovery should be reliably high, got {recovery}");
    }

    /// The page showed a Fountain file coming back by its parity, with a droplet
    /// known to be missing, which no reads say.
    #[test]
    fn parity_does_not_bring_a_fountain_file_back() {
        let codec = make_codec("fountain").unwrap();
        let data: Vec<u8> = (0..300u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let of = |redundancy| estimate_recovery_probability(codec.as_ref(), &data, HardwareProfile::OxfordNanopore, redundancy, 3.0, 10);
        assert!(of(0) < 1.0 && of(0) == of(40), "{} and {}", of(0), of(40));
    }

    #[test]
    fn benchmark_rejects_unknown_codec() {
        let err = run_benchmark(BenchmarkRequest {
            codec: "not-a-codec".into(),
            profile: "illumina".into(),
            redundancy: 0,
            data: Some("hello".into()),
        })
        .unwrap_err();
        assert!(err.contains("unknown codec"));
    }

    #[test]
    fn pipeline_demo_recovers_under_pristine_profile() {
        let result = run_pipeline_demo(PipelineRequest {
            data: "hello nucle".into(),
            profile: "pristine".into(),
            redundancy: 2,
        })
        .unwrap();
        assert!(result.recovery.success);
        assert_eq!(result.recovery.recovered_preview, "hello nucle");
    }

    /// The visualizer's default message under its default settings used to
    /// fail every time for both sequencers: one read per strand left
    /// Reed-Solomon facing more wrong strands than its parity covers.
    #[test]
    fn pipeline_demo_recovers_the_default_message_through_sequencer_noise() {
        for profile in ["illumina", "nanopore"] {
            let request = || PipelineRequest {
                data: "Hello NucleOS! DNA storage demo.".into(),
                profile: profile.into(),
                redundancy: 3,
            };
            let result = run_pipeline_demo(request()).unwrap();
            assert!(result.recovery.success, "{profile}");
            assert_eq!(result.recovery.recovered_preview, "Hello NucleOS! DNA storage demo.");
            assert_eq!(result.coverage, 10);
            assert!(result.strands.iter().all(|s| s.dropped == (s.reads == 0)));
            // Ten is the average: strands get more reads or fewer.
            assert!(result.strands.iter().any(|s| s.reads != 10));
            assert_eq!(result.consensus_exact, result.strands.iter().filter(|s| s.consensus_exact).count());
            // The same message and settings replay the same run.
            let again = run_pipeline_demo(request()).unwrap();
            let reads = |r: &PipelineResponse| r.strands.iter().map(|s| s.after_noise.clone()).collect::<Vec<_>>();
            assert_eq!(reads(&result), reads(&again), "{profile}");
        }
    }

    /// Reads that decode to another message are not a recovery. The page said
    /// "Recovered exactly" whenever anything decoded.
    #[test]
    fn another_message_is_not_a_recovery() {
        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let other = codec.encode(b"Jello NucleOS").unwrap().strands;
        let lengths: Vec<usize> = other.iter().map(DnaStrand::len).collect();
        let groups: Vec<Vec<DnaStrand>> = other.into_iter().map(|strand| vec![strand; 5]).collect();
        let view = read_back(&codec, b"Hello NucleOS", &groups, StrandLayout::new(rs_config(0), &lengths));
        assert_eq!((view.success, view.recovered_preview.as_str()), (false, "Jello NucleOS"));
    }

    #[test]
    fn pipeline_demo_rejects_oversized_input() {
        let big = "x".repeat(2001);
        let err = run_pipeline_demo(PipelineRequest {
            data: big,
            profile: "illumina".into(),
            redundancy: 2,
        })
        .unwrap_err();
        assert!(err.contains("capped at 2000"));
    }

    #[test]
    fn shelf_life_matches_the_published_half_life_and_falls_with_temperature() {
        let resp = run_shelf_life(ShelfLifeRequest {
            medium: "encapsulated".into(),
            celsius: 25.0,
            strand_len: 150,
            data_strands: 100,
            parity_strands: 20,
            copies_per_strand: 10,
            target_percent: 99.9,
        })
        .unwrap();
        let half = resp.strand_half_life_years.unwrap();
        assert!((half - 38_000.0).abs() < 1_000.0, "{half}");
        let life = resp.shelf_life_years.unwrap();
        assert_eq!(resp.curve.len(), 48);
        // Monotone up to floating-point rounding in the binomial sum.
        assert!(resp.curve.windows(2).all(|w| w[0].recovery_probability + 1e-9 >= w[1].recovery_probability));
        assert!(resp.curve.first().unwrap().years < life && resp.curve.last().unwrap().years > life);
        let lives: Vec<f64> = resp.by_temperature.iter().map(|r| r.shelf_life_years.unwrap()).collect();
        assert!(lives.windows(2).all(|w| w[0] > w[1]), "{lives:?}");
    }

    #[test]
    fn shelf_life_rejects_bad_input() {
        let req = |medium: &str, celsius: f64, target: f64| ShelfLifeRequest {
            medium: medium.into(),
            celsius,
            strand_len: 150,
            data_strands: 100,
            parity_strands: 20,
            copies_per_strand: 10,
            target_percent: target,
        };
        assert!(run_shelf_life(req("tape", 25.0, 99.9)).unwrap_err().contains("unknown storage medium"));
        assert!(run_shelf_life(req("bone", 500.0, 99.9)).is_err());
        assert!(run_shelf_life(req("bone", 25.0, 100.0)).is_err());
        let defaults: ShelfLifeRequest = serde_json::from_str(r#"{"medium":"bone","celsius":10}"#).unwrap();
        assert_eq!(defaults.strand_len, 150);
        assert!(run_shelf_life(defaults).is_ok());
    }
}
