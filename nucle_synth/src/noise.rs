//! # Noise Injection Engine
//!
//! Sends collections of DNA strands through synthesis, storage and
//! sequencing, as a [`SimulationConfig`] says. There are two channels:
//!
//! - [`Channel::Molecules`], the one everything uses unless it asks for the
//!   other: [`crate::molecules`].
//! - [`Channel::IndependentCopies`], the older one, kept so that a seeded
//!   run of it still gives what it gave. It is kinder than real pools: every
//!   read is a molecule of its own, and strands are lost copy by copy, so at
//!   any usual depth none is.

use crate::errors::ErrorModel;
use crate::molecules::{self, standard_normal, Run, Sequenced, DEFAULT_COPIES};
use crate::profiles::HardwareProfile;
use crate::strand::{SynthStrand, SynthPool};
use nucle_codec::base::StrandCollection;
use nucle_codec::stable_rng::StableRng;
use serde::{Serialize, Deserialize};
use std::fmt;

// ---------------------------------------------------------------------------
// Simulation Configuration
// ---------------------------------------------------------------------------

/// Which model of a pool a simulation uses. A change to what a seed gives is
/// a new channel with a new name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Channel {
    /// Reads of molecules of strands made in unequal amounts
    /// ([`crate::molecules`]).
    #[default]
    #[serde(rename = "molecules-1")]
    Molecules,
    /// `coverage_depth` copies of every strand, each with errors of its own
    /// and each lost at a fixed rate.
    #[serde(rename = "independent-copies")]
    IndependentCopies,
}

impl Channel {
    /// The name reports and stored files give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Molecules => "molecules-1",
            Self::IndependentCopies => "independent-copies",
        }
    }

    /// The channel of configurations saved before there were two.
    fn before_molecules() -> Self {
        Self::IndependentCopies
    }
}

fn default_copies() -> f64 {
    DEFAULT_COPIES
}

/// Configuration for the noise injection simulation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulationConfig {
    /// PRNG seed for reproducible simulations.
    pub seed: u64,

    #[serde(default = "Channel::before_molecules")]
    pub channel: Channel,

    /// Reads per strand: the reads sequenced divided by the strands
    /// ordered. A strand gets more or fewer by its amount and by chance; in
    /// the older channel, this many less those lost.
    pub coverage_depth: u32,

    /// Molecules of each strand taken from the tube to be amplified and
    /// read, on average. Fewer copies lose strands no depth brings back.
    /// The older channel has no such number.
    #[serde(default = "default_copies")]
    pub copies: f64,

    /// Hardware profile for synthesis errors.
    pub synthesis_profile: HardwareProfile,

    /// Hardware profile for sequencing errors.
    pub sequencing_profile: HardwareProfile,

    /// Whether to simulate long-term storage decay between synthesis and
    /// sequencing.
    pub simulate_decay: bool,

    /// Strand breaks per nucleotide per unit of `storage_time`. Use
    /// [`SimulationConfig::with_storage`] to derive it from a storage medium
    /// and temperature (then the unit is years).
    pub decay_rate: f64,

    /// How long the pool sits in storage, in the unit `decay_rate` uses.
    /// Each molecule survives intact with probability
    /// `exp(-decay_rate * length * storage_time)`; a broken one cannot be
    /// amplified and drops out before sequencing.
    pub storage_time: f64,

    /// Spread of reads across strands: each strand draws a weight
    /// `w = exp(sigma * z - sigma^2 / 2)` (mean 1) and keeps each of its
    /// `coverage_depth` copies with probability `min(1, w)`, so
    /// under-represented strands lose reads the way real pools do. 0 gives
    /// every strand full coverage and draws no extra random numbers. Only
    /// the older channel uses it.
    #[serde(default)]
    pub coverage_log_sigma: f64,
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            channel: Channel::Molecules,
            coverage_depth: 1,
            copies: DEFAULT_COPIES,
            synthesis_profile: HardwareProfile::TwistBioscience,
            sequencing_profile: HardwareProfile::Illumina,
            simulate_decay: false,
            decay_rate: 1e-9,
            storage_time: 1.0,
            coverage_log_sigma: 0.0,
        }
    }
}

impl SimulationConfig {
    /// Simulate Twist synthesis + Illumina sequencing (common pipeline).
    pub fn twist_illumina() -> Self {
        Self {
            synthesis_profile: HardwareProfile::TwistBioscience,
            sequencing_profile: HardwareProfile::Illumina,
            ..Default::default()
        }
    }

