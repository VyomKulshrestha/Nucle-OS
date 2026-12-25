//! How many droplets a Fountain file needs to come back through a channel,
//! by counting files.
//!
//! The strands of the other codecs carry their numbers, so what a stripe
//! survives follows from how many are lost or wrong
//! ([`NucleOS::plan_parity`]). A Fountain file with a droplet missing cannot use
//! its parity, since nothing says which one it was. What helps it are more
//! droplets, and how many of the wrong ones the others tell hangs on which they
//! are (`nucle_codec::droplet_rank`), for which there is no formula. So whole
//! files go through the channel and are read as `dna_read` reads them. A count
//! of some files shows no more than it can: 20 of 20 do not say that one in
//! 1,000 is lost, or that it is not.

use crate::restore::PoolReads;
use crate::syscall::{encode_for_pool, simulated_reads, CodecKind, NucleOS};
use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::{FileEntry, CODEC_FOUNTAIN};
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::pipeline::RETRY_WORK;
use nucle_synth::planning::StrandOutcomes;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ops::Range;

/// Files that were stored with so many droplets and read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct FilesCounted {
    pub droplets: usize,
    pub back: usize,
    pub tried: usize,
}

impl FilesCounted {
    /// Of those tried, the share that was lost.
    pub fn lost(&self) -> f64 {
        1.0 - self.back as f64 / self.tried.max(1) as f64
    }

    /// The largest share of files that can be lost with none of these being so
    /// more often than one time in 20.
    pub fn could_lose(&self) -> f64 {
        1.0 - 0.05f64.powf(1.0 / self.tried.max(1) as f64)
    }
}

/// How a Fountain file is to be stored for a channel. In JSON it has the fields
/// of a [`nucle_synth::planning::ParityPlan`], with `null` for what is not known.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DropletPlan {
    /// Droplets to store, or what a store writes if no number of them does.
    pub data_strands: usize,
    /// How its strands fare through the channel.
    pub outcomes: StrandOutcomes,
    /// None are planned: 0, or `null` if the codec does not suit the channel.
    pub parity: Option<usize>,
    /// Never known: the files that came back were counted.
    pub failure_probability: Option<f64>,
    /// Of the droplets, those that a store does not write by itself.
    pub more_droplets: usize,
    /// The files that were counted at each number of droplets, the planned one
    /// last. Empty if the pool has no noise.
    pub counted: Vec<FilesCounted>,
}

impl DropletPlan {
    /// Whether files came back as often as was asked, as far as counted.
    pub fn suits(&self) -> bool {
        self.parity.is_some()
    }

    /// What was counted at the planned number of droplets, or at the last.
    pub fn last_count(&self) -> Option<FilesCounted> {
        self.counted.last().copied()
    }
}

/// Files counted at each number of droplets, and the reads of them all, if more
/// than the least is asked for: some seconds.
const MOST_FILES: usize = 20;
const LEAST_FILES: usize = 3;
const READS_COUNTED: usize = 100_000;

/// Reads of a file up to which more droplets are tried. Each takes a file to
/// tell that it is not enough.
const READS_WITH_MORE: usize = 60_000;

/// Files that are read at once after the first, and droplets of them, each of
/// which takes up to 50 KB of memory.
const FILES_AT_ONCE: usize = 4;
const DROPLETS_AT_ONCE: usize = 10_000;

