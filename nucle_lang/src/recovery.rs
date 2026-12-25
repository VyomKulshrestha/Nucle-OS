//! How likely a stored file is to come back, for `expect recovery` on a
//! store: from the share of strands the simulator leaves without a read, and
//! the parity the store writes (see `nucle_synth::planning`).

use crate::ast::{Codec, Profile};
use nucle_codec::bootstrap::{FileEntry, CODEC_FOUNTAIN, CODEC_HEDGES, CODEC_TERNARY, CODEC_TERNARY_SCREENED, CODEC_YINYANG, CODEC_YINYANG_SCREENED};
use nucle_synth::noise::SimulationConfig;
use nucle_synth::planning::{failure_probability, parity_for, strand_loss_probability, StrandOutcomes, StrandTrial, DEFAULT_LOSS_SAMPLES, RS_MAX_SYMBOLS};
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

/// How often the parity named beside a warning would lose the file: what
/// `nucle store --channel` plans for.
const PLANNED_LOSS: f64 = 0.001;

/// How the strands of a file of 1 KB fare, by codec, profile and reads per
/// strand: its strands of data, the share with no usable read, and of the
/// strands decoded in the trial how many came back with nothing and wrong, and
/// in how many of their symbols the wrong ones are so if those are few
/// (`NucleOS::try_strands`). The trial takes seconds, and the checker runs
/// while a program is typed. `the_strand_table_is_what_a_trial_finds` says how
/// the table is made. A Twist pool is read by Illumina, as Illumina's is made
/// by Twist, so it has no lines of its own.
const STRANDS: &str = include_str!("strand_outcomes.txt");

/// What is expected of a stored file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Expected {
    /// How often it comes back, in percent.
    pub percent: f64,
    /// Percent of its strands that are lost or read wrong.
    pub missing: f64,
    /// Parity strands per stripe that would bring it back 99.9% of the time.
    pub parity: Option<usize>,
}

/// The size a store is looked at for when its file is not there to see.
pub(crate) const UNSEEN_BYTES: usize = 100 * 1024;

/// How many strands of data a file of `bytes` takes.
pub(crate) fn data_strands(codec: Codec, bytes: usize) -> usize {
    let codec = match codec {
        Codec::Ternary => CODEC_TERNARY,
        Codec::Fountain => CODEC_FOUNTAIN,
        Codec::YinYang => CODEC_YINYANG,
        Codec::Hedges => CODEC_HEDGES,
        Codec::YinYangScreened => CODEC_YINYANG_SCREENED,
        Codec::TernaryScreened => CODEC_TERNARY_SCREENED,
    };
    let size = u32::try_from(bytes).unwrap_or(u32::MAX);
    let entry = FileEntry { name: String::new(), codec, size, version: 1, data_strands: 0, parity_strands: 0, hash_prefix: [0; 4], primer: None, rs_parity: None };
    entry.data_strands_needed().unwrap_or(1)
}

/// The size of the largest file, of up to [`UNSEEN_BYTES`], that is expected
/// back at least `target` percent of the time.
pub(crate) fn most_bytes(target: f64, percent: impl Fn(usize) -> Option<f64>) -> usize {
    let (mut comes, mut too_large) = (0, UNSEEN_BYTES + 1);
    // The chance only falls with each strand more.
    while too_large - comes > 1 {
        let middle = (comes + too_large) / 2;
        if percent(middle).is_some_and(|percent| percent >= target) {
            comes = middle;
        } else {
            too_large = middle;
        }
    }
    comes
}

/// How often something happens, in a message. Close to how often a file should
/// come back, the first decimal says on which side of it this is.
pub(crate) fn how_often(percent: f64) -> String {
    match percent {
        ..0.5 => "hardly ever".to_string(),
        0.5..90.0 => format!("about {percent:.0}% of the time"),
        _ => format!("about {:.1}% of the time", (percent * 10.0).floor() / 10.0),
    }
}

/// A size in a message.
pub(crate) fn size_text(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} bytes"),
        1024..10_240 => format!("{:.1} KB", bytes as f64 / 1024.0),
        10_240..10_485_760 => format!("{} KB", bytes / 1024),
        _ => format!("{} MB", bytes / 1_048_576),
    }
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
            Some((key, StrandTrial { data_strands, unread, attempts: count()?, undecoded: count()?, wrong: count()?, slightly: count()?, slight_places: count()?, places: count()? }))
        };
        STRANDS.lines().filter(|line| !line.starts_with('#')).filter_map(entry).collect()
    })
}

