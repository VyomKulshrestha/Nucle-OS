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
use nucle_synth::molecules::DEFAULT_COPIES;
use nucle_synth::planning::StrandOutcomes;
use nucle_synth::profiles::HardwareProfile;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::ops::Range;
use std::time::{Duration, Instant};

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

    /// The largest share of files that can be lost with no more than were of
    /// these, more often than one time in 20 (Clopper and Pearson, one-sided).
    pub fn could_lose(&self) -> f64 {
        let lost = self.tried.saturating_sub(self.back);
        if self.back == 0 {
            return 1.0;
        }
        // The chance of so few lost, which falls with the share that is.
        let so_few = |share: f64| -> f64 {
            let mut chance = (1.0 - share).powi(self.tried as i32);
            let mut sum = chance;
            for i in 0..lost {
                chance *= (self.tried - i) as f64 / (i + 1) as f64 * share / (1.0 - share);
                sum += chance;
            }
            sum
        };
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..50 {
            let middle = (low + high) / 2.0;
            if so_few(middle) > 0.05 { low = middle } else { high = middle }
        }
        high
    }
}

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
const COUNTED_BEFORE: &str = include_str!("fountain_files.txt");

/// What the table calls a profile. A Twist pool is read by Illumina, as
/// Illumina's is made by Twist.
fn in_the_table(profile: HardwareProfile) -> Option<&'static str> {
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
    for line in COUNTED_BEFORE.lines() {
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
    /// Whether as many of the files counted came back as was asked. `null` where
    /// none was counted, since the file is too large for that.
    pub suits: Option<bool>,
    /// The files that were counted at each number of droplets, the planned one
    /// last.
    pub counted: Vec<FilesCounted>,
    /// The largest share of files that can be lost with such a count
    /// ([`FilesCounted::could_lose`]).
    pub could_lose: Option<f64>,
    /// Whether that is no more than was asked. So few files seldom show it.
    pub target_shown: bool,
    /// Whether more droplets than a store writes were tried, or would have been.
    /// Not for a large file.
    pub more_tried: bool,
    /// Files that were counted at some other time, if this one was not.
    pub before: Option<CountedBefore>,
}

impl DropletPlan {
    /// What was counted at the planned number of droplets, or at the last.
    pub fn last_count(&self) -> Option<FilesCounted> {
        self.counted.last().copied()
    }

    fn with(mut self, suits: Option<bool>, max_failure: f64) -> Self {
        self.suits = suits;
        self.parity = if suits == Some(false) { None } else { Some(0) };
        self.could_lose = self.last_count().map(|count| count.could_lose());
        self.target_shown = self.could_lose.is_some_and(|share| share <= max_failure);
        self
    }
}

/// Files counted at each number of droplets, and the reads that all of them have
/// where that gives fewer. A file of 100 KB from 10 reads has 96,000, and is the
/// largest that is counted: some ten seconds on a desktop PC.
const MOST_FILES: usize = 20;
const READS_COUNTED: usize = 60_000;
const READS_OF_ONE: usize = 100_000;
const DROPLETS_OF_ONE: usize = 10_000;

/// Reads and droplets of a file up to which more droplets are tried. Each number
/// of them takes a file to tell that it is not enough, and one that is lost takes
/// the longest: 20 seconds with 10,000 droplets.
const READS_WITH_MORE: usize = 60_000;
const DROPLETS_WITH_MORE: usize = 6_500;

/// Bytes of a file whose strands are looked at to see how they fare, which does
/// not hang on how many there are.
pub(crate) const PIECE: usize = 8 * 1024;

/// Files that are read at once after the first, and droplets of them, each of
/// which takes up to 50 KB of memory.
const FILES_AT_ONCE: usize = 4;
const DROPLETS_AT_ONCE: usize = 10_000;

/// Says what is being counted if that takes more than some seconds, and again
/// each time some have gone by.
struct Progress<'a> {
    said: Cell<Instant>,
    say: &'a dyn Fn(String),
}

impl<'a> Progress<'a> {
    fn new(say: &'a dyn Fn(String)) -> Self {
        Self { said: Cell::new(Instant::now()), say }
    }

    fn at(&self, file: usize, files: usize, droplets: usize, reads: usize) {
        if self.said.get().elapsed() > Duration::from_secs(3) || reads > READS_OF_ONE / 4 {
            self.said.set(Instant::now());
            (self.say)(format!("Reading file {file} of up to {files} through the simulated channel, with {droplets} droplets and {reads} reads."));
        }
    }
}

