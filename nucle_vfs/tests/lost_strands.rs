//! Reed-Solomon parity gives back a file that has lost any strands up to
//! the parity it was stored with, whichever strands they are and however
//! small the file.
//!
//! A small file is the hard case: with every full-length strand gone,
//! nothing that survived shows how long the lost ones were.

use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::syscall::{CodecKind, NucleOS};

fn random_bytes(size: usize, seed: u64) -> Vec<u8> {
    let mut rng = StableRng::seed_from_u64(seed);
    (0..size).map(|_| rng.gen_u8()).collect()
}

/// Every set of `count` numbers below `n`, in order.
fn subsets(n: usize, count: usize) -> Vec<Vec<usize>> {
    if count == 0 {
        return vec![Vec::new()];
    }
    (count - 1..n)
        .flat_map(|last| {
            subsets(last, count - 1).into_iter().map(move |mut set| {
                set.push(last);
                set
            })
        })
        .collect()
}

/// Stores `size` random bytes, then reads them back once for every set of
/// strands the parity can miss. Returns the reads made and those that failed.
fn sweep(codec: CodecKind, size: usize, parity: usize) -> (usize, Vec<String>) {
    let data = random_bytes(size, size as u64);
    let mut os = NucleOS::new(10);
    let written = os.dna_write_with_codec("f", &data, parity, codec).unwrap();
    let ids = os.pool.get_file_strand_ids(&written.file_id);
    let whole = os.pool.clone();
    let (mut reads, mut failed) = (0, Vec::new());
    for lost in (0..=parity).flat_map(|count| subsets(ids.len(), count)) {
        // A file needs at least one strand.
        if lost.len() == ids.len() {
            continue;
        }
        for &i in &lost {
            assert!(os.pool.remove_strand(ids[i]));
        }
        reads += 1;
        match os.dna_read("f") {
            Ok(back) if back == data => {}
            Ok(_) => failed.push(format!("{codec:?} {size} bytes, parity {parity}, without {lost:?}: WRONG BYTES")),
            Err(e) => failed.push(format!("{codec:?} {size} bytes, parity {parity}, without {lost:?}: {e}")),
        }
        os.pool = whole.clone();
    }
    (reads, failed)
}

fn assert_all_come_back(codec: CodecKind, cases: impl IntoIterator<Item = (usize, usize)>) {
    let (mut reads, mut failed) = (0, Vec::new());
    for (size, parity) in cases {
        let (r, f) = sweep(codec, size, parity);
        reads += r;
        failed.extend(f);
    }
    failed.truncate(failed.len().min(20_000));
    assert!(failed.is_empty(), "{} of {reads} reads failed, the first of them:\n{}", failed.len(), failed[..failed.len().min(10)].join("\n"));
}

/// Every size up to four strands at parity 1 and 2, then more parity than
/// data at the sizes where the strand count changes.
fn sizes_and_parities() -> impl Iterator<Item = (usize, usize)> {
    (1..=100).flat_map(|size| [(size, 1), (size, 2)]).chain([1, 21, 22, 31, 32, 46, 47, 67, 68].map(|size| (size, 4)))
}

#[test]
fn ternary_files_survive_any_strands_their_parity_covers() {
    assert_all_come_back(CodecKind::Ternary, sizes_and_parities());
}

#[test]
fn yin_yang_files_survive_any_strands_their_parity_covers() {
    assert_all_come_back(CodecKind::YinYang, sizes_and_parities());
}

#[test]
fn hedges_files_survive_any_strands_their_parity_covers() {
    let sizes = [0, 1, 15, 16, 17, 32, 33, 48, 64];
    assert_all_come_back(CodecKind::Hedges, sizes.into_iter().flat_map(|size| (1..=4).map(move |parity| (size, parity))));
}

#[test]
fn fountain_files_survive_any_strands_their_parity_covers() {
    let sizes = [1, 12, 13, 28, 29, 60];
    assert_all_come_back(CodecKind::Fountain, sizes.into_iter().flat_map(|size| (1..=4).map(move |parity| (size, parity))));
}

/// Ten Illumina reads of every strand are enough for a vote to get all of
/// them right, so a file needs no parity: also when its last strand is
/// shorter than the rest, as Yin-Yang writes it.
#[test]
fn files_with_a_short_last_strand_come_back_from_illumina_reads_without_parity() {
    for codec in [CodecKind::YinYang, CodecKind::Ternary, CodecKind::Fountain, CodecKind::Hedges] {
        // Yin-Yang ends these in strands of 10, 58, 106, 146 and 150 bases.
        for size in [103, 115, 127, 137, 138] {
            for seed in 0..2 {
                let data = random_bytes(size, seed);
                let noise = SimulationConfig::realistic(HardwareProfile::Illumina, 10, 700 + seed);
                let mut os = NucleOS::new(10).with_noise(noise);
                os.dna_write_with_codec("f", &data, 0, codec).unwrap();
                assert_eq!(os.dna_read("f").as_ref(), Ok(&data), "{codec:?}, {size} bytes, seed {seed}");
            }
        }
    }
}

/// A Fountain file reads without the droplets it lost. The report of what
/// correction changed lines up with the strands that are there, and says
/// nothing about the ones that are not.
#[test]
fn a_lost_droplet_does_not_shift_the_error_report() {
    let data = random_bytes(200, 1);
    let mut os = NucleOS::new(10);
    let written = os.dna_write_with_codec("f", &data, 0, CodecKind::Fountain).unwrap();
    let ids = os.pool.get_file_strand_ids(&written.file_id);
    assert!(os.pool.remove_strand(ids[2]));
    assert_eq!(os.dna_read("f").as_ref(), Ok(&data));
    let report = os.catalog.get_by_name("f").unwrap().manifest.as_ref().unwrap().recovery_manifest.as_ref().unwrap();
    let expected: Vec<(usize, f64)> = (0..ids.len()).filter(|&i| i != 2).map(|i| (i, 0.0)).collect();
    assert_eq!(report.observed_error_distribution, expected);
}
