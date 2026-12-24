//! How likely a stored file is to come back, for `expect recovery` on a
//! store: from the share of strands the simulator leaves without a read, and
//! the parity the store writes (see `nucle_synth::planning`).

use crate::ast::Profile;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::planning::{failure_probability, strand_loss_probability, StrandOutcomes, DEFAULT_LOSS_SAMPLES, RS_MAX_SYMBOLS};
use nucle_synth::profiles::HardwareProfile;
use std::collections::BTreeMap;
use std::sync::Mutex;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