impl NucleOS {
    /// The droplets that `data` needs, stored as a Fountain file, to come back
    /// through this pool's noise channel with at most `max_failure` of the files
    /// counted lost: as many as a store writes, or up to three times that. Files are
    /// counted until one too many is lost, and then with a third more, unless a
    /// file has too many reads for that or more have stopped to help. One with more than 100,000 or
    /// 10,000 droplets is not counted at all, and what is known of others is given. `say` hears what is
    /// being counted where it takes long.
    pub fn plan_droplets(&self, data: &[u8], max_failure: f64, say: &dyn Fn(String)) -> Result<DropletPlan, String> {
        if !(max_failure > 0.0 && max_failure < 1.0) {
            return Err(format!("failure target must be between 0 and 1, got {max_failure}"));
        }
        let progress = Progress::new(say);
        let config = FountainConfig::default();
        let pair = self.primers.assign_next(0).ok_or("the pool has no primer pair to plan with")?;
        let codec = FountainCodec::new(config.clone());
        // A file with more droplets starts with those of one with fewer.
        let droplets = |at_least: usize| encode_for_pool(data, &codec, Some(&config), at_least, pair).map(|encoded| encoded.strands);
        // Choosing them takes minutes for 1 MB, and is for files that are counted.
        let by_size = codec.base_droplets(data.len());
        let mut plan = DropletPlan {
            data_strands: by_size,
            outcomes: StrandOutcomes::default(),
            parity: Some(0),
            failure_probability: None,
            more_droplets: 0,
            suits: Some(true),
            counted: Vec::new(),
            could_lose: None,
            target_shown: false,
            more_tried: true,
            before: None,
        };
        if !self.simulate_noise {
            return Ok(plan);
        }
        plan.outcomes = self.try_strands(&data[..data.len().min(PIECE)], CodecKind::Fountain, crate::syscall::PLAN_DECODE_SAMPLES)?.as_found();
        let come_right = 1.0 - plan.outcomes.missing() - plan.outcomes.wrong;
        let needed = codec.segment_count(data.len());
        let coverage = self.noise_config.coverage_depth.max(1) as usize;
        let can_be_tried = |count: usize| count <= DROPLETS_WITH_MORE && count.saturating_mul(coverage) <= READS_WITH_MORE;
        plan.more_tried = can_be_tried(by_size * 4 / 3);

        // With fewer copies fewer come back than were counted.
        plan.before = counted_before(self.noise_config.sequencing_profile, coverage).filter(|_| self.noise_config.copies >= DEFAULT_COPIES);
        let none_so_small = plan.before.as_ref().is_some_and(|before| before.files.iter().any(|counted| counted.back == 0 && counted.bytes <= data.len()));
        if !plan.more_tried && (none_so_small || by_size as f64 * come_right < needed as f64) {
            return Ok(plan.with(Some(false), max_failure));
        }
        if by_size > DROPLETS_OF_ONE || by_size.saturating_mul(coverage) > READS_OF_ONE {
            return Ok(plan.with(None, max_failure));
        }
        plan.before = None;
        let stored = droplets(0)?;
        plan.data_strands = stored.len();
        for thirds in 3..=9 {
            let count = stored.len() * thirds / 3;
            let reads_of_one = count * coverage;
            if thirds > 3 && !can_be_tried(count) {
                break;
            }
            // Too few do not hold the file whichever they are.
            if (count as f64) * come_right < needed as f64 {
                continue;
            }
            let strands = if thirds == 3 { stored.clone() } else { droplets(count)? };
            let files = (READS_COUNTED / reads_of_one).clamp(1, MOST_FILES);
            let counted = self.count_files(data, &strands, files, max_failure, &progress)?;
            plan.counted.push(counted);
            if counted.lost() <= max_failure {
                plan.more_droplets = strands.len() - stored.len();
                plan.data_strands = strands.len();
                return Ok(plan.with(Some(true), max_failure));
            }
            // More have to help more, once some files come back.
            let lost: Vec<f64> = plan.counted.iter().map(FilesCounted::lost).collect();
            if let [before @ .., _, _] = &lost[..] {
                let best = before.iter().copied().fold(1.0, f64::min);
                if best < 1.0 && lost[before.len()..].iter().all(|&lost| lost >= best) {
                    break;
                }
            }
        }
        Ok(plan.with(Some(false), max_failure))
    }

