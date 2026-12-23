//! Several real `nucle-cli` processes changing one pool at once, spawned
//! together so that they overlap. Each takes its turn (`nucle_vfs::update`):
//! a command that says it succeeded is in the pool, one that could not have
//! the pool says that nothing was done, and nobody's change is lost.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn nucle_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nucle-cli")
}

fn scratch_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nucle_cli_concurrency_test_{}_{}", name, std::process::id()))
}

#[test]
fn two_concurrent_stores_never_silently_lose_a_write() {
    let pool_dir = scratch_dir("race_pool");
    let src_dir = scratch_dir("race_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let file_a = src_dir.join("race_a.txt");
    let file_b = src_dir.join("race_b.txt");
    std::fs::write(&file_a, b"race file A").unwrap();
    std::fs::write(&file_b, b"race file B").unwrap();

    // Spawn (not run-and-wait) both as close together as possible, so they
    // genuinely overlap rather than running strictly sequentially.
    let child_a = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg(&file_a)
        .arg("--redundancy").arg("1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn nucle-cli for process A");
    let child_b = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg(&file_b)
        .arg("--redundancy").arg("1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn nucle-cli for process B");

    let output_a = child_a.wait_with_output().unwrap();
    let output_b = child_b.wait_with_output().unwrap();

    let list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for list");
    let listed = String::from_utf8_lossy(&list.stdout).to_string();

    for (label, output, filename) in [("A", &output_a, "race_a.txt"), ("B", &output_b, "race_b.txt")] {
        assert!(output.status.success(), "process {} failed: {}", label, String::from_utf8_lossy(&output.stderr));
        assert!(
            listed.contains(filename),
            "process {} reported success but '{}' is missing from the final pool -- silent data loss:\nlist output: {}",
            label, filename, listed
        );
    }

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

fn nucle(pool: &Path, args: &[&str]) -> std::process::Child {
    Command::new(nucle_cli_bin())
        .arg("--pool-dir")
        .arg(pool)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn nucle-cli")
}

fn finished(child: std::process::Child) -> (bool, String) {
    let output = child.wait_with_output().unwrap();
    (output.status.success(), format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))
}

fn listed(pool: &Path) -> Vec<String> {
    let (_, json) = finished(nucle(pool, &["--json", "list"]));
    let files: serde_json::Value = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    let mut names: Vec<String> = files.as_array().unwrap().iter().map(|f| f["filename"].as_str().unwrap().to_string()).collect();
    names.sort();
    names
}

/// Twelve files `0.txt` to `11.txt` in a new directory, and a pool beside it.
fn twelve(name: &str) -> (PathBuf, Vec<String>, PathBuf) {
    let dir = scratch_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let files = (0..12)
        .map(|i| {
            let path = dir.join(format!("{i:02}.txt"));
            std::fs::write(&path, format!("file {i}")).unwrap();
            path.to_str().unwrap().to_string()
        })
        .collect();
    (dir.join("pool"), files, dir)
}

/// Ten of these used to be refused with "Operation succeeded but failed to
/// persist", and their files were gone.
#[test]
fn every_one_of_twelve_parallel_stores_is_kept() {
    let (pool, files, dir) = twelve("twelve");
    let stores: Vec<_> = files.iter().map(|file| nucle(&pool, &["store", file])).collect();
    for store in stores {
        let (ok, said) = finished(store);
        assert!(ok, "{said}");
    }
    assert_eq!(listed(&pool).len(), 12);

    // Every kind of change at once, each to a file of its own, and reads.
    let changes = [
        vec!["delete", "00.txt", "--confirm"],
        vec!["rename", "01.txt", "moved.txt"],
        vec!["migrate", "02.txt", "--redundancy", "4"],
        vec!["retrieve", "03.txt"],
        vec!["scan"],
        vec!["delete", "04.txt", "--confirm"],
        vec!["store", &files[0]],
        vec!["capacity", "100000000"],
    ];
    // 00.txt is deleted and stored: one of the two waits for the other and
    // may find a file it has not seen.
    let running: Vec<_> = changes.iter().map(|args| nucle(&pool, args)).collect();
    let done: Vec<_> = running.into_iter().map(finished).collect();
    for (args, (ok, said)) in changes.iter().zip(&done) {
        assert!(*ok || ((args[1] == "00.txt" || args[1] == files[0]) && said.contains("changed '00.txt'")), "{args:?}: {said}");
    }
    let names = listed(&pool);
    for gone in ["01.txt", "04.txt"] {
        assert!(!names.contains(&gone.to_string()), "{gone}: {names:?}");
    }
    assert!(names.contains(&"moved.txt".to_string()), "{names:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store that cannot have the pool says that nothing was stored, and
/// nothing is.
#[test]
fn a_change_that_waited_too_long_says_nothing_was_done() {
    let (pool, files, dir) = twelve("busy");
    assert!(finished(nucle(&pool, &["store", &files[0]])).0);
    let before = std::fs::read(pool.join("state.json")).unwrap();
    let lock = std::fs::OpenOptions::new().write(true).open(pool.join(".lock")).unwrap();
    lock.lock().unwrap();
    for (args, nothing) in [
        (vec!["store", files[1].as_str()], "nothing was stored"),
        (vec!["store", files[0].as_str()], "nothing was stored"),
        (vec!["delete", "00.txt", "--confirm"], "nothing was deleted"),
        (vec!["rename", "00.txt", "b.txt"], "nothing was renamed"),
        (vec!["migrate", "00.txt", "--redundancy", "4"], "nothing was migrated"),
    ] {
        let (ok, said) = finished(nucle(&pool, &[&["--wait", "0"], args.as_slice()].concat()));
        assert!(!ok && said.contains(nothing) && said.contains("another process"), "{args:?}: {said}");
        assert!(!said.contains("succeeded") && !said.contains('✓'), "{args:?}: {said}");
    }
    // Reading does not wait for anyone.
    let (ok, said) = finished(nucle(&pool, &["--wait", "0", "retrieve", "00.txt"]));
    assert!(ok && said.contains("file 0"), "{said}");
    assert_eq!(listed(&pool), ["00.txt"]);
    drop(lock);
    assert!(std::fs::read(pool.join("state.json")).unwrap() == before);
    let _ = std::fs::remove_dir_all(&dir);
}
