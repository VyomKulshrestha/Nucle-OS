//! # Ways of making and reading a pool
//!
//! For the channel in [`crate::molecules`], a profile gives the molecules a
//! synthesis makes ([`HardwareProfile::synthesis`]) and how an instrument
//! reads them ([`HardwareProfile::instrument`]). Errors per base, outside
//! runs of one base:
//!
//! | Profile | In the molecule | In each read | Fitted on |
//! |---|---:|---:|---|
//! | Twist | 0.07% | | DNAformer, Illumina reads (Bar-Lev et al. 2025) |
//! | Illumina | | 0.05% | the same |
//! | Nanopore: MinION, fast or early base calls | | 5.0% | Clustered Nanopore Reads (Srinivasavaradhan et al. 2021) |
//! | Nanopore, super-accurate calls | | 1.2% | DNA-MGC+, PromethION R10.4.1 (Khabbaz et al. 2026) |
//! | Array pool, high fidelity | 0.07% | 0.04% | ERP173549 (Gimpel et al. 2026) |
//! | Array pool, low fidelity | 1.1% | 0.4% | ERP173549 |
//! | IDT oPools, column synthesis | 0.08%, 0.8% | | assumed: no public reads to fit |
//!
//! A sequencer's pool is taken to be made by Twist, and a synthesizer's to
//! be read by Illumina. The two array pools were measured from synthesis to
//! reads: runs ERR15127739 (high fidelity, 692,992 read pairs) and
//! ERR15127744 (low fidelity, 1,041,806 pairs), read 1, the 10,833
//! non-repetitive 129 nt references. Which of their substitutions sit in
//! the molecule comes from the diluted runs of the same pools, where two
//! reads of a strand are often of one molecule and then share them.
//!
//! [`HardwareProfile::error_rates`] and [`HardwareProfile::to_error_model`]
//! give the numbers of the older channel, in which every read is a molecule
//! of its own ([`crate::noise::Channel::IndependentCopies`]).

use crate::errors::{ErrorRates, MeasuredFeatures, StandardErrorModel};
use crate::molecules::{Errors, Instrument, Library, Synthesis, Yield};
use serde::{Serialize, Deserialize};

/// Enumeration of known hardware platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareProfile {
    /// Illumina short-read sequencing (e.g., NovaSeq, MiSeq).
    /// Low error rate, substitution-dominant, quality degrades at 3' end.
    Illumina,

    /// Oxford Nanopore MinION with fast or early base calls: about 5.5%
    /// errors per base, more in homopolymers.
    OxfordNanopore,

    /// Oxford Nanopore R10.4.1 with super-accurate base calls: about 1.3%.
    OxfordNanoporeSup,

    /// Twist Bioscience silicon-chip oligo synthesis.
    /// Very low error rate, deletion-dominant.
    TwistBioscience,

    /// IDT oPools array-based synthesis.
    /// Low error rate, deletion-dominant.
    Idt,

    /// Traditional column-based phosphoramidite synthesis.
    /// Higher error rate, deletion + truncation dominant.
    ColumnSynthesis,

    /// No errors — pristine channel for baseline testing.
    Pristine,

    /// A high-fidelity array oligo pool, measured end to end on real reads
    /// (ERR15127739). Already includes sequencing.
    ArrayHighFidelity,

    /// A low-fidelity array oligo pool, measured end to end on real reads
    /// (ERR15127744): about 14x the high-fidelity error, transition-dominated
    /// and almost entirely in the molecules. Already includes sequencing.
    ArrayLowFidelity,
}

