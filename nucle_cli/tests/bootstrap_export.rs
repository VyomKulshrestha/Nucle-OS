//! `nucle bootstrap export`: a FASTA whose header lists exactly the strands
//! in it, the same every time.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_bootstrap_export_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `nucle --json --pool-dir pool ...` in `dir`, which must succeed.
fn nucle(dir: &Path, args: &[&str]) -> serde_json::Value {
    let out = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(["--json", "--pool-dir", "pool"]).args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn store(dir: &Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).unwrap();
    nucle(dir, &["store", name, "--codec", "hedges", "-r", "2"]);
}

fn names(fasta: &str) -> Vec<&str> {
    fasta.lines().filter_map(|l| l.strip_prefix('>')).collect()
}

/// The header of `fasta` lists as many strands as the file holds.
fn listed(dir: &Path, fasta: &str) -> Vec<(String, u64)> {
    let header = nucle(dir, &["bootstrap", "inspect", fasta]);
    let files = header["files"].as_array().unwrap();
    let strands: u64 = files.iter().map(|f| f["data_strands"].as_u64().unwrap() + f["parity_strands"].as_u64().unwrap()).sum();
    let text = std::fs::read_to_string(dir.join(fasta)).unwrap();
    let not_header = names(&text).iter().filter(|name| !name.ends_with(" header")).count();
    assert_eq!(strands, not_header as u64, "{fasta}");
    files.iter().map(|f| (f["name"].as_str().unwrap().to_string(), f["version"].as_u64().unwrap())).collect()
}

fn pool(name: &str) -> PathBuf {
    let dir = scratch(name);
    store(&dir, "notes.txt", "the first version");
    for i in 0..5 {
        store(&dir, &format!("file{i}.txt"), &format!("file number {i}"));
    }
    store(&dir, "notes.txt", "the second version, a little longer");
    dir
}

#[test]
fn one_pool_gives_one_export() {
    let dir = pool("same");
    let exports: Vec<String> = (0..3)
        .map(|i| {
            nucle(&dir, &["bootstrap", "export", &format!("{i}.fasta")]);
            std::fs::read_to_string(dir.join(format!("{i}.fasta"))).unwrap()
        })
        .collect();
    assert!(exports.iter().all(|e| *e == exports[0]), "three exports of one pool differ");
}

/// The header lists current versions, so those are what an export holds.
#[test]
fn an_export_holds_what_its_header_lists() {
    let dir = pool("current");
    let report = nucle(&dir, &["bootstrap", "export", "pool.fasta"]);
    let mut expected: Vec<(String, u64)> = (0..5).map(|i| (format!("file{i}.txt"), 1)).collect();
    expected.push(("notes.txt".to_string(), 2));
    assert_eq!(listed(&dir, "pool.fasta"), expected);
    assert_eq!(report["older_versions_left_out"], serde_json::json!([{ "name": "notes.txt", "version": 1 }]));
    let text = std::fs::read_to_string(dir.join("pool.fasta")).unwrap();
    assert!(names(&text).iter().any(|n| n.ends_with("notes.txt v2 d0")) && !text.contains("notes.txt v1"), "{:?}", names(&text));

    nucle(&dir, &["restore", "pool.fasta", "--out", "restored"]);
    assert_eq!(std::fs::read_to_string(dir.join("restored/notes.txt")).unwrap(), "the second version, a little longer");
}

/// Asked for all versions, the header lists all of them, and each comes back
/// under a name of its own.
#[test]
fn every_version_can_be_exported_and_restored() {
    let dir = pool("versions");
    let report = nucle(&dir, &["bootstrap", "export", "pool.fasta", "--all-versions"]);
    assert_eq!(report["older_versions_left_out"], serde_json::json!([]));
    let listed = listed(&dir, "pool.fasta");
    assert_eq!(listed.iter().filter(|(name, _)| name == "notes.txt").map(|(_, v)| *v).collect::<Vec<_>>(), [1, 2]);

    nucle(&dir, &["restore", "pool.fasta", "--out", "restored"]);
    let read = |name: &str| std::fs::read_to_string(dir.join("restored").join(name)).unwrap();
    assert_eq!((read("notes.txt"), read("notes.txt.v1")), ("the second version, a little longer".to_string(), "the first version".to_string()));
}

/// v0.1.98 wrote strands in any order, and those of older versions with
/// them, which its header does not list.
#[test]
fn an_export_of_an_earlier_release_still_reads() {
    let dir = scratch("old");
    let old = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/export_v0.1.98.fasta");
    let header = nucle(&dir, &["bootstrap", "inspect", old]);
    assert_eq!(header["files"].as_array().unwrap().len(), 2);
    nucle(&dir, &["restore", old, "--out", "restored"]);
    assert_eq!(std::fs::read_to_string(dir.join("restored/notes.txt")).unwrap(), "the second version\n");
    assert_eq!(std::fs::read_to_string(dir.join("restored/other.txt")).unwrap(), "another file\n");
}
