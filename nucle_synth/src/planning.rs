//! # Parity Planning
//!
//! Reed-Solomon parity can replace any strand that is missing, but only up
//! to its parity count per stripe, and no decoder can rebuild a strand that
//! no read covers. How many strands go unread is a property of the channel:
//! dropout, the spread of reads across strands, and how many reads each
//! strand gets. Through the measured low-fidelity array channel at 3 reads
//! per strand about a fifth of strands get no read at all, so 16 parity
//! strands for 64 data strands lose the file more often than not.
//!
//! A strand can be lost three ways, counted in [`StrandOutcomes`]: no read
//! survives, reads survive but none decodes, or it decodes to the wrong
//! strand. [`share_without_a_read`] and [`unread_share`] tell the first; the
//! caller measures the other two with its own decoder.
//!
//! What a stripe with so many of each survives is what the decoder does
//! (`nucle_ecc::reed_solomon`):
//!
//! - A missing strand takes one parity strand.
//! - Strands that are wrong all along are found together, at all places of the
//!   stripe, and take one each and one more for the finding.
//! - A strand with a few wrong symbols is corrected at those places, for two
//!   parity strands at each. So such strands take two for each of them that is
//!   wrong in the same place, where most are, and not two each. Reading also
//!   leaves every strand out in turn and asks the file's hash. So one alone
//!   takes one, and of several in one place one does.
//!
//! Losses are independent in the simulator, so the chance that these come to
//! at most the parity is a sum over how many there are of each.
//! [`failure_probability`] is that sum, for a plan and for a forecast alike.
//! [`parity_for`] picks the smallest parity per stripe that keeps the chance of
//! losing any stripe under a target, from shares at the upper end of what the
//! trial leaves open.

use crate::decay::binomial_cdf;
use crate::noise::{NoiseEngine, SimulationConfig};
use nucle_codec::base::{DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::stable_rng::StableRng;
use std::sync::OnceLock;

/// Symbols per Reed-Solomon codeword over GF(256), data and parity together;
/// mirrors the striping of `nucle_ecc::reed_solomon::ReedSolomon`.
pub const RS_MAX_SYMBOLS: usize = 256;

/// Sample strands a planner should simulate: enough to put a loss rate near
/// a fifth within about a percentage point.
pub const DEFAULT_LOSS_SAMPLES: usize = 4000;

/// Strands drawn where the channel says how many reads each gets without making
/// them. At 10 reads per strand 0.9 in 100 have none, and 4,000 strands give
/// anything from 0.6 to 1.2.
const LOSS_DRAWS: usize = 100_000;

/// The share of strands of `len` bases that get no read through `config`,
/// seeded independently of it as [`unread_share`] is. `None` for a channel that
/// only a simulation can tell it of.
pub fn share_without_a_read(config: &SimulationConfig, len: usize) -> Option<f64> {
    let probe = SimulationConfig { seed: config.seed ^ 0x9E37_79B9_7F4A_7C15, ..config.clone() };
    probe.share_without_a_read(len, LOSS_DRAWS)
}

/// The share of `strands` that get no read `usable` accepts after passing
/// through `config`, its coverage included. Seeded independently of
/// `config`, so planning never shifts the noise a later write or read sees.
pub fn unread_share(config: &SimulationConfig, strands: &[DnaStrand], usable: impl Fn(&DnaStrand) -> bool) -> f64 {
    if strands.is_empty() {
        return 0.0;
    }
    let mut probe = config.clone();
    probe.seed = config.seed ^ 0x9E37_79B9_7F4A_7C15;
    let result = NoiseEngine::new(probe).simulate(&StrandCollection::from_strands(strands.to_vec(), 0));
    let mut read = vec![false; strands.len()];
    for s in result.pool.strands.iter().filter(|s| s.is_intact && !s.is_truncated) {
        if !read[s.source] && usable(&s.sequence) {
            read[s.source] = true;
        }
    }
    read.iter().filter(|&&r| !r).count() as f64 / strands.len() as f64
}

/// The chance that a random strand of `strand_len` nucleotides gets no
/// intact read through `config`, from `samples` strands or more.
pub fn strand_loss_probability(config: &SimulationConfig, strand_len: usize, samples: usize) -> f64 {
    if let Some(share) = share_without_a_read(config, strand_len) {
        return share;
    }
    let mut rng = StableRng::seed_from_u64(0x0D15_EA5E ^ strand_len as u64);
    let strands: Vec<DnaStrand> = (0..samples)
        .map(|_| DnaStrand::new((0..strand_len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect()))
        .collect();
    unread_share(config, &strands, |_| true)
}

/// How each strand of a file fares through a channel, as shares of all
/// strands.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StrandOutcomes {
    /// No usable read.
    pub unread: f64,
    /// Read, but no read or consensus decodes.
    pub undecoded: f64,
    /// Decoded to something other than the strand written.
    pub wrong: f64,
    /// Those of the wrong ones that are so in a quarter of their Reed-Solomon
    /// symbols or fewer, mostly in one.
    #[serde(default)]
    pub slight: f64,
    /// The share of its symbols that such a strand has wrong.
    #[serde(default)]
    pub slight_off: f64,
    /// Symbols of a strand.
    #[serde(default)]
    pub places: usize,
}

impl StrandOutcomes {
    /// A channel whose only loss is strands nobody reads.
    pub fn unread_only(unread: f64) -> Self {
        Self { unread, ..Self::default() }
    }

    /// Strands that leave a gap: unread or undecoded.
    pub fn missing(&self) -> f64 {
        (self.unread + self.undecoded).min(1.0)
    }
}

/// What a trial found of a file's strands, before anything is made of it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StrandTrial {
    /// Data strands the file encodes to.
    pub data_strands: usize,
    /// Share of strands with no usable read.
    pub unread: f64,
    /// Strands that had one and were decoded, and how many of them came back
    /// with nothing and with the wrong strand.
    pub attempts: usize,
    pub undecoded: usize,
    pub wrong: usize,
    /// How many of the wrong ones are so in a quarter of their Reed-Solomon
    /// symbols or fewer, mostly in one, and in how many of them together.
    pub slightly: usize,
    pub slight_places: usize,
    /// Symbols of a strand.
    pub places: usize,
}

