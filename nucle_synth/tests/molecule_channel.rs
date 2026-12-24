//! The channel by molecules loses strands, spreads reads and repeats errors
//! as real pools do.

use nucle_codec::base::{DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::stable_rng::StableRng;
use nucle_synth::molecules::{sequence, Errors, Instrument, Library, Run, Synthesis, Yield};
use nucle_synth::noise::{NoiseEngine, SimulationConfig};
use nucle_synth::profiles::HardwareProfile;

fn random_strands(count: usize, length: usize) -> Vec<DnaStrand> {
    let mut rng = StableRng::seed_from_u64(5);
    (0..count).map(|_| DnaStrand::new((0..length).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect())).collect()
}

/// Reads of each of `count` strands.
fn reads_per_strand(config: SimulationConfig, count: usize) -> Vec<usize> {
    let collection = StrandCollection::from_strands(random_strands(count, 24), 0);
    let result = NoiseEngine::new(config).simulate(&collection);
    let mut reads = vec![0; count];
    result.pool.strands.iter().filter(|s| s.is_intact).for_each(|s| reads[s.source] += 1);
    reads
}

fn missing(reads: &[usize]) -> f64 {
    reads.iter().filter(|&&n| n == 0).count() as f64 / reads.len() as f64
}

/// Real pools of Twist's strands thinned to 5 reads per strand miss 1.4 to
/// 7.8% of them, and to 10 reads 0.1 to 3.8%. The older channel misses none.
#[test]
fn usual_depths_leave_strands_without_a_read() {
    for profile in [HardwareProfile::Illumina, HardwareProfile::OxfordNanopore, HardwareProfile::TwistBioscience] {
        for (depth, range) in [(5, 0.014..0.078), (10, 0.001..0.038)] {
            let lost = missing(&reads_per_strand(SimulationConfig::realistic(profile, depth, 1), 10_000));
            assert!(range.contains(&lost), "{} at {depth} reads: {lost}", profile.name());
            assert_eq!(missing(&reads_per_strand(SimulationConfig::independent_copies(profile, depth, 1), 10_000)), 0.0);
        }
    }
}

/// The dilution series of ERP173549 (Gimpel et al. 2026): molecules per
/// strand as counted from the insertions two reads share, reads per strand,
/// and the share of the 11,293 strands that has no read. The runs of 2 and
/// 10 copies of the high-fidelity pool, and of 10 and 25 of the other, took
/// no part in the fit.
#[test]
fn few_copies_lose_the_strands_they_lose_in_real_pools() {
    let runs = [
        (HardwareProfile::ArrayHighFidelity, [(3.2, 92, 0.131), (6.8, 118, 0.058), (11.2, 122, 0.032), (38.7, 125, 0.011), (1000.0, 62, 0.0074)]),
        (HardwareProfile::ArrayLowFidelity, [(5.4, 90, 0.129), (7.5, 107, 0.095), (17.7, 98, 0.045), (20.9, 93, 0.039), (1000.0, 94, 0.0061)]),
    ];
    for (profile, series) in runs {
        for (copies, depth, real) in series {
            let lost = missing(&reads_per_strand(SimulationConfig::realistic(profile, depth, 3).with_copies(copies), 11_293));
            assert!((lost / real).ln().abs() < 1.4f64.ln(), "{} at {copies} copies: {lost}, really {real}", profile.name());
        }
    }
}

/// Gimpel et al. 2023 lose 24% of the sequences of an electrochemical pool
/// (a spread of 1.30) stored at 10 copies for one half-life. That figure is
/// no part of the fit.
#[test]
fn a_pool_stored_for_a_half_life_loses_what_others_find() {
    let synthesis = Synthesis { amounts: Yield { spread: 1.30, weak: 0.0 }, errors: Errors::none(), gaps: 0.0 };
    let instrument = HardwareProfile::Pristine.instrument();
    let strands = random_strands(12_000, 100);
    let run = Run { seed: 1, reads: 200.0, copies: 10.0, breaks_per_nt: std::f64::consts::LN_2 / 100.0 };
    let out = sequence(&strands, &synthesis, &instrument, run);
    let read: std::collections::HashSet<usize> = out.reads.iter().map(|r| r.source).collect();
    let lost = 1.0 - read.len() as f64 / 12_000.0;
    assert!((0.21..0.27).contains(&lost), "{lost}");
}

#[test]
fn reads_average_the_depth_asked_for_and_spread_over_strands() {
    let reads = reads_per_strand(SimulationConfig::realistic(HardwareProfile::Illumina, 30, 2), 10_000);
    let mean = reads.iter().sum::<usize>() as f64 / 10_000.0;
    assert!((mean / 30.0 - 1.0).abs() < 0.03, "{mean}");
    let variance = reads.iter().map(|&n| (n as f64 - mean).powi(2)).sum::<f64>() / 10_000.0;
    let spread = variance.sqrt() / mean;
    // Even strands would give 0.18. Real pools at 20 to 100 reads: 0.29 to 0.71.
    assert!((0.29..0.71).contains(&spread), "{spread}");
}

/// The share of errors of one read that a second read of the strand has too.
fn shared_errors(copies: f64) -> f64 {
    let strands = random_strands(400, 200);
    let clean = Instrument { errors: Errors::none(), unevenness: 0.0, library: Library::MERGED_PAIRS };
    let run = Run { seed: 4, reads: 8.0, copies, breaks_per_nt: 0.0 };
    let out = sequence(&strands, &HardwareProfile::ColumnSynthesis.synthesis(), &clean, run);
    let (mut both, mut wrong) = (0.0, 0.0);
    for pair in out.reads.windows(2).filter(|p| p[0].source == p[1].source && p[0].has_errors()) {
        wrong += 1.0;
        both += f64::from(u8::from(pair[0].sequence == pair[1].sequence));
    }
    both / wrong
}

/// Reads of one molecule have its errors, which no vote among them removes.
#[test]
fn reads_of_few_molecules_share_their_errors() {
    let (few, many) = (shared_errors(2.0), shared_errors(1000.0));
    assert!(few > 0.3, "{few}");
    assert!(many < 0.02, "{many}");
}

#[test]
fn a_pristine_channel_gives_exact_copies_of_every_strand() {
    let strands = random_strands(50, 80);
    let result = NoiseEngine::new(SimulationConfig::pristine().with_coverage(7)).simulate(&StrandCollection::from_strands(strands.clone(), 0));
    assert_eq!(result.pool.strands.len(), 350);
    for (i, read) in result.pool.strands.iter().enumerate() {
        assert_eq!((read.source, &read.sequence), (i / 7, &strands[i / 7]));
    }
}

/// What happens to a strand depends on the seed and its place, not on the
/// strands beside it.
#[test]
fn more_strands_change_nothing_for_those_before_them() {
    let strands = random_strands(60, 80);
    let reads_of_first = |count: usize| {
        let collection = StrandCollection::from_strands(strands[..count].to_vec(), 0);
        let result = NoiseEngine::new(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 6, 11)).simulate(&collection);
        result.pool.strands.into_iter().filter(|r| r.source < 20).map(|r| (r.source, r.sequence)).collect::<Vec<_>>()
    };
    assert_eq!(reads_of_first(20), reads_of_first(60));
}

