//! Two processes that change one pool: the second waits, and does not act on
//! a file it has not seen. (Threads here; a lock file does not know the
//! difference.)

use nucle_vfs::audit::read_events;
use nucle_vfs::syscall::NucleOS;
use nucle_vfs::update::{update, PoolAt, UpdateError};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

fn pool(name: &str, files: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_turns_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for file in files {
        store(file)(&dir).unwrap();
    }
    dir
}

fn at(dir: &Path) -> PoolAt<'_> {
    PoolAt { dir, passphrase: None, only_encrypted: false, max_files: 10, wait: Duration::from_secs(20) }
}

type Change = Box<dyn Fn(&Path) -> Result<(), UpdateError> + Send + Sync>;

fn change(f: impl Fn(&mut NucleOS) -> Result<(), String> + Send + Sync + 'static) -> Change {
    Box::new(move |dir| update(at(dir), &f).map(|_| ()))
}

fn store(name: &str) -> Change {
    let name = name.to_string();
    change(move |os| os.dna_write(&name, b"content", 0).map(drop))
}

fn delete(name: &str) -> Change {
    let name = name.to_string();
    change(move |os| os.dna_delete(&name).map(drop))
}

fn rename(from: &str, to: &str) -> Change {
    let (from, to) = (from.to_string(), to.to_string());
    change(move |os| os.dna_rename(&from, &to).map(drop))
}

/// Runs `second` while another process holds the pool and is making `first`.
fn second_waits_for(dir: &Path, first: impl Fn(&mut NucleOS) + Sync, second: &Change) -> Result<(), UpdateError> {
    let (started, start) = mpsc::channel();
    std::thread::scope(|scope| {
        let first = &first;
        let holding = scope.spawn(move || {
            update(at(dir), |os| {
                started.send(()).unwrap();
                // The second finds the pool taken and looks at what it was
                // given for.
                std::thread::sleep(Duration::from_millis(600));
                first(os);
                Ok(())
            })
            .unwrap();
        });
        start.recv().unwrap();
        let result = second(dir);
        holding.join().unwrap();
        result
    })
}

fn versions(dir: &Path, name: &str) -> usize {
    NucleOS::open(dir, 10).unwrap().dna_history(name).len()
}