    /// Simulate Twist synthesis + Nanopore sequencing.
    pub fn twist_nanopore() -> Self {
        Self {
            synthesis_profile: HardwareProfile::TwistBioscience,
            sequencing_profile: HardwareProfile::OxfordNanopore,
            ..Default::default()
        }
    }

    /// No errors and no losses: exactly `coverage_depth` perfect copies of
    /// every strand, unless they are stored.
    pub fn pristine() -> Self {
        Self {
            synthesis_profile: HardwareProfile::Pristine,
            sequencing_profile: HardwareProfile::Pristine,
            ..Default::default()
        }
    }

    /// A realistic run for a pool declared with `profile`: how it is made
    /// and read come from [`stages`], at the given depth and seed, with
    /// [`DEFAULT_COPIES`] and no storage.
    pub fn realistic(profile: HardwareProfile, coverage_depth: u32, seed: u64) -> Self {
        let (synthesis_profile, sequencing_profile) = stages(profile);
        Self {
            seed,
            coverage_depth,
            synthesis_profile,
            sequencing_profile,
            simulate_decay: false,
            decay_rate: 0.0,
            storage_time: 0.0,
            ..Self::default()
        }
    }

    /// The same run through the older channel, as it was set up before there
    /// was another.
    pub fn independent_copies(profile: HardwareProfile, coverage_depth: u32, seed: u64) -> Self {
        let (synthesis_profile, sequencing_profile) = realistic_stage_pair(profile);
        Self {
            channel: Channel::IndependentCopies,
            synthesis_profile,
            sequencing_profile,
            coverage_log_sigma: profile.coverage_log_sigma(),
            ..Self::realistic(profile, coverage_depth, seed)
        }
    }

    /// Whether [`NoiseEngine::sequence`] gives reads that have to be sorted
    /// by what is in them.
    pub fn gives_raw_reads(&self) -> bool {
        self.channel == Channel::Molecules && self.sequencing_profile != HardwareProfile::Pristine
    }

    /// What the molecules go through, as [`molecules::sequence`] takes it.
    fn run(&self) -> Run {
        let breaks_per_nt = if self.simulate_decay { (self.decay_rate * self.storage_time).max(0.0) } else { 0.0 };
        Run { seed: self.seed, reads: f64::from(self.coverage_depth), copies: self.copies, breaks_per_nt }
    }

    fn changes_nothing(&self) -> bool {
        [self.synthesis_profile, self.sequencing_profile] == [HardwareProfile::Pristine; 2] && self.run().breaks_per_nt == 0.0
    }

    /// The share of strands of `len` bases that get no read, from what the
    /// channel draws for `draws` of them. `None` for a channel that settles it
    /// with each read it makes.
    pub fn share_without_a_read(&self, len: usize, draws: usize) -> Option<f64> {
        if self.channel != Channel::Molecules {
            return None;
        }
        if self.changes_nothing() {
            return Some(0.0);
        }
        let without = molecules::strands_without_a_read(draws, len, &self.synthesis_profile.synthesis(), self.run());
        Some(without as f64 / draws.max(1) as f64)
    }

    /// Age the pool for `years` in `medium` at `celsius` before sequencing,
    /// using that medium's published Arrhenius kinetics.
    pub fn with_storage(mut self, medium: crate::decay::StorageMedium, celsius: f64, years: f64) -> Self {
        self.simulate_decay = true;
        self.decay_rate = medium.break_rate_per_nt_year(celsius);
        self.storage_time = years;
        self
    }

    /// Set coverage depth.
    pub fn with_coverage(mut self, depth: u32) -> Self {
        self.coverage_depth = depth;
        self
    }

    /// Set the molecules of each strand taken from the tube.
    pub fn with_copies(mut self, copies: f64) -> Self {
        self.copies = copies;
        self
    }

    /// Set PRNG seed.
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }
}

/// How a pool declared with `profile` is made and how it is read: a
/// sequencer's pool is made by Twist, a synthesizer's is read by Illumina,
/// and an array pool was measured from one end to the other.
pub fn stages(profile: HardwareProfile) -> (HardwareProfile, HardwareProfile) {
    use HardwareProfile::*;
    match profile {
        Illumina | OxfordNanopore | OxfordNanoporeSup => (TwistBioscience, profile),
        TwistBioscience | Idt | ColumnSynthesis => (profile, Illumina),
        Pristine | ArrayHighFidelity | ArrayLowFidelity => (profile, profile),
    }
}

