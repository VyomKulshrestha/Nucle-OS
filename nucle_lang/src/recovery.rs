//! How likely a stored file is to come back, for `expect recovery` on a
//! store: from the share of strands the simulator leaves without a read, and
//! the parity the store writes (see `nucle_synth::planning`).

use crate::ast::{Codec, Profile};
use nucle_synth::noise::SimulationConfig;
use nucle_synth::planning::{failure_probability, parity_for, recovery_probability, strand_loss_probability, StrandOutcomes, StrandTrial, DEFAULT_LOSS_SAMPLES, RS_MAX_SYMBOLS};
use nucle_synth::profiles::HardwareProfile;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

pub(crate) fn profile_to_hardware(profile: Profile) -> HardwareProfile {
    match profile {
        Profile::Illumina => HardwareProfile::Illumina,
        Profile::Nanopore => HardwareProfile::OxfordNanopore,
        Profile::Twist => HardwareProfile::TwistBioscience,
        Profile::Idt => HardwareProfile::Idt,
    }
}

/// Reads per strand past which no more are simulated here. A strand that gets
/// none of so many is not there to be read.
const MOST_READS: usize = 30;

/// Reads per strand a simulated store makes and no more. Making and voting on a
/// read takes about 0.15 ms and 2 KB, so 5 KB of file take some seconds here;
/// at 100000x a file of five letters does not come to an end. A few dozen reads
/// already give a strand back at any profile's error rate.
pub(crate) const MOST_READS_SIMULATED: usize = 300;

/// Whether a strand gets a read does not hang on how long it is, and a short
/// one is simulated sooner.
const SAMPLE_LENGTH: usize = 16;

/// The share of a pool's strands that get no read at `coverage`. Each is
/// simulated once in a process.
pub(crate) fn unread(profile: Profile, coverage: usize) -> f64 {
    static KNOWN: Mutex<BTreeMap<(String, usize), f64>> = Mutex::new(BTreeMap::new());
    let coverage = coverage.clamp(1, MOST_READS);
    let key = (profile.to_string(), coverage);
    if let Some(share) = KNOWN.lock().ok().and_then(|known| known.get(&key).copied()) {
        return share;
    }
    let config = SimulationConfig::realistic(profile_to_hardware(profile), coverage as u32, 42);
    let share = strand_loss_probability(&config, SAMPLE_LENGTH, DEFAULT_LOSS_SAMPLES);
    if let Ok(mut known) = KNOWN.lock() {
        known.insert(key, share);
    }
    share
}

/// The chance, in percent, that a file of `data_strands` comes back if every
/// strand with a read is read right. It is no higher than that.
pub(crate) fn chance_percent(unread: f64, parity: usize, data_strands: usize) -> f64 {
    100.0 * (1.0 - failure_probability(data_strands, parity, &StrandOutcomes::unread_only(unread)))
}

/// The most strands of data a file can have and still come back more often
/// than `target` percent of the time. `None` if a file that fills a whole
/// stripe does: how many stripes a file has is only known when it is stored.
pub(crate) fn most_data_strands(unread: f64, parity: usize, target: f64) -> Option<usize> {
    let meets = |data_strands: usize| chance_percent(unread, parity, data_strands) > target;
    let stripe = RS_MAX_SYMBOLS.saturating_sub(parity).max(1);
    if meets(stripe) {
        return None;
    }
    // The chance only falls with each strand more.
    let (mut fits, mut too_many) = (0, stripe);
    while too_many - fits > 1 {
        let middle = (fits + too_many) / 2;
        if meets(middle) {
            fits = middle;
        } else {
            too_many = middle;
        }
    }
    Some(fits)
}

/// How often a file should come back for a store without `expect recovery` to
/// go unremarked, in percent.
pub(crate) const EXPECTED_PERCENT: f64 = 95.0;

/// How far under its target a forecast has to be to be worth a warning, in
/// points. It is the least to expect: ternary and HEDGES files of which 95 in
/// 100 were counted to come back were forecast at 84 or more.
const RUNS_LOW: f64 = 15.0;