impl StrandTrial {
    /// The shares to plan with. The trial is far smaller than the sample for
    /// the unread ones, so each of its rates is taken at the upper end of its
    /// 95% Wilson interval: none failing in 200 tries still allows about 2%.
    pub fn at_worst(&self) -> StrandOutcomes {
        self.shares(|count| wilson_upper(count, self.attempts))
    }

    /// The shares as they were found.
    pub fn as_found(&self) -> StrandOutcomes {
        self.shares(|count| count as f64 / self.attempts.max(1) as f64)
    }

    fn shares(&self, rate: impl Fn(usize) -> f64) -> StrandOutcomes {
        let of_all = |count: usize| (1.0 - self.unread) * rate(count);
        let slight = of_all(self.slightly);
        let places = self.places.max(1);
        StrandOutcomes {
            unread: self.unread,
            undecoded: of_all(self.undecoded),
            wrong: (of_all(self.wrong - self.slightly) + slight).min(1.0),
            slight,
            slight_off: (self.slight_places as f64 / (self.slightly * places).max(1) as f64).max(1.0 / places as f64),
            places,
        }
    }

    /// Counts a strand that came back with `off` of its symbols wrong.
    pub fn count_wrong(&mut self, off: usize) {
        self.wrong += usize::from(off > 0);
        if off > 0 && 4 * off <= self.places {
            self.slightly += 1;
            self.slight_places += off;
        }
    }
}

/// The upper end of the 95% Wilson score interval for `hits` in `trials`;
/// zero with no trials, since there is then nothing to bound.
fn wilson_upper(hits: usize, trials: usize) -> f64 {
    if trials == 0 {
        return 0.0;
    }
    let (n, p, z2) = (trials as f64, hits as f64 / trials as f64, 1.96f64 * 1.96);
    let centre = p + z2 / (2.0 * n);
    let spread = (z2 * (p * (1.0 - p) / n + z2 / (4.0 * n * n))).sqrt();
    ((centre + spread) / (1.0 + z2 / n)).min(1.0)
}

/// The logarithm of `n!`. Those for a stripe are worked out once.
fn ln_factorial(n: usize) -> f64 {
    static KNOWN: OnceLock<Vec<f64>> = OnceLock::new();
    let known = KNOWN.get_or_init(|| {
        let mut sum = 0.0;
        let next = |i: usize| {
            sum += (i.max(1) as f64).ln();
            sum
        };
        (0..=RS_MAX_SYMBOLS).map(next).collect()
    });
    known.get(n).copied().unwrap_or_else(|| known[RS_MAX_SYMBOLS] + (RS_MAX_SYMBOLS + 1..=n).map(|i| (i as f64).ln()).sum::<f64>())
}

