//! Fountain files that were sent through the simulated channel and counted.
//!
//! What the spare droplets of a Fountain file make up for follows from no formula
//! (`nucle_vfs::droplet_plan`), and counting files takes seconds to minutes. So
//! the checker of NucleScript, which runs in an editor and in a browser, looks up
//! files that were counted before. A test of `nucle_vfs` counts them.

use crate::profiles::HardwareProfile;
use serde::Serialize;

/// Files of one size that were counted, each of other bytes, with as many
/// droplets as a store writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SizeCounted {
    pub bytes: usize,
    pub tried: usize,
    pub back: usize,
}

impl SizeCounted {
    pub fn percent(&self) -> f64 {
        100.0 * self.back as f64 / self.tried.max(1) as f64
    }
}

/// The files that were counted at one depth.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CountedBefore {
    /// Reads per strand.
    pub coverage: usize,
    /// Smallest first. A larger file is lost more often, so where none of a size
    /// came back, larger ones were not counted.
    pub files: Vec<SizeCounted>,
}

/// Fountain files that were counted, by profile and reads per strand, at 1,000
/// copies: how large they were, how many went through the channel and how many
/// came back.
pub const FOUNTAIN_FILES: &str = include_str!("fountain_files.txt");

/// What the table calls a profile. A Twist pool is read by Illumina, as
/// Illumina's is made by Twist.
pub fn in_the_table(profile: HardwareProfile) -> Option<&'static str> {
    match profile {
        HardwareProfile::Illumina | HardwareProfile::TwistBioscience => Some("Illumina"),
        HardwareProfile::OxfordNanopore => Some("Nanopore"),
        HardwareProfile::Idt => Some("IDT"),
        _ => None,
    }
}

/// The files counted at `coverage` reads per strand, or at the next lower number
/// that was. Below all of them, those of the lowest: no more come back from fewer
/// reads.
pub fn counted_before(profile: HardwareProfile, coverage: usize) -> Option<CountedBefore> {
    let name = in_the_table(profile)?;
    let mut found: Option<CountedBefore> = None;
    for line in FOUNTAIN_FILES.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some(name) {
            continue;
        }
        let numbers: Vec<usize> = words.filter_map(|word| word.parse().ok()).collect();
        let [depth, bytes, tried, back] = numbers[..] else { continue };
        if found.as_ref().is_some_and(|found| found.coverage != depth) {
            // In the order of the depths.
            if depth > coverage {
                break;
            }
            found = None;
        }
        found.get_or_insert(CountedBefore { coverage: depth, files: Vec::new() }).files.push(SizeCounted { bytes, tried, back });
    }
    found
}

impl CountedBefore {
    /// What stands for a file of `bytes`: the smallest that was counted and is no
    /// smaller, or the largest.
    pub fn like(&self, bytes: usize) -> Option<SizeCounted> {
        self.files.iter().find(|counted| counted.bytes >= bytes).or(self.files.last()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_answers_for_every_depth_and_size() {
        let at = |profile, coverage| counted_before(profile, coverage).unwrap();
        assert_eq!(at(HardwareProfile::TwistBioscience, 10), at(HardwareProfile::Illumina, 12));
        // Below the least depth, those of the least, and above the most of the most.
        assert_eq!((at(HardwareProfile::Idt, 1), at(HardwareProfile::OxfordNanopore, 500)), (at(HardwareProfile::Idt, 2), at(HardwareProfile::OxfordNanopore, 20)));
        assert_eq!((at(HardwareProfile::OxfordNanopore, 1).coverage, at(HardwareProfile::Illumina, 7).coverage), (2, 6));
        assert_eq!(counted_before(HardwareProfile::ArrayLowFidelity, 10), None);
        let nanopore = at(HardwareProfile::OxfordNanopore, 10);
        assert_eq!([500, 1_024, 5_000, 900_000].map(|bytes| nanopore.like(bytes).unwrap().bytes), [1_024, 1_024, 10_240, 51_200]);
    }
}