/// How often the parity named beside a warning would lose the file: what
/// `nucle store --channel` plans for.
const PLANNED_LOSS: f64 = 0.001;

/// How the strands of a file of 1 KB fare, by codec, profile and reads per
/// strand: its strands of data, the share with no usable read, and of the
/// strands decoded in the trial how many came back with nothing and wrong
/// (`NucleOS::try_strands`). The trial takes seconds, and the checker runs
/// while a program is typed. `the_strand_table_is_what_a_trial_finds` says how
/// the table is made. A Twist pool is read by Illumina, as Illumina's is made
/// by Twist, so it has no lines of its own.
const STRANDS: &str = include_str!("strand_outcomes.txt");

/// What is expected of a stored file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Expected {
    /// About how often it comes back at least, in percent.
    pub percent: f64,
    /// Percent of its strands that are lost or read wrong.
    pub missing: f64,
    /// Parity strands per stripe that would bring it back 99.9% of the time.
    pub parity: Option<usize>,
}

type Trials = BTreeMap<(String, String, usize), StrandTrial>;

fn strand_table() -> &'static Trials {
    static TABLE: OnceLock<Trials> = OnceLock::new();
    TABLE.get_or_init(|| {
        let entry = |line: &str| {
            let mut words = line.split_whitespace();
            let key = (words.next()?.to_string(), words.next()?.to_string(), words.next()?.parse().ok()?);
            let (data_strands, unread) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?);
            let mut count = || words.next()?.parse().ok();
            Some((key, StrandTrial { data_strands, unread, attempts: count()?, undecoded: count()?, wrong: count()? }))
        };
        STRANDS.lines().filter(|line| !line.starts_with('#')).filter_map(entry).collect()
    })
}

/// How often a file of `data_strands`, or one of 1 KB, comes back from
/// `coverage` reads per strand with `parity` parity strands per stripe. For
/// depths between those in the table, the one below. Nothing for a Fountain
/// file: its spare droplets make up for lost strands too, and are not counted
/// here.
pub(crate) fn expected(codec: Codec, profile: Profile, coverage: usize, parity: usize, data_strands: Option<usize>) -> Option<Expected> {
    let profile = if profile == Profile::Twist { Profile::Illumina } else { profile };
    let key = |coverage| (codec.to_string(), profile.to_string(), coverage);
    let (_, trial) = strand_table().range(key(0)..=key(coverage)).next_back()?;
    let (data_strands, found) = (data_strands.unwrap_or(trial.data_strands), trial.as_found());
    Some(Expected {
        percent: 100.0 * recovery_probability(data_strands, parity, &found),
        missing: 100.0 * (found.missing() + found.wrong),
        parity: parity_for(data_strands, &trial.at_worst(), PLANNED_LOSS),
    })
}

impl Expected {
    /// Whether it falls short of `target`, in percent, or of what is expected
    /// of any store.
    pub(crate) fn falls_short(&self, target: Option<f64>) -> bool {
        self.percent + RUNS_LOW < target.unwrap_or(EXPECTED_PERCENT)
    }

