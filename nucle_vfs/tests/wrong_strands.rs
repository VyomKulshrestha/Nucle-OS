//! Strands that arrived and are not what was written: a wrong vote, another
//! strand's reads. Reed-Solomon parity has to find them as well as replace
//! them.

use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::syscall::{CodecKind, NucleOS};

const PRIMER: usize = 20;

/// A pool with one file of `size` random bytes, and those.
fn stored(codec: CodecKind, size: usize, parity: usize, rng: &mut StableRng) -> (NucleOS, Vec<u8>, String) {
    let data: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
    let mut os = NucleOS::new(10);
    let written = os.dna_write_with_codec("f", &data, parity, codec).unwrap();
    (os, data, written.file_id)
}

/// Gives `count` of the file's strands other bases between their primers,
/// all of them in the stripe of the first data strand.
fn make_wrong(os: &mut NucleOS, file: &str, parity: usize, count: usize, rng: &mut StableRng) {
    let ids = os.pool.get_file_strand_ids(file);
    let first_stripe: Vec<u64> = ids
        .into_iter()
        .filter(|&id| {
            let entry = os.pool.get_strand(id).unwrap();
            entry.source_index < if entry.is_parity { parity } else { 256 - parity }
        })
        .collect();
    let mut left = first_stripe;
    for _ in 0..count {
        let id = left.swap_remove(rng.gen_range(0..left.len()));
        let mut entry = os.pool.get_strand(id).unwrap().clone();
        let mut bases = entry.strand.bases().to_vec();
        let end = bases.len() - PRIMER;
        for base in &mut bases[PRIMER..end] {
            *base = Nucleotide::from_bits(rng.gen_range(0..4) as u8).unwrap();
        }
        entry.strand = DnaStrand::new(bases);
        assert!(os.pool.remove_strand(id));
        os.pool.add_strand(entry);
    }
}

/// Position by position, parity 8 corrects 4 wrong strands of a stripe. They
/// are wrong at every position, and together the positions show up to 7.
/// With 5 a read used to try leaving out one strand after another, of the
/// whole file, and fail.
#[test]
fn a_stripe_can_have_one_wrong_strand_less_than_parity() {
    let mut rng = StableRng::seed_from_u64(7);
    for codec in [CodecKind::Ternary, CodecKind::YinYang, CodecKind::Fountain, CodecKind::Hedges] {
        let parity = 8;
        for wrong in 5..parity {
            let (mut os, data, file) = stored(codec, 6_500, parity, &mut rng);
            make_wrong(&mut os, &file, parity, wrong, &mut rng);
            let read = os.dna_read("f").unwrap_or_else(|e| panic!("{codec:?} with {wrong} wrong: {e}"));
            assert!(read == data, "{codec:?} with {wrong} wrong");
        }
    }
}

/// How many of `NUCLE_WRONG_CASES` files come back, for each number of wrong
/// strands in a stripe. Prints a table.
#[test]
#[ignore = "a measurement, best run in release"]
fn measure_wrong_strands() {
    let cases: usize = std::env::var("NUCLE_WRONG_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(20);
    let mut rng = StableRng::seed_from_u64(8);
    for codec in [CodecKind::Ternary, CodecKind::YinYang, CodecKind::Fountain, CodecKind::Hedges] {
        for (size, parity) in [(1_000, 4), (20_000, 8), (20_000, 16)] {
            let row: Vec<String> = (parity / 2..=parity + 1)
                .map(|wrong| {
                    let start = std::time::Instant::now();
                    let right = (0..cases)
                        .filter(|_| {
                            let (mut os, data, file) = stored(codec, size, parity, &mut rng);
                            make_wrong(&mut os, &file, parity, wrong, &mut rng);
                            match os.dna_read("f") {
                                Ok(read) => {
                                    assert!(read == data, "wrong bytes");
                                    true
                                }
                                Err(_) => false,
                            }
                        })
                        .count();
                    format!("{wrong}: {right} ({:.2} s)", start.elapsed().as_secs_f64() / cases as f64)
                })
                .collect();
            println!("{codec:?} {size} bytes parity {parity}, wrong strands: right of {cases} (seconds each)  {}", row.join("  "));
        }
    }
}

/// The same through simulated sequencing, where strands get wrong votes.
#[test]
#[ignore = "a measurement, best run in release"]
fn measure_noisy_reads() {
    let cases: usize = std::env::var("NUCLE_WRONG_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(100);
    for codec in [CodecKind::Ternary, CodecKind::YinYang] {
        for (profile, coverages, parity) in [
            (HardwareProfile::OxfordNanopore, [4, 6, 8], 8),
            (HardwareProfile::OxfordNanopore, [4, 6, 8], 16),
            (HardwareProfile::Illumina, [1, 2, 3], 8),
        ] {
            let row: Vec<String> = coverages
                .into_iter()
                .map(|coverage| {
                    let start = std::time::Instant::now();
                    let right = (0..cases as u64)
                        .filter(|&seed| {
                            let mut rng = StableRng::seed_from_u64(seed);
                            let data: Vec<u8> = (0..4_000).map(|_| rng.gen_u8()).collect();
                            let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(profile, coverage, seed));
                            os.dna_write_with_codec("f", &data, parity, codec).unwrap();
                            os.dna_read("f").is_ok_and(|read| read == data)
                        })
                        .count();
                    format!("{coverage}x: {right} ({:.2} s)", start.elapsed().as_secs_f64() / cases as f64)
                })
                .collect();
            println!("{codec:?} 4000 bytes parity {parity} {profile:?}, reads: right of {cases} (seconds each)  {}", row.join("  "));
        }
    }
}