impl NucleOS {
    /// The droplets that `data` needs, stored as a Fountain file, to come back
    /// through this pool's noise channel with at most `max_failure` of the files
    /// counted lost: as many as a store writes, or up to three times that. Files are
    /// counted until one too many is lost, and then with a third more, unless a
    /// file has too many reads for that ([`READS_WITH_MORE`]).
    pub fn plan_droplets(&self, data: &[u8], max_failure: f64) -> Result<DropletPlan, String> {
        if !(max_failure > 0.0 && max_failure < 1.0) {
            return Err(format!("failure target must be between 0 and 1, got {max_failure}"));
        }
        let config = FountainConfig::default();
        let pair = self.primers.assign_next(0).ok_or("the pool has no primer pair to plan with")?;
        let codec = FountainCodec::new(config.clone());
        // A file with more droplets starts with those of one with fewer.
        let droplets = |at_least: usize| encode_for_pool(data, &codec, Some(&config), at_least, pair).map(|encoded| encoded.strands);
        let stored = droplets(0)?;
        let mut plan = DropletPlan { data_strands: stored.len(), outcomes: StrandOutcomes::default(), parity: Some(0), failure_probability: None, more_droplets: 0, counted: Vec::new() };
        if !self.simulate_noise {
            return Ok(plan);
        }
        plan.outcomes = self.try_strands(data, CodecKind::Fountain, crate::syscall::PLAN_DECODE_SAMPLES)?.as_found();
        let come_right = 1.0 - plan.outcomes.missing() - plan.outcomes.wrong;
        let needed = codec.segment_count(data.len());
        for thirds in 3..=9 {
            let count = stored.len() * thirds / 3;
            let reads_of_one = count * self.noise_config.coverage_depth.max(1) as usize;
            if thirds > 3 && reads_of_one > READS_WITH_MORE {
                break;
            }
            // More are not checked against each other, and too few do not hold
            // the file whichever they are.
            if thirds > 3 && count > FountainCodec::CHECKED_DROPLETS || count as f64 * come_right < needed as f64 {
                continue;
            }
            let strands = if thirds == 3 { stored.clone() } else { droplets(count)? };
            let files = (READS_COUNTED / reads_of_one).clamp(LEAST_FILES, MOST_FILES);
            let counted = self.count_files(data, &strands, files, max_failure)?;
            plan.counted.push(counted);
            if counted.lost() <= max_failure {
                plan.more_droplets = strands.len() - stored.len();
                plan.data_strands = strands.len();
                return Ok(plan);
            }
        }
        plan.parity = None;
        Ok(plan)
    }

    /// Sends `files` files with the droplets that a store writes through this
    /// pool's channel, and counts how many come back.
    pub fn count_fountain_files(&self, data: &[u8], files: usize) -> Result<FilesCounted, String> {
        let config = FountainConfig::default();
        let pair = self.primers.assign_next(0).ok_or("the pool has no primer pair to plan with")?;
        let droplets = encode_for_pool(data, &FountainCodec::new(config.clone()), Some(&config), 0, pair)?.strands;
        self.count_files(data, &droplets, files, 1.0)
    }

    /// Reads `files` files with these droplets, or until more than
    /// `max_failure` of so many are lost.
    fn count_files(&self, data: &[u8], droplets: &[DnaStrand], files: usize, max_failure: f64) -> Result<FilesCounted, String> {
        let at_once = (DROPLETS_AT_ONCE / droplets.len()).clamp(1, FILES_AT_ONCE);
        let mut counted = FilesCounted { droplets: droplets.len(), back: 0, tried: 0 };
        while counted.tried < files && (counted.tried - counted.back) as f64 <= max_failure * files as f64 {
            // One alone first: where most are lost, that one is too.
            let more = if counted.tried == 0 { 1 } else { at_once.min(files - counted.tried) };
            counted.back += self.files_back(data, droplets, counted.tried..counted.tried + more)?;
            counted.tried += more;
        }
        Ok(counted)
    }

