//! What a simulated pool holds: the reads a sequencer would give of the
//! strands that were written.

use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::pool::{DnaPool, PoolEntry};
use nucle_vfs::syscall::{CodecKind, NucleOS};

fn random_bytes(size: usize, seed: u64) -> Vec<u8> {
    let mut rng = StableRng::seed_from_u64(seed);
    (0..size).map(|_| rng.gen_u8()).collect()
}

/// Reads of each data strand and of each parity strand in the pool.
fn reads_per_strand(os: &NucleOS, file_id: &str, data: usize, parity: usize) -> (Vec<usize>, Vec<usize>) {
    let (mut of_data, mut of_parity) = (vec![0; data], vec![0; parity]);
    for entry in os.pool.get_file_strands(file_id) {
        let counts = if entry.is_parity { &mut of_parity } else { &mut of_data };
        counts[entry.source_index] += 1;
    }
    (of_data, of_parity)
}

/// Parity is worth having only if it is not lost together with what it
/// protects. The two were simulated apart, each from the start of the same
/// random stream, so parity strand `i` lost the reads data strand `i` lost.
#[test]
fn a_parity_strand_does_not_share_the_luck_of_a_data_strand() {
    let data = random_bytes(16 * 100, 1);
    let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 10, 7));
    let written = os.dna_write_with_codec("f", &data, 100, CodecKind::Hedges).unwrap();
    assert_eq!((written.data_strand_count, written.parity_strand_count), (100, 100));
    let (of_data, of_parity) = reads_per_strand(&os, &written.file_id, 100, 100);
    assert!(of_data.iter().any(|&n| n < 10), "every strand has all its reads: {of_data:?}");
    assert_ne!(of_data, of_parity);
}

/// The error rate a read reports is counted from the reads. It used to be
/// the sequencer's nominal rate: 7% for Nanopore whatever came out, and 0
/// here, where the errors come from the synthesis.
#[test]
fn the_observed_error_rate_is_what_the_reads_have() {
    let observed = |config: SimulationConfig| {
        let data = random_bytes(600, 3);
        let mut os = NucleOS::new(10).with_noise(config);
        os.dna_write_with_codec("f", &data, 12, CodecKind::Ternary).unwrap();
        assert_eq!(os.dna_read("f").unwrap(), data);
        let file = os.catalog.get_by_name("f").unwrap();
        file.manifest.as_ref().unwrap().recovery_manifest.as_ref().unwrap().observed_error_rate
    };
    let made_badly = SimulationConfig {
        synthesis_profile: HardwareProfile::ColumnSynthesis,
        sequencing_profile: HardwareProfile::Pristine,
        ..SimulationConfig::realistic(HardwareProfile::ColumnSynthesis, 12, 5)
    };
    let from_synthesis = observed(made_badly);
    assert!((0.006..0.012).contains(&from_synthesis), "{from_synthesis}");
    let nanopore = observed(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 12, 5));
    assert!((0.05..0.065).contains(&nanopore), "{nanopore}");
    assert_eq!(observed(SimulationConfig::pristine().with_coverage(3)), 0.0);
}

/// A file written through the channel says which one it was, and a manifest
/// from before there were two says the older one.
#[test]
fn a_file_names_the_channel_it_went_through() {
    let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 10, 1).with_copies(50.0));
    os.dna_write_with_codec("f", b"some bytes", 2, CodecKind::Ternary).unwrap();
    let assumed = os.catalog.get_by_name("f").unwrap().manifest.as_ref().unwrap().simulation_assumptions.clone().unwrap();
    assert_eq!((assumed.channel.as_str(), assumed.copies), ("molecules-1", Some(50.0)));

    let older = r#"{"seed":42,"coverage_depth":10,"synthesis_profile":"Twist Bioscience","sequencing_profile":"Illumina"}"#;
    let older: nucle_vfs::file::SimulationAssumptions = serde_json::from_str(older).unwrap();
    assert_eq!((older.channel.as_str(), older.copies), ("independent-copies", None));
}


/// The pool with every read said to be of the first file's first strand.
fn without_labels(os: &NucleOS, file_ids: &[&str]) -> DnaPool {
    let mut pool = DnaPool::new();
    for entry in file_ids.iter().flat_map(|id| os.pool.get_file_strands(id)) {
        pool.add_strand(PoolEntry { strand: entry.strand.clone(), file_id: file_ids[0].to_string(), strand_index: 0, source_index: 0, is_parity: false });
    }
    pool
}

