//! What is in a file must not decide whether it comes back. Strands of a file
//! that repeats itself are alike but for their number, text has few of the
//! bytes there are, and a file can hold what looks like something else: DNA, a
//! number, the start of another strand. So files of many kinds are read back,
//! in every codec, from their own strands as they are exported, from these
//! shuffled and half of them turned round, and from simulated Illumina reads.
//! Text comes back from noisier reads too, as random bytes do.
//!
//! `NUCLE_ALL_CONTENTS=1 cargo test --release -p nucle_vfs --test contents`
//! takes every size, up to 150 KB, which is some minutes in release.

use nucle_codec::base::{DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::{NoiseEngine, SimulationConfig};
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::restore::restore_from_reads;
use nucle_vfs::syscall::{CodecKind, NucleOS};

pub const CODECS: [CodecKind; 6] = [CodecKind::Ternary, CodecKind::YinYang, CodecKind::Hedges, CodecKind::Fountain, CodecKind::YinYangScreened, CodecKind::TernaryScreened];

/// How a file's strands reach the reader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reads {
    /// Each strand once, as `nucle bootstrap export` writes them.
    Export,
    /// The same in any order, half of them turned round.
    Turned,
    /// Ten simulated Illumina reads of each.
    Illumina,
}

/// Files of `size` bytes of every kind there is here, with names.
pub fn contents(size: usize) -> Vec<(String, Vec<u8>)> {
    let repeat = |bytes: &[u8]| -> Vec<u8> { bytes.iter().copied().cycle().take(size).collect() };
    let of_lines = |line: &dyn Fn(usize) -> String| -> Vec<u8> { (0..).flat_map(|i| line(i).into_bytes()).take(size).collect() };
    let mut rng = StableRng::seed_from_u64(size as u64);
    let random: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
    const BASE64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut files = vec![
        ("one line again and again", repeat(b"2026-12-25 10:00:00 INFO request served in 12 ms\n")),
        ("a log", of_lines(&|i| format!("2026-12-25 10:{:02}:{:02} INFO request {i} served in {} ms\n", i / 60 % 60, i % 60, 7 + i * 13 % 40))),
        ("CSV", of_lines(&|i| if i == 0 { "id,name,value,unit\n".into() } else { format!("{i},sample {},{}.5,mg\n", i % 7, i * 31 % 1000) })),
        ("JSON", of_lines(&|i| format!("{}\n  {{\n    \"id\": {i},\n    \"tags\": [],\n    \"ok\": true\n  }}", if i == 0 { "[" } else { "," }))),
        ("source code", of_lines(&|i| format!("    fn part_{i}(&self) -> usize {{\n        self.parts[{i}].len()\n    }}\n\n"))),
        ("a table drawn with lines", "╔══════════════════════════════╗\n║ Files:               0       ║\n╚══════════════════════════════╝\n".bytes().cycle().take(size).collect()),
        ("base64", random.iter().enumerate().map(|(i, &byte)| if i % 77 == 76 { b'\n' } else { BASE64[usize::from(byte) % 64] }).collect()),
        ("DNA in FASTA", of_lines(&|i| if i % 3 == 0 { format!(">read {}\n", i / 3) } else { (0..60).map(|k| ['A', 'C', 'G', 'T'][(i * 7 + k * k + i * k) % 4]).chain(['\n']).collect() })),
        ("compressed", [&[0x1F, 0x8B, 8, 0, 0, 0, 0, 0, 0, 3], &random[..]].concat()[..size].to_vec()),
        ("random", random),
        ("numbers", (0..size.div_ceil(4) as u32).flat_map(u32::to_le_bytes).take(size).collect()),
        ("small numbers", (0..size).map(|i| (i % 5) as u8).collect()),
    ]
    .into_iter()
    .map(|(name, bytes)| (name.to_string(), bytes))
    .collect::<Vec<_>>();
    files.extend([0u8, 0xFF, 0x55, b' '].map(|byte| (format!("byte {byte:#04x}"), vec![byte; size])));
    // Yin-Yang puts 36 bytes in a strand, HEDGES 16, ternary 24 or so.
    for period in (2..=40).filter(|period| [2, 3, 4, 7, 8, 9, 12, 16, 17, 18, 24, 32, 36, 37, 40].contains(period)) {
        files.push((format!("a period of {period}"), repeat(&(0..period).map(|_| rng.gen_u8()).collect::<Vec<u8>>())));
    }
    files
}