/// P(X = k) for X ~ Binomial(n, p), in log space.
fn binomial_pmf(n: usize, k: usize, p: f64) -> f64 {
    if k > n {
        return 0.0;
    }
    if p <= 0.0 || p >= 1.0 {
        let certain = if p <= 0.0 { 0 } else { n };
        return if k == certain { 1.0 } else { 0.0 };
    }
    let ln_choose = ln_factorial(n) - ln_factorial(k) - ln_factorial(n - k);
    (ln_choose + k as f64 * p.ln() + (n - k) as f64 * (1.0 - p).ln()).exp()
}

/// The counts of a binomial that are not next to impossible, and how likely
/// each is.
fn likely(n: usize, p: f64) -> impl Iterator<Item = (usize, f64)> {
    const HARDLY: f64 = 1e-13;
    (0..=n).map(move |k| (k, binomial_pmf(n, k, p))).skip_while(|&(_, chance)| chance < HARDLY).take_while(|&(_, chance)| chance >= HARDLY)
}

/// The chance that a stripe of `n` strands, `parity` of them parity, comes out:
/// that the decoder corrects what is missing and wrong in it (see the module's
/// documentation).
fn stripe_survival(n: usize, parity: usize, outcomes: &StrandOutcomes) -> f64 {
    if outcomes.wrong <= 0.0 {
        return binomial_cdf(n, parity, outcomes.missing());
    }
    let slight = outcomes.slight.min(outcomes.wrong).clamp(0.0, 1.0);
    // Of the strands that are not one kind, the share that is the next.
    let of_rest = |share: f64, rest: f64| if rest > 0.0 { (share / rest).clamp(0.0, 1.0) } else { 0.0 };
    let all_along = of_rest(outcomes.wrong - slight, 1.0 - slight);
    let missing = of_rest(outcomes.missing(), 1.0 - outcomes.wrong);
    // For so many strands that are not wrong, the chance that up to 0, 1, 2 and
    // so on of them are missing.
    let mut up_to: Vec<Vec<f64>> = vec![Vec::new(); n + 1];
    let mut missing_up_to = |strands: usize, most: usize| -> f64 {
        if most >= strands {
            return 1.0;
        }
        let sums = &mut up_to[strands];
        if sums.is_empty() {
            let mut sum = 0.0;
            sums.extend((0..=parity).map(|k| {
                sum += binomial_pmf(strands, k, missing);
                sum.min(1.0)
            }));
        }
        sums[most]
    };
    // With `most` parity strands gone to those with few wrong symbols.
    let mut without_slight = |n: usize, most: usize, any_slight: bool| -> f64 {
        let comes = likely(n, all_along).map(|(wrong, chance)| {
            // Left out, a strand is no help to find others, which takes one.
            let finding = match (wrong > 0, any_slight) {
                (true, true) => most.max(2),
                (true, false) => 1,
                (false, _) => most,
            };
            parity.checked_sub(wrong + finding).map_or(0.0, |left| chance * missing_up_to(n - wrong, left))
        });
        comes.sum()
    };
    let mut comes = 0.0;
    for (few, chance) in likely(n, slight) {
        if few < 2 {
            comes += chance * without_slight(n - few, few, few > 0);
            continue;
        }
        // How many of them are wrong in the same place, where most are.
        let mut before = 0.0;
        for together in 1..=few {
            let no_more = if together == few { 1.0 } else { binomial_cdf(few, together, outcomes.slight_off).powf(outcomes.places as f64) };
            let most = if together > 1 { 2 * together - 1 } else { 2 };
            if no_more - before > 1e-12 {
                comes += chance * (no_more - before) * without_slight(n - few, most, true);
            }
            before = no_more;
            if 1.0 - before < 1e-12 {
                break;
            }
        }
    }
    comes.min(1.0)
}

/// The chance that all stripes of `data_strands` strands come out, at `parity`
/// parity strands for each and the chance `of_stripe` for one with so many
/// strands, parity included.
fn all_stripes(data_strands: usize, parity: usize, of_stripe: impl Fn(usize) -> f64) -> f64 {
    let per_stripe = RS_MAX_SYMBOLS.saturating_sub(parity).max(1);
    let (full, rest) = (data_strands / per_stripe, data_strands % per_stripe);
    let of_full = if full > 0 { of_stripe(per_stripe + parity).powf(full as f64) } else { 1.0 };
    of_full * if rest > 0 { of_stripe(rest + parity) } else { 1.0 }
}