/// The (synthesis, sequencing) profiles of the older channel for a pool
/// whose declared profile is `profile`.
///
/// Illumina and Oxford Nanopore are sequencers: nobody synthesizes DNA on
/// them, so those pools are written by Twist and read by the named
/// instrument. Applying a sequencer's error model to both stages doubles
/// its per-base error rate (Nanopore would simulate at roughly 14% instead
/// of roughly 7%). Every other profile is used for both stages; Twist's
/// and IDT's own rates are low enough that applying them twice is
/// immaterial, and Pristine twice is still zero.
pub fn realistic_stage_pair(profile: HardwareProfile) -> (HardwareProfile, HardwareProfile) {
    match profile {
        HardwareProfile::Illumina | HardwareProfile::OxfordNanopore | HardwareProfile::OxfordNanoporeSup => (HardwareProfile::TwistBioscience, profile),
        // Measured end to end: sequencing is already in the profile.
        p if p.includes_sequencing() => (p, HardwareProfile::Pristine),
        other => (other, other),
    }
}

// ---------------------------------------------------------------------------
// Simulation Results
// ---------------------------------------------------------------------------

/// Results from running a noise simulation.
#[derive(Debug, Clone)]
pub struct SimulationResult {
    /// The pool of strands after error injection.
    pub pool: SynthPool,
    /// Configuration used.
    pub config: SimulationConfig,
    /// Number of input strands.
    pub input_strand_count: usize,
    /// Reads that came out. The older channel counts the lost ones too.
    pub output_strand_count: usize,
    /// Input strands with at least one read.
    pub strands_read: usize,
    /// Molecules that broke during storage and so never reached sequencing.
    pub decayed_count: usize,
}

impl SimulationResult {
    /// The share of strands that were read at all; in the older channel, of
    /// copies that were not lost.
    pub fn survival_rate(&self) -> f64 {
        match self.config.channel {
            Channel::Molecules if self.input_strand_count > 0 => self.strands_read as f64 / self.input_strand_count as f64,
            _ => self.pool.survival_rate(),
        }
    }

    /// Average per-base error rate across intact strands.
    pub fn avg_error_rate(&self) -> f64 {
        self.pool.avg_error_rate()
    }
}

impl fmt::Display for SimulationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let errors = self.pool.total_errors();
        writeln!(f, "┌─ Simulation Results ────────────────")?;
        writeln!(f, "│ Synthesis:     {}", self.config.synthesis_profile.name())?;
        writeln!(f, "│ Sequencing:    {}", self.config.sequencing_profile.name())?;
        writeln!(f, "│ Channel:       {}", self.config.channel.name())?;
        writeln!(f, "│ Coverage:      {}×", self.config.coverage_depth)?;
        if self.config.channel == Channel::Molecules {
            writeln!(f, "│ Copies:        {} per strand", self.config.copies)?;
        }
        if self.config.simulate_decay {
            writeln!(f, "│ Storage:       {} time units, {} decayed", self.config.storage_time, self.decayed_count)?;
        }
        writeln!(f, "│ Input strands: {}", self.input_strand_count)?;
        writeln!(f, "│ Output strands:{}", self.output_strand_count)?;
        writeln!(f, "│ Strands read:  {}", self.strands_read)?;
        writeln!(f, "│ Survival:      {:.1}%", self.survival_rate() * 100.0)?;
        writeln!(f, "│ Avg error rate:{:.4}%", self.avg_error_rate() * 100.0)?;
        writeln!(f, "│ Substitutions: {}", errors.substitutions)?;
        writeln!(f, "│ Insertions:    {}", errors.insertions)?;
        writeln!(f, "│ Deletions:     {}", errors.deletions)?;
        write!(f, "└──────────────────────────────────────")
    }
}

// ---------------------------------------------------------------------------
// Noise Engine
// ---------------------------------------------------------------------------

/// The main noise injection engine.
///
/// Takes a collection of pristine DNA strands and produces a `SynthPool`
/// with realistic errors injected according to the simulation configuration.
pub struct NoiseEngine {
    config: SimulationConfig,
}

impl NoiseEngine {
    /// Create a new noise engine with the given configuration.
    pub fn new(config: SimulationConfig) -> Self {
        Self { config }
    }

    /// Create an engine with default settings.
    pub fn default_engine() -> Self {
        Self::new(SimulationConfig::default())
    }