/// Fountain files that were counted, by profile and reads per strand: how large
/// they were, how many went through the channel and how many came back
/// (`NucleOS::count_fountain_files`). Such a file has no use of its parity once a
/// droplet is lost, and what its spare droplets make up for follows from no
/// formula.
const FOUNTAIN_FILES: &str = include_str!("fountain_files.txt");

/// Fountain files of one size that went through a channel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Counted {
    pub bytes: usize,
    pub tried: usize,
    pub back: usize,
}

impl Counted {
    pub(crate) fn percent(&self) -> f64 {
        100.0 * self.back as f64 / self.tried.max(1) as f64
    }
}

/// The Fountain files counted at `coverage` reads per strand, or at the next
/// lower number that was, smallest first. A larger file is lost more often, so
/// where none of a size came back, larger ones were not counted.
pub(crate) fn fountain_files(profile: Profile, coverage: usize) -> Vec<Counted> {
    type Rows = BTreeMap<(String, usize), Vec<Counted>>;
    static TABLE: OnceLock<Rows> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut rows = Rows::new();
        for line in FOUNTAIN_FILES.lines().filter(|line| !line.starts_with('#')) {
            let mut words = line.split_whitespace();
            let Some(profile) = words.next() else { continue };
            let numbers: Vec<usize> = words.filter_map(|word| word.parse().ok()).collect();
            if let [coverage, bytes, tried, back] = numbers[..] {
                rows.entry((profile.to_string(), coverage)).or_default().push(Counted { bytes, tried, back });
            }
        }
        rows
    });
    let profile = if profile == Profile::Twist { Profile::Illumina } else { profile };
    let key = |coverage| (profile.to_string(), coverage);
    table.range(key(0)..=key(coverage)).next_back().map(|(_, counted)| counted.clone()).unwrap_or_default()
}

/// What stands for a Fountain file of `bytes`: the smallest that was counted and
/// is no smaller, or the largest.
pub(crate) fn fountain_like(files: &[Counted], bytes: usize) -> Option<Counted> {
    files.iter().find(|counted| counted.bytes >= bytes).or(files.last()).copied()
}

/// What helps a Fountain file that is not expected back.
pub(crate) const FOUNTAIN_ADVICE: &str = "Its parity cannot make up for a lost droplet: raise `coverage`, or use the codec that `nucle parity -c fountain` names where this one does not suit";

