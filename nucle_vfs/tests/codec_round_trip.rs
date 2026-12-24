//! Whatever a store accepts, a retrieve gives back exactly, for every codec
//! and with no noise in the way.
//!
//! The sizes are the ones where a layout changes: nothing at all, one byte,
//! one segment of the 16-byte codecs and a byte either side of it, the last
//! file that fits one Reed-Solomon stripe and a byte either side of that;
//! then every size up to a few strands, and random sizes up to 5,000 bytes.
//!
//! `NUCLE_ROUND_TRIP_CASES=500` gives each codec 500 random files instead of
//! the few that keep this quick, and tries every size and parity around the
//! stripe edge; it wants `--release`.

use nucle_codec::stable_rng::StableRng;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

const CODECS: [(CodecKind, &str); 6] = [
    (CodecKind::Ternary, "ternary"),
    (CodecKind::Fountain, "fountain"),
    (CodecKind::YinYang, "yin-yang"),
    (CodecKind::Hedges, "hedges"),
    (CodecKind::YinYangScreened, "yin-yang-screened"),
    (CodecKind::TernaryScreened, "ternary-screened"),
];
const PARITIES: [usize; 3] = [0, 2, 8];
const MAX_RANDOM_SIZE: usize = 5_000;
const QUICK_RANDOM_CASES: usize = 3;

/// Random files per codec, when a long run is asked for.
fn thorough() -> Option<usize> {
    std::env::var("NUCLE_ROUND_TRIP_CASES").ok()?.parse().ok()
}

#[derive(Debug, Clone, Copy)]
enum Content {
    Zeros,
    Ones,
    Random,
    Text,
}

const CONTENTS: [Content; 4] = [Content::Zeros, Content::Ones, Content::Random, Content::Text];

#[derive(Debug, Clone)]
struct Case {
    codec: CodecKind,
    name: &'static str,
    size: usize,
    content: Content,
    parity: usize,
    seed: u64,
}

impl Case {
    fn data(&self) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(self.seed);
        const WORDS: [&str; 8] = ["strand ", "pool ", "read ", "primer ", "\n", "the ", "of ", "decode "];
        match self.content {
            Content::Zeros => vec![0; self.size],
            Content::Ones => vec![0xFF; self.size],
            Content::Random => (0..self.size).map(|_| rng.gen_u8()).collect(),
            Content::Text => {
                let mut text = String::new();
                while text.len() < self.size {
                    text.push_str(WORDS[rng.gen_range(0..WORDS.len())]);
                }
                text.into_bytes()[..self.size].to_vec()
            }
        }
    }

    /// What went wrong between storing the file and having it back. Only a
    /// file with nothing in it may be refused.
    fn run(&self) -> Result<(), String> {
        let data = self.data();
        let mut os = NucleOS::new(10);
        // The Fountain screen looks at the primer-tagged molecule, so the
        // droplets depend on which pair the file gets.
        for k in 0..self.seed % 5 {
            os.dna_write(&format!("before-{k}"), b"x", 0).map_err(|e| format!("filler refused: {e}"))?;
        }
        match os.dna_write_with_codec("file", &data, self.parity, self.codec) {
            Ok(_) => {}
            Err(_) if data.is_empty() => return Ok(()),
            Err(e) => return Err(format!("refused: {e}")),
        }
        match os.dna_read("file") {
            Ok(back) if back == data => Ok(()),
            Ok(back) => Err(format!("WRONG BYTES ({} for {})", back.len(), data.len())),
            Err(e) => Err(format!("unreadable: {}", e.chars().take(110).collect::<String>())),
        }
    }
}

/// The largest file whose data strands fit one Reed-Solomon stripe.
fn stripe_bytes(codec: CodecKind, parity: usize) -> usize {
    let strands = 256 - parity;
    match codec {
        // 150 trits a strand, 6 to a byte, after a 4-byte length.
        CodecKind::Ternary | CodecKind::TernaryScreened => strands * 25 - 4,
        // 142 bases a strand, 4 to a byte, after a 4-byte length.
        CodecKind::YinYang => strands * 142 / 4 - 4,
        CodecKind::YinYangScreened => strands * 34 - 4,
        CodecKind::Hedges => strands * 16,
        // Three droplets for every two 16-byte segments.
        CodecKind::Fountain => strands * 2 / 3 * 16 - 4,
    }
}