#[test]
fn a_file_another_process_changed_meanwhile_is_left_alone() {
    let changed = |name: &str| Err(UpdateError::Changed(name.to_string()));
    let new_x = |os: &mut NucleOS| drop(os.dna_write("x", b"new", 0).unwrap());
    for (what, second, name) in [
        ("delete", delete("x"), "x"),
        ("store", store("x"), "x"),
        ("rename", rename("x", "y"), "x"),
        ("rename onto it", rename("other", "x2"), "x2"),
    ] {
        let dir = pool("seen", &["x", "other"]);
        if name == "x" {
            assert_eq!(second_waits_for(&dir, new_x, &second), changed("x"), "{what}");
            assert_eq!((versions(&dir, "x"), versions(&dir, "y")), (2, 0), "{what}");
        } else {
            // A name nobody had is one nobody has seen taken.
            let result = second_waits_for(&dir, |os| drop(os.dna_write("x2", b"new", 0).unwrap()), &second);
            assert!(matches!(result, Err(UpdateError::Refused(_))), "{what}: {result:?}");
            assert_eq!((versions(&dir, "x2"), versions(&dir, "other")), (1, 1), "{what}");
        }
        let logged = read_events(&dir).unwrap();
        let last = logged.last().unwrap();
        assert!(!last.success, "{what}: {last:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_new_name_taken_meanwhile_is_not_stored_over() {
    let dir = pool("new_name", &["other"]);
    let result = second_waits_for(&dir, |os| drop(os.dna_write("x", b"theirs", 0).unwrap()), &store("x"));
    assert_eq!(result, Err(UpdateError::Changed("x".into())));
    assert!(read_events(&dir).unwrap().last().unwrap().detail.contains("not saved: another process changed 'x' first"));
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_read("x").unwrap(), b"theirs");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn changes_to_other_files_do_not_get_in_the_way() {
    let dir = pool("others", &["x", "y", "z"]);
    for second in [delete("y"), store("new"), store("z"), rename("z", "z2")] {
        assert_eq!(second_waits_for(&dir, |os| drop(os.dna_write("x", b"new", 0).unwrap()), &second), Ok(()));
    }
    assert_eq!(["x", "y", "new", "z", "z2"].map(|name| versions(&dir, name)), [5, 0, 1, 0, 2]);
    let _ = fs::remove_dir_all(&dir);
}

/// Half a change is none.
#[test]
fn a_change_that_fails_part_way_leaves_the_pool_as_it_was() {
    let dir = pool("part_way", &["x"]);
    let before = fs::read(dir.join("state.json")).unwrap();
    let result = update(at(&dir), |os| {
        os.dna_write("y", b"content", 0)?;
        os.dna_delete("x")?;
        os.dna_delete("no such file").map(drop)
    });
    assert!(matches!(result, Err(UpdateError::Refused(_))));
    assert!(fs::read(dir.join("state.json")).unwrap() == before);
    let logged: Vec<_> = read_events(&dir).unwrap().into_iter().skip(1).map(|e| (e.operation, e.filename, e.success)).collect();
    let expected = [("write", "y"), ("delete", "x"), ("delete", "no such file")].map(|(o, f)| (o.to_string(), f.to_string(), false));
    assert_eq!(logged, expected);
    let _ = fs::remove_dir_all(&dir);
}

/// Reading leaves the pool alone, unless there is something new to record.
#[test]
fn a_second_read_has_nothing_to_record() {
    let dir = pool("reads", &["x"]);
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_read("x").unwrap();
    let reads = os.take_reads();
    assert_eq!(reads.len(), 1);
    update(at(&dir), |os| {
        os.record_reads(&reads);
        Ok(())
    })
    .unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    let manifest = os.catalog.get_by_name("x").unwrap().manifest.clone().unwrap();
    assert_eq!(manifest.recovery_manifest.as_ref(), Some(&reads[0].1));
    os.dna_read("x").unwrap();
    assert!(os.take_reads().is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// A copy of a pool's directory, but for its lock.
fn copy(from: &Path, name: &str) -> PathBuf {
    let to = pool(name, &[]);
    fs::create_dir_all(&to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap() != ".lock" {
            fs::copy(&path, to.join(path.file_name().unwrap())).unwrap();
        }
    }
    to
}

/// An instance knew a pool by how often it was saved. Opened from one pool and
/// saved into another that was saved as often, it replaced that.
#[test]
fn an_instance_is_saved_in_the_pool_it_was_opened_from_only() {
    for key in [None, Some("a key")] {
        let open = |dir: &Path| match key {
            Some(key) => NucleOS::open_encrypted(dir, 10, key).unwrap(),
            None => NucleOS::open(dir, 10).unwrap(),
        };
        let encrypt = |dir: &Path| key.map(|key| NucleOS::open(dir, 10).unwrap().enable_encryption(dir, key).unwrap());
        let name = |name: &str| format!("{name}_{}", key.is_some());
        let (a, b) = (pool(&name("own"), &["a.txt"]), pool(&name("other"), &["b.txt"]));
        encrypt(&a);
        encrypt(&b);
        let files = |dir: &Path| open(dir).dna_list("").into_iter().map(|file| file.filename).collect::<Vec<_>>();

        let mut os = open(&a);
        os.dna_write("new.txt", b"new", 0).unwrap();
        let theirs = fs::read(b.join("state.json")).unwrap();
        let refused = os.persist(&b).unwrap_err();
        assert!(refused.contains("was opened from") && refused.contains(&name("own")), "{refused}");
        assert!(fs::read(b.join("state.json")).unwrap() == theirs);
        // Nor where there is no pool, or a copy of its own: the log and the key
        // stay where it was opened.
        let nowhere = pool(&name("nowhere"), &[]);
        assert!(os.persist(&nowhere).is_err() && !nowhere.exists());
        assert!(os.persist(&copy(&a, &name("copy"))).is_err());
        // It can be saved where it belongs, by any path that leads there.
        os.persist(&a.join("..").join(a.file_name().unwrap())).unwrap();
        assert_eq!(files(&a), ["a.txt", "new.txt"]);
        os.dna_write("again.txt", b"again", 0).unwrap();
        os.persist(&a).unwrap();

        // Another pool that was saved as often has taken the place of its own.
        let mut os = open(&a);
        let other = pool(&name("as_often"), &["x.txt", "y.txt", "z.txt"]);
        if key.is_none() {
            for file in ["state.json", "state.json.previous"] {
                fs::copy(other.join(file), a.join(file)).unwrap();
            }
            os.dna_write("late.txt", b"late", 0).unwrap();
            let refused = os.persist(&a).unwrap_err();
            assert!(refused.contains("another"), "{refused}");
            assert_eq!(files(&a), ["x.txt", "y.txt", "z.txt"]);
        }
        for dir in [a, b, other] {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// One that was never in a directory gets the first it is saved in, and does not
/// take the place of a pool.
#[test]
fn a_new_instance_belongs_where_it_is_saved_first() {
    let (first, second, there) = (pool("first", &[]), pool("second", &[]), pool("there", &["a.txt"]));
    let mut os = NucleOS::new(10);
    os.dna_write("n.txt", b"n", 0).unwrap();
    assert!(os.persist(&there).is_err());
    os.persist(&first).unwrap();
    os.persist(&first).unwrap();
    assert!(os.persist(&second).unwrap_err().contains("was opened from") && !second.exists());
    assert_eq!(NucleOS::open(&there, 10).unwrap().dna_list("").len(), 1);
    for dir in [first, there] {
        let _ = fs::remove_dir_all(dir);
    }
}
