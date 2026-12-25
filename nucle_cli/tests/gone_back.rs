//! A pool or an image whose file was damaged, so that the copy of the save
//! before it is opened. What is older in it than it should be is said as long as
//! it is there, and reading makes nothing of it permanent.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_gone_back_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Whether a command succeeded, what it printed, and what it said besides.
fn nucle(dir: &Path, args: &[&str]) -> (bool, Vec<u8>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    let out = command.current_dir(dir).env_remove("NUCLEOS_POOL_DIR").env_remove("NUCLEOS_POOL_PASSPHRASE").args(args).output().unwrap();
    (out.status.success(), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned())
}

fn done(dir: &Path, args: &[&str]) {
    let (ok, printed, said) = nucle(dir, args);
    assert!(ok, "{args:?}: {}{said}", String::from_utf8_lossy(&printed));
}

/// The answer in JSON, whether the command succeeded, and what it said.
fn json(dir: &Path, args: &[&str]) -> (Value, bool, String) {
    let (ok, printed, said) = nucle(dir, &[&["--json"], args].concat());
    let value = serde_json::from_slice(&printed).unwrap_or_else(|e| panic!("{args:?}: {e}: {}{said}", String::from_utf8_lossy(&printed)));
    (value, ok, said)
}

/// Changes one byte in the middle of a file, and gives what it is then.
fn damage(path: &Path) -> Vec<u8> {
    let mut bytes = std::fs::read(path).unwrap();
    let at = bytes.len() / 2;
    bytes[at] ^= 1;
    std::fs::write(path, &bytes).unwrap();
    bytes
}

const NOTICE: &str = "recovery_notice";