    /// Access the configuration.
    pub fn config(&self) -> &SimulationConfig {
        &self.config
    }

    /// Run the full simulation pipeline on a strand collection. The reads
    /// come back in the order of the strands they are of
    /// ([`SynthStrand::source`]).
    pub fn simulate(&self, collection: &StrandCollection) -> SimulationResult {
        match self.config.channel {
            Channel::Molecules => self.simulate_molecules(collection),
            Channel::IndependentCopies => self.simulate_independent_copies(collection),
        }
    }

    /// The same run with its reads as a sequencer gives them, which is not as
    /// the strands were written
    /// ([`molecules::Sequenced::as_the_sequencer_gives`]). A pristine run,
    /// and the older channel, have no such reads: they give what
    /// [`Self::simulate`] does.
    pub fn sequence(&self, collection: &StrandCollection) -> SimulationResult {
        let mut result = self.simulate(collection);
        if self.config.gives_raw_reads() {
            let reads = Sequenced { reads: result.pool.strands, broken: 0 };
            let library = self.config.sequencing_profile.instrument().library;
            result.pool = SynthPool::from_strands(reads.as_the_sequencer_gives(library, self.config.seed));
            result.output_strand_count = result.pool.len();
        }
        result
    }

    fn simulate_molecules(&self, collection: &StrandCollection) -> SimulationResult {
        let config = &self.config;
        let (reads, broken) = if config.changes_nothing() {
            let copies = (0..config.coverage_depth.max(1)).map(|_| ());
            let reads = collection.strands.iter().enumerate().flat_map(|(source, strand)| {
                copies.clone().map(move |()| SynthStrand { source, ..SynthStrand::pristine(strand.clone(), 0) })
            });
            (reads.enumerate().map(|(id, read)| SynthStrand { strand_id: id as u64, ..read }).collect(), 0)
        } else {
            let run = config.run();
            let out = molecules::sequence(&collection.strands, &config.synthesis_profile.synthesis(), &config.sequencing_profile.instrument(), run);
            (out.reads, out.broken as usize)
        };
        self.result(collection, reads, broken)
    }

    fn result(&self, collection: &StrandCollection, reads: Vec<SynthStrand>, decayed_count: usize) -> SimulationResult {
        let mut read = vec![false; collection.strands.len()];
        for strand in reads.iter().filter(|s| s.is_intact) {
            read[strand.source] = true;
        }
        SimulationResult {
            config: self.config.clone(),
            input_strand_count: collection.strands.len(),
            output_strand_count: reads.len(),
            strands_read: read.iter().filter(|&&r| r).count(),
            decayed_count,
            pool: SynthPool::from_strands(reads),
        }
    }

    fn simulate_independent_copies(&self, collection: &StrandCollection) -> SimulationResult {
        let mut rng = StableRng::seed_from_u64(self.config.seed);

        let synth_model = self.config.synthesis_profile.to_error_model();
        let seq_model = self.config.sequencing_profile.to_error_model();

        let mut all_strands: Vec<SynthStrand> = Vec::new();
        let mut strand_id: u64 = 0;
        let mut decayed = 0usize;

        for (source, strand) in collection.strands.iter().enumerate() {
            let keep = if self.config.coverage_log_sigma > 0.0 {
                let sigma = self.config.coverage_log_sigma;
                (sigma * standard_normal(&mut rng) - sigma * sigma / 2.0).exp().min(1.0)
            } else {
                1.0
            };
            // Generate `coverage_depth` copies of each strand
            for _copy in 0..self.config.coverage_depth {
                let mut synth = SynthStrand::pristine(strand.clone(), strand_id);
                synth.source = source;
                strand_id += 1;

                if keep < 1.0 && rng.gen_f64() >= keep {
                    synth.is_intact = false;
                    all_strands.push(synth);
                    continue;
                }

                // Step 1: Apply synthesis errors
                synth_model.apply(&mut synth, &mut rng);

                // Skip further processing if strand was dropped
                if !synth.is_intact {
                    all_strands.push(synth);
                    continue;
                }

                // Storage: a molecule with any backbone break cannot be
                // amplified, so it never reaches the sequencer.
                if self.config.simulate_decay && self.config.decay_rate > 0.0 && self.config.storage_time > 0.0 {
                    let survival = crate::decay::strand_survival(
                        self.config.decay_rate,
                        synth.len(),
                        self.config.storage_time,
                    );
                    if rng.gen_f64() >= survival {
                        synth.is_intact = false;
                        decayed += 1;
                        all_strands.push(synth);
                        continue;
                    }
                }

                // Step 2: Apply sequencing errors (on top of synthesis errors)
                let synth_errors = synth.error_count.clone();
                seq_model.apply(&mut synth, &mut rng);

                // Accumulate errors from both stages
                synth.error_count.substitutions += synth_errors.substitutions;
                synth.error_count.insertions += synth_errors.insertions;
                synth.error_count.deletions += synth_errors.deletions;

                all_strands.push(synth);
            }
        }

        self.result(collection, all_strands, decayed)
    }

