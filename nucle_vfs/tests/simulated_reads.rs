//! What a simulated pool holds: the reads a sequencer would give of the
//! strands that were written.

use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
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