/// Why a file does not come back, if it does not: from `nucle restore`, and
/// from the pool as well if its reads are simulated.
pub fn not_back(bytes: &[u8], codec: CodecKind, parity: usize, reads: Reads, seed: u64) -> Option<String> {
    let mut os = NucleOS::new(4);
    if let Err(why) = os.dna_write_with_codec("file", bytes, parity, codec) {
        // Fountain cannot make strands within the limits of every file.
        return Some(format!("not stored: {why}"));
    }
    let mut strands = os.strands_with_header().unwrap();
    let mut rng = StableRng::seed_from_u64(seed);
    match reads {
        Reads::Export => {}
        Reads::Turned => {
            for i in (1..strands.len()).rev() {
                strands.swap(i, rng.gen_range(0..i + 1));
            }
            strands.iter_mut().step_by(2).for_each(|strand| *strand = strand.reverse_complement());
        }
        Reads::Illumina => {
            let channel = SimulationConfig::realistic(HardwareProfile::Illumina, 10, seed);
            strands = NoiseEngine::new(channel.clone()).sequence(&StrandCollection::from_strands(strands, 0)).pool.strands.into_iter().map(|read| read.sequence).collect::<Vec<DnaStrand>>();
            let mut os = NucleOS::new(4).with_noise(channel);
            if let Err(why) = os.dna_write_with_codec("file", bytes, parity, codec).and_then(|_| os.dna_read("file")).and_then(|read| if read == bytes { Ok(()) } else { Err("other bytes".into()) }) {
                return Some(format!("from the pool: {why}"));
            }
        }
    }
    match restore_from_reads(&strands, None) {
        Ok(report) if report.files[0].bytes.as_deref() == Some(bytes) => None,
        Ok(report) => Some(report.files[0].problem.clone().unwrap_or_else(|| "other bytes".into())),
        Err(why) => Some(why),
    }
}

/// Files of the `kinds` in every codec, at one size, read in each of these ways.
fn come_back(size: usize, kinds: impl Fn(&str) -> bool, ways: &[Reads]) {
    let mut lost = Vec::new();
    for (name, bytes) in contents(size).into_iter().filter(|(name, _)| kinds(name)) {
        for codec in CODECS {
            for &reads in ways {
                let parity = if reads == Reads::Illumina { 16 } else { 2 };
                if let Some(why) = not_back(&bytes, codec, parity, reads, size as u64) {
                    lost.push(format!("{size} bytes, {name}, {codec:?}, {reads:?}: {why}"));
                }
            }
        }
    }
    assert!(lost.is_empty(), "{} did not come back:\n{}", lost.len(), lost.join("\n"));
}

/// Text that repeats itself, stored in plain Yin-Yang, did not come back from
/// its own export: 24 of these 31 kinds of file did not at 2,940 bytes.
#[test]
fn files_of_every_kind_come_back() {
    // In Yin-Yang 37 bytes are two strands and 2,940 are 83, in which most
    // periods come round again.
    come_back(37, |_| true, &[Reads::Turned]);
    come_back(1_000, |_| true, &[Reads::Turned]);
    let repeating = |name: &str| ["one line again and again", "a period of 12"].contains(&name);
    come_back(2_940, repeating, &[Reads::Export]);
    come_back(1_000, repeating, &[Reads::Illumina]);
}

#[test]
fn files_of_every_kind_and_size_come_back() {
    if std::env::var_os("NUCLE_ALL_CONTENTS").is_none() {
        return;
    }
    for size in [1, 2, 16, 17, 36, 100, 2_940, 20_000, 150_000] {
        come_back(size, |_| true, &[Reads::Export, Reads::Turned, Reads::Illumina]);
    }
}