/// X and then Y were written to a block. `block read` gave X, "verified", with
/// exit code 0 and a warning, and saved the copy that X is in as the image: from
/// then on it gave X without a word.
#[test]
fn an_older_copy_of_an_image_is_not_read_as_if_it_were_the_image() {
    let dir = scratch("image");
    for (name, content) in [("x", "the older block!"), ("y", "the newer block!"), ("z", "of another block")] {
        std::fs::write(dir.join(name), content).unwrap();
    }
    done(&dir, &["block", "create", "d.img", "--backend", "rewritable-nanopore", "--block-size", "16", "--capacity-blocks", "4", "--latency-ms", "0", "--coverage", "12"]);
    for (lba, file) in [("1", "z"), ("0", "x"), ("0", "y")] {
        done(&dir, &["block", "write", "d.img", lba, file]);
    }
    let read = |lba: &str| {
        let (answer, ok, said) = json(&dir, &["block", "read", "d.img", lba, "-o", "out", "--force"]);
        (answer, ok, said, std::fs::read_to_string(dir.join("out")).unwrap_or_default())
    };
    let (answer, ok, said, bytes) = read("0");
    assert!(ok && said.is_empty() && answer.get(NOTICE).is_none() && answer["may_be_old"] == false, "{answer}{said}");
    assert_eq!(bytes, "the newer block!");

    // A read makes nothing of the copy, however often.
    done(&dir, &["block", "write", "d.img", "0", "y"]);
    std::fs::write(dir.join("d.img.previous"), older_image(&dir)).unwrap();
    let damaged = damage(&dir.join("d.img"));
    for _ in 0..3 {
        for lba in ["0", "1"] {
            let (answer, ok, said, bytes) = read(lba);
            assert!(!ok && said.contains("may be older") && answer["ok"] == false, "{answer}{said}");
            assert!(answer[NOTICE].as_str().unwrap().contains("the copy of the write before it"), "{answer}");
            assert_eq!((&answer["may_be_old"], &answer["verified"]), (&true.into(), &false.into()));
            assert_eq!(bytes, if lba == "0" { "the older block!" } else { "of another block" });
        }
        let (info, ok, _) = json(&dir, &["block", "info", "d.img"]);
        assert!(ok && info[NOTICE].is_string(), "{info}");
        assert!(std::fs::read(dir.join("d.img")).unwrap() == damaged, "a read replaced the damaged image");
    }
    // A write does, and keeps the damaged one. What it did not write can still
    // be old, and nothing but writing it again changes that.
    done(&dir, &["block", "write", "d.img", "2", "z"]);
    assert!(std::fs::read(dir.join("d.img.damaged")).unwrap() == damaged);
    for _ in 0..2 {
        for (lba, old) in [("0", true), ("1", true), ("2", false)] {
            let (answer, ok, said, _) = read(lba);
            assert!(ok != old && answer["may_be_old"] == old && answer[NOTICE].is_string(), "{lba}: {answer}{said}");
        }
    }
    for lba in ["0", "1"] {
        done(&dir, &["block", "write", "d.img", lba, "y"]);
    }
    for lba in ["0", "1", "2"] {
        let (answer, ok, said, _) = read(lba);
        assert!(ok && answer.get(NOTICE).is_none() && answer["verified"] == true && said.is_empty(), "{lba}: {answer}{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The image with X in block 0, made again: a read saves the image too, so the
/// copy beside it is not the one of the write before.
fn older_image(dir: &Path) -> Vec<u8> {
    done(dir, &["block", "create", "older.img", "--backend", "rewritable-nanopore", "--block-size", "16", "--capacity-blocks", "4", "--latency-ms", "0", "--coverage", "12", "--force"]);
    for (lba, file) in [("1", "z"), ("0", "x")] {
        done(dir, &["block", "write", "older.img", lba, file]);
    }
    std::fs::read(dir.join("older.img")).unwrap()
}

/// What is written to a write-once array stays, so a block that an older copy has
/// is no older one. It is said that the image is damaged until it is written.
#[test]
fn a_block_of_an_array_is_not_old() {
    let dir = scratch("array");
    std::fs::write(dir.join("x"), "sixteen bytes of").unwrap();
    done(&dir, &["block", "create", "d.img", "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4", "--latency-ms", "0"]);
    for lba in ["0", "1"] {
        done(&dir, &["block", "write", "d.img", lba, "x"]);
    }
    let damaged = damage(&dir.join("d.img"));
    for _ in 0..2 {
        let (answer, ok, _) = json(&dir, &["block", "read", "d.img", "0", "-o", "out", "--force"]);
        assert!(!ok && answer[NOTICE].is_string() && std::fs::read(dir.join("d.img")).unwrap() == damaged, "{answer}");
    }
    done(&dir, &["block", "write", "d.img", "1", "x"]);
    let (answer, ok, said) = json(&dir, &["block", "read", "d.img", "0", "-o", "out", "--force"]);
    assert!(ok && answer.get(NOTICE).is_none() && answer["may_be_old"] == false, "{answer}{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same of a pool: `retrieve` gave what a file held before, with exit code 0,
/// and what it noted about the read saved the older state for good.
#[test]
fn an_older_copy_of_a_pool_is_not_read_as_if_it_were_the_pool() {
    for key in [&[][..], &["--pool-key", "k"]] {
        let dir = scratch(if key.is_empty() { "pool" } else { "encrypted" });
        let at = |args: &[&'static str]| -> Vec<&str> { [&["--pool-dir", "p"], key, args].concat() };
        let store = |name: &str, content: &str| {
            std::fs::write(dir.join(name), content).unwrap();
            done(&dir, &[&["--pool-dir", "p"], key, &["store", name]].concat());
        };
        if !key.is_empty() {
            done(&dir, &at(&["encrypt-pool"]));
        }
        store("kept.txt", "kept");
        store("a.txt", "older");
        store("a.txt", "newer");
        let state = dir.join("p").join("state.json");
        let damaged = damage(&state);
        for _ in 0..2 {
            let (answer, ok, said) = json(&dir, &at(&["retrieve", "a.txt"]));
            assert!(!ok && answer["content"] == "older" && answer["ok"] == false && said.contains("a.txt"), "{answer}{said}");
            assert!(answer[NOTICE].as_str().unwrap().contains("write 'a.txt'"), "{answer}");
            // By the log nothing happened to this one since.
            let (answer, ok, _) = json(&dir, &at(&["retrieve", "kept.txt"]));
            assert!(ok && answer["content"] == "kept" && answer[NOTICE].is_string(), "{answer}");
            for args in [&["list"][..], &["pool"], &["scan"], &["history", "a.txt"], &["search", "a"], &["capacity"]] {
                let (answer, ok, said) = json(&dir, &at(args));
                assert!(answer[NOTICE].is_string() && said.contains("Warning"), "{args:?}: {answer}{said}");
                assert_eq!(ok, args != ["scan"], "{args:?}: {answer}");
            }
            assert!(std::fs::read(&state).unwrap() == damaged, "a command that reads replaced the damaged state");
        }
        // The bytes are there, for who wants them.
        let (ok, printed, _) = nucle(&dir, &at(&["retrieve", "a.txt"]));
        assert!(!ok && printed == b"older");

        // A change goes on from the copy and keeps the damaged file. The file
        // is still older than what was stored, and that is said.
        store("b.txt", "b");
        assert!(std::fs::read(dir.join("p").join("state.json.damaged")).unwrap() == damaged);
        for _ in 0..2 {
            let (answer, ok, said) = json(&dir, &at(&["retrieve", "a.txt"]));
            assert!(!ok && answer["content"] == "older" && answer[NOTICE].as_str().unwrap().contains("'a.txt'") && said.contains("store it again"), "{answer}{said}");
            assert!(json(&dir, &at(&["list"])).0[NOTICE].is_string());
            assert!(json(&dir, &at(&["retrieve", "b.txt"])).1);
        }
        // An older version that is asked for by its number is what it is.
        assert!(json(&dir, &at(&["retrieve", "a.txt", "--version", "1"])).1);
        store("a.txt", "newer");
        let (answer, ok, said) = json(&dir, &at(&["retrieve", "a.txt"]));
        assert!(ok && answer["content"] == "newer" && answer.get(NOTICE).is_none(), "{answer}{said}");
        assert!(json(&dir, &at(&["list"])).0.is_array() && json(&dir, &at(&["scan"])).1);

        // A file that is gone altogether is missed too, by name, wherever the
        // pool is looked at.
        store("last.txt", "last");
        damage(&state);
        for change in [false, true] {
            if change {
                store("b.txt", "b again");
            }
            let (answer, ok, _) = json(&dir, &at(&["retrieve", "last.txt"]));
            assert!(!ok && answer["error"]["message"].as_str().unwrap().contains("lost with a damaged state"), "{answer}");
            let (answer, ok, said) = json(&dir, &at(&["bootstrap", "export", "e.fasta", "--force"]));
            assert!(!ok && answer["files_lost"] == serde_json::json!(["last.txt"]) && said.contains("'last.txt'"), "{answer}{said}");
            assert!(answer["error"]["message"].as_str().unwrap().contains("'last.txt'") && answer["files"].as_array().unwrap().len() == 3, "{answer}");
            for args in [&["list"][..], &["audit"], &["scan"], &["pool"]] {
                let (answer, ok, said) = json(&dir, &at(args));
                assert!(answer[NOTICE].as_str().unwrap().contains("'last.txt'") && said.contains("'last.txt'"), "{args:?}: {answer}{said}");
                assert_eq!(ok, args != ["scan"], "{args:?}: {answer}");
            }
        }
        assert!(json(&dir, &at(&["audit"])).0["results"].as_array().unwrap().len() > 5);
        // It is settled when it is stored again, or deleted: then it is not missed.
        done(&dir, &at(&["delete", "last.txt", "--confirm"]));
        assert!(!nucle(&dir, &at(&["delete", "last.txt", "--confirm"])).0);
        assert!(json(&dir, &at(&["bootstrap", "export", "e.fasta", "--force"])).1);
        // Deleted and renamed files are not missed.
        done(&dir, &at(&["rename", "b.txt", "c.txt"]));
        done(&dir, &at(&["delete", "a.txt", "--confirm"]));
        store("b.txt", "another");
        for args in [&["list"][..], &["audit"]] {
            let (answer, ok, said) = json(&dir, &at(args));
            assert!(ok && answer.is_array() && said.is_empty(), "{answer}{said}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// With no log there is no knowing which files are older.
#[test]
fn without_a_log_every_file_of_an_older_copy_may_be_old() {
    let dir = scratch("no_log");
    for content in ["older", "newer"] {
        std::fs::write(dir.join("a.txt"), content).unwrap();
        done(&dir, &["--pool-dir", "p", "store", "a.txt"]);
    }
    std::fs::remove_file(dir.join("p").join("audit.log")).unwrap();
    damage(&dir.join("p").join("state.json"));
    for _ in 0..2 {
        let (answer, ok, _) = json(&dir, &["--pool-dir", "p", "retrieve", "a.txt"]);
        assert!(!ok && answer["content"] == "older" && answer[NOTICE].is_string(), "{answer}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Codecs with their droplets, so that `extend-fountain` has something to extend.
fn store_as(dir: &Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).unwrap();
    done(dir, &["--pool-dir", "p", "store", name, "--codec", "fountain"]);
}

/// A new version made of the older bytes counted as the file stored again:
/// `migrate`, and from then on `retrieve` gave ONE where TWO was written, with
/// exit code 0.
#[test]
fn a_new_version_is_not_made_of_older_bytes() {
    let dir = scratch("migrate");
    let at = |args: &[&'static str]| -> Vec<&str> { [&["--pool-dir", "p"], args].concat() };
    let is_older = |name: &'static str| {
        let (answer, ok, said) = json(&dir, &at(&["retrieve", name]));
        assert!(!ok && answer["content"] == "ONE" && said.contains("store it again"), "{name}: {answer}{said}");
    };
    store_as(&dir, "a.txt", "ONE");
    store_as(&dir, "a.txt", "TWO");
    damage(&dir.join("p").join("state.json"));
    for changed in [false, true] {
        if changed {
            store_as(&dir, "b.txt", "b");
        }
        for args in [&["migrate", "a.txt", "--codec", "ternary"][..], &["migrate", "a.txt", "-r", "4"], &["extend-fountain", "a.txt", "--droplets", "5"], &["agent", "migrate a.txt to hedges"]] {
            let (answer, ok, said) = json(&dir, &at(args));
            let why = answer["error"]["message"].as_str().unwrap();
            assert!(!ok && why.contains("Store the file again first") && why.contains("'a.txt' is older than"), "{args:?}: {answer}{said}");
            is_older("a.txt");
        }
        assert_eq!(nucle(&dir, &at(&["history", "a.txt"])).1.iter().filter(|b| **b == b'\n').count(), 2, "a version was made");
    }
    // What is not older can be migrated, and no other name settles it.
    done(&dir, &at(&["migrate", "b.txt", "--codec", "ternary"]));
    done(&dir, &at(&["capacity", "9000000"]));
    done(&dir, &at(&["rename", "a.txt", "c.txt"]));
    for _ in 0..2 {
        is_older("c.txt");
        assert!(!nucle(&dir, &at(&["migrate", "c.txt", "--codec", "ternary"])).0);
    }
    store_as(&dir, "c.txt", "TWO");
    done(&dir, &at(&["migrate", "c.txt", "--codec", "ternary"]));
    let (answer, ok, said) = json(&dir, &at(&["retrieve", "c.txt"]));
    assert!(ok && answer["content"] == "TWO" && answer.get(NOTICE).is_none(), "{answer}{said}");

    // A file that takes the name of one that was lost does not settle it either.
    store_as(&dir, "last.txt", "last");
    damage(&dir.join("p").join("state.json"));
    let (ok, _, said) = nucle(&dir, &at(&["rename", "b.txt", "last.txt"]));
    assert!(!ok && said.contains("'last.txt' and is missed"), "{said}");
    done(&dir, &at(&["delete", "last.txt", "--confirm"]));
    done(&dir, &at(&["rename", "b.txt", "last.txt"]));
    assert!(json(&dir, &at(&["scan"])).1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The log of a release up to v0.1.98 has no versions. What it says is lost was
/// forgotten with the first change.
#[test]
fn what_an_older_log_says_is_lost_stays_so_after_a_change() {
    let dir = scratch("older_log");
    let at = |args: &[&'static str]| -> Vec<&str> { [&["--pool-dir", "p"], args].concat() };
    for (name, content) in [("a.txt", "ONE"), ("last.txt", "last"), ("a.txt", "TWO")] {
        store_as(&dir, name, content);
    }
    // Two saves are lost, so that one of the files is gone.
    let state = dir.join("p").join("state.json");
    let log = dir.join("p").join("audit.log");
    let before = std::fs::read_to_string(&log).unwrap();
    let older: String = before.lines().map(|line| {
        let mut event: Value = serde_json::from_str(line).unwrap();
        event.as_object_mut().unwrap().remove("saved_as");
        format!("{event}\n")
    }).collect();
    assert_ne!(before, older);
    let other = scratch("older_log_first");
    store_as(&other, "a.txt", "ONE");
    std::fs::copy(other.join("p").join("state.json"), dir.join("p").join("state.json.previous")).unwrap();
    let first: Value = serde_json::from_str(std::fs::read_to_string(other.join("p").join("audit.log")).unwrap().lines().next().unwrap()).unwrap();
    let second: Value = serde_json::from_str(older.lines().next().unwrap()).unwrap();
    std::fs::write(&log, older.replace(second["archive_id"].as_str().unwrap(), first["archive_id"].as_str().unwrap())).unwrap();
    damage(&state);

    let look = |changed: bool| {
        let (answer, ok, said) = json(&dir, &at(&["retrieve", "a.txt"]));
        assert!(!ok && answer["content"] == "ONE" && said.contains("'a.txt'"), "{changed}: {answer}{said}");
        let (answer, ok, said) = json(&dir, &at(&["bootstrap", "export", "e.fasta", "--force"]));
        assert!(!ok && answer["files_lost"] == serde_json::json!(["last.txt"]), "{changed}: {answer}{said}");
    };
    look(false);
    for change in [&["store", "b.txt"][..], &["capacity", "9000000"], &["store", "b.txt"]] {
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        done(&dir, &at(change));
        look(true);
    }
    store_as(&dir, "a.txt", "TWO");
    done(&dir, &at(&["delete", "last.txt", "--confirm"]));
    for args in [&["retrieve", "a.txt"][..], &["bootstrap", "export", "e.fasta", "--force"], &["scan"]] {
        let (answer, ok, said) = json(&dir, &at(args));
        assert!(ok && answer.get(NOTICE).is_none(), "{args:?}: {answer}{said}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other);
}

/// The warning says that the damaged state is kept. `encrypt-pool` removed it,
/// and it can be all that is left of a file.
#[test]
fn a_damaged_state_is_kept_when_the_pool_is_encrypted() {
    let dir = scratch("kept");
    let kept = dir.join("p").join("state.json.damaged");
    let state = dir.join("p").join("state.json");
    let key = &["--pool-dir", "p", "--pool-key", "k"][..];
    for name in ["one-file.txt", "another-file.txt"] {
        store_as(&dir, name, name);
    }
    let damaged = damage(&state);
    let is_plain = || std::fs::read(&kept).unwrap().windows(12).any(|w| w == b"another-file");
    for first in [true, false] {
        let (ok, _, said) = nucle(&dir, &[key, &["encrypt-pool"]].concat());
        assert!(ok && said.contains("state.json.damaged") && said.contains("encrypted"), "{first}: {said}");
        assert!(kept.exists() && !is_plain(), "{first}");
        // No save of the encrypted pool takes it away, and one that finds it in
        // plain text, as a release before this one left it, encrypts it.
        std::fs::write(&kept, &damaged).unwrap();
        let (_, _, said) = nucle(&dir, &[key, &["list"]].concat());
        assert!(said.contains("state.json.damaged") && said.contains("encrypts"), "{first}: {said}");
        done(&dir, &[key, &["capacity", "9000000"]].concat());
        assert!(!is_plain(), "{first}");
        assert!(nucle(&dir, &[key, &["list"]].concat()).2.lines().all(|line| !line.contains("not encrypted")));
        let (ok, _, said) = nucle(&dir, &[key, &["decrypt-pool"]].concat());
        assert!(ok && said.contains("state.json.damaged") && said.contains("kept"), "{first}: {said}");
        assert!(std::fs::read(&kept).unwrap() == damaged, "{first}: it is not what it was");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// `delete` with a log that cannot be written said that it was done, and from then
/// on every command said that the pool had been damaged.
#[test]
fn a_command_that_cannot_log_what_it_did_says_so() {
    let dir = scratch("log");
    let at = |args: &[&'static str]| -> Vec<&str> { [&["--pool-dir", "p"], args].concat() };
    for name in ["a.txt", "b.txt", "c.txt"] {
        store_as(&dir, name, name);
    }
    let log = dir.join("p").join("audit.log");
    let writable = std::fs::metadata(&log).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&log, read_only).unwrap();
    if std::fs::OpenOptions::new().append(true).open(&log).is_ok() {
        // Nothing is read-only for root.
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let missed = |name: &str| {
        let (answer, ok, said) = json(&dir, &at(&["list"]));
        let notice = answer[NOTICE].as_str().unwrap_or_default().to_string();
        assert!(ok && notice.contains(&format!("'{name}' is not there any more")) && said.contains(&notice), "{answer}{said}");
        assert!(!notice.contains("was damaged once") && notice.contains("could not log"), "{notice}");
    };
    // Also when it is given again, as long as the log cannot be written.
    for _ in 0..2 {
        let (answer, ok, said) = json(&dir, &at(&["delete", "a.txt", "--confirm"]));
        let notice = answer[NOTICE].as_str().unwrap();
        for part in ["audit log", "could not be written", "is saved", "Later commands will say", "'a.txt' is not there any more", "`nucle delete a.txt --confirm`"] {
            assert!(ok && notice.contains(part) && said.contains(part), "{part}: {answer}{said}");
        }
        missed("a.txt");
    }
    let (_, _, said) = nucle(&dir, &at(&["rename", "b.txt", "d.txt"]));
    assert!(said.contains("could not be written") && said.contains("'b.txt'") && said.contains("'d.txt'"), "{said}");
    std::fs::write(dir.join("e.txt"), "e").unwrap();
    for args in [&["store", "e.txt"][..], &["migrate", "c.txt", "--codec", "ternary"], &["agent", "store e.txt"]] {
        let (ok, _, said) = nucle(&dir, &at(args));
        assert!(ok && said.contains("could not be written") && !said.contains("Later commands"), "{args:?}: {said}");
    }
    // What only reads has nothing to log that anyone goes by.
    assert!(!nucle(&dir, &at(&["retrieve", "c.txt"])).2.contains("could not be written"));

    std::fs::set_permissions(&log, writable).unwrap();
    missed("a.txt");
    let (ok, _, said) = nucle(&dir, &at(&["delete", "a.txt", "--confirm"]));
    assert!(ok && !said.contains("could not be written"), "{said}");
    assert!(json(&dir, &at(&["list"])).0.is_array());
    assert!(!nucle(&dir, &at(&["delete", "a.txt", "--confirm"])).0);
    // Renamed without a word in the log, and deleted under the new name.
    done(&dir, &at(&["delete", "d.txt", "--confirm"]));
    missed("b.txt");
    done(&dir, &at(&["delete", "b.txt", "--confirm"]));
    assert!(json(&dir, &at(&["scan"])).0.get(NOTICE).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The second damaged state took the name of the first, and a file that was only in
/// that was nowhere.
#[test]
fn every_damaged_state_is_kept_and_named() {
    let dir = scratch("every");
    let state = dir.join("p").join("state.json");
    let names = ["state.json.damaged", "state.json.damaged.2", "state.json.damaged.3"];
    let mut damaged = Vec::new();
    store_as(&dir, "a.txt", "a");
    for (i, name) in names.iter().enumerate() {
        std::fs::write(dir.join("b.txt"), format!("b {i}")).unwrap();
        done(&dir, &["--pool-dir", "p", "store", "b.txt"]);
        damaged.push(damage(&state));
        let (_, _, said) = nucle(&dir, &["--pool-dir", "p", "list"]);
        assert!(said.contains(&format!("keeps the damaged file as '{name}'")), "{said}");
        done(&dir, &["--pool-dir", "p", "capacity", "9000000"]);
        for (name, damaged) in names.iter().zip(&damaged) {
            assert!(std::fs::read(dir.join("p").join(name)).unwrap() == *damaged, "{i}: {name}");
        }
    }
    let all = |said: &str| names.iter().all(|name| said.contains(&format!("{name}'")));
    let is_kept = |plain: bool| names.iter().zip(&damaged).all(|(name, damaged)| (std::fs::read(dir.join("p").join(name)).unwrap() == *damaged) == plain);
    let (ok, _, said) = nucle(&dir, &["--pool-dir", "p", "delete", "a.txt", "--confirm"]);
    assert!(ok && all(&said), "{said}");
    let key = &["--pool-dir", "p", "--pool-key", "k"][..];
    let (ok, _, said) = nucle(&dir, &[key, &["encrypt-pool"]].concat());
    assert!(ok && all(&said) && is_kept(false), "{said}");
    let (ok, _, said) = nucle(&dir, &[key, &["decrypt-pool"]].concat());
    assert!(ok && all(&said) && is_kept(true), "{said}");
    // They are the pool's, and not to be written over.
    let (ok, _, said) = nucle(&dir, &["--pool-dir", "p", "bootstrap", "export", "p/state.json.damaged.2", "--force"]);
    assert!(!ok && is_kept(true), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}
