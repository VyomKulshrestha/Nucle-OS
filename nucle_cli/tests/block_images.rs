//! Block-device images shared by real processes, and images a crash damaged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BACKENDS: [&str; 2] = ["synthesis-array", "rewritable-nanopore"];

fn nucle(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(args).output().expect("failed to spawn nucle-cli")
}

fn said(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// An image of 16 blocks of 16 bytes, and a file for each block's data.
fn image(name: &str, backend: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("nucle_cli_images_{name}_{backend}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let image = dir.join("disk.dnaimg");
    let created = nucle(&[
        "block", "create", image.to_str().unwrap(), "--backend", backend, "--block-size", "16", "--capacity-blocks", "16",
        "--latency-ms", "0", "--coverage", "12",
    ]);
    assert!(created.status.success(), "{}", said(&created));
    for lba in 0..16 {
        fs::write(dir.join(format!("{lba}.in")), block(lba)).unwrap();
    }
    (dir, image)
}

fn block(lba: usize) -> Vec<u8> {
    format!("block number {lba:03}").into_bytes()
}

fn write(dir: &Path, image: &Path, lba: usize) -> Output {
    nucle(&["block", "write", image.to_str().unwrap(), &lba.to_string(), dir.join(format!("{lba}.in")).to_str().unwrap()])
}

fn read(dir: &Path, image: &Path, lba: usize) -> Result<Vec<u8>, String> {
    let out = dir.join(format!("{lba}.out"));
    let _ = fs::remove_file(&out);
    let output = nucle(&["block", "read", image.to_str().unwrap(), &lba.to_string(), "--output", out.to_str().unwrap()]);
    if output.status.success() { Ok(fs::read(&out).unwrap()) } else { Err(said(&output)) }
}

/// Twelve writers at once used to report twelve blocks written and leave
/// one: each loaded the image, changed it and saved it over the others'.
#[test]
fn blocks_written_by_parallel_processes_are_all_there() {
    for backend in BACKENDS {
        let (dir, image) = image("parallel", backend);
        let writers: Vec<_> = (0..12)
            .map(|lba| {
                Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
                    .args(["block", "write", image.to_str().unwrap(), &lba.to_string(), dir.join(format!("{lba}.in")).to_str().unwrap()])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for (lba, writer) in writers.into_iter().enumerate() {
            let output = writer.wait_with_output().unwrap();
            assert!(output.status.success(), "{backend}, block {lba}: {}", said(&output));
        }
        let info = nucle(&["--json", "block", "info", image.to_str().unwrap()]);
        let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
        assert_eq!(info["written_blocks"], 12, "{backend}");
        for lba in 0..12 {
            assert_eq!(read(&dir, &image, lba), Ok(block(lba)), "{backend}, block {lba}");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Of several processes creating one image, one creates it.
#[test]
fn an_image_is_created_once() {
    let (dir, _) = image("create", "synthesis-array");
    let image = dir.join("new.dnaimg");
    let creators: Vec<_> = (0..6)
        .map(|_| {
            Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
                .args(["block", "create", image.to_str().unwrap(), "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let created = creators.into_iter().filter_map(|mut c| c.wait().unwrap().success().then_some(())).count();
    assert_eq!(created, 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_image_costs_the_last_write_and_not_the_disk() {
    for backend in BACKENDS {
        let (dir, image) = image("damage", backend);
        for lba in [0, 1] {
            assert!(write(&dir, &image, lba).status.success());
        }
        let previous = dir.join("disk.dnaimg.previous");
        let good = fs::read(&image).unwrap();
        let good_previous = fs::read(&previous).unwrap();
        let mut one_base = good.clone();
        let is_base = |b: &u8| b"ACGT".contains(b);
        let at = (0..good.len()).find(|&i| good[i..].iter().take(60).filter(|b| is_base(b)).count() == 60).unwrap() + 30;
        one_base[at] = if good[at] == b'C' { b'A' } else { b'C' };
        let mut damages = vec![Some(vec![0; good.len()]), None];
        // Both backends are read by the same code; one goes through it all.
        if backend == "synthesis-array" {
            damages.extend([Some(good[..good.len() / 2].to_vec()), Some(Vec::new()), Some(one_base)]);
        }
        for damage in damages {
            // Reading a whole nanopore image saves it, and renews the copy.
            fs::write(&previous, &good_previous).unwrap();
            match &damage {
                Some(bytes) => fs::write(&image, bytes).unwrap(),
                None => drop(fs::remove_file(&image)),
            }
            let output = nucle(&["block", "info", image.to_str().unwrap()]);
            assert!(output.status.success(), "{backend}: {}", said(&output));
            assert!(said(&output).contains("disk.dnaimg") && said(&output).contains("the copy of the write before it"), "{}", said(&output));
            // Its blocks are there, and whether they are the last is not known.
            assert!(read(&dir, &image, 0).unwrap_err().contains("may be older"), "{backend}");
            assert_eq!(fs::read(dir.join("0.out")).unwrap(), block(0), "{backend}");
            assert!(read(&dir, &image, 1).unwrap_err().contains("never written"), "{backend}");
            // Written again, the block is there and the image is whole. A block
            // that can be rewritten has to be, before it is known not to be old.
            for lba in if backend == "synthesis-array" { vec![1] } else { vec![1, 0] } {
                let output = write(&dir, &image, lba);
                assert!(output.status.success(), "{backend}: {}", said(&output));
            }
            assert_eq!((read(&dir, &image, 0), read(&dir, &image, 1)), (Ok(block(0)), Ok(block(1))), "{backend}");
            let output = nucle(&["block", "info", image.to_str().unwrap()]);
            assert!(!said(&output).contains("copy"), "{}", said(&output));
        }
        fs::write(&previous, b"").unwrap();
        fs::write(&image, [0; 64]).unwrap();
        let output = nucle(&["block", "info", image.to_str().unwrap()]);
        assert!(!output.status.success() && said(&output).contains("64 zero bytes"), "{}", said(&output));
        let _ = fs::remove_dir_all(&dir);
    }
}

/// An image from before there were checksums.
#[test]
fn an_image_without_a_checksum_still_opens() {
    let (dir, image) = image("old", "synthesis-array");
    assert!(write(&dir, &image, 3).status.success());
    let text = fs::read_to_string(&image).unwrap();
    let old: Vec<&str> = text.lines().filter(|l| !l.starts_with("  \"sha256\"") && !l.starts_with("  \"saves\"")).collect();
    assert!(old.len() < text.lines().count(), "there was no checksum to take out");
    fs::write(&image, old.join("\n")).unwrap();
    assert_eq!(read(&dir, &image, 3), Ok(block(3)));
    assert!(write(&dir, &image, 4).status.success());
    assert_eq!(read(&dir, &image, 3), Ok(block(3)));
    let _ = fs::remove_dir_all(&dir);
}

/// A block with every base on its own, as version 1 of the format has them.
fn unpacked(block: &serde_json::Value) -> serde_json::Value {
    let mut block = block.clone();
    for groups in block.as_object_mut().into_iter().flat_map(|b| b.iter_mut()).filter(|(key, _)| key.ends_with("_groups")).map(|(_, groups)| groups) {
        for group in groups.as_array_mut().unwrap() {
            let copies = group.as_array().unwrap().iter().flat_map(|copies| {
                let bases: Vec<String> = copies[1].as_str().unwrap().chars().map(String::from).collect();
                vec![serde_json::json!({ "bases": bases }); copies[0].as_u64().unwrap() as usize]
            });
            *group = copies.collect();
        }
    }
    block
}

/// The image as v0.1.98 saves it after a `block write`: version 1, and
/// without the fields it does not know.
fn save_as_an_older_release(image: &Path) {
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(image).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("sha256");
    json["format_version"] = 1.into();
    json["blocks"] = json["packed_blocks"].as_array().unwrap().iter().map(unpacked).collect();
    json.as_object_mut().unwrap().remove("packed_blocks");
    for block in json["blocks"].as_array_mut().unwrap().iter_mut().filter_map(|b| b.as_object_mut()) {
        block.retain(|key, _| ["data_groups", "parity_groups", "original_size"].contains(&key.as_str()));
    }
    fs::write(image, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
}

/// Without a checksum, damage past the parity can read back as other bytes
/// with nothing to tell.
#[test]
fn reading_a_block_without_a_checksum_warns_until_it_is_written_again() {
    let (dir, image) = image("unverified", "rewritable-nanopore");
    let out = dir.join("7.out");
    let read_7 = || {
        let output = nucle(&["--json", "block", "read", image.to_str().unwrap(), "7", "--output", out.to_str().unwrap(), "--force"]);
        assert!(output.status.success(), "{}", said(&output));
        assert_eq!(fs::read(&out).unwrap(), block(7));
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        (json["verified"].as_bool(), String::from_utf8_lossy(&output.stderr).to_string())
    };
    assert!(write(&dir, &image, 7).status.success());
    assert_eq!(read_7(), (Some(true), String::new()));
    save_as_an_older_release(&image);
    let (verified, warning) = read_7();
    assert_eq!(verified, Some(false));
    assert!(warning.contains("block 7 has no checksum") && warning.contains("cannot be verified"), "{warning}");
    assert!(write(&dir, &image, 7).status.success());
    assert_eq!(read_7(), (Some(true), String::new()));
    let _ = fs::remove_dir_all(&dir);
}

fn read_counter(image: &Path) -> u64 {
    let json: serde_json::Value = serde_json::from_slice(&fs::read(image).unwrap()).unwrap();
    json["read_counter"].as_u64().unwrap()
}

/// Every pass through a nanopore draws its own noise. Reads by the command
/// never saved that they had happened, so each drew the noise of the first,
/// and one that failed would have failed for ever.
#[test]
fn every_read_of_a_nanopore_block_counts() {
    let (dir, image) = image("counter", "rewritable-nanopore");
    assert!(write(&dir, &image, 5).status.success());
    let written = read_counter(&image);
    for reads in 1..=3 {
        assert_eq!(read(&dir, &image, 5), Ok(block(5)));
        assert_eq!(read_counter(&image), written + reads);
    }
    // A read that fails has been through the pore as well.
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&image).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("sha256");
    json["packed_blocks"][5]["data_groups"].as_array_mut().unwrap().iter_mut().for_each(|group| *group = serde_json::json!([]));
    json["packed_blocks"][5]["parity_groups"] = serde_json::json!([]);
    fs::write(&image, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
    assert!(read(&dir, &image, 5).unwrap_err().contains("could not be read back"));
    assert_eq!(read_counter(&image), written + 4);
    // Several at once are counted one by one.
    let readers: Vec<_> = (0..6)
        .map(|i| {
            assert!(write(&dir, &image, i).status.success());
            Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
                .args(["block", "read", image.to_str().unwrap(), &i.to_string(), "--output", dir.join(format!("{i}.out")).to_str().unwrap(), "--force"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut reader in readers {
        assert!(reader.wait().unwrap().success());
    }
    let after = read_counter(&image);
    assert!(after >= written + 4 + 6 + 6, "{after}");
    let _ = fs::remove_dir_all(&dir);
}

/// A synthesis array's strands are what they are: reading leaves the image
/// alone, and works on one that cannot be written.
#[test]
fn reading_a_synthesis_array_changes_nothing() {
    let (dir, image) = image("untouched", "synthesis-array");
    assert!(write(&dir, &image, 1).status.success());
    let before = fs::read(&image).unwrap();
    assert_eq!(read(&dir, &image, 1), Ok(block(1)));
    assert!(fs::read(&image).unwrap() == before);
    let _ = fs::remove_dir_all(&dir);
}

/// A capacity with a few digits too many was an abort for want of memory, with
/// nothing on standard output for `--json`.
#[test]
fn an_image_is_not_larger_than_a_memory_can_hold() {
    let dir = std::env::temp_dir().join(format!("nucle_cli_images_too_large_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let image = dir.join("disk.dnaimg");
    for backend in BACKENDS {
        for (option, value) in [("--capacity-blocks", "99999999999999"), ("--capacity-blocks", "18446744073709551615"), ("--coverage", "4294967295")] {
            let output = nucle(&["--json", "block", "create", image.to_str().unwrap(), "--backend", backend, option, value]);
            let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{option} {value}: {e}: {}", said(&output)));
            assert!(answer["ok"] == false && answer["error"]["message"].as_str().unwrap().contains("at most"), "{answer}");
            assert!(!output.status.success() && fs::read_dir(&dir).unwrap().next().is_none(), "{}", said(&output));
        }
    }
    let _ = fs::remove_dir_all(&dir);
}