/// The chance a file of `data_strands` strands with `parity` parity strands
/// per stripe cannot be rebuilt when its strands fare as `outcomes` says,
/// independently.
pub fn failure_probability(data_strands: usize, parity: usize, outcomes: &StrandOutcomes) -> f64 {
    let survive = all_stripes(data_strands, parity, |n| stripe_survival(n, parity, outcomes));
    (1.0 - survive).max(0.0)
}

/// The smallest parity per stripe that keeps [`failure_probability`] at or
/// below `max_failure`, or `None` if no parity a stripe can hold does.
pub fn parity_for(data_strands: usize, outcomes: &StrandOutcomes, max_failure: f64) -> Option<usize> {
    if data_strands == 0 || (outcomes.missing() <= 0.0 && outcomes.wrong <= 0.0) {
        return Some(0);
    }
    let meets = |parity: usize| failure_probability(data_strands, parity, outcomes) <= max_failure;
    // The chance falls with each parity strand more, so look in ever larger
    // steps, and then between the last two.
    let mut enough = (0..).map(|step| (1usize << step) - 1).take_while(|&parity| parity < RS_MAX_SYMBOLS).find(|&parity| meets(parity))?;
    let mut too_few = match enough {
        0 => return Some(0),
        _ => enough / 2,
    };
    while enough - too_few > 1 {
        let middle = (enough + too_few) / 2;
        if meets(middle) {
            enough = middle;
        } else {
            too_few = middle;
        }
    }
    Some(enough)
}

/// A parity plan for one file through one channel.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParityPlan {
    /// Data strands the file encodes to.
    pub data_strands: usize,
    /// How its strands fare through the channel.
    pub outcomes: StrandOutcomes,
    /// Parity strands per Reed-Solomon stripe.
    pub parity: usize,
    /// Chance the file still cannot be rebuilt at that parity.
    pub failure_probability: f64,
}

