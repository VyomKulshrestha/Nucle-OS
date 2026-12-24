//! HEDGES files whose strands are numbered with three bytes, through a block
//! device and through an order sheet. That takes more than 65,536 strands, or
//! 100 where the tests say so (see `most_with_two_bytes` in
//! `nucle_codec::hedges`), which only debug builds listen to.
#![cfg(debug_assertions)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PRIMERS: usize = 40;
const NARROW: usize = 152 + PRIMERS;
const WIDE: usize = 160 + PRIMERS;

fn nucle(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(args).current_dir(dir).env("NUCLE_TEST_TWO_BYTE_STRANDS", "100").output().unwrap()
}

fn done(out: Output) {
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_wide_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn bytes(len: usize, seed: u32) -> Vec<u8> {
    (0..len as u32).map(|i| ((i + seed).wrapping_mul(2_654_435_761) >> 21) as u8).collect()
}

/// A block of 1,600 bytes has 100 strands and 2 of parity.
#[test]
fn a_block_with_wide_strand_numbers_reads_back() {
    let dir = scratch("block");
    let block = bytes(1_600, 1);
    std::fs::write(dir.join("block.bin"), &block).unwrap();
    for backend in ["synthesis-array", "rewritable-nanopore"] {
        done(nucle(&dir, &["block", "create", backend, "--backend", backend, "--block-size", "1600", "--capacity-blocks", "2", "--latency-ms", "0"]));
        done(nucle(&dir, &["block", "write", backend, "1", "block.bin"]));
        done(nucle(&dir, &["block", "read", backend, "1", "--output", "back.bin", "--force"]));
        assert!(std::fs::read(dir.join("back.bin")).unwrap() == block, "{backend}");
        // Its strands are of the wide kind, give or take the array's errors.
        let image = std::fs::read_to_string(dir.join(backend)).unwrap();
        let strands: Vec<&str> = image.split('"').filter(|text| text.len() > 100 && text.bytes().all(|b| b"ACGT".contains(&b))).collect();
        let wide = strands.iter().filter(|strand| strand.len().abs_diff(WIDE - PRIMERS) <= 3).count();
        assert!(strands.len() >= 102 && wide * 10 >= strands.len() * 9, "{backend}: {wide} of {}", strands.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The oligos of a sheet, without their names.
fn oligos(dir: &Path, sheet: &str) -> Vec<String> {
    std::fs::read_to_string(dir.join(sheet)).unwrap().lines().filter(|line| !line.starts_with('>')).map(str::to_string).collect()
}

/// What a sequencer makes of an oligo: three reads, every other one of the
/// opposite strand, each with a base wrong or missing at a place of its own.
fn reads_of(oligos: &[String]) -> String {
    let mut reads = String::new();
    for (i, oligo) in oligos.iter().enumerate() {
        for copy in 0..3 {
            let mut read = oligo.clone().into_bytes();
            let at = (i * 37 + copy * 61) % read.len();
            match (i + copy) % 3 {
                0 => drop(read.remove(at)),
                _ => read[at] = if read[at] == b'A' { b'C' } else { b'A' },
            }
            if copy == 1 {
                read = read.iter().rev().map(|base| b"TGCA"[b"ACGT".iter().position(|b| b == base).unwrap()]).collect();
            }
            reads += &(String::from_utf8(read).unwrap() + "\n");
        }
    }
    reads
}

/// A file of 2,500 bytes has 157 strands and 3 of parity, and one of 1,000
/// has 66: two orders for one tube, whose reads give both files back.
#[test]
fn orders_with_wide_and_narrow_strand_numbers_are_restored_from_one_tube() {
    let dir = scratch("order");
    for (name, len, more) in [("wide", 2_500, &[][..]), ("narrow", 1_000, &["--in-tube", "wide.fasta"][..])] {
        std::fs::write(dir.join(format!("{name}.bin")), bytes(len, 7)).unwrap();
        let program = format!("pool tube: DnaPool {{ codec: Hedges, redundancy: 3x, profile: Twist }}\nstore \"{name}.bin\" into tube\n");
        std::fs::write(dir.join("p.nsl"), program).unwrap();
        let sheet = format!("{name}.fasta");
        done(nucle(&dir, &[&["hardware", "order", "p.nsl", "--vendor", "twist", "--out", &sheet], more].concat()));
    }
    let lengths = |sheet: &str, len: usize| oligos(&dir, sheet).iter().filter(|oligo| oligo.len() == len).count();
    let (wide, narrow) = (oligos(&dir, "wide.fasta"), oligos(&dir, "narrow.fasta"));
    // The header's strands are as long as narrow ones.
    assert_eq!((lengths("wide.fasta", WIDE), lengths("narrow.fasta", WIDE)), (160, 0));
    assert_eq!((lengths("wide.fasta", NARROW) + 160, lengths("narrow.fasta", NARROW)), (wide.len(), narrow.len()));

    std::fs::write(dir.join("reads.txt"), reads_of(&[wide, narrow].concat())).unwrap();
    done(nucle(&dir, &["restore", "reads.txt", "--out", "back"]));
    for (name, len) in [("wide", 2_500), ("narrow", 1_000)] {
        assert!(std::fs::read(dir.join("back/tube").join(format!("{name}.bin"))).unwrap() == bytes(len, 7), "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