impl HardwareProfile {
    /// The error rates of the older channel, where strands are lost at a
    /// rate ([`crate::noise::Channel::IndependentCopies`]).
    pub fn error_rates(&self) -> ErrorRates {
        match self {
            HardwareProfile::Illumina => ErrorRates {
                substitution: 0.001,    // ~0.1% (Q30); measured 2.8e-4 (R1) to 7.1e-4 (R2)
                insertion: 0.00002,     // measured sequencing-attributed 2.8e-6 to 1.9e-5
                deletion: 0.00002,      // measured sequencing-attributed 4.8e-6 to 1.9e-5
                strand_dropout: 0.02,   // ~2% strand loss
                truncation: 0.0,        // Not applicable (sequencing, not synthesis)
            },

            HardwareProfile::OxfordNanopore => ErrorRates {
                substitution: 0.03,     // ~3% (R10.4 + SUP)
                insertion: 0.02,        // ~2%
                deletion: 0.02,         // ~2%
                strand_dropout: 0.03,   // ~3%
                truncation: 0.0,
            },

            HardwareProfile::OxfordNanoporeSup => ErrorRates {
                substitution: 0.0044,
                insertion: 0.0019,
                deletion: 0.0059,
                strand_dropout: 0.0,
                truncation: 0.0,
            },

            HardwareProfile::TwistBioscience => ErrorRates {
                substitution: 0.0001,   // ~0.01%
                insertion: 0.00005,     // ~0.005%
                deletion: 0.0003,       // ~0.03% (dominant error)
                strand_dropout: 0.01,   // ~1%
                truncation: 0.005,      // ~0.5% truncation
            },

            HardwareProfile::Idt => ErrorRates {
                substitution: 0.0002,   // ~0.02%
                insertion: 0.0001,      // ~0.01%
                deletion: 0.0005,       // ~0.05%
                strand_dropout: 0.015,  // ~1.5%
                truncation: 0.008,      // ~0.8%
            },

            HardwareProfile::ColumnSynthesis => ErrorRates {
                substitution: 0.002,    // ~0.2%
                insertion: 0.001,       // ~0.1%
                deletion: 0.005,        // ~0.5% (dominant)
                strand_dropout: 0.03,   // ~3%
                truncation: 0.02,       // ~2% (incomplete coupling)
            },

            HardwareProfile::Pristine => ErrorRates::zero(),

            // Run-of-1 indel rates; homopolymer factors raise longer runs.
            // Dropout = references with no reads at all.
            HardwareProfile::ArrayHighFidelity => ErrorRates {
                substitution: 7.47e-4,
                insertion: 5.52e-5,
                deletion: 2.63e-4,
                strand_dropout: 81.0 / 10_833.0,
                truncation: 0.0,
            },

            HardwareProfile::ArrayLowFidelity => ErrorRates {
                substitution: 9.82e-3,
                insertion: 7.28e-4,
                deletion: 4.23e-3,
                strand_dropout: 58.0 / 10_833.0,
                truncation: 0.0,
            },
        }
    }

    /// For the older channel: standard deviation of ln(reads per strand /
    /// mean); 0 gives every strand the same coverage. Measured 0.77 and 1.14
    /// for the two array pools.
    pub fn coverage_log_sigma(&self) -> f64 {
        match self {
            HardwareProfile::ArrayHighFidelity => 0.77,
            HardwareProfile::ArrayLowFidelity => 1.14,
            _ => 0.0,
        }
    }

    /// Whether this profile was measured end to end, sequencing included,
    /// so no separate sequencing stage should be added on top.
    pub fn includes_sequencing(&self) -> bool {
        matches!(self, HardwareProfile::ArrayHighFidelity | HardwareProfile::ArrayLowFidelity)
    }

    /// The measured channel structure of the array-pool profiles.
    fn measured_features(&self) -> Option<MeasuredFeatures> {
        // Substitution rates per reference base, rows/columns A, T, G, C.
        match self {
            HardwareProfile::ArrayHighFidelity => Some(MeasuredFeatures {
                substitution: [
                    [0.0, 2.669e-4, 3.517e-4, 2.86e-5],
                    [1.405e-4, 0.0, 5.18e-5, 1.650e-4],
                    [2.563e-4, 6.942e-4, 0.0, 5.49e-5],
                    [4.136e-4, 4.785e-4, 7.86e-5, 0.0],
                ],
                first_base_sub_factor: 6.5,
                sub_ramp: (0.7, 1.3),
                ins_ramp: (1.0, 1.0),
                del_ramp: (1.0, 1.0),
                homopolymer_del: [1.0, 1.14, 1.10, 1.19, 1.11, 2.42],
                homopolymer_ins: [1.0, 1.03, 0.99, 1.02, 1.11, 3.11],
            }),
            HardwareProfile::ArrayLowFidelity => Some(MeasuredFeatures {
                substitution: [
                    [0.0, 5.075e-3, 7.048e-3, 8.698e-4],
                    [1.825e-3, 0.0, 5.759e-4, 7.713e-3],
                    [5.565e-3, 1.887e-3, 0.0, 6.505e-4],
                    [6.645e-4, 7.360e-3, 4.806e-4, 0.0],
                ],
                first_base_sub_factor: 1.33,
                sub_ramp: (0.85, 1.12),
                ins_ramp: (1.35, 0.62),
                del_ramp: (1.1, 0.95),
                homopolymer_del: [1.0, 1.04, 1.07, 1.10, 1.21, 1.75],
                homopolymer_ins: [1.0, 1.80, 2.06, 2.29, 2.35, 3.03],
            }),
            _ => None,
        }
    }