impl ParityPlan {
    /// [`parity_for`] as a plan; `None` when even a stripe that is nearly
    /// all parity cannot meet `max_failure`.
    pub fn new(data_strands: usize, outcomes: StrandOutcomes, max_failure: f64) -> Option<Self> {
        let parity = parity_for(data_strands, &outcomes, max_failure)?;
        Some(Self {
            data_strands,
            outcomes,
            parity,
            failure_probability: failure_probability(data_strands, parity, &outcomes),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::HardwareProfile;

    /// A trial of 1,000 strands: `(how many, wrong in so many of 40 symbols)`.
    fn trial(unread: f64, off: &[(usize, usize)]) -> StrandTrial {
        let mut trial = StrandTrial { unread, attempts: 1_000, places: 40, ..StrandTrial::default() };
        off.iter().for_each(|&(strands, off)| (0..strands).for_each(|_| trial.count_wrong(off)));
        trial
    }

    /// Each wrong strand counted as two missing ones, whatever the decoder
    /// needs for it: 1 KB in ternary from 10 nanopore reads was planned 46
    /// parity strands, and 700 of 700 files came back with 12.
    #[test]
    fn a_wrong_strand_costs_what_the_decoder_takes_for_it() {
        let survives = |n: usize, parity: usize, trial: StrandTrial| stripe_survival(n, parity, &trial.as_found());
        assert_eq!(survives(48, 0, trial(0.0, &[])), 1.0);
        let missing = trial(0.1, &[]);
        assert!((survives(50, 6, missing) - binomial_cdf(50, 6, 0.1)).abs() < 1e-12);

        // Wrong all along: up to one less than the parity, and one alone too
        // takes two.
        let along = trial(0.0, &[(100, 30)]);
        assert_eq!((along.wrong, along.slightly), (100, 0));
        assert!((survives(50, 7, along) - binomial_cdf(50, 6, 0.1)).abs() < 1e-12);
        assert!((survives(50, 1, along) - 0.9f64.powi(50)).abs() < 1e-12);

        // Wrong in one symbol: one can be left out, and of more than one those
        // that meet in one place count, for two each.
        let slight = trial(0.0, &[(200, 1)]);
        assert_eq!((slight.wrong, slight.slightly, slight.slight_places), (200, 200, 200));
        let one_or_none = 0.8f64.powi(5) + 5.0 * 0.2 * 0.8f64.powi(4);
        assert!((survives(5, 1, slight) - one_or_none).abs() < 1e-12);
        // Two of two strands are in one place once in 40 times, and take three.
        let meet = 1.0 - (1.0 - 1.0 / 1600.0f64).powi(40);
        assert!((survives(2, 2, slight) - (1.0 - 0.04 * meet)).abs() < 1e-9 && (survives(2, 3, slight) - 1.0).abs() < 1e-12);
        assert!(survives(48, 6, slight) > 0.99 && survives(48, 6, trial(0.2, &[])) < 0.2);

        // Both kinds, and missing ones: nothing is counted twice or left out.
        let all = trial(0.1, &[(100, 30), (100, 2)]);
        assert!((survives(20, 200, all) - 1.0).abs() < 1e-9);
        assert!(survives(50, 20, all) < survives(50, 21, all) && survives(50, 20, all) < survives(50, 20, missing));
    }

    #[test]
    fn measured_low_fidelity_reads_leave_a_fifth_of_strands_unread_at_three_reads() {
        let at = |coverage| {
            strand_loss_probability(&SimulationConfig::realistic(HardwareProfile::ArrayLowFidelity, coverage, 1), 192, 4000)
        };
        let (three, six) = (at(3), at(6));
        // The diagnosis measured 21.7% and 11.7% on 640 HEDGES strands.
        assert!((0.17..0.27).contains(&three), "{three}");
        assert!((0.08..0.16).contains(&six), "{six}");
        let pristine = SimulationConfig::realistic(HardwareProfile::Pristine, 3, 1);
        assert_eq!(strand_loss_probability(&pristine, 192, 1000), 0.0);
        // Reads the caller cannot use count as no read.
        let strands = vec![DnaStrand::new(vec![Nucleotide::A; 40]); 10];
        assert_eq!(unread_share(&pristine, &strands, |_| false), 1.0);
    }

    #[test]
    fn parity_grows_with_loss_and_meets_its_target() {
        let fifth = StrandOutcomes::unread_only(0.217);
        // 64 data strands at a fifth lost: 16 parity fails more often than not.
        assert!(failure_probability(64, 16, &fifth) > 0.5);
        let p = parity_for(64, &fifth, 1e-3).unwrap();
        assert!(failure_probability(64, p, &fifth) <= 1e-3);
        assert!(failure_probability(64, p - 1, &fifth) > 1e-3, "{p} is not the smallest");
        let plan = ParityPlan::new(64, fifth, 1e-3).unwrap();
        assert_eq!((plan.data_strands, plan.parity), (64, p));
        assert!(parity_for(64, &StrandOutcomes::unread_only(0.05), 1e-3).unwrap() < p);
        assert_eq!(parity_for(64, &StrandOutcomes::default(), 1e-3), Some(0));
        // Nine strands in ten lost still fits, with ten data strands to a
        // stripe; a channel that reads nothing does not.
        assert_eq!(parity_for(64, &StrandOutcomes::unread_only(0.9), 1e-3), Some(246));
        assert_eq!(parity_for(64, &StrandOutcomes::unread_only(1.0), 1e-3), None);
    }

    #[test]
    fn a_clean_decode_trial_still_allows_a_little_failure() {
        let of = |trial: StrandTrial| StrandTrial { attempts: 200, ..trial }.at_worst();
        let clean = of(trial(0.2, &[]));
        assert!((0.014..0.016).contains(&clean.undecoded), "{clean:?}");
        // As much for each way to be wrong.
        assert_eq!((clean.slight, clean.wrong), (clean.undecoded, 2.0 * clean.undecoded));
        assert_eq!((clean.slight_off, clean.places), (1.0 / 40.0, 40));
        let some = StrandTrial { undecoded: 10, ..trial(0.2, &[]) };
        assert!(of(some).undecoded > 0.8 * 10.0 / 200.0);
        assert_eq!(StrandTrial { unread: 1.0, ..StrandTrial::default() }.at_worst().missing(), 1.0);
    }

    #[test]
    fn large_files_split_into_stripes_like_reed_solomon() {
        // Three full stripes, one that is not full, and two and a part.
        let half_if = |strands: usize| move |n: usize| if n == strands { 0.5 } else { 0.0 };
        assert_eq!(all_stripes(600, 56, half_if(256)), 0.125);
        assert_eq!(all_stripes(64, 16, half_if(80)), 0.5);
        assert_eq!(all_stripes(2 * (RS_MAX_SYMBOLS - 16) + 5, 16, |n| if n == RS_MAX_SYMBOLS { 0.5 } else { n as f64 }), 0.25 * 21.0);
        // More stripes, each a chance to fail.
        let tenth = StrandOutcomes::unread_only(0.1);
        assert!(failure_probability(600, 40, &tenth) > failure_probability(150, 40, &tenth));
    }
}