/// Runs the cases on up to four cores and returns the failures.
fn run_all(cases: &[Case]) -> Vec<(Case, String)> {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4);
    let mut failures: Vec<(usize, String)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    while let Some((i, case)) = {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        cases.get(i).map(|c| (i, c))
                    } {
                        mine.extend(case.run().err().map(|e| (i, e)));
                    }
                    mine
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("a round-trip worker panicked")).collect()
    });
    failures.sort();
    failures.into_iter().map(|(i, e)| (cases[i].clone(), e)).collect()
}

fn assert_all_round_trip(cases: Vec<Case>) {
    let failures = run_all(&cases);
    let mut totals: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for case in &cases {
        totals.entry(case.name).or_default().0 += 1;
    }
    for (case, _) in &failures {
        totals.entry(case.name).or_default().1 += 1;
    }
    for (name, (run, failed)) in &totals {
        println!("{name}: {failed} of {run} files lost");
    }
    let shown: Vec<String> = failures.iter().take(12).map(|(case, e)| format!("{case:?}: {e}")).collect();
    assert!(failures.is_empty(), "{totals:?} (files, lost)\n{}", shown.join("\n"));
}

#[test]
fn files_at_the_edges_of_the_layout_come_back() {
    let mut cases = Vec::new();
    for (codec, name) in CODECS {
        for parity in PARITIES {
            for size in [0, 1, 2, 15, 16, 17] {
                for content in CONTENTS {
                    let seed = cases.len() as u64;
                    cases.push(Case { codec, name, size, content, parity, seed });
                }
            }
        }
    }
    assert_all_round_trip(cases);
}

/// The last strand of a file holds what is left over, so its length walks
/// through every value as the size grows.
#[test]
fn every_small_size_comes_back() {
    let mut cases = Vec::new();
    for (codec, name) in CODECS {
        // Fountain pads to whole 16-byte segments, its 4-byte length
        // included, so only sizes next to a segment's edge differ.
        for size in (0..=160usize).filter(|size| codec != CodecKind::Fountain || thorough().is_some() || (size + 5) % 16 < 3) {
            let seed = cases.len() as u64;
            cases.push(Case { codec, name, size, content: Content::Random, parity: 0, seed });
        }
    }
    assert_all_round_trip(cases);
}

#[test]
fn files_either_side_of_a_full_stripe_come_back() {
    let mut cases = Vec::new();
    let quick = thorough().is_none();
    for (codec, name) in CODECS {
        for parity in if quick { &[2][..] } else { &[2, 8] } {
            let parity = *parity;
            let full = stripe_bytes(codec, parity);
            for size in (full - usize::from(!quick))..=full + 1 {
                let seed = cases.len() as u64;
                cases.push(Case { codec, name, size, content: Content::Random, parity, seed });
            }
        }
    }
    assert_all_round_trip(cases);
}

#[test]
fn files_of_random_sizes_come_back() {
    let per_codec = thorough().unwrap_or(QUICK_RANDOM_CASES);
    let mut rng = StableRng::seed_from_u64(0x5EED);
    let mut cases = Vec::new();
    for (codec, name) in CODECS {
        for _ in 0..per_codec {
            cases.push(Case {
                codec,
                name,
                size: rng.gen_range(1..MAX_RANDOM_SIZE + 1),
                content: CONTENTS[rng.gen_range(0..CONTENTS.len())],
                parity: PARITIES[rng.gen_range(0..PARITIES.len())],
                seed: rng.next_u64(),
            });
        }
    }
    assert_all_round_trip(cases);
}

/// A HEDGES file of more than 65,536 strands, with its parity, has wider
/// strand numbers: 152 bases up to there and 160 past it.
#[test]
fn a_hedges_file_can_have_more_strands_than_two_bytes_count() {
    let data: Vec<u8> = (0..1_040_385u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 21) as u8).collect();
    for (size, strands, bases) in [(1_040_384, 65_536, 152), (1_040_385, 65_539, 160)] {
        let mut os = NucleOS::new(10);
        let written = os.dna_write_with_codec("f", &data[..size], 2, CodecKind::Hedges).unwrap();
        let ids = os.pool.get_file_strand_ids(&written.file_id);
        assert_eq!((ids.len(), os.pool.get_strand(ids[0]).unwrap().strand.len()), (strands, bases + 40));
        assert!([12, 13, 65_000].iter().all(|&lost| os.pool.remove_strand(ids[lost])));
        assert!(os.dna_read("f").unwrap() == data[..size], "{size} bytes");
    }
}