/// No sequencer says which strand a read is of, or which file. The pool kept
/// both beside each simulated read and `dna_read` sorted by them, so what
/// sorting reads by their contents costs was in no figure.
#[test]
fn files_come_back_from_reads_that_do_not_say_what_they_are() {
    for (profile, reads, parity) in [(HardwareProfile::Illumina, 10, 12), (HardwareProfile::OxfordNanopore, 14, 40)] {
        for codec in CodecKind::ALL {
            let files = [random_bytes(300, 8), random_bytes(420, 9)];
            let write = |mut os: NucleOS| {
                let ids: Vec<String> = files.iter().enumerate().map(|(i, data)| os.dna_write_with_codec(&format!("f{i}"), data, parity, codec).unwrap().file_id).collect();
                os.pool = without_labels(&os, &[&ids[0], &ids[1]]);
                os
            };
            let mut os = write(NucleOS::new(10).with_noise(SimulationConfig::realistic(profile, reads, 4)));
            for (i, data) in files.iter().enumerate() {
                assert_eq!(os.dna_read(&format!("f{i}")).as_ref(), Ok(data), "{codec:?}, {profile:?}");
            }
            let manifest = os.catalog.get_by_name("f1").unwrap().manifest.as_ref().unwrap();
            assert_eq!(manifest.recovery_manifest.as_ref().unwrap().reads_sorted_by.as_deref(), Some("primers and contents"));

            // Labels that are wrong are given up for what the reads hold.
            let mut labelled = write(NucleOS::new(10).with_labelled_reads().with_noise(SimulationConfig::realistic(profile, reads, 4)));
            assert_eq!(labelled.dna_read("f1").as_ref(), Ok(&files[1]), "{codec:?}, {profile:?}");
            let manifest = labelled.catalog.get_by_name("f1").unwrap().manifest.as_ref().unwrap();
            assert_eq!(manifest.recovery_manifest.as_ref().unwrap().reads_sorted_by.as_deref(), Some("primers and contents"));
        }
    }
}

/// Labelled reads are there to measure against, and a file says it had them.
#[test]
fn a_file_read_by_labels_says_so() {
    let data = random_bytes(300, 8);
    let mut os = NucleOS::new(10).with_labelled_reads().with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 10, 4));
    os.dna_write_with_codec("f", &data, 12, CodecKind::Ternary).unwrap();
    assert_eq!(os.dna_read("f").unwrap(), data);
    let manifest = os.catalog.get_by_name("f").unwrap().manifest.clone().unwrap();
    assert!(!manifest.simulation_assumptions.unwrap().as_sequenced);
    assert_eq!(manifest.recovery_manifest.unwrap().reads_sorted_by.as_deref(), Some("labels"));

    // A file that was not simulated has no reads to sort.
    let mut os = NucleOS::new(10);
    os.dna_write_with_codec("f", &data, 12, CodecKind::Ternary).unwrap();
    assert_eq!(os.dna_read("f").unwrap(), data);
    let manifest = os.catalog.get_by_name("f").unwrap().manifest.clone().unwrap();
    assert_eq!(manifest.recovery_manifest.unwrap().reads_sorted_by, None);
}

/// What a pool says of its reads is where a read of them starts, and the
/// file's hash decides. A flag that is wrong costs time and not the file.
#[test]
fn a_file_comes_back_whatever_its_pool_says_of_the_reads() {
    let data = random_bytes(300, 8);
    for codec in CodecKind::ALL {
        for labelled in [false, true] {
            let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 10, 4));
            os.labelled_reads = labelled;
            let id = os.dna_write_with_codec("f", &data, 12, codec).unwrap().file_id;
            if !labelled {
                os.pool = without_labels(&os, &[&id]);
            }
            os.dna_read("f").unwrap();
            let manifest = os.catalog.get_version_mut("f", 1).unwrap().manifest.as_mut().unwrap();
            manifest.simulation_assumptions.as_mut().unwrap().as_sequenced = labelled;
            manifest.recovery_manifest.as_mut().unwrap().reads_sorted_by = Some("nothing at all".into());
            assert_eq!(os.dna_read("f").as_ref(), Ok(&data), "{codec:?}, labelled {labelled}");
        }
    }
}

/// Reads told by their number are checked further along the strand, and
/// strands of a file that repeats itself are the same there.
#[test]
fn a_file_that_repeats_itself_has_no_more_errors_than_another() {
    let observed = |data: Vec<u8>, codec: CodecKind| {
        let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 10, 2));
        os.dna_write_with_codec("f", &data, 16, codec).unwrap();
        assert_eq!(os.dna_read("f").unwrap(), data);
        let file = os.catalog.get_by_name("f").unwrap();
        file.manifest.as_ref().unwrap().recovery_manifest.as_ref().unwrap().observed_error_rate
    };
    for codec in [CodecKind::Ternary, CodecKind::YinYang, CodecKind::Hedges] {
        let (same, random) = (observed(vec![7; 2000], codec), observed(random_bytes(2000, 1), codec));
        assert!(same < 1.5 * random && random < 0.01, "{codec:?}: {same} and {random}");
    }
}

/// Strands with the same contents differ in little more than their number, and
/// nanopore reads of one strand by more than that. All strands of a file of up
/// to 16 bytes are alike, parity included, and so are those of repeated blocks.
#[test]
fn small_and_repeating_files_come_back_from_nanopore_reads() {
    let files = [vec![5u8], random_bytes(9, 1), random_bytes(16, 2), vec![0; 400], random_bytes(16, 3).repeat(20)];
    let (mut back, mut of) = (0, 0);
    let mut lost = Vec::new();
    for reads in [10, 30] {
        for (i, data) in files.iter().enumerate() {
            for seed in 0..3 {
                let mut os = NucleOS::new(4).with_noise(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, reads, seed));
                os.dna_write_with_codec("f", data, 12, CodecKind::Hedges).unwrap();
                of += 1;
                match os.dna_read("f") {
                    Ok(read) if read == *data => back += 1,
                    other => lost.push((reads, i, seed, other.err())),
                }
            }
        }
    }
    assert!(back + 1 >= of, "{back} of {of}: {lost:?}");
}