#[test]
fn the_chance_of_no_read_follows_from_the_amounts() {
    for amounts in [Yield::EVEN, Yield { spread: 0.3, weak: 0.05 }, Yield { spread: 0.6, weak: 1.0 }] {
        let synthesis = Synthesis { amounts, errors: Errors::none(), gaps: 0.0 };
        let clean = Instrument { errors: Errors::none(), unevenness: 0.0, library: Library::MERGED_PAIRS };
        let strands = random_strands(40_000, 4);
        for mean in [2.0, 5.0] {
            // So deep that a strand is missing only if it has no molecule.
            let out = sequence(&strands, &synthesis, &clean, Run { seed: 8, reads: 60.0, copies: mean, breaks_per_nt: 0.0 });
            let read: std::collections::HashSet<usize> = out.reads.iter().map(|r| r.source).collect();
            let (lost, expected) = (1.0 - read.len() as f64 / 40_000.0, amounts.chance_of_none(mean));
            assert!((lost - expected).abs() < 0.007, "{amounts:?} at {mean}: {lost}, expected {expected}");
        }
    }
}

/// A seed goes on giving what it gives. A change here is a new channel, with
/// a new name ([`nucle_synth::noise::Channel`]), or new numbers in a profile,
/// which the stability log has to tell.
#[test]
fn the_channel_gives_what_it_gave() {
    let collection = StrandCollection::from_strands(random_strands(40, 150), 0);
    let digest = |profile, copies| {
        let result = NoiseEngine::new(SimulationConfig::realistic(profile, 6, 77).with_copies(copies)).simulate(&collection);
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for read in &result.pool.strands {
            for byte in read.sequence.to_string().bytes().chain(read.source.to_le_bytes()) {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        format!("{hash:016x}")
    };
    let given = [
        digest(HardwareProfile::Illumina, 1000.0),
        digest(HardwareProfile::OxfordNanopore, 1000.0),
        digest(HardwareProfile::OxfordNanoporeSup, 10.0),
        digest(HardwareProfile::Idt, 10.0),
        digest(HardwareProfile::ArrayHighFidelity, 5.0),
        digest(HardwareProfile::ArrayLowFidelity, 5.0),
    ];
    assert_eq!(
        given,
        ["4c1478c68b09822f", "d7c34061641e586d", "4dd05a843e950edd", "9d6331af16e4a3d8", "0323df0cf240bc3a", "f980c4aa36a25ba3"]
    );
}

/// The errors the profiles are said to make are the errors in the reads.
#[test]
fn reads_have_the_error_rates_the_docs_give() {
    let collection = StrandCollection::from_strands(random_strands(2_000, 150), 0);
    // Per base of the strands, gaps left out by leaving out reads that lost
    // more than ten bases.
    for (profile, percent) in [
        (HardwareProfile::Illumina, 0.12),
        (HardwareProfile::OxfordNanopore, 5.8),
        (HardwareProfile::OxfordNanoporeSup, 1.35),
        (HardwareProfile::ArrayHighFidelity, 0.11),
        (HardwareProfile::ArrayLowFidelity, 1.5),
    ] {
        let result = NoiseEngine::new(SimulationConfig::realistic(profile, 10, 21)).simulate(&collection);
        let whole: Vec<_> = result.pool.strands.iter().filter(|r| r.len() + 10 >= 150 || r.error_count.deletions < 10).collect();
        let errors: usize = whole.iter().map(|r| r.error_count.total()).sum();
        let found = 100.0 * errors as f64 / (150 * whole.len()) as f64;
        assert!((found / percent - 1.0).abs() < 0.1, "{}: {found:.3}%, said to be {percent}%", profile.name());
    }
}

/// Reads come from a sequencer either way round, with adapters on, some cut
/// short and some two strands long, and shuffled. Taken apart again they are
/// the reads the strands gave.
#[test]
fn a_sequencer_gives_reads_with_what_the_library_put_on_them() {
    let strands = random_strands(500, 120);
    let config = SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 10, 5);
    let collection = StrandCollection::from_strands(strands.clone(), 0);
    let clean = NoiseEngine::new(config.clone()).simulate(&collection).pool.strands;
    let raw = NoiseEngine::new(config).sequence(&collection).pool.strands;

    let joined = raw.iter().filter(|r| r.joined_to.is_some()).count();
    assert_eq!(raw.len() + joined, clean.len());
    let mut per_strand = vec![0i64; strands.len()];
    clean.iter().for_each(|r| per_strand[r.source] += 1);
    raw.iter().flat_map(|r| [Some(r.source), r.joined_to]).flatten().for_each(|s| per_strand[s] -= 1);
    assert!(per_strand.iter().all(|&n| n == 0));
    let share = joined as f64 / raw.len() as f64;
    assert!((0.035..0.065).contains(&share), "{share}");
    assert!(raw.windows(2).any(|w| w[0].source > w[1].source), "in the order of the strands");

    // Whether a strand's middle is in the read as written or turned.
    let middle = |r: &DnaStrand, s: usize| strands[s].bases()[40..80].windows(12).filter(|w| r.bases().windows(12).any(|x| x == *w)).count();
    let turned = raw.iter().filter(|r| r.joined_to.is_none() && middle(&r.sequence, r.source) < middle(&r.sequence.reverse_complement(), r.source)).count();
    let share = turned as f64 / raw.len() as f64;
    assert!((0.4..0.55).contains(&share), "{share}");
    let longer = raw.iter().filter(|r| r.len() > 130).count() as f64 / raw.len() as f64;
    assert!(longer > 0.97, "{longer} have adapters");
}

/// A plan took the share of strands without a read from 4,000 simulated ones.
/// At 10 reads per strand that is 35 of them give or take 6, and the seed the
/// warning of a store uses gave 24: 0.6% where 0.9% are lost.
#[test]
fn the_share_without_a_read_is_what_many_simulated_strands_show() {
    use nucle_synth::planning::share_without_a_read;
    let strands: Vec<DnaStrand> = vec![DnaStrand::from_str("ACGTTGCAAC").unwrap(); 60_000];
    for (profile, reads, copies) in [(HardwareProfile::Illumina, 10, 1_000.0), (HardwareProfile::Illumina, 3, 1_000.0), (HardwareProfile::OxfordNanopore, 10, 10.0)] {
        let config = SimulationConfig::realistic(profile, reads, 7).with_copies(copies);
        let read: std::collections::HashSet<usize> = NoiseEngine::new(config.clone()).simulate(&StrandCollection::from_strands(strands.clone(), 0)).pool.strands.iter().map(|read| read.source).collect();
        let simulated = 1.0 - read.len() as f64 / strands.len() as f64;
        for seed in [7, 42, 99] {
            let drawn = share_without_a_read(&SimulationConfig { seed, ..config.clone() }, 10).unwrap();
            // Four standard deviations of the two together.
            let within = 4.0 * (simulated * (1.0 / 60_000.0 + 1.0 / 100_000.0)).sqrt();
            assert!((drawn - simulated).abs() < within, "{profile:?} {reads}x, {copies} copies: {drawn} and {simulated}");
        }
    }
    assert_eq!(share_without_a_read(&SimulationConfig::independent_copies(HardwareProfile::Illumina, 10, 7), 10), None);
}