    /// How many of `runs` files with these droplets come back, each sent through
    /// this pool's channel with noise of its own.
    fn files_back(&self, data: &[u8], droplets: &[DnaStrand], runs: Range<usize>) -> Result<usize, String> {
        let config = FountainConfig::default();
        let pair = self.primers.assign_next(0).ok_or("the pool has no primer pair to plan with")?;
        let hash = Sha256::digest(data);
        let entry = FileEntry {
            name: String::new(),
            codec: CODEC_FOUNTAIN,
            size: u32::try_from(data.len()).unwrap_or(u32::MAX),
            version: 1,
            data_strands: u32::try_from(droplets.len()).unwrap_or(u32::MAX),
            parity_strands: 0,
            hash_prefix: std::array::from_fn(|i| hash[i]),
            primer: None,
            rs_parity: Some(0),
        };
        let tagged: Vec<DnaStrand> = droplets.iter().map(|droplet| pair.tag_strand(droplet)).collect();
        let comes_back = |&run: &usize| {
            let mut noise = self.noise_config.clone();
            noise.seed ^= 0xA076_1D64_78BD_642F_u64.wrapping_add(run as u64);
            let raw = noise.gives_raw_reads();
            let reads: Vec<DnaStrand> = simulated_reads(&noise, raw, &tagged).into_iter().map(|read| read.sequence).collect();
            PoolReads::find(&reads, pair, &entry, Some(&config), true).rebuilt(RETRY_WORK).is_ok_and(|back| back == data)
        };
        let runs: Vec<usize> = runs.collect();
        Ok(parallel_map(&runs, comes_back).into_iter().filter(|back| *back).count())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;
    use nucle_synth::noise::SimulationConfig;
    use nucle_synth::profiles::HardwareProfile;

    fn bytes(count: usize) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(3);
        (0..count).map(|_| rng.gen_u8()).collect()
    }

    /// What is counted is what a store and a read give, with parity or without.
    #[test]
    fn as_many_files_are_counted_as_a_read_gives_back() {
        let (data, files) = (bytes(1_000), 8);
        let noise = SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 8, 42);
        let counted = NucleOS::new(4).with_noise(noise.clone()).count_fountain_files(&data, files).unwrap();
        assert!(counted.tried == files && (1..files).contains(&counted.back), "{counted:?}");
        let read = |parity: usize| {
            let back = (0..files as u64).filter(|run| {
                let mut noise = noise.clone();
                noise.seed ^= 0xA076_1D64_78BD_642F_u64.wrapping_add(*run);
                let mut os = NucleOS::new(4).with_noise(noise);
                os.dna_write_with_codec("f", &data, parity, CodecKind::Fountain).unwrap();
                os.dna_read("f").is_ok_and(|read| read == data)
            });
            back.count()
        };
        assert_eq!(read(0), counted.back);
        // Other strands in the tube are other reads, so by a file more or less.
        assert!(read(16).abs_diff(counted.back) <= 3, "{} and {}", read(16), counted.back);
    }

    #[test]
    fn a_plan_adds_droplets_where_files_are_lost_and_says_where_none_help() {
        let plan = |profile, reads, size: usize| NucleOS::new(4).with_noise(SimulationConfig::realistic(profile, reads, 42)).plan_droplets(&bytes(size), 1e-3).unwrap();
        let clean = plan(HardwareProfile::Illumina, 10, 500);
        assert!(clean.suits() && clean.more_droplets == 0 && clean.counted.len() == 1 && clean.last_count().unwrap().lost() == 0.0, "{clean:?}");
        let noisy = plan(HardwareProfile::OxfordNanopore, 6, 500);
        assert!(noisy.suits() && noisy.more_droplets > 0 && noisy.counted[0].lost() > 0.0 && noisy.last_count().unwrap().lost() == 0.0, "{noisy:?}");
        assert_eq!(noisy.last_count().unwrap().droplets, noisy.data_strands);
        let hopeless = plan(HardwareProfile::OxfordNanopore, 1, 500);
        assert!(!hopeless.suits() && hopeless.more_droplets == 0, "{hopeless:?}");

        // Without noise nothing is lost, and nothing is counted.
        let still = NucleOS::new(4).plan_droplets(&bytes(500), 1e-3).unwrap();
        assert_eq!((still.parity, still.counted.len(), still.data_strands), (Some(0), 0, clean.data_strands));
        assert!(NucleOS::new(4).plan_droplets(&bytes(500), 1.0).is_err());
        assert!(NucleOS::new(4).plan_parity(&bytes(500), CodecKind::Fountain, 1e-3).unwrap_err().contains("droplet"));
    }

    #[test]
    fn a_count_says_no_more_than_it_shows() {
        let count = |back, tried| FilesCounted { droplets: 100, back, tried };
        assert!((count(20, 20).could_lose() - 0.139).abs() < 1e-3 && count(3, 3).could_lose() > 0.6);
        assert_eq!((count(15, 20).lost(), count(20, 20).lost()), (0.25, 0.0));
    }
}
