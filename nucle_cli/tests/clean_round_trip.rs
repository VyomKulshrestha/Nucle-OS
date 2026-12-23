//! `encode`/`decode` and `store`/`retrieve` as separate processes, with no
//! noise: what went in comes out, and damage to a strand file is repaired or
//! reported, never printed as the file.

use nucle_codec::stable_rng::StableRng;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn nucle(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(args).output().expect("failed to spawn nucle-cli")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_clean_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn random_bytes(size: usize, seed: u64) -> Vec<u8> {
    let mut rng = StableRng::seed_from_u64(seed);
    (0..size).map(|_| rng.gen_u8()).collect()
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// Encodes `data` and gives the strand file's lines.
fn encode(dir: &Path, data: &[u8]) -> Vec<String> {
    let (input, strands) = (dir.join("in.bin"), dir.join("in.dna"));
    std::fs::write(&input, data).unwrap();
    let out = nucle(&["encode", input.to_str().unwrap(), "-o", strands.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out));
    std::fs::read_to_string(&strands).unwrap().lines().map(str::to_string).collect()
}

/// Decodes a strand file: its exit code, the bytes it wrote if it wrote
/// any, and what it said.
fn decode(dir: &Path, lines: &[String], size: usize) -> (Option<i32>, Option<Vec<u8>>, String) {
    let (strands, output) = (dir.join("read.dna"), dir.join("out.bin"));
    std::fs::write(&strands, lines.join("\n")).unwrap();
    let _ = std::fs::remove_file(&output);
    let out = nucle(&["decode", strands.to_str().unwrap(), "-o", output.to_str().unwrap(), "-s", &size.to_string()]);
    (out.status.code(), std::fs::read(&output).ok(), text(&out))
}

/// The line strand `n`'s bases are on.
fn strand_line(lines: &[String], n: usize) -> usize {
    lines.iter().position(|l| l.starts_with(&format!(">{n:04}"))).unwrap() + 1
}

fn substitute(line: &mut String, position: usize) {
    let new = if line.as_bytes()[position] == b'G' { "T" } else { "G" };
    line.replace_range(position..position + 1, new);
}

#[test]
fn encoded_files_decode_whatever_their_size_and_content() {
    let dir = scratch("sizes");
    // 21 bytes fill one strand, 46 two.
    for size in [1, 2, 15, 16, 17, 20, 21, 22, 46, 47, 333, 5_000] {
        for (kind, data) in [vec![0; size], vec![0xFF; size], b"plain text. ".repeat(500)[..size].to_vec(), random_bytes(size, size as u64)].into_iter().enumerate() {
            if size > 100 && kind < 3 {
                continue;
            }
            let lines = encode(&dir, &data);
            let (code, back, said) = decode(&dir, &lines, size);
            assert_eq!((code, back.as_ref()), (Some(0), Some(&data)), "{size} bytes: {said}");
            assert!(!said.contains("Warning"), "{said}");
        }
    }
    let empty = dir.join("empty");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(nucle(&["encode", empty.to_str().unwrap()]).status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_strand_file_gives_the_file_or_an_error() {
    let dir = scratch("damage");
    let data = random_bytes(300, 1);
    let clean = encode(&dir, &data);
    let (a, b) = (strand_line(&clean, 3), strand_line(&clean, 7));

    // A size that is wrong, over a checksum that is right.
    let (code, back, said) = decode(&dir, &clean, 299);
    assert_eq!((code, back.as_ref()), (Some(0), Some(&data)), "{said}");
    assert!(said.contains("Warning: --size says 299 bytes, and the file is 300"), "{said}");

    // A strand of another file of that size in place of this one's, with
    // and without the checksum line.
    let mut lines = clean.clone();
    lines[a - 1..=a].clone_from_slice(&encode(&dir, &random_bytes(300, 9))[a - 1..=a]);
    let (code, back, said) = decode(&dir, &lines, 300);
    assert_eq!((code, back), (Some(1), None), "{said}");
    assert!(said.contains("1 of 13 strands belong to another file (0003)"), "{said}");
    lines.retain(|l| !l.starts_with("# SHA-256"));
    let (code, back, said) = decode(&dir, &lines, 300);
    assert_eq!((code, back), (Some(1), None), "{said}");

    // A strand twice.
    let mut lines = clean.clone();
    lines.extend_from_slice(&clean[a - 1..=a]);
    let (code, back, said) = decode(&dir, &lines, 300);
    assert_eq!((code, back.as_ref()), (Some(0), Some(&data)), "{said}");

    // A strand twice and another gone.
    let mut lines = clean.clone();
    lines[b - 1] = clean[a - 1].clone();
    lines[b] = clean[a].clone();
    let (code, back, said) = decode(&dir, &lines, 300);
    assert_eq!((code, back), (Some(1), None), "{said}");
    assert!(said.contains("strands are missing (numbers from 0: 7)"), "{said}");

    // One wrong base, anywhere in a strand.
    for position in (0..162).step_by(7) {
        let mut lines = clean.clone();
        substitute(&mut lines[a], position);
        let (code, back, said) = decode(&dir, &lines, 300);
        assert_eq!((code, back.as_ref()), (Some(0), Some(&data)), "base {position}: {said}");
        assert!(said.contains("Warning: strand 0003 had a wrong base"), "{said}");
    }

    // More damage than a checksum can undo.
    let mut lines = clean.clone();
    [15, 50, 90].into_iter().for_each(|p| substitute(&mut lines[a], p));
    let (code, back, said) = decode(&dir, &lines, 300);
    assert_eq!((code, back), (Some(1), None), "{said}");
    assert!(said.contains("do not match their checksums and cannot be put right (0003)"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_strand_file_from_before_checksums_decodes_with_a_warning() {
    let dir = scratch("old");
    let data = random_bytes(300, 2);
    let old: Vec<String> = encode(&dir, &data)
        .into_iter()
        .filter(|l| !l.starts_with("# SHA-256"))
        .map(|l| if l.starts_with('>') { l.split(' ').next().unwrap().to_string() } else { l })
        .collect();
    let (code, back, said) = decode(&dir, &old, 300);
    assert_eq!((code, back.as_ref()), (Some(0), Some(&data)), "{said}");
    assert!(said.contains("cannot be verified"), "{said}");
    // Its size is the only thing it can be held to.
    let (code, back, said) = decode(&dir, &old, 299);
    assert_eq!((code, back), (Some(1), None), "{said}");
    assert!(said.contains("the strands hold 300 bytes and --size says 299"), "{said}");
    // What the strands themselves show is an error, checksums or not.
    let mut missing = old.clone();
    let line = strand_line(&old, 5);
    missing.drain(line - 1..=line);
    let (code, back, said) = decode(&dir, &missing, 300);
    assert_eq!((code, back), (Some(1), None), "{said}");
    assert!(said.contains("strands are missing (numbers from 0: 5)"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 16 and 100 bytes are where Fountain lost most files, and 32 is a size
/// Yin-Yang could not read without parity.
#[test]
fn stored_files_can_be_retrieved_with_every_codec() {
    std::thread::scope(|scope| {
        for codec in ["ternary", "fountain", "yin-yang", "hedges"] {
            scope.spawn(move || {
                let dir = scratch(codec);
                let pool = dir.join("pool");
                let pool = pool.to_str().unwrap();
                for (k, size) in [1, 16, 32, 100].into_iter().enumerate() {
                    let parity = ["0", "2"][k % 2];
                    let data = random_bytes(size, 40 + size as u64);
                    let name = format!("{size}.bin");
                    let input = dir.join(&name);
                    std::fs::write(&input, &data).unwrap();
                    let input = input.to_str().unwrap();
                    let stored = nucle(&["--pool-dir", pool, "store", input, "--codec", codec, "-r", parity]);
                    assert!(stored.status.success(), "{codec}, {size} bytes: {}", text(&stored));
                    let read = nucle(&["--pool-dir", pool, "--json", "retrieve", &name]);
                    assert!(read.status.success(), "{codec}, {size} bytes: {}", text(&read));
                    let result: serde_json::Value = serde_json::from_slice(&read.stdout).unwrap();
                    let content = result["content"].as_str().unwrap();
                    let back = if result["is_text"] == true { content.as_bytes().to_vec() } else { from_hex(content) };
                    assert_eq!(back, data, "{codec}, {size} bytes");
                }
                let _ = std::fs::remove_dir_all(&dir);
            });
        }
    });
}

fn from_hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}
