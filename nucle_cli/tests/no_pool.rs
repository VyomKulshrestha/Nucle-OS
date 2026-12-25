//! A place with no pool in it, as a mistyped `--pool-dir` is, and things that are
//! no files.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_no_pool_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    dir
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    command.current_dir(dir).env_remove("NUCLEOS_POOL_DIR").env_remove("NUCLEOS_TENANT").args(args);
    command
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// `bootstrap export` wrote a header of no files and exited with 0, a listing said
/// that no files are stored, and `retrieve` made the folder. What only looks at a
/// pool, or changes what is in one, makes none, and says that there is none.
#[test]
fn a_command_that_needs_a_pool_says_that_there_is_none_and_makes_none() {
    let dir = scratch("mistyped");
    let commands: &[&[&str]] = &[
        &["bootstrap", "export", "out.fasta"], &["list"], &["pool"], &["retrieve", "a.txt"], &["retrieve", "a.txt", "-o", "out.txt"], &["history", "a.txt"], &["search", "a"], &["capacity"],
        &["audit"], &["scan"], &["confirm-users"], &["shelf-life", "--stored", "a.txt"], &["rename", "a.txt", "b.txt"], &["delete", "a.txt", "--confirm"], &["migrate", "a.txt", "-r", "3"],
        &["extend-fountain", "a.txt", "--droplets", "2"], &["--pool-key", "k", "decrypt-pool"], &["agent", "list files"], &["agent", "retrieve a.txt"], &["agent", "delete a.txt", "--confirm"],
        &["agent", "migrate a.txt to hedges"],
    ];
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    for place in [&["--pool-dir", "mistyped"][..], &["--pool-dir", "empty"], &[], &["--tenant", "ghost"]] {
        for args in commands {
            let out = command(&dir, &[place, args].concat()).output().unwrap();
            assert!(!out.status.success(), "{place:?} {args:?}: {}", said(&out));
            // A key is refused for a pool that is not encrypted, whether it is one or not.
            assert!(said(&out).contains("there is no pool at") || args.contains(&"--pool-key"), "{place:?} {args:?}: {}", said(&out));
            let there: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
            assert!(there.len() == 2 && std::fs::read_dir(dir.join("empty")).unwrap().next().is_none(), "{place:?} {args:?} made {there:?}");
        }
    }
    // The exporter can be started before the pool is there, and says so.
    let mut serving = command(&dir, &["--pool-dir", "mistyped", "serve", "--port", "19195"]).stderr(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(serving.stderr.take().unwrap()), &mut line).unwrap();
    serving.kill().unwrap();
    serving.wait().unwrap();
    assert!(line.contains("there is no pool at"), "{line}");
    assert!(!dir.join("mistyped").exists());

    // What makes a pool still does, and a pool with nothing in it is one.
    assert!(command(&dir, &["--pool-dir", "first", "capacity", "1000000"]).output().unwrap().status.success());
    let listed = command(&dir, &["--pool-dir", "first", "list"]).output().unwrap();
    assert!(listed.status.success() && said(&listed).contains("No files stored"), "{}", said(&listed));
    for args in [&["--pool-dir", "second", "store", "a.txt"][..], &["--pool-dir", "third", "agent", "store a.txt"], &["--pool-dir", "fourth", "confirm-users", "--add", "me"]] {
        let out = command(&dir, args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", said(&out));
    }
    // A list of users is there before the first file is.
    assert!(said(&command(&dir, &["--pool-dir", "fourth", "confirm-users"]).output().unwrap()).contains("me"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// `store CON` waited for somebody to type, and `store NUL` said "Incorrect
/// function". On other systems `/dev/zero` never ends.
#[test]
fn a_device_or_a_folder_is_not_read_as_a_file() {
    let dir = scratch("devices");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("p.nsl"), "pool p: DnaPool { codec: Hedges, redundancy: 2x, profile: Twist }\nstore \"sub\" into p\n").unwrap();
    assert!(command(&dir, &["block", "create", "d.img", "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4"]).output().unwrap().status.success());
    let devices: &[&str] = if cfg!(windows) { &["CON", "con", "NUL", "CONIN$", "./NUL"] } else { &["/dev/zero", "/dev/null"] };
    for device in devices.iter().chain(&["sub"]) {
        let sentence = format!("store \"{device}\"");
        for args in [
            &["store", device][..], &["agent", &sentence], &["encode", device], &["decode", device, "--size", "1"], &["simulate", device], &["cost", device], &["parity", device],
            &["restore", device, "--out", "r"], &["bootstrap", "inspect", device], &["block", "write", "d.img", "0", device], &["bench", device], &["check", device], &["run", device], &["fmt", device],
        ] {
            let mut child = command(&dir, args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
            let end = Instant::now() + Duration::from_secs(30);
            while child.try_wait().unwrap().is_none() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            let in_time = child.try_wait().unwrap().is_some();
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            assert!(in_time && !out.status.success(), "{args:?}: ended in time: {in_time}. {}", said(&out));
            assert!(said(&out).contains(if *device == "sub" { "is a folder" } else { "is a device" }), "{args:?}: {}", said(&out));
        }
    }
    assert!(!dir.join(".nucleos").exists());
    let out = command(&dir, &["run", "p.nsl"]).output().unwrap();
    assert!(!out.status.success() && said(&out).contains("is a folder"), "{}", said(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sequencing data mostly comes compressed. That was "stream did not contain
/// valid UTF-8".
#[test]
fn a_compressed_file_is_called_one() {
    let dir = scratch("compressed");
    // The first bytes of each kind, and some that are in no text.
    for (name, start) in [("gzip", &[0x1f, 0x8b, 8, 0][..]), ("zstd", &[0x28, 0xb5, 0x2f, 0xfd]), ("xz", &[0xfd, b'7', b'z', b'X', b'Z', 0]), ("bzip2", b"BZh9"), ("zip", b"PK\x03\x04")] {
        std::fs::write(dir.join("reads.fastq.gz"), [start, &[0xff, 0xfe, 0x80, 0x00]].concat()).unwrap();
        for args in [&["restore", "reads.fastq.gz", "--out", "r"][..], &["decode", "reads.fastq.gz", "--size", "1"], &["bootstrap", "inspect", "reads.fastq.gz"], &["reads", "reads.fastq.gz", "a.txt"], &["check", "reads.fastq.gz"]] {
            let out = command(&dir, args).output().unwrap();
            assert!(!out.status.success() && said(&out).contains(&format!("compressed with {name}")) && said(&out).contains("unpack"), "{args:?}: {}", said(&out));
        }
        // To store it, it is a file like any other.
        assert!(command(&dir, &["--pool-dir", "p", "store", "reads.fastq.gz"]).output().unwrap().status.success());
    }
    std::fs::write(dir.join("other"), [0xffu8, 0xfe, 0x80]).unwrap();
    let out = command(&dir, &["restore", "other", "--out", "r"]).output().unwrap();
    assert!(said(&out).contains("is not text"), "{}", said(&out));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An export replaced what was there, and `hardware order` asks for `--force`.
#[test]
fn an_exported_batch_replaces_a_file_only_when_told_to() {
    let dir = scratch("batch");
    std::fs::write(dir.join("p.nsl"), "pool p: DnaPool { codec: Hedges, redundancy: 2x, profile: Twist }\nstore \"a.txt\" into p\n").unwrap();
    std::fs::copy(dir.join("p.nsl"), dir.join("q.nsl")).unwrap();
    for (sources, outputs) in [(&["p.nsl"][..], &["batch.json"][..]), (&["p.nsl", "q.nsl"], &["batch_1.json", "batch_2.json"])] {
        // The last of them, so that nothing is written before it is found.
        let theirs = dir.join(outputs[outputs.len() - 1]);
        std::fs::write(&theirs, "mine").unwrap();
        let export = |more: &[&str]| command(&dir, &[&["hardware", "export"], sources, &["--confirm"], more].concat()).output().unwrap();
        let out = export(&[]);
        assert!(!out.status.success() && said(&out).contains("already exists; use --force"), "{}", said(&out));
        assert_eq!(std::fs::read(&theirs).unwrap(), b"mine");
        assert!(outputs[..outputs.len() - 1].iter().all(|name| !dir.join(name).exists()), "part of it was exported");
        assert!(export(&["--force"]).status.success());
        assert!(outputs.iter().all(|name| std::fs::read_to_string(dir.join(name)).unwrap().starts_with('[')));
        // Another provider writes no file, and names none.
        for (provider, files) in [("mock", false), ("mock-delayed", false), ("file-export", true)] {
            outputs.iter().for_each(|name| std::fs::remove_file(dir.join(name)).unwrap_or_default());
            let out = export(&["--provider", provider, "--json"]);
            let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{provider}: {e}: {}", said(&out)));
            let named: Vec<&serde_json::Value> = answer.as_array().map_or_else(|| vec![&answer["exported_file"]], |of| of.iter().map(|one| &one["exported_file"]).collect());
            let expected: Vec<serde_json::Value> = outputs.iter().map(|name| if files { (*name).into() } else { serde_json::Value::Null }).collect();
            assert!(out.status.success() && named == expected.iter().collect::<Vec<_>>(), "{provider}: {answer}");
            assert!(outputs.iter().all(|name| dir.join(name).exists() == files), "{provider}");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