    /// The molecules of a pool made this way. A sequencer's pool is taken
    /// to be made by Twist.
    pub fn synthesis(&self) -> Synthesis {
        match self {
            HardwareProfile::Pristine => Synthesis { amounts: Yield::EVEN, errors: Errors::none(), gaps: 0.0 },
            HardwareProfile::ArrayHighFidelity | HardwareProfile::ArrayLowFidelity => {
                let (amounts, gaps) = match self {
                    HardwareProfile::ArrayHighFidelity => (Yield { spread: 0.25, weak: 0.5 }, 0.0025),
                    _ => (Yield { spread: 0.60, weak: 1.0 }, 0.009),
                };
                let rates = self.error_rates();
                let features = self.measured_features().unwrap_or_else(|| Errors::none().features);
                Synthesis {
                    amounts,
                    errors: Errors {
                        insertion: rates.insertion,
                        deletion: rates.deletion,
                        features: features.with_substitutions_times(self.substitutions_in_molecule()),
                        repeats: 0.99,
                        hot_spots: 0.0,
                    },
                    gaps,
                }
            }
            // Assumed: IDT's and column synthesis' rates, and the amounts of
            // electrochemical synthesis at 50% GC (Gimpel et al. 2023).
            HardwareProfile::Idt => Synthesis { amounts: UNMEASURED_YIELD, errors: Errors::uniform(0.0002, 0.0001, 0.0005), gaps: 0.005 },
            HardwareProfile::ColumnSynthesis => Synthesis { amounts: UNMEASURED_YIELD, errors: Errors::uniform(0.002, 0.001, 0.005), gaps: 0.005 },
            HardwareProfile::TwistBioscience | HardwareProfile::Illumina | HardwareProfile::OxfordNanopore | HardwareProfile::OxfordNanoporeSup => Synthesis {
                amounts: Yield { spread: 0.25, weak: 0.08 },
                errors: Errors { insertion: 5.0e-5, deletion: 2.1e-4, features: twist_read_by_illumina(0.45), repeats: 0.99, hot_spots: 0.0 },
                gaps: 0.005,
            },
        }
    }

    /// How a pool is read. A synthesizer's is taken to be read by Illumina.
    pub fn instrument(&self) -> Instrument {
        // Most reads have no error of the sequencer's and a few have many.
        // The low-fidelity pool's reads also carry the errors of its error-prone
        // polymerase, which fall on all of them alike.
        let illumina = |features: MeasuredFeatures| Instrument {
            errors: Errors { insertion: 1.0e-5, deletion: 1.0e-5, features, repeats: 0.99, hot_spots: HOT_SPOTS },
            unevenness: if *self == HardwareProfile::ArrayLowFidelity { 1.0 } else { 30.0 },
            library: Library::MERGED_PAIRS,
        };
        match self {
            HardwareProfile::Pristine => Instrument { errors: Errors::none(), unevenness: 0.0, library: Library::MERGED_PAIRS },
            HardwareProfile::OxfordNanopore => Instrument {
                errors: Errors {
                    insertion: 0.0182,
                    deletion: 0.0147,
                    features: MeasuredFeatures {
                        substitution: [
                            [0.0, 3.0e-3, 1.15e-2, 3.0e-3],
                            [3.0e-3, 0.0, 3.0e-3, 1.48e-2],
                            [1.21e-2, 3.4e-3, 0.0, 2.3e-3],
                            [3.2e-3, 1.54e-2, 2.4e-3, 0.0],
                        ],
                        homopolymer_del: [1.0, 1.27, 2.04, 3.4, 5.6, 10.0],
                        homopolymer_ins: [1.0, 1.0, 1.2, 1.4, 1.3, 1.3],
                        ..Errors::none().features
                    },
                    repeats: 0.4,
                    hot_spots: HOT_SPOTS,
                },
                unevenness: 0.22,
                library: Library::LIGATED,
            },
            HardwareProfile::OxfordNanoporeSup => Instrument {
                errors: Errors {
                    insertion: 0.0019,
                    deletion: 0.0056,
                    features: MeasuredFeatures {
                        substitution: [
                            [0.0, 7.0e-4, 1.5e-3, 1.1e-3],
                            [8.0e-4, 0.0, 1.1e-3, 1.8e-3],
                            [4.2e-3, 1.4e-3, 0.0, 1.5e-3],
                            [1.0e-3, 1.9e-3, 1.2e-3, 0.0],
                        ],
                        homopolymer_del: [1.0, 1.0, 1.2, 1.6, 2.4, 6.5],
                        homopolymer_ins: [1.0, 1.05, 1.2, 1.3, 1.3, 1.5],
                        ..Errors::none().features
                    },
                    repeats: 0.4,
                    hot_spots: HOT_SPOTS,
                },
                unevenness: 1.5,
                library: Library::LIGATED,
            },
            HardwareProfile::ArrayHighFidelity | HardwareProfile::ArrayLowFidelity => {
                let features = self.measured_features().unwrap_or_else(|| Errors::none().features);
                illumina(features.with_substitutions_times(1.0 - self.substitutions_in_molecule()))
            }
            HardwareProfile::Illumina | HardwareProfile::TwistBioscience | HardwareProfile::Idt | HardwareProfile::ColumnSynthesis => illumina(twist_read_by_illumina(0.55)),
        }
    }