    /// One read of every strand through the older channel with a single
    /// hardware profile (combined synth+seq).
    pub fn simulate_single_profile(
        collection: &StrandCollection,
        profile: HardwareProfile,
        seed: u64,
    ) -> SimulationResult {
        let config = SimulationConfig {
            seed,
            channel: Channel::IndependentCopies,
            coverage_depth: 1,
            synthesis_profile: profile,
            sequencing_profile: HardwareProfile::Pristine, // Only one stage
            simulate_decay: false,
            decay_rate: 0.0,
            storage_time: 0.0,
            ..SimulationConfig::default()
        };
        NoiseEngine::new(config).simulate(collection)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::base::DnaStrand;

    fn make_test_collection() -> StrandCollection {
        let strands: Vec<DnaStrand> = (0..10)
            .map(|_| DnaStrand::from_str("ATCGATCGATCGATCGATCGATCG").unwrap())
            .collect();
        StrandCollection::from_strands(strands, 60)
    }

    #[test]
    fn test_pristine_simulation() {
        let collection = make_test_collection();
        let engine = NoiseEngine::new(SimulationConfig::pristine());

        let result = engine.simulate(&collection);

        assert_eq!(result.input_strand_count, 10);
        assert_eq!(result.output_strand_count, 10);
        assert!((result.survival_rate() - 1.0).abs() < f64::EPSILON);
        assert_eq!(result.avg_error_rate(), 0.0);
    }

    #[test]
    fn test_coverage_depth() {
        let collection = make_test_collection();
        let config = SimulationConfig::pristine().with_coverage(5);
        let engine = NoiseEngine::new(config);

        let result = engine.simulate(&collection);

        // 10 strands × 5 copies = 50 output strands
        assert_eq!(result.output_strand_count, 50);
    }

    #[test]
    fn test_illumina_pipeline() {
        let collection = make_test_collection();
        let config = SimulationConfig::twist_illumina().with_seed(42);
        let engine = NoiseEngine::new(config);

        let result = engine.simulate(&collection);

        // Should have some errors but mostly intact
        assert!(result.survival_rate() > 0.5);
    }

    #[test]
    fn test_nanopore_more_errors_than_illumina() {
        let collection = make_test_collection();

        let illumina_result = NoiseEngine::new(
            SimulationConfig::twist_illumina().with_seed(42)
        ).simulate(&collection);

        let nanopore_result = NoiseEngine::new(
            SimulationConfig::twist_nanopore().with_seed(42)
        ).simulate(&collection);

        // Nanopore should have higher error rate than Illumina
        assert!(
            nanopore_result.avg_error_rate() >= illumina_result.avg_error_rate(),
            "nanopore ({:.4}) should have >= errors than illumina ({:.4})",
            nanopore_result.avg_error_rate(),
            illumina_result.avg_error_rate()
        );
    }

    #[test]
    fn test_simulation_result_display() {
        let collection = make_test_collection();
        let engine = NoiseEngine::new(SimulationConfig::pristine());
        let result = engine.simulate(&collection);
        let display = format!("{}", result);
        assert!(display.contains("Simulation Results"));
        assert!(display.contains("Pristine"));
    }

    #[test]
    fn test_single_profile_simulation() {
        let collection = make_test_collection();
        let result = NoiseEngine::simulate_single_profile(
            &collection,
            HardwareProfile::Illumina,
            42,
        );
        assert_eq!(result.input_strand_count, 10);
    }

    #[test]
    fn sequencer_profiles_are_written_by_twist_and_read_by_the_sequencer() {
        assert_eq!(
            realistic_stage_pair(HardwareProfile::OxfordNanopore),
            (HardwareProfile::TwistBioscience, HardwareProfile::OxfordNanopore)
        );
        assert_eq!(
            realistic_stage_pair(HardwareProfile::Illumina),
            (HardwareProfile::TwistBioscience, HardwareProfile::Illumina)
        );
        assert_eq!(realistic_stage_pair(HardwareProfile::Idt), (HardwareProfile::Idt, HardwareProfile::Idt));
        assert_eq!(stages(HardwareProfile::OxfordNanopore), (HardwareProfile::TwistBioscience, HardwareProfile::OxfordNanopore));
        assert_eq!(stages(HardwareProfile::Idt), (HardwareProfile::Idt, HardwareProfile::Illumina));
        let config = SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 7, 3);
        assert_eq!(config.synthesis_profile, HardwareProfile::TwistBioscience);
        assert_eq!(config.coverage_depth, 7);
        assert_eq!(config.seed, 3);
    }