/// Reads of `strands` with this share of the bases wrong and lost or gained,
/// half of the reads turned round, in any order.
fn noisy(strands: &[DnaStrand], depth: usize, (wrong, lost_or_gained): (f64, f64), seed: u64) -> Vec<DnaStrand> {
    let mut rng = StableRng::seed_from_u64(seed);
    let mut reads = Vec::new();
    for i in 0..depth * strands.len() {
        let mut bases = Vec::new();
        for &base in strands[i % strands.len()].bases() {
            let any = Nucleotide::ALL[rng.gen_range(0..4)];
            let at = rng.gen_f64();
            if at < wrong {
                bases.push(if any == base { base.complement() } else { any });
            } else if at < wrong + lost_or_gained / 2.0 {
            } else if at < wrong + lost_or_gained {
                bases.extend([base, any]);
            } else {
                bases.push(base);
            }
        }
        let read = DnaStrand::new(bases);
        reads.push(if rng.gen_range(0..2) == 0 { read } else { read.reverse_complement() });
    }
    for i in (1..reads.len()).rev() {
        reads.swap(i, rng.gen_range(0..i + 1));
    }
    reads
}

/// Yin-Yang strands of text that repeats itself differ in their number alone,
/// or in little more. Reads put together by likeness mixed them, so that text
/// was lost at noise that random bytes came back from every time.
#[test]
fn text_comes_back_from_noisy_reads_as_random_bytes_do() {
    let all = std::env::var_os("NUCLE_ALL_CONTENTS").is_some();
    let (codecs, sizes): (&[CodecKind], &[usize]) = if all { (&CODECS, &[1_000, 6_000]) } else { (&[CodecKind::YinYang], &[2_000]) };
    let channels: &[(usize, (f64, f64))] = if all { &[(10, (0.02, 0.005)), (30, (0.02, 0.005)), (30, (0.03, 0.01)), (20, (0.03, 0.03))] } else { &[(10, (0.02, 0.005)), (20, (0.03, 0.03))] };
    let mut lost = Vec::new();
    for &size in sizes {
        for (name, bytes) in contents(size).into_iter().filter(|(name, _)| ["one line again and again", "a table drawn with lines", "JSON", "random"].contains(&name.as_str())) {
            for &codec in codecs {
                let mut os = NucleOS::new(4);
                os.dna_write_with_codec("file", &bytes, 4, codec).unwrap();
                let strands = os.strands_with_header().unwrap();
                for (seed, &(depth, errors)) in channels.iter().enumerate() {
                    let report = restore_from_reads(&noisy(&strands, depth, errors, seed as u64), None).unwrap();
                    if report.files[0].bytes.as_ref() != Some(&bytes) {
                        lost.push(format!("{size} bytes, {name}, {codec:?}, {depth} reads at {errors:?}: {:?}", report.files[0].problem));
                    }
                }
            }
        }
    }
    assert!(lost.is_empty(), "{} did not come back:\n{}", lost.len(), lost.join("\n"));
}

/// Through nanopore a quarter of the reads start as no strand of a HEDGES file
/// does. Those of strands that hold the same were put with any of these or left
/// out, and twice as many strands did not decode as of random bytes.
#[test]
fn text_in_hedges_comes_back_from_nanopore_reads_as_random_bytes_do() {
    let files = if std::env::var_os("NUCLE_ALL_CONTENTS").is_some() { 40 } else { 1 };
    let mut lost = Vec::new();
    for (name, bytes) in contents(3_000).into_iter().filter(|(name, _)| ["one line again and again", "JSON", "random"].contains(&name.as_str())) {
        for seed in 0..files {
            let mut os = NucleOS::new(4).with_noise(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 10, seed * 977 + 5));
            os.dna_write_with_codec("file", &bytes, 6, CodecKind::Hedges).unwrap();
            if let Err(why) = os.dna_read("file") {
                lost.push(format!("{name}, seed {seed}: {why}"));
            }
        }
    }
    // Some are lost at this parity, whatever they hold.
    assert!(lost.len() <= files as usize / 10, "{} did not come back:\n{}", lost.len(), lost.join("\n"));
}
