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
    let out = nucle(&["encode", input.to_str().unwrap(), "-o", strands.to_str().unwrap(), "--force"]);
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
        for codec in ["ternary", "fountain", "yin-yang", "hedges", "yin-yang-screened", "ternary-screened"] {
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

/// A binary file used to come back as the line "Binary data (N bytes)" and
/// exit code 0.
#[test]
fn retrieve_delivers_the_bytes_or_fails() {
    let dir = scratch("deliver");
    let pool = dir.join("pool");
    let pool = pool.to_str().unwrap();
    let binary = random_bytes(300, 7);
    let text_file = b"two lines\nand no line end".to_vec();
    for (name, data) in [("b.bin", &binary), ("t.txt", &text_file)] {
        std::fs::write(dir.join(name), data).unwrap();
        assert!(nucle(&["--pool-dir", pool, "store", dir.join(name).to_str().unwrap()]).status.success());
        // Into a pipe or a file, exactly the bytes.
        let piped = nucle(&["--pool-dir", pool, "retrieve", name]);
        assert!(piped.status.success(), "{}", text(&piped));
        assert!(&piped.stdout == data, "{name}: {} bytes for {}", piped.stdout.len(), data.len());

        let out = dir.join(format!("{name}.out"));
        let out = out.to_str().unwrap();
        let written = nucle(&["--pool-dir", pool, "retrieve", name, "--output", out]);
        assert!(written.status.success(), "{}", text(&written));
        assert_eq!(&std::fs::read(out).unwrap(), data);
        // A file that is there stays as it is, unless told otherwise.
        std::fs::write(out, b"mine").unwrap();
        let refused = nucle(&["--pool-dir", pool, "retrieve", name, "--output", out]);
        assert_eq!(refused.status.code(), Some(1));
        assert!(text(&refused).contains("--force"), "{}", text(&refused));
        assert_eq!(std::fs::read(out).unwrap(), b"mine");
        let forced = nucle(&["--pool-dir", pool, "--json", "retrieve", name, "-o", out, "--force"]);
        assert!(forced.status.success(), "{}", text(&forced));
        assert_eq!(&std::fs::read(out).unwrap(), data);
        let result: serde_json::Value = serde_json::from_slice(&forced.stdout).unwrap();
        assert_eq!((result["output"].as_str(), result["size"].as_u64()), (Some(out), Some(data.len() as u64)));
        assert!(result.get("content").is_none());
    }
    let nowhere = nucle(&["--pool-dir", pool, "retrieve", "b.bin", "--output", dir.join("no/such/x").to_str().unwrap()]);
    assert_eq!(nowhere.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--force` is for a file of the user's. On `state.json` it replaced the
/// pool with one of the files stored in it.
#[test]
fn retrieve_does_not_write_over_a_pools_own_files() {
    let dir = scratch("own_files");
    let (pool, other) = (dir.join("pool"), dir.join("other"));
    let input = dir.join("a.txt");
    std::fs::write(&input, b"a file").unwrap();
    for pool in [&pool, &other] {
        for _ in 0..2 {
            let stored = nucle(&["--pool-dir", pool.to_str().unwrap(), "store", input.to_str().unwrap()]);
            assert!(stored.status.success(), "{}", text(&stored));
        }
    }
    let files = |pool: &Path| -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(pool).unwrap().map(|e| e.unwrap().path()).map(|p| (p.clone(), std::fs::read(p).unwrap())).collect();
        files.sort();
        files.retain(|(path, _)| !path.ends_with("audit.log"));
        files
    };
    let before = (files(&pool), files(&other));
    let retrieve = |out: &Path| nucle(&["--pool-dir", pool.to_str().unwrap(), "retrieve", "a.txt", "-o", out.to_str().unwrap(), "--force"]);
    let mut own = vec![other.join("state.json"), pool.join("..").join("pool").join("state.json")];
    own.extend(["state.json", "state.json.previous", "state.json.damaged", "key.json", "key.json.previous", "config.json", "audit.log", "primers.json", ".lock"].map(|n| pool.join(n)));
    #[cfg(windows)]
    own.push(pool.join("State.JSON"));
    for path in own {
        let refused = retrieve(&path);
        assert!(!refused.status.success(), "{}", path.display());
        assert!(text(&refused).contains("one of the files a pool is kept in"), "{}: {}", path.display(), text(&refused));
    }
    assert!((files(&pool), files(&other)) == before);
    // Any other name there is the user's, and so are these names elsewhere.
    for path in [pool.join("a.txt"), dir.join("state.json")] {
        let written = retrieve(&path);
        assert!(written.status.success(), "{}: {}", path.display(), text(&written));
        assert_eq!(std::fs::read(&path).unwrap(), b"a file");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `block read` wrote over whatever was there.
#[test]
fn a_block_replaces_a_file_only_with_force() {
    let dir = scratch("exists");
    let (input, image, out) = (dir.join("in.bin"), dir.join("disk.dnaimg"), dir.join("mine.txt"));
    let [input, image, out] = [&input, &image, &out].map(|p| p.to_str().unwrap());
    std::fs::write(input, [7; 16]).unwrap();
    for args in [
        &["block", "create", image, "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "2", "--latency-ms", "0"][..],
        &["block", "write", image, "0", input],
    ] {
        let done = nucle(args);
        assert!(done.status.success(), "{args:?}: {}", text(&done));
    }
    std::fs::write(out, b"mine").unwrap();
    let refused = nucle(&["block", "read", image, "0", "-o", out]);
    assert!(!refused.status.success() && text(&refused).contains("already exists; use --force to replace it"), "{}", text(&refused));
    assert_eq!(std::fs::read(out).unwrap(), b"mine");
    let forced = nucle(&["block", "read", image, "0", "-o", out, "--force"]);
    assert!(forced.status.success(), "{}", text(&forced));
    assert_eq!(std::fs::read(out).unwrap(), [7; 16]);
    // Over its own image it would be the end of the image.
    let over_itself = nucle(&["block", "read", image, "0", "-o", image, "--force"]);
    assert!(!over_itself.status.success() && text(&over_itself).contains("block-device image"), "{}", text(&over_itself));
    assert!(nucle(&["block", "info", image]).status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The round trip as the operations guide has it, back onto the file.
#[test]
fn decode_replaces_the_file_it_came_from() {
    let dir = scratch("round_trip");
    let (input, strands) = (dir.join("report.bin"), dir.join("report.dna"));
    let [input, strands] = [&input, &strands].map(|p| p.to_str().unwrap());
    std::fs::write(input, [9; 40]).unwrap();
    assert!(nucle(&["encode", input, "-o", strands]).status.success());
    std::fs::write(input, b"damaged since").unwrap();
    let decoded = nucle(&["decode", strands, "-o", input, "-s", "40"]);
    assert!(decoded.status.success(), "{}", text(&decoded));
    assert_eq!(std::fs::read(input).unwrap(), [9; 40]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `encode` and `doc` wrote over whatever was there.
#[test]
fn encode_and_doc_replace_a_file_only_with_force() {
    let dir = scratch("made_files");
    let (input, program, out) = (dir.join("in.bin"), dir.join("p.nsl"), dir.join("mine.txt"));
    let [input, program, out] = [&input, &program, &out].map(|p| p.to_str().unwrap());
    std::fs::write(input, [7; 16]).unwrap();
    std::fs::write(program, "/// Documented.\npool hot: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }\n").unwrap();
    for command in [&["encode", input, "--output", out][..], &["doc", program, "--output", out]] {
        std::fs::write(out, b"mine").unwrap();
        let refused = nucle(command);
        assert!(!refused.status.success() && text(&refused).contains("already exists; use --force to replace it"), "{command:?}: {}", text(&refused));
        assert_eq!(std::fs::read(out).unwrap(), b"mine");
        let forced = nucle(&[command, &["--force"]].concat());
        assert!(forced.status.success(), "{command:?}: {}", text(&forced));
        assert_ne!(std::fs::read(out).unwrap(), b"mine");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// So did an order sheet, and a pool's strands.
#[test]
fn a_sheet_and_an_export_replace_a_file_only_with_force() {
    let dir = scratch("sheets");
    let run = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_nucle-cli")).current_dir(&dir).args(args).output().unwrap();
    std::fs::write(dir.join("a.txt"), "to be ordered").unwrap();
    std::fs::write(dir.join("p.nsl"), "pool lab: DnaPool { codec: Hedges, redundancy: 4x, profile: Twist }\nstore \"a.txt\" into lab\n").unwrap();
    let ran = run(&["--pool-dir", "pool", "run", "p.nsl"]);
    assert!(ran.status.success(), "{}", text(&ran));
    let out = dir.join("mine.fasta");
    for command in [&["hardware", "order", "p.nsl", "--vendor", "twist", "--out", "mine.fasta"][..], &["--pool-dir", "pool", "bootstrap", "export", "mine.fasta"]] {
        std::fs::write(&out, b"mine").unwrap();
        let refused = run(command);
        assert!(!refused.status.success() && text(&refused).contains("already exists; use --force to replace it"), "{command:?}: {}", text(&refused));
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        let forced = run(&[command, &["--force"]].concat());
        assert!(forced.status.success(), "{command:?}: {}", text(&forced));
        assert!(std::fs::read(&out).unwrap().starts_with(b">"));
    }
    // A batch file is written again and again, but not over a pool's files.
    let before = std::fs::read(dir.join("pool").join("state.json")).unwrap();
    for command in [
        &["--pool-dir", "pool", "bootstrap", "export", "pool/state.json", "--force"][..],
        &["hardware", "export", "p.nsl", "--provider", "file-export", "--confirm", "--output", "pool/state.json"],
    ] {
        let refused = run(command);
        assert!(!refused.status.success() && text(&refused).contains("a pool is kept in"), "{command:?}: {}", text(&refused));
    }
    assert!(std::fs::read(dir.join("pool").join("state.json")).unwrap() == before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The copy an image falls back to is its last chance, and was as easy to
/// write over as any file.
#[test]
fn no_output_goes_over_an_images_own_files() {
    let dir = scratch("image_files");
    let (input, strands, image, pool) = (dir.join("in.bin"), dir.join("in.dna"), dir.join("disk.dnaimg"), dir.join("pool"));
    let [input, strands, image, pool] = [&input, &strands, &image, &pool].map(|p| p.to_str().unwrap());
    std::fs::write(input, [7; 16]).unwrap();
    let block = |rest: &[&str]| nucle(&[&["block"], rest].concat());
    for done in [
        nucle(&["encode", input, "-o", strands]),
        nucle(&["--pool-dir", pool, "store", input]),
        block(&["create", image, "--backend", "rewritable-nanopore", "--block-size", "16", "--capacity-blocks", "2", "--latency-ms", "0"]),
        block(&["write", image, "0", input]),
        block(&["write", image, "1", input]),
    ] {
        assert!(done.status.success(), "{}", text(&done));
    }
    let previous = format!("{image}.previous");
    let good = std::fs::read(&previous).unwrap();
    // The image itself damaged, the copy is what tells whose files they are.
    for damaged in [false, true] {
        if damaged {
            std::fs::write(image, [0; 500]).unwrap();
        }
        for own in ["", ".previous", ".damaged", ".lock", ".previous.tmp"].map(|suffix| format!("{image}{suffix}")) {
            for command in [
                &["block", "read", image, "0", "-o", &own, "--force"][..],
                &["--pool-dir", pool, "retrieve", "in.bin", "-o", &own, "--force"],
                &["decode", strands, "-s", "16", "-o", &own],
                &["encode", input, "-o", &own, "--force"],
            ] {
                let refused = nucle(command);
                assert!(!refused.status.success() && text(&refused).contains("block-device image"), "{command:?}: {}", text(&refused));
            }
        }
        assert!(std::fs::read(&previous).unwrap() == good, "the copy was changed");
    }
    // Only the names around an image are its own.
    let beside = format!("{image}.txt");
    assert!(nucle(&["decode", strands, "-s", "16", "-o", &beside]).status.success());
    let lock = dir.join("other.lock");
    std::fs::write(&lock, "mine").unwrap();
    assert!(nucle(&["decode", strands, "-s", "16", "-o", lock.to_str().unwrap()]).status.success());
    let _ = std::fs::remove_dir_all(&dir);
}