/// Counts, in a message.
pub(crate) fn fountain_counts(files: &[Counted]) -> String {
    let each: Vec<String> = files.iter().map(|counted| format!("{} of {} of {}", counted.back, counted.tried, size_text(counted.bytes))).collect();
    match &each[..] {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// How often a file of `data_strands` comes back from `coverage` reads per
/// strand with `parity` parity strands per stripe. For
/// depths between those in the table, the one below. Nothing for a Fountain
/// file ([`fountain_files`]).
pub(crate) fn expected(codec: Codec, profile: Profile, coverage: usize, parity: usize, data_strands: usize) -> Option<Expected> {
    let profile = if profile == Profile::Twist { Profile::Illumina } else { profile };
    let key = |coverage| (codec.to_string(), profile.to_string(), coverage);
    let (_, trial) = strand_table().range(key(0)..=key(coverage)).next_back()?;
    let found = trial.as_found();
    Some(Expected {
        percent: 100.0 * (1.0 - failure_probability(data_strands, parity, &found)),
        missing: 100.0 * (found.missing() + found.wrong),
        parity: parity_for(data_strands, &trial.at_worst(), PLANNED_LOSS),
    })
}

impl Expected {
    /// Whether it falls short of `target`, in percent, or of what is expected
    /// of any store.
    pub(crate) fn falls_short(&self, target: Option<f64>) -> bool {
        self.percent < target.unwrap_or(EXPECTED_PERCENT)
    }

    /// The parity that would do, as advice: for the file, or for one of so many
    /// bytes.
    pub(crate) fn advice(&self, bytes: Option<usize>) -> String {
        let file = bytes.map_or_else(|| "it".to_string(), |bytes| format!("one of {}", size_text(bytes)));
        match self.parity {
            Some(parity) => format!("`redundancy: {parity}x` would bring {file} back 99.9% of the time"),
            None => "no parity would make up for that; raise `coverage`".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::parallel::parallel_map;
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
        // Of Illumina reads few strands are wrong, so it takes more to count.
        let trial = os.try_strands(&file, kind, if profile == Profile::Nanopore { 2_048 } else { 16_384 }).unwrap();
        format!(
            "{codec} {profile} {coverage} {} {:.4} {} {} {} {} {} {}",
            trial.data_strands, trial.unread, trial.attempts, trial.undecoded, trial.wrong, trial.slightly, trial.slight_places, trial.places
        )
    }

    /// The table is written by this test, in about half an hour on four cores:
    /// `NUCLE_WRITE_STRAND_TABLE=1 cargo test --release -p nucle_lang --lib strand_table`.
    /// With how some lines start in place of the 1, such as `"Ternary,Hedges IDT"`,
    /// it writes those again and leaves the others. Those for HEDGES reads from
    /// Nanopore take most of the time.
    /// It is stale if the channel, the consensus or the sorting of reads
    /// changes what a trial finds.
    #[test]
    fn the_strand_table_is_what_a_trial_finds() {
        const DEPTHS: [usize; 12] = [1, 2, 3, 4, 5, 6, 8, 10, 12, 15, 20, 30];
        if let Ok(which) = std::env::var("NUCLE_WRITE_STRAND_TABLE") {
            let mut cells: Vec<(String, Codec, Profile, usize)> = Vec::new();
            for codec in [Codec::Ternary, Codec::YinYang, Codec::Hedges, Codec::YinYangScreened, Codec::TernaryScreened] {
                for profile in [Profile::Illumina, Profile::Nanopore, Profile::Idt] {
                    cells.extend(DEPTHS.map(|depth| (format!("{codec} {profile} {depth} "), codec, profile, depth)));
                }
            }
            let rows = parallel_map(&cells, |(key, codec, profile, depth)| match STRANDS.lines().find(|line| line.starts_with(key.as_str())) {
                Some(line) if which != "1" && !which.split(',').any(|start| key.starts_with(start)) => line.to_string(),
                _ => tried(*codec, *profile, *depth),
            });
            let head = "# codec, profile, reads per strand, strands of data in 1 KB, share of strands with\n# no read, strands decoded, of these with nothing, of these wrong, of the wrong ones\n# those with few wrong symbols, how many symbols that is, symbols of a strand.\n# Written by the test the_strand_table_is_what_a_trial_finds.\n";
            std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/strand_outcomes.txt"), format!("{head}{}\n", rows.join("\n"))).unwrap();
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

    /// The files of one line of `fountain_files.txt`. Each is another file, since
    /// it hangs on which droplets a file has how well it does without some.
    fn count_fountain(profile: Profile, coverage: usize, bytes: usize, files: usize) -> Counted {
        let comes_back = |&i: &u64| {
            let mut rng = StableRng::seed_from_u64(1 + i);
            let file: Vec<u8> = (0..bytes).map(|_| rng.gen_u8()).collect();
            let os = NucleOS::new(4).with_noise(SimulationConfig::realistic(profile_to_hardware(profile), coverage as u32, 42 + i));
            os.count_fountain_files(&file, 1).unwrap().back
        };
        let runs: Vec<u64> = (0..files as u64).collect();
        // A large one has the memory for itself.
        let back = if bytes > 20_000 { runs.iter().map(comes_back).sum() } else { parallel_map(&runs, comes_back).into_iter().sum() };
        Counted { bytes, tried: files, back }
    }

    /// The table is written by this test, in about half an hour on four cores:
    /// `NUCLE_WRITE_FOUNTAIN_TABLE=1 cargo test --release -p nucle_lang --lib fountain_table`.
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
            for profile in [Profile::Illumina, Profile::Nanopore, Profile::Idt] {
                for coverage in DEPTHS {
                    for (bytes, files) in SIZES {
                        let key = format!("{profile} {coverage} {bytes} ");
                        let kept = FOUNTAIN_FILES.lines().find(|line| line.starts_with(&key)).filter(|_| which != "1" && !which.split(',').any(|start| key.starts_with(start)));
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
        for (profile, coverage) in [(Profile::Illumina, 2), (Profile::Idt, 3)] {
            let row = fountain_files(profile, coverage)[0];
            assert_eq!(count_fountain(profile, coverage, row.bytes, row.tried), row, "{profile} {coverage}");
        }
        assert_eq!(fountain_files(Profile::Twist, 10), fountain_files(Profile::Illumina, 12));
        assert_eq!(fountain_files(Profile::Illumina, 1), []);
    }

    #[test]
    fn a_depth_between_two_in_the_table_counts_as_the_lower() {
        let of = |coverage| expected(Codec::Ternary, Profile::Illumina, coverage, 4, 42);
        assert_eq!(of(7), of(6));
        assert_eq!(of(400), of(30));
        assert!(of(4).unwrap().percent < of(10).unwrap().percent);
        assert_eq!(of(0), None);
        assert_eq!(expected(Codec::Fountain, Profile::Illumina, 10, 4, 42), None);
    }
}