    #[test]
    fn realistic_nanopore_noise_is_half_the_doubled_rate() {
        let collection = make_test_collection();
        let doubled = SimulationConfig {
            channel: Channel::IndependentCopies,
            synthesis_profile: HardwareProfile::OxfordNanopore,
            sequencing_profile: HardwareProfile::OxfordNanopore,
            ..SimulationConfig::default()
        }
        .with_coverage(40);
        let realistic = SimulationConfig::independent_copies(HardwareProfile::OxfordNanopore, 40, 42);
        let doubled_rate = NoiseEngine::new(doubled).simulate(&collection).avg_error_rate();
        let realistic_rate = NoiseEngine::new(realistic).simulate(&collection).avg_error_rate();
        assert!(
            realistic_rate < doubled_rate * 0.75,
            "realistic {realistic_rate} vs doubled {doubled_rate}"
        );
    }

    #[test]
    fn decay_drops_the_older_channels_copies_at_the_arrhenius_rate() {
        use crate::decay::{strand_survival, StorageMedium};
        // 10 strands x 400 copies of 24 nt, in bone at 25 °C for 500 years.
        let collection = make_test_collection();
        let config = SimulationConfig { channel: Channel::IndependentCopies, ..SimulationConfig::pristine() }
            .with_coverage(400)
            .with_storage(StorageMedium::Bone, 25.0, 500.0);
        let result = NoiseEngine::new(config.clone()).simulate(&collection);
        let expected_loss = 1.0 - strand_survival(config.decay_rate, 24, 500.0);
        let observed_loss = result.decayed_count as f64 / 4000.0;
        assert!(
            (observed_loss - expected_loss).abs() < 0.03,
            "observed {observed_loss}, expected {expected_loss}"
        );
        assert_eq!(result.pool.intact_count(), 4000 - result.decayed_count);
    }

    #[test]
    fn decay_breaks_molecules_at_the_arrhenius_rate() {
        use crate::decay::{strand_survival, StorageMedium};
        let collection = make_test_collection();
        let config = SimulationConfig::pristine().with_copies(400.0).with_storage(StorageMedium::Bone, 25.0, 500.0);
        let result = NoiseEngine::new(config.clone()).simulate(&collection);
        let expected = 4000.0 * (1.0 - strand_survival(config.decay_rate, 24, 500.0));
        assert!((result.decayed_count as f64 - expected).abs() < 4.0 * expected.sqrt(), "{} of {expected}", result.decayed_count);
    }

    #[test]
    fn decay_is_off_unless_requested() {
        let collection = make_test_collection();
        let result = NoiseEngine::new(SimulationConfig::pristine().with_coverage(50)).simulate(&collection);
        assert_eq!(result.decayed_count, 0);
        // Encapsulated DNA barely changes over a decade even at room temperature.
        let short = SimulationConfig::pristine()
            .with_coverage(50)
            .with_storage(crate::decay::StorageMedium::Encapsulated, 25.0, 10.0);
        assert_eq!(NoiseEngine::new(short).simulate(&collection).decayed_count, 0);
    }

    #[test]
    fn test_reproducibility() {
        let collection = make_test_collection();

        let r1 = NoiseEngine::new(SimulationConfig::twist_illumina().with_seed(123))
            .simulate(&collection);
        let r2 = NoiseEngine::new(SimulationConfig::twist_illumina().with_seed(123))
            .simulate(&collection);

        // Same seed should produce same results
        assert_eq!(r1.pool.intact_count(), r2.pool.intact_count());
        assert_eq!(
            r1.pool.total_errors().total(),
            r2.pool.total_errors().total()
        );
    }
}
