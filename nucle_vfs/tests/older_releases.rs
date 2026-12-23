//! One pool used by this release and by an older one in turn. An older
//! release knows nothing of the copies beside the state and the key, of the
//! state's checksum, or of the version a log entry was saved in: it saves
//! `state.json` without them and leaves the copies as they are.

use nucle_vfs::crypto::is_encrypted;
use nucle_vfs::syscall::{NucleOS, STATE_FILE_NAME};
use std::fs;
use std::path::{Path, PathBuf};

const PASSPHRASE: &str = "a passphrase";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_older_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn open(dir: &Path) -> NucleOS {
    if is_encrypted(dir) { NucleOS::open_encrypted(dir, 10, PASSPHRASE).unwrap() } else { NucleOS::open(dir, 10).unwrap() }
}

fn store(dir: &Path, name: &str) {
    let mut os = open(dir);
    os.dna_write(name, name.as_bytes(), 2).unwrap();
    os.persist(dir).unwrap();
}

/// Runs `change`, and leaves the directory as v0.1.98 would have.
fn by_an_older_release(dir: &Path, change: impl FnOnce(&Path)) {
    let copies = ["state.json.previous", "state.json.damaged", "key.json.previous"].map(|name| (dir.join(name), fs::read(dir.join(name)).ok()));
    let log = dir.join("audit.log");
    let logged = fs::read_to_string(&log).unwrap_or_default().lines().count();
    change(dir);
    for (path, bytes) in copies {
        match bytes {
            Some(bytes) => fs::write(path, bytes).unwrap(),
            None => drop(fs::remove_file(path)),
        }
    }
    let state = dir.join(STATE_FILE_NAME);
    if let Ok(text) = fs::read_to_string(&state) {
        let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("  \"sha256\"")).collect();
        fs::write(&state, lines.join("\n")).unwrap();
    }
    let entries: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .enumerate()
        .map(|(i, line)| {
            let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
            if i >= logged {
                event.as_object_mut().unwrap().remove("saved_as");
            }
            format!("{event}\n")
        })
        .collect();
    fs::write(&log, entries.concat()).unwrap();
}

fn cut_short(path: &Path) {
    let bytes = fs::read(path).unwrap();
    fs::write(path, &bytes[..bytes.len() / 2]).unwrap();
}

fn version(dir: &Path) -> u64 {
    let state: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(STATE_FILE_NAME)).unwrap()).unwrap();
    state["version"].as_u64().unwrap()
}

/// The copy is from before `b`, and the older release saved `c` and `d`
/// after it.
#[test]
fn what_an_older_release_saved_is_among_what_is_lost() {
    let dir = scratch("lost");
    store(&dir, "a.txt");
    store(&dir, "b.txt");
    for name in ["c.txt", "d.txt"] {
        by_an_older_release(&dir, |dir| store(dir, name));
    }
    let last = version(&dir);
    assert_eq!(open(&dir).dna_list("").len(), 4);
    cut_short(&dir.join(STATE_FILE_NAME));

    let mut os = open(&dir);
    let notice = os.recovery_notice().unwrap().to_string();
    for lost in ["at least", "write 'b.txt'", "write 'c.txt'", "write 'd.txt'"] {
        assert!(notice.contains(lost), "no {lost}: {notice}");
    }
    assert!(!notice.contains("a.txt"), "{notice}");
    // A process of the older release may still have the pool open at the
    // version it saved, and must not find that version again.
    os.dna_write("e.txt", b"e", 2).unwrap();
    os.persist(&dir).unwrap();
    assert!(version(&dir) > last, "version {} after {last}", version(&dir));
    let _ = fs::remove_dir_all(&dir);
}

/// Nothing in the log was logged with its version. What the copy holds is
/// not lost, and the rest is.
#[test]
fn a_log_without_versions_is_compared_with_the_copy() {
    let dir = scratch("unversioned");
    by_an_older_release(&dir, |dir| store(dir, "a.txt"));
    // Saves without a change to log: the copy now has only a.txt.
    open(&dir).persist(&dir).unwrap();
    by_an_older_release(&dir, |dir| store(dir, "b.txt"));
    by_an_older_release(&dir, |dir| {
        let mut os = open(dir);
        os.dna_write("gone.txt", b"gone", 0).unwrap();
        os.dna_delete("gone.txt").unwrap();
        os.persist(dir).unwrap();
    });
    fs::remove_file(dir.join(STATE_FILE_NAME)).unwrap();
    let os = open(&dir);
    let notice = os.recovery_notice().unwrap();
    assert!(notice.contains("at least: write 'b.txt'."), "{notice}");
    let _ = fs::remove_dir_all(&dir);
}