    /// Of an array pool's substitutions, the share that sits in the
    /// molecules taken from the tube. Two reads share substitutions 0.26 to
    /// 0.55 times as often as insertions in the high-fidelity runs of 2 to 25
    /// copies, and 0.57 to 0.62 times in the low-fidelity runs of 5 to 50
    /// (`channel_check --undiluted`).
    fn substitutions_in_molecule(&self) -> f64 {
        if *self == HardwareProfile::ArrayLowFidelity { 0.60 } else { 0.45 }
    }

    /// Create a StandardErrorModel configured for this hardware.
    pub fn to_error_model(&self) -> StandardErrorModel {
        let model = StandardErrorModel::new(self.name(), self.error_rates());

        // Illumina has position-dependent quality degradation
        if *self == HardwareProfile::Illumina {
            model.with_position_dependence(2.0)
        } else if let Some(features) = self.measured_features() {
            model.with_measured(features)
        } else {
            model
        }
    }

    /// What a figure from this profile should not be read without: how far
    /// other pools are from the one it was fitted to, or that none was.
    pub fn caveat(&self) -> Option<&'static str> {
        match self {
            HardwareProfile::OxfordNanopore => Some(
                "fitted to one MinION pool with 5.8% errors; pools read with fast base calls have 6.4 to 7.0%, \
                 and one of them gives back up to 15 strands in 100 fewer than this profile",
            ),
            HardwareProfile::OxfordNanoporeSup => Some("fitted to one PromethION pool with super-accurate base calls"),
            HardwareProfile::Idt | HardwareProfile::ColumnSynthesis => Some("not fitted to any pool: no public reads were found, so the numbers are assumed"),
            _ => None,
        }
    }

    /// Human-readable name of this platform.
    pub fn name(&self) -> &str {
        match self {
            HardwareProfile::Illumina => "Illumina",
            HardwareProfile::OxfordNanopore => "Oxford Nanopore",
            HardwareProfile::OxfordNanoporeSup => "Oxford Nanopore, super-accurate calls",
            HardwareProfile::TwistBioscience => "Twist Bioscience",
            HardwareProfile::Idt => "IDT oPools",
            HardwareProfile::ColumnSynthesis => "Column Synthesis",
            HardwareProfile::Pristine => "Pristine (no errors)",
            HardwareProfile::ArrayHighFidelity => "Array pool, high fidelity (measured)",
            HardwareProfile::ArrayLowFidelity => "Array pool, low fidelity (measured)",
        }
    }

    /// All available profiles.
    pub fn all() -> Vec<HardwareProfile> {
        vec![
            HardwareProfile::Illumina,
            HardwareProfile::OxfordNanopore,
            HardwareProfile::OxfordNanoporeSup,
            HardwareProfile::TwistBioscience,
            HardwareProfile::Idt,
            HardwareProfile::ColumnSynthesis,
            HardwareProfile::Pristine,
            HardwareProfile::ArrayHighFidelity,
            HardwareProfile::ArrayLowFidelity,
        ]
    }
}

/// For syntheses no public reads show.
const UNMEASURED_YIELD: Yield = Yield { spread: 0.58, weak: 0.05 };

/// How much places in a strand differ in the errors of their reads, the
/// same for every instrument here ([`Errors::hot_spots`]).
const HOT_SPOTS: f64 = 1.1;