    /// The parity that would do, as advice.
    pub(crate) fn advice(&self) -> String {
        match self.parity {
            Some(parity) => format!("`redundancy: {parity}x` would bring it back 99.9% of the time"),
            None => "no parity would make up for that; raise `coverage`".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;
    use nucle_vfs::syscall::{CodecKind, NucleOS};

    #[test]
    fn the_largest_file_is_the_last_that_meets_the_target() {
        for (unread, parity, target) in [(0.05, 4, 99.5), (0.3, 16, 90.0), (0.9, 2, 50.0), (0.01, 8, 99.999)] {
            let most = most_data_strands(unread, parity, target);
            let counted = (1..=RS_MAX_SYMBOLS - parity).find(|&n| chance_percent(unread, parity, n) <= target).map(|n| n - 1);
            assert_eq!(most, counted, "{unread} {parity} {target}");
        }
        assert_eq!(most_data_strands(0.0, 0, 99.999), None);
        assert_eq!(most_data_strands(0.0, 0, 100.0), Some(0));
    }

    #[test]
    fn a_short_strand_gets_a_read_as_often_as_a_long_one() {
        for profile in [Profile::Illumina, Profile::Nanopore, Profile::Twist, Profile::Idt] {
            let config = SimulationConfig::realistic(profile_to_hardware(profile), 1, 42);
            let long = strand_loss_probability(&config, 192, DEFAULT_LOSS_SAMPLES);
            assert!((long - unread(profile, 1)).abs() < 0.02, "{profile}: {long} and {}", unread(profile, 1));
        }
    }
    /// The line of `strand_outcomes.txt` for one codec, profile and depth.
    fn tried(codec: Codec, profile: Profile, coverage: usize) -> String {
        let kind = match codec {
            Codec::Ternary => CodecKind::Ternary,
            Codec::YinYang => CodecKind::YinYang,
            Codec::Hedges => CodecKind::Hedges,
            Codec::Fountain => CodecKind::Fountain,
            Codec::YinYangScreened => CodecKind::YinYangScreened,
            Codec::TernaryScreened => CodecKind::TernaryScreened,
        };
        let mut rng = StableRng::seed_from_u64(1);
        let file: Vec<u8> = (0..1024).map(|_| rng.gen_u8()).collect();
        let os = NucleOS::new(4).with_noise(SimulationConfig::realistic(profile_to_hardware(profile), coverage as u32, 42));
        let trial = os.try_strands(&file, kind, 2048).unwrap();
        format!("{codec} {profile} {coverage} {} {:.4} {} {} {}", trial.data_strands, trial.unread, trial.attempts, trial.undecoded, trial.wrong)
    }

    /// The table is written by this test, in about 25 minutes on four cores:
    /// `NUCLE_WRITE_STRAND_TABLE=1 cargo test --release -p nucle_lang --lib strand_table`.
    /// It is stale if the channel, the consensus or the sorting of reads
    /// changes what a trial finds.
    #[test]
    fn the_strand_table_is_what_a_trial_finds() {
        const DEPTHS: [usize; 12] = [1, 2, 3, 4, 5, 6, 8, 10, 12, 15, 20, 30];
        if std::env::var_os("NUCLE_WRITE_STRAND_TABLE").is_some() {
            let mut table = "# codec, profile, reads per strand, strands of data in 1 KB, share of strands with\n# no usable read, strands decoded, of these with nothing, of these wrong.\n# Written by the test the_strand_table_is_what_a_trial_finds.\n".to_string();
            for codec in [Codec::Ternary, Codec::YinYang, Codec::Hedges, Codec::YinYangScreened, Codec::TernaryScreened] {
                for profile in [Profile::Illumina, Profile::Nanopore, Profile::Idt] {
                    for depth in DEPTHS {
                        table += &(tried(codec, profile, depth) + "\n");
                    }
                }
            }
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/strand_outcomes.txt"), table).unwrap();
            return;
        }
        assert_eq!(strand_table().len(), 5 * 3 * DEPTHS.len());
        for (codec, profile, depth) in [(Codec::Hedges, Profile::Illumina, 4), (Codec::Ternary, Profile::Illumina, 1)] {
            let now = tried(codec, profile, depth);
            assert!(STRANDS.lines().any(|line| line == now), "not in the table: {now}");
        }
        let alike = |profile| format!("{:?}", SimulationConfig::realistic(profile_to_hardware(profile), 1, 1));
        assert_eq!(alike(Profile::Twist), alike(Profile::Illumina));
    }

    #[test]
    fn a_depth_between_two_in_the_table_counts_as_the_lower() {
        let of = |coverage| expected(Codec::Ternary, Profile::Illumina, coverage, 4, None);
        assert_eq!(of(7), of(6));
        assert_eq!(of(400), of(30));
        assert!(of(4).unwrap().percent < of(10).unwrap().percent);
        assert_eq!(of(0), None);
        assert_eq!(expected(Codec::Fountain, Profile::Illumina, 10, 4, None), None);
    }
}