    /// Sends `files` files with the droplets that a store writes through this
    /// pool's channel, and counts how many come back.
    pub fn count_fountain_files(&self, data: &[u8], files: usize) -> Result<FilesCounted, String> {
        let config = FountainConfig::default();
        let pair = self.primers.assign_next(0).ok_or("the pool has no primer pair to plan with")?;
        let droplets = encode_for_pool(data, &FountainCodec::new(config.clone()), Some(&config), 0, pair)?.strands;
        self.count_files(data, &droplets, files, 1.0, &Progress::new(&|_| {}))
    }

    /// Reads `files` files with these droplets, or until more than
    /// `max_failure` of so many are lost.
    fn count_files(&self, data: &[u8], droplets: &[DnaStrand], files: usize, max_failure: f64, progress: &Progress) -> Result<FilesCounted, String> {
        let at_once = (DROPLETS_AT_ONCE / droplets.len()).clamp(1, FILES_AT_ONCE);
        let mut counted = FilesCounted { droplets: droplets.len(), back: 0, tried: 0 };
        while counted.tried < files && (counted.tried - counted.back) as f64 <= max_failure * files as f64 {
            // One alone first: where most are lost, that one is too.
            let more = if counted.tried == 0 { 1 } else { at_once.min(files - counted.tried) };
            progress.at(counted.tried + 1, files, droplets.len(), droplets.len() * self.noise_config.coverage_depth as usize);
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
        let plan = |profile, reads, size: usize| NucleOS::new(4).with_noise(SimulationConfig::realistic(profile, reads, 42)).plan_droplets(&bytes(size), 1e-3, &|_| {}).unwrap();
        let clean = plan(HardwareProfile::Illumina, 10, 500);
        assert!(clean.suits == Some(true) && clean.more_droplets == 0 && clean.counted.len() == 1 && clean.last_count().unwrap().lost() == 0.0, "{clean:?}");
        let noisy = plan(HardwareProfile::OxfordNanopore, 6, 500);
        assert!(noisy.suits == Some(true) && noisy.more_droplets > 0 && noisy.counted[0].lost() > 0.0 && noisy.last_count().unwrap().lost() == 0.0, "{noisy:?}");
        assert_eq!(noisy.last_count().unwrap().droplets, noisy.data_strands);
        let hopeless = plan(HardwareProfile::OxfordNanopore, 1, 500);
        assert!(hopeless.suits == Some(false) && hopeless.more_droplets == 0, "{hopeless:?}");

        // Without noise nothing is lost, and nothing is counted.
        let still = NucleOS::new(4).plan_droplets(&bytes(500), 1e-3, &|_| {}).unwrap();
        assert_eq!((still.parity, still.counted.len()), (Some(0), 0));

        // A file too large to be counted: what is known of others.
        let large = plan(HardwareProfile::Illumina, 10, 300_000);
        assert_eq!((large.suits, large.parity, large.counted.len(), large.could_lose, large.target_shown), (None, Some(0), 0, None, false));
        assert_eq!((large.before.unwrap().files[2].bytes, large.data_strands), (51_200, 28_127));
        assert!(large.outcomes.unread > 0.0);
        // None of 50 KB came back from 10 Nanopore reads, so none is sent.
        let hopeless = plan(HardwareProfile::OxfordNanopore, 10, 100_000);
        assert!(hopeless.suits == Some(false) && hopeless.counted.is_empty() && !hopeless.more_tried, "{hopeless:?}");
        assert!(NucleOS::new(4).plan_droplets(&bytes(500), 1.0, &|_| {}).is_err());
        assert!(NucleOS::new(4).plan_parity(&bytes(500), CodecKind::Fountain, 1e-3).unwrap_err().contains("droplet"));
    }

    /// The files of one line of `fountain_files.txt`. Each is another file, since
    /// it hangs on which droplets a file has how well it does without some.
    fn count_fountain(profile: HardwareProfile, coverage: usize, bytes: usize, files: usize) -> SizeCounted {
        let comes_back = |&i: &u64| {
            let mut rng = StableRng::seed_from_u64(1 + i);
            let file: Vec<u8> = (0..bytes).map(|_| rng.gen_u8()).collect();
            let os = NucleOS::new(4).with_noise(SimulationConfig::realistic(profile, coverage as u32, 42 + i));
            os.count_fountain_files(&file, 1).unwrap().back
        };
        let runs: Vec<u64> = (0..files as u64).collect();
        // A large one has the memory for itself.
        let back = if bytes > 20_000 { runs.iter().map(comes_back).sum::<usize>() } else { parallel_map(&runs, comes_back).into_iter().sum::<usize>() };
        SizeCounted { bytes, tried: files, back }
    }

    /// The table is written by this test, in about half an hour on four cores:
    /// `NUCLE_WRITE_FOUNTAIN_TABLE=1 cargo test --release -p nucle_vfs --lib fountain_table`.
    /// With how some lines start in place of the 1, such as `"Nanopore 15 ,IDT 3 "`,
    /// it counts those again and leaves the others.
    /// It is stale if the channel, the sorting of reads or the search for wrong
    /// droplets changes what comes back.
    #[test]
    fn the_fountain_table_is_what_counting_gives() {
        const DEPTHS: [usize; 9] = [2, 3, 4, 5, 6, 8, 10, 15, 20];
        const SIZES: [(usize, usize); 3] = [(1_024, 20), (10_240, 20), (51_200, 5)];
        if let Ok(which) = std::env::var("NUCLE_WRITE_FOUNTAIN_TABLE") {
            let mut rows = String::from("# profile, reads per strand, bytes of a file, files counted, files that came back.\n# Written by the test the_fountain_table_is_what_counting_gives.\n");
            for profile in [HardwareProfile::Illumina, HardwareProfile::OxfordNanopore, HardwareProfile::Idt] {
                for coverage in DEPTHS {
                    for (bytes, files) in SIZES {
                        let key = format!("{} {coverage} {bytes} ", in_the_table(profile).unwrap());
                        let kept = COUNTED_BEFORE.lines().find(|line| line.starts_with(&key)).filter(|_| which != "1" && !which.split(',').any(|start| key.starts_with(start)));
                        let line = kept.map_or_else(|| format!("{key}{files} {}", count_fountain(profile, coverage, bytes, files).back), str::to_string);
                        rows += &format!("{line}\n");
                        if line.ends_with(" 0") {
                            break;
                        }
                    }
                }
            }
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/fountain_files.txt"), rows).unwrap();
            return;
        }
        for (profile, coverage) in [(HardwareProfile::Illumina, 2), (HardwareProfile::Idt, 3)] {
            let row = counted_before(profile, coverage).unwrap().files[0];
            assert_eq!(count_fountain(profile, coverage, row.bytes, row.tried), row, "{profile:?} {coverage}");
        }
        let at = |profile, coverage| counted_before(profile, coverage).unwrap();
        assert_eq!(at(HardwareProfile::TwistBioscience, 10), at(HardwareProfile::Illumina, 12));
        // Below the least depth, those of the least, and above the most of the most.
        assert_eq!((at(HardwareProfile::Idt, 1), at(HardwareProfile::OxfordNanopore, 500)), (at(HardwareProfile::Idt, 2), at(HardwareProfile::OxfordNanopore, 20)));
        assert_eq!((at(HardwareProfile::OxfordNanopore, 1).coverage, at(HardwareProfile::Illumina, 7).coverage), (2, 6));
        assert_eq!(counted_before(HardwareProfile::ArrayLowFidelity, 10), None);
        let nanopore = at(HardwareProfile::OxfordNanopore, 10);
        assert_eq!([500, 1_024, 5_000, 900_000].map(|bytes| nanopore.like(bytes).unwrap().bytes), [1_024, 1_024, 10_240, 51_200]);
    }

    #[test]
    fn a_count_says_no_more_than_it_shows() {
        let count = |back, tried| FilesCounted { droplets: 100, back, tried };
        assert!((count(20, 20).could_lose() - 0.139).abs() < 1e-3 && count(3, 3).could_lose() > 0.6);
        assert_eq!((count(15, 20).lost(), count(20, 20).lost()), (0.25, 0.0));
        // With some lost, more can be than were: of 20 with 14 lost, up to 86.0%
        // (Clopper-Pearson, one-sided).
        assert!((count(6, 20).could_lose() - 0.8604).abs() < 1e-3, "{}", count(6, 20).could_lose());
        assert!((count(19, 20).could_lose() - 0.2161).abs() < 1e-3 && count(0, 5).could_lose() == 1.0);
    }
}