/// `part` of the substitutions in DNAformer's Illumina reads of Twist's
/// strands. They cannot be told apart in that pool; the parts are those of
/// the high-fidelity array pool, also Twist's.
fn twist_read_by_illumina(part: f64) -> MeasuredFeatures {
    MeasuredFeatures {
        substitution: [
            [0.0, 2.6e-4, 2.7e-4, 9.0e-5],
            [1.7e-4, 0.0, 7.0e-5, 1.9e-4],
            [3.9e-4, 1.09e-3, 0.0, 1.1e-4],
            [2.6e-4, 5.2e-4, 1.2e-4, 0.0],
        ],
        sub_ramp: (0.7, 1.3),
        homopolymer_del: [1.0, 1.1, 1.14, 1.3, 1.5, 3.7],
        homopolymer_ins: [1.0, 1.0, 1.0, 1.0, 1.0, 3.0],
        ..Errors::none().features
    }
    .with_substitutions_times(part)
}

/// Builder for custom hardware profiles with user-defined error rates.
#[derive(Debug, Clone)]
pub struct CustomProfileBuilder {
    name: String,
    rates: ErrorRates,
    position_dependent: bool,
    end_degradation: f64,
}

impl CustomProfileBuilder {
    /// Start building a custom profile with a name.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            rates: ErrorRates::zero(),
            position_dependent: false,
            end_degradation: 1.0,
        }
    }

    /// Set substitution rate.
    pub fn substitution(mut self, rate: f64) -> Self {
        self.rates.substitution = rate;
        self
    }

    /// Set insertion rate.
    pub fn insertion(mut self, rate: f64) -> Self {
        self.rates.insertion = rate;
        self
    }

    /// Set deletion rate.
    pub fn deletion(mut self, rate: f64) -> Self {
        self.rates.deletion = rate;
        self
    }

    /// Set strand dropout rate.
    pub fn strand_dropout(mut self, rate: f64) -> Self {
        self.rates.strand_dropout = rate;
        self
    }

    /// Set truncation rate.
    pub fn truncation(mut self, rate: f64) -> Self {
        self.rates.truncation = rate;
        self
    }

    /// Enable position-dependent error rates.
    pub fn position_dependent(mut self, end_factor: f64) -> Self {
        self.position_dependent = true;
        self.end_degradation = end_factor;
        self
    }

    /// Build the error model.
    pub fn build(self) -> StandardErrorModel {
        let model = StandardErrorModel::new(&self.name, self.rates);
        if self.position_dependent {
            model.with_position_dependence(self.end_degradation)
        } else {
            model
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ErrorModel;

    #[test]
    fn test_all_profiles_have_names() {
        for profile in HardwareProfile::all() {
            assert!(!profile.name().is_empty());
        }
    }

    #[test]
    fn test_illumina_profile() {
        let rates = HardwareProfile::Illumina.error_rates();
        // Illumina: substitution dominant, very low indel
        assert!(rates.substitution > rates.insertion);
        assert!(rates.substitution > rates.deletion);
        assert!(rates.total_per_base() < 0.01); // < 1% total
    }

    #[test]
    fn test_nanopore_profile() {
        let rates = HardwareProfile::OxfordNanopore.error_rates();
        // Nanopore: higher overall, indel-heavy
        assert!(rates.total_per_base() > 0.01); // > 1% total
        assert!(rates.insertion > 0.01);
        assert!(rates.deletion > 0.01);
    }

    #[test]
    fn test_pristine_profile() {
        let rates = HardwareProfile::Pristine.error_rates();
        assert_eq!(rates.total_per_base(), 0.0);
        assert_eq!(rates.strand_dropout, 0.0);
    }

    #[test]
    fn test_custom_profile_builder() {
        let model = CustomProfileBuilder::new("my-hardware")
            .substitution(0.005)
            .insertion(0.002)
            .deletion(0.003)
            .strand_dropout(0.01)
            .position_dependent(2.5)
            .build();

        assert_eq!(model.name(), "my-hardware");
        let rates = model.error_rates();
        assert!((rates.substitution - 0.005).abs() < f64::EPSILON);
        assert!(model.position_dependent);
    }

    #[test]
    fn test_illumina_position_dependent() {
        let model = HardwareProfile::Illumina.to_error_model();
        assert!(model.position_dependent);
    }

    #[test]
    fn test_twist_not_position_dependent() {
        let model = HardwareProfile::TwistBioscience.to_error_model();
        assert!(!model.position_dependent);
    }
}
