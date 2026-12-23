//! The audit log says what happened to the pool, not what was asked for.

use nucle_vfs::audit::read_events;
use nucle_vfs::syscall::NucleOS;
use std::fs;
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_trail_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn logged(dir: &Path) -> Vec<(String, String, bool)> {
    read_events(dir).unwrap().into_iter().map(|e| (e.operation, e.filename, e.success)).collect()
}

/// Two processes store into one pool; the second to save is refused. The
/// log used to have both as stored.
#[test]
fn a_store_that_was_not_saved_is_not_logged_as_one() {
    let dir = scratch("audit");
    let mut first = NucleOS::open(&dir, 10).unwrap();
    let mut second = NucleOS::open(&dir, 10).unwrap();
    first.dna_write("first.txt", b"one", 0).unwrap();
    second.dna_write("second.txt", b"two", 0).unwrap();
    first.persist(&dir).unwrap();
    assert!(second.persist(&dir).is_err());
    let events = read_events(&dir).unwrap();
    let of = |name: &str| events.iter().filter(|e| e.filename == name).collect::<Vec<_>>();
    assert!(of("first.txt").len() == 1 && of("first.txt")[0].success, "{events:?}");
    assert!(of("second.txt").len() == 1 && !of("second.txt")[0].success, "{events:?}");
    assert!(of("second.txt")[0].detail.contains("not saved"), "{events:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn what_was_never_saved_is_logged_as_never_saved_and_the_order_is_kept() {
    let dir = scratch("audit_order");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_write("a.txt", b"one", 0).unwrap();
    os.dna_read("a.txt").unwrap();
    os.dna_rename("a.txt", "b.txt").unwrap();
    os.persist(&dir).unwrap();
    os.dna_read("b.txt").unwrap();
    os.dna_delete("b.txt").unwrap();
    drop(os);
    let expected = [("write", "a.txt", true), ("read", "a.txt", true), ("rename", "a.txt", true), ("read", "b.txt", true), ("delete", "b.txt", false)];
    let got = logged(&dir);
    assert_eq!(got.iter().map(|(o, f, s)| (o.as_str(), f.as_str(), *s)).collect::<Vec<_>>(), expected);
    let _ = fs::remove_dir_all(&dir);
}

/// A crash can leave the log's last line half written or as zeros. The next
/// event must not be written onto the end of it.
#[test]
fn an_event_after_a_torn_line_is_not_lost_with_it() {
    let dir = scratch("torn_log");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_write("a.txt", b"one", 0).unwrap();
    os.persist(&dir).unwrap();
    for tail in [&b"{\"timestamp\": 17"[..], &[0; 40], &[0xFF, 0xFE, b'x']] {
        let log = dir.join("audit.log");
        let mut bytes = fs::read(&log).unwrap();
        let before = read_events(&dir).unwrap().len();
        bytes.extend_from_slice(tail);
        fs::write(&log, bytes).unwrap();
        assert!(NucleOS::open(&dir, 10).unwrap().dna_read("nowhere").is_err());
        assert_eq!(read_events(&dir).unwrap().len(), before + 1);
    }
    let _ = fs::remove_dir_all(&dir);
}
