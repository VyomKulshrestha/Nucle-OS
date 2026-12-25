//! What a pool directory looks like after a power cut, and what is left of
//! the pool: the current state damaged or gone in every way a file can be.

use nucle_vfs::syscall::{NucleOS, STATE_FILE_NAME};
use std::fs;
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_damage_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn store(os: &mut NucleOS, dir: &Path, name: &str, data: &[u8]) {
    os.dna_write(name, data, 2).unwrap();
    os.persist(dir).unwrap();
}

/// A pool holding `kept.txt`, then saved again with `last.txt` as well.
fn two_saves(name: &str) -> PathBuf {
    let dir = scratch(name);
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "kept.txt", b"in both saves");
    store(&mut os, &dir, "last.txt", b"only in the last save");
    dir
}

/// Every way the current state can be left, with the good bytes to hand.
fn damages(good: &[u8]) -> Vec<(&'static str, Option<Vec<u8>>)> {
    let half = good.len() / 2;
    let mut zero_tail = good.to_vec();
    zero_tail[half..].fill(0);
    // Still JSON, and one base in the middle of a strand is another.
    let is_base = |b: &u8| b"ACGT".contains(b);
    let at = (0..good.len()).find(|&i| good[i..].iter().take(60).filter(|b| is_base(b)).count() == 60).unwrap() + 30;
    let mut one_base = good.to_vec();
    one_base[at] = if good[at] == b'C' { b'A' } else { b'C' };
    vec![
        ("zeros", Some(vec![0; good.len()])),
        ("cut short", Some(good[..half].to_vec())),
        ("empty", Some(Vec::new())),
        ("half zeros", Some(zero_tail)),
        ("one base changed", Some(one_base)),
        ("missing", None),
    ]
}

#[test]
fn a_damaged_state_file_costs_the_last_save_and_not_the_pool() {
    let dir = two_saves("fallback");
    let state = dir.join(STATE_FILE_NAME);
    let good = fs::read(&state).unwrap();
    let previous = fs::read(nucle_durable::previous_path(&state)).unwrap();
    for (what, damage) in damages(&good) {
        match damage {
            Some(bytes) => fs::write(&state, bytes).unwrap(),
            None => fs::remove_file(&state).unwrap(),
        }
        let mut os = NucleOS::open(&dir, 10).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(os.dna_read("kept.txt").unwrap(), b"in both saves", "{what}");
        assert!(os.dna_read("last.txt").is_err(), "{what}");
        let notice = os.recovery_notice().unwrap_or_else(|| panic!("{what}: said nothing"));
        assert!(notice.contains("state.json") && notice.contains("write 'last.txt'"), "{what}: {notice}");
        assert!(!notice.contains("write 'kept.txt'"), "{what}: {notice}");

        // The pool goes on from there, and the damaged file does not become
        // the copy to fall back on.
        store(&mut os, &dir, "after.txt", b"written after the damage");
        assert_eq!(fs::read(nucle_durable::previous_path(&state)).unwrap(), previous, "{what}");
        let mut again = NucleOS::open(&dir, 10).unwrap();
        // Nothing is damaged any more, and what was lost is still missed.
        let notice = again.recovery_notice().unwrap_or_default();
        assert!(!again.state_is_damaged() && notice.starts_with("The pool was damaged once") && notice.contains("'last.txt' is not there any more"), "{what}: {notice}");
        assert_eq!(again.dna_read("after.txt").unwrap(), b"written after the damage");
        fs::write(&state, &good).unwrap();
    }
    let _ = fs::remove_dir_all(&dir);
}

/// After a delete the copy is of the same save, and the message said that what
/// was saved since was lost.
#[test]
fn nothing_is_said_to_be_lost_that_is_not() {
    let dir = two_saves("nothing_lost");
    let state = dir.join(STATE_FILE_NAME);
    let damage = || fs::write(&state, [0; 64]).unwrap();
    let notice = || NucleOS::open(&dir, 10).unwrap().recovery_notice().unwrap().to_string();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_delete("last.txt").unwrap();
    os.persist(&dir).unwrap();
    let after_delete = fs::read(&state).unwrap();
    damage();
    let said = notice();
    assert!(said.contains("no file was stored, renamed or deleted after that save") && !said.contains("Lost with it") && !said.contains("is lost"), "{said}");

    // What was, is named as before.
    fs::write(&state, after_delete).unwrap();
    store(&mut NucleOS::open(&dir, 10).unwrap(), &dir, "newest.txt", b"new");
    damage();
    assert!(notice().contains("Lost with it, by the audit log, at least: write 'newest.txt'."), "{}", notice());
    // And without a log to go by nothing is known.
    fs::remove_file(dir.join("audit.log")).unwrap();
    assert!(notice().contains("the audit log does not say"), "{}", notice());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_pool_with_neither_copy_left_is_an_error_that_names_both() {
    let dir = two_saves("neither");
    let state = dir.join(STATE_FILE_NAME);
    fs::write(&state, [0; 100]).unwrap();
    fs::write(nucle_durable::previous_path(&state), b"{").unwrap();
    let err = NucleOS::open(&dir, 10).err().expect("nothing to open");
    assert!(err.contains("100 zero bytes") && err.contains("state.json.previous"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

/// Saved once, so there is no copy, and one base has changed since. The
/// parity mends it.
#[test]
fn a_changed_base_with_no_copy_to_go_back_to_does_not_cost_the_pool() {
    let dir = scratch("one_save");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "only.txt", b"saved once");
    let state = dir.join(STATE_FILE_NAME);
    let good = fs::read(&state).unwrap();
    let changed = damages(&good).into_iter().find(|(what, _)| *what == "one base changed").and_then(|(_, bytes)| bytes).unwrap();
    fs::write(&state, changed).unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert!(os.recovery_notice().unwrap().contains("opened as it is"), "{:?}", os.recovery_notice());
    assert_eq!(os.dna_read("only.txt").unwrap(), b"saved once");
    let _ = fs::remove_dir_all(&dir);
}

/// A pool from before there were checksums or previous copies.
#[test]
fn a_pool_saved_without_a_checksum_still_opens_and_gains_one() {
    let dir = two_saves("old");
    let state = dir.join(STATE_FILE_NAME);
    let text = fs::read_to_string(&state).unwrap();
    let old: String = text.lines().filter(|l| !l.starts_with("  \"sha256\"")).map(|l| format!("{l}\n")).collect();
    assert!(old.trim_end() != text, "there was no checksum to take out");
    fs::write(&state, old.trim_end()).unwrap();
    fs::remove_file(nucle_durable::previous_path(&state)).unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert!(os.recovery_notice().is_none());
    assert_eq!(os.dna_read("last.txt").unwrap(), b"only in the last save");
    os.persist(&dir).unwrap();
    assert_eq!(fs::read(nucle_durable::previous_path(&state)).unwrap(), old.trim_end().as_bytes());
    assert!(fs::read_to_string(&state).unwrap().contains("\"sha256\""));
    let _ = fs::remove_dir_all(&dir);
}

/// The previous copy must not be where the plain text of an encrypted pool
/// stays behind.
#[test]
fn encrypting_a_pool_leaves_no_plain_copy_and_both_copies_can_be_opened() {
    let dir = two_saves("encrypted");
    NucleOS::open(&dir, 10).unwrap().enable_encryption(&dir, "a passphrase").unwrap();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = fs::read(&path).unwrap();
        let leaks = bytes.windows(8).any(|w| w == b"kept.txt");
        assert!(!leaks || path.ends_with("audit.log"), "{} holds a file name", path.display());
    }
    for name in [STATE_FILE_NAME, "key.json"] {
        let path = dir.join(name);
        let good = fs::read(&path).unwrap();
        for damage in [vec![0; good.len()], good[..good.len() / 2].to_vec()] {
            fs::write(&path, damage).unwrap();
            let mut os = NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(os.dna_read("kept.txt").unwrap(), b"in both saves");
        }
        fs::remove_file(&path).unwrap();
        assert!(NucleOS::open(&dir, 10).is_err(), "without {name} the pool is still encrypted");
        assert!(NucleOS::open_encrypted(&dir, 10, "a passphrase").is_ok(), "{name}");
        assert!(NucleOS::open_encrypted(&dir, 10, "another").is_err(), "{name}");
        fs::write(&path, good).unwrap();
    }
    let mut os = NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap();
    os.disable_encryption(&dir).unwrap();
    fs::write(dir.join(STATE_FILE_NAME), b"").unwrap();
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_read("last.txt").unwrap(), b"only in the last save");
    let _ = fs::remove_dir_all(&dir);
}

/// Leftovers in plain text, from saves that were interrupted and from a state
/// that was damaged, when the pool is encrypted.
#[test]
fn encrypting_a_pool_clears_every_plain_leftover() {
    for damaged in [false, true] {
        let dir = two_saves("leftovers");
        let state = dir.join(STATE_FILE_NAME);
        let plain = fs::read(&state).unwrap();
        for name in ["state.json.damaged", "state.json.tmp", "state.json.previous.tmp", "state.json.damaged.tmp"] {
            fs::write(dir.join(name), &plain).unwrap();
        }
        if damaged {
            // Its head is gone, and the names are all still there.
            let mut bytes = plain.clone();
            bytes[..200].fill(0);
            fs::write(&state, bytes).unwrap();
        }
        NucleOS::open(&dir, 10).unwrap().enable_encryption(&dir, "a passphrase").unwrap();
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let leaks = fs::read(&path).unwrap().windows(8).any(|w| w == b"kept.txt");
            assert!(!leaks || path.ends_with("audit.log"), "{} holds a file name", path.display());
            assert!(path.extension().is_none_or(|extension| extension != "tmp"), "{} is left", path.display());
        }
        assert!(dir.join("state.json.damaged").exists(), "what can be all that is left of a file was removed");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The key was read from its copy in silence, and with that the pool had one
/// file between it and being unreadable for good.
#[test]
fn a_missing_or_damaged_key_is_put_back_from_its_copy_and_said() {
    let dir = two_saves("key");
    NucleOS::open(&dir, 10).unwrap().enable_encryption(&dir, "a passphrase").unwrap();
    let (key, copy) = (dir.join("key.json"), dir.join("key.json.previous"));
    let good = fs::read(&key).unwrap();
    for damage in [None, Some(vec![0; 40])] {
        match &damage {
            None => fs::remove_file(&key).unwrap(),
            Some(bytes) => fs::write(&key, bytes).unwrap(),
        }
        assert!(NucleOS::open_encrypted(&dir, 10, "another").is_err());
        assert!(fs::read(&key).ok() == damage, "restored for a wrong passphrase");
        let mut os = NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap();
        let notice = os.recovery_notice().expect("said nothing");
        assert!(notice.contains("key.json") && notice.contains("put back"), "{notice}");
        assert_eq!(os.dna_read("last.txt").unwrap(), b"only in the last save");
        assert_eq!(fs::read(&key).unwrap(), good);
        assert!(NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap().recovery_notice().is_none());
    }
    // And the other way round.
    fs::remove_file(&copy).unwrap();
    NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap();
    assert_eq!(fs::read(&copy).unwrap(), good);
    let _ = fs::remove_dir_all(&dir);
}

/// Both copies of the state deleted. The pool used to open as a new one, and
/// a listing said there were no files.
#[test]
fn a_pool_whose_state_is_gone_is_not_an_empty_pool() {
    let dir = two_saves("gone");
    let state = dir.join(STATE_FILE_NAME);
    fs::remove_file(&state).unwrap();
    fs::remove_file(nucle_durable::previous_path(&state)).unwrap();
    let err = NucleOS::open(&dir, 10).err().expect("opened");
    for said in ["state is gone", "state.json", "2 changes", "write 'last.txt'"] {
        assert!(err.contains(said), "{said}: {err}");
    }
    assert!(!state.exists());
    // Once the log is out of the way it is a new pool.
    fs::rename(dir.join("audit.log"), dir.join("old.log")).unwrap();
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_list("").len(), 0);

    // A store that failed, or was never saved, leaves a log and no state.
    let dir = scratch("never_saved");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_read("nothing").unwrap_err();
    os.dna_write("a.txt", b"a", 0).unwrap();
    drop(os);
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_list("").len(), 0);
    let _ = fs::remove_dir_all(&dir);
}

/// The state put back by hand from a copy is whole, so nothing about it says
/// that a file was stored since. The count of pairs says it, and the audit log
/// does when the count is gone, damaged or was never written.
#[test]
fn a_primer_pair_does_not_come_back_with_an_older_copy_of_the_state() {
    for (what, count) in [("count kept", None), ("no count", Some(None)), ("garbage", Some(Some(&b"garbage"[..]))), ("zeros", Some(Some(&[0; 40][..])))] {
        let dir = scratch(&format!("older_copy_{}", what.replace(' ', "_")));
        let state = dir.join(STATE_FILE_NAME);
        let mut os = NucleOS::open(&dir, 10).unwrap();
        store(&mut os, &dir, "a.txt", b"a");
        let copy = fs::read(&state).unwrap();
        store(&mut os, &dir, "b.txt", b"b");
        assert_eq!(primer(&os, "b.txt"), "P0001");
        fs::write(&state, copy).unwrap();
        match count {
            None => {}
            Some(None) => fs::remove_file(dir.join("primers.json")).unwrap(),
            Some(Some(bytes)) => fs::write(dir.join("primers.json"), bytes).unwrap(),
        }

        let mut os = NucleOS::open(&dir, 10).unwrap();
        let said = os.recovery_notice().unwrap_or_default().contains("primers.json");
        assert_eq!(said, matches!(count, Some(Some(_))), "{what}: {:?}", os.recovery_notice());
        store(&mut os, &dir, "c.txt", b"c");
        assert_eq!(primer(&os, "c.txt"), "P0002", "{what}");
        let again = NucleOS::open(&dir, 10).unwrap();
        assert!(!again.recovery_notice().unwrap_or_default().contains("primers.json"), "{what}: the save wrote the count again");
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The bases of the 86th pair and the 170th leave a small Fountain file too few
/// droplets. The store failed, and so did every one after it, until a larger file took
/// the pair.
#[test]
fn a_primer_pair_that_does_not_suit_a_file_is_passed_over() {
    use nucle_vfs::syscall::CodecKind::{Fountain, Ternary};
    let dir = scratch("passed_over");
    let small = |i: usize| format!("small file {i}, of some bytes").into_bytes();
    let large: Vec<u8> = (0..3_000u32).map(|i| (i * i % 251) as u8).collect();
    let store_as = |os: &mut NucleOS, name: &str, data: &[u8], codec| {
        os.dna_write_with_codec(name, data, 0, codec).unwrap_or_else(|why| panic!("{name}: {why}"));
        os.persist(&dir).unwrap();
        primer(os, name)
    };
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.skip_primers(85);
    assert_eq!(store_as(&mut os, "0", &small(0), Fountain), "P0086");
    assert_eq!((os.primers_used(), store_as(&mut os, "1", &small(1), Fountain).as_str()), (87, "P0087"));

    // Another file is given it, also after the pool was closed: a larger one or one in
    // another codec. It is given once.
    let files = |name: &str| fs::read(dir.join(name)).unwrap();
    let kept = [STATE_FILE_NAME, "state.json.previous", "audit.log", "primers.json"].map(|name| (name, files(name)));
    let put_back = || kept.iter().for_each(|(name, bytes)| fs::write(dir.join(name), bytes).unwrap());
    for (data, codec) in [(&large, Fountain), (&small(2), Ternary)] {
        put_back();
        let mut os = NucleOS::open(&dir, 10).unwrap();
        assert_eq!(store_as(&mut os, "2", data, codec), "P0085");
        assert_eq!(os.dna_read("2").unwrap(), *data);
        os.dna_delete("2").unwrap();
        os.persist(&dir).unwrap();
        for mut os in [os, NucleOS::open(&dir, 10).unwrap()] {
            os.dna_write_with_codec("3", data, 0, codec).unwrap();
            assert_eq!(primer(&os, "3"), "P0088");
        }
    }
    // The count beside the state knows it as well, and the log what was given last.
    for missing in ["", "primers.json", "audit.log"] {
        put_back();
        let mut os = NucleOS::open(&dir, 10).unwrap();
        assert_eq!(store_as(&mut os, "2", &large, Fountain), "P0085");
        assert_eq!(store_as(&mut os, "3", &large, Fountain), "P0088");
        // The copy that is opened now has the pair as passed over.
        fs::write(dir.join(STATE_FILE_NAME), "").unwrap();
        fs::write(dir.join("state.json.previous"), &kept[0].1).unwrap();
        let _ = fs::remove_file(dir.join(missing));
        let mut os = NucleOS::open(&dir, 10).unwrap();
        assert_eq!(store_as(&mut os, "4", &large, Fountain), "P0089", "without '{missing}'");
    }
    // An older count that was put back has pairs in it that were given since.
    put_back();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store_as(&mut os, "2", &large, Fountain);
    os.dna_delete("2").unwrap();
    os.persist(&dir).unwrap();
    store_as(&mut os, "3", &large, Fountain);
    fs::write(dir.join("primers.json"), &kept[3].1).unwrap();
    assert_eq!(store_as(&mut NucleOS::open(&dir, 10).unwrap(), "4", &large, Fountain), "P0089");

    // Every pair of a pool in turn, each once.
    let mut os = NucleOS::new(10);
    os.skip_primers(76);
    let pairs: std::collections::BTreeSet<String> = (0..20)
        .map(|i| {
            os.dna_write_with_codec(&i.to_string(), &small(0), 0, Fountain).unwrap();
            primer(&os, &i.to_string())
        })
        .collect();
    assert!(pairs.len() == 20 && !pairs.contains("P0085"), "{pairs:?}");
    // A count that cannot be right is none to count on from.
    let mut os = NucleOS::new(10);
    os.skip_primers(usize::MAX);
    assert!(os.dna_write_with_codec("a", &large, 0, Fountain).unwrap_err().contains("primer pairs"));
    // A plan is made with the first pair, unless that does not suit the file.
    let mut planned = NucleOS::new(100).with_noise(nucle_synth::noise::SimulationConfig::default());
    planned.primers.primers.swap(0, 85);
    planned.try_strands(&small(0), Fountain, 1).unwrap();
    planned.plan_droplets(&small(0), 0.01, &|_| {}).unwrap();
    assert!(planned.count_fountain_files(&small(0), 2).unwrap().tried > 0);
    // What no pair makes good is said at once.
    assert!(NucleOS::new(10).dna_write_with_codec("empty", b"", 0, Fountain).unwrap_err().contains("empty"));
    let _ = fs::remove_dir_all(&dir);
}

fn primer(os: &NucleOS, name: &str) -> String {
    os.catalog.get_by_name(name).unwrap().primer_id.clone()
}

/// The strands of a lost file may still be in the tube, and a new file with
/// their primer pair would be read together with them.
#[test]
fn a_primer_pair_does_not_come_back_after_a_loss() {
    let dir = scratch("primers");
    let state = dir.join(STATE_FILE_NAME);
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "a.txt", b"a");
    // Three files in one save, as a program makes it.
    for name in ["b.txt", "c.txt", "d.txt"] {
        os.dna_write(name, name.as_bytes(), 0).unwrap();
    }
    os.persist(&dir).unwrap();
    let kept = [STATE_FILE_NAME, "state.json.previous", "audit.log", "primers.json"].map(|name| (dir.join(name), fs::read(dir.join(name)).ok()));
    let mut losses: Vec<(&str, Vec<&str>)> = vec![("all there", vec![]), ("no log", vec!["audit.log"]), ("no count", vec!["primers.json"])];
    // With the state gone as well, the log has to go before the pool opens.
    losses.push(("a new pool", vec!["audit.log", "state.json.previous"]));
    for (what, missing) in losses {
        for (path, bytes) in &kept {
            bytes.iter().for_each(|bytes| fs::write(path, bytes).unwrap());
        }
        missing.iter().for_each(|name| drop(fs::remove_file(dir.join(name))));
        if what == "a new pool" { fs::remove_file(&state).unwrap() } else { fs::write(&state, [0; 100]).unwrap() }
        let mut os = NucleOS::open(&dir, 10).unwrap();
        assert!(os.catalog.get_by_name("d.txt").is_none(), "{what}");
        store(&mut os, &dir, "e.txt", b"e");
        assert_eq!(primer(&os, "e.txt"), "P0004", "{what}");
        // Lost once more before the next save.
        fs::write(&state, b"").unwrap();
        if what != "a new pool" {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            store(&mut os, &dir, "f.txt", b"f");
            assert_eq!(primer(&os, "f.txt"), "P0005", "{what}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Takes the last entry out of the log, as it is between a save and its entry.
fn hold_back_the_last_entry(dir: &Path) -> String {
    let log = dir.join("audit.log");
    let text = fs::read_to_string(&log).unwrap();
    let (before, last) = text.trim_end().rsplit_once('\n').unwrap();
    fs::write(&log, format!("{before}\n")).unwrap();
    format!("{last}\n")
}

fn append(dir: &Path, entry: &str) {
    use std::io::Write;
    fs::OpenOptions::new().append(true).open(dir.join("audit.log")).unwrap().write_all(entry.as_bytes()).unwrap();
}

/// A change is logged after it is saved. Whoever opened the pool in between was
/// told that the file that was deleted is lost with a damaged state.
#[test]
fn a_change_that_is_not_logged_yet_is_no_loss() {
    let dir = two_saves("not_logged_yet");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_delete("last.txt").unwrap();
    os.persist(&dir).unwrap();
    let entry = hold_back_the_last_entry(&dir);
    // The process that deleted it is still at it: it has the lock.
    let lock = fs::OpenOptions::new().write(true).open(dir.join(".lock")).unwrap();
    lock.lock().unwrap();
    let opening = std::thread::spawn({
        let dir = dir.clone();
        move || NucleOS::open(&dir, 10).unwrap().recovery_notice().map(str::to_string)
    });
    std::thread::sleep(std::time::Duration::from_millis(400));
    append(&dir, &entry);
    drop(lock);
    assert_eq!(opening.join().unwrap(), None);
    let _ = fs::remove_dir_all(&dir);
}

/// The entry never comes when the process was killed first or the disk was full.
/// No one waits for it, and it is said that something is missing: it can be.
#[test]
fn a_change_that_was_never_logged_is_not_waited_for() {
    let dir = two_saves("never_logged");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    os.dna_delete("last.txt").unwrap();
    os.persist(&dir).unwrap();
    hold_back_the_last_entry(&dir);
    let started = std::time::Instant::now();
    let os = NucleOS::open(&dir, 10).unwrap();
    let notice = os.recovery_notice().unwrap();
    assert!(notice.contains("'last.txt' is not there any more") && notice.contains("cut off"), "{notice}");
    assert!(started.elapsed().as_secs() < 3, "waited {:?}", started.elapsed());
    // Not even for one that has the pool for long.
    let lock = fs::OpenOptions::new().write(true).open(dir.join(".lock")).unwrap();
    lock.lock().unwrap();
    assert!(NucleOS::open(&dir, 10).unwrap().recovery_notice().is_some());
    assert!(started.elapsed().as_secs() < 30, "waited {:?}", started.elapsed());
    drop(lock);

    // What a damaged state took is missed whether or not the save after it is in
    // the log, and at once if it is.
    let dir = two_saves("lost_and_not_logged");
    fs::write(dir.join(STATE_FILE_NAME), b"").unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "after.txt", b"after");
    let is_missed = || NucleOS::open(&dir, 10).unwrap().recovery_notice().is_some_and(|notice| notice.contains("'last.txt' is not there any more"));
    let lock = fs::OpenOptions::new().write(true).open(dir.join(".lock")).unwrap();
    lock.lock().unwrap();
    let started = std::time::Instant::now();
    assert!(is_missed() && started.elapsed().as_secs() < 3, "waited {:?}", started.elapsed());
    drop(lock);
    hold_back_the_last_entry(&dir);
    assert!(is_missed());
    let _ = fs::remove_dir_all(&dir);
}

/// The first save of a pool, seen by one who looked for a state before it and at
/// the log after it: "its state is gone".
#[test]
fn a_pool_that_is_made_meanwhile_is_not_gone() {
    let dir = scratch("made_meanwhile");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "first.txt", b"first");
    let state = fs::read(dir.join(STATE_FILE_NAME)).unwrap();
    fs::remove_file(dir.join(STATE_FILE_NAME)).unwrap();
    let lock = fs::OpenOptions::new().write(true).open(dir.join(".lock")).unwrap();
    lock.lock().unwrap();
    let opening = std::thread::spawn({
        let dir = dir.clone();
        move || NucleOS::open(&dir, 10).map(|os| os.dna_list("").len())
    });
    std::thread::sleep(std::time::Duration::from_millis(400));
    fs::write(dir.join(STATE_FILE_NAME), state).unwrap();
    drop(lock);
    assert_eq!(opening.join().unwrap(), Ok(1));
    let _ = fs::remove_dir_all(&dir);
}

/// Two files under two spellings of one path, and the damage took one of them.
/// To delete what is missed is not to delete the other.
#[test]
fn a_file_that_was_lost_is_not_taken_for_one_of_another_spelling() {
    let dir = scratch("spellings");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "in//a.txt", b"another file");
    store(&mut os, &dir, "in/a.txt", b"lost");
    fs::write(dir.join(STATE_FILE_NAME), b"").unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert_eq!(os.files_lost(), ["in/a.txt"]);
    let found = nucle_vfs::pool_name::to_change(&os, "in/a.txt").unwrap();
    assert_eq!(found.name, "in/a.txt");
    os.dna_delete(&found.name).unwrap();
    os.persist(&dir).unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert!(os.files_lost().is_empty() && os.recovery_notice().is_none());
    assert!(nucle_vfs::pool_name::to_change(&os, "in/a.txt").unwrap_err().contains("'in//a.txt'"));
    assert_eq!(os.dna_read("in//a.txt").unwrap(), b"another file");
    let _ = fs::remove_dir_all(&dir);
}

/// The files of a pool as an editor or a transfer as text leaves them.
fn end_lines_with_crlf(path: &Path) {
    let bytes = fs::read(path).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    fs::write(path, text.replace('\n', "\r\n")).unwrap();
}

/// The checksum of a state with CRLF at the ends of its lines was not looked at, so
/// a damaged strand was opened without a word.
#[test]
fn a_pool_is_held_to_its_checksums_however_the_lines_end() {
    let dir = two_saves("crlf");
    let state = dir.join(STATE_FILE_NAME);
    let good = fs::read(&state).unwrap();
    for name in [STATE_FILE_NAME, "state.json.previous", "primers.json", "audit.log"] {
        end_lines_with_crlf(&dir.join(name));
    }
    let as_text = fs::read(&state).unwrap();
    assert_ne!(as_text, good);
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert_eq!(os.recovery_notice(), None);
    assert_eq!((os.dna_read("last.txt").unwrap(), os.primers_used()), (b"only in the last save".to_vec(), 2));
    assert_eq!(nucle_vfs::audit::read_events(&dir).unwrap().iter().filter(|event| event.is_change()).count(), 2);

    for (what, damage) in damages(&as_text) {
        let Some(damage) = damage else { continue };
        fs::write(&state, damage).unwrap();
        let os = NucleOS::open(&dir, 10).unwrap();
        assert!(os.state_is_damaged() && os.recovery_notice().unwrap().contains("'last.txt'"), "{what}: {:?}", os.recovery_notice());
    }
    // A changed count is no count.
    let primers = dir.join("primers.json");
    fs::write(&primers, fs::read_to_string(&primers).unwrap().replace("\"given_out\": 2", "\"given_out\": 1")).unwrap();
    fs::write(&state, &as_text).unwrap();
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert!(os.recovery_notice().unwrap().contains("primers.json"), "{:?}", os.recovery_notice());
    // The next save writes them as they were.
    store(&mut os, &dir, "after.txt", b"after");
    assert!(!fs::read(&state).unwrap().contains(&b'\r') && !fs::read(&primers).unwrap().contains(&b'\r'));
    assert_eq!(NucleOS::open(&dir, 10).unwrap().recovery_notice(), None);
    let _ = fs::remove_dir_all(&dir);
}

/// A state in plain text is known for one by how it begins.
#[test]
fn a_plain_state_with_other_line_ends_is_no_ciphertext() {
    let dir = two_saves("crlf_encrypted");
    let state = dir.join(STATE_FILE_NAME);
    end_lines_with_crlf(&state);
    let plain = fs::read(&state).unwrap();
    NucleOS::open(&dir, 10).unwrap().enable_encryption(&dir, "a passphrase").unwrap();
    let encrypted = fs::read(&state).unwrap();
    // It was not written with the key, so it is refused and not called damaged.
    fs::write(&state, &plain).unwrap();
    let why = NucleOS::open_encrypted(&dir, 10, "a passphrase").err().expect("a plain state was opened");
    assert!(why.contains("not encrypted"), "{why}");
    fs::write(&state, &encrypted).unwrap();
    // A release up to v0.1.98 leaves the key's copy behind when it decrypts.
    NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap().dna_read("last.txt").unwrap();
    fs::remove_file(dir.join("key.json")).unwrap();
    fs::write(&state, &plain).unwrap();
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_read("last.txt").unwrap(), b"only in the last save");
    let _ = fs::remove_dir_all(&dir);
}

/// `jq -c`, Python's `json` and others write a state anew with nothing changed in it.
/// It counted as damaged, the copy of the save before was opened, and the last store
/// was gone from the pool.
#[test]
fn a_state_that_another_program_wrote_anew_is_what_it_was() {
    let dir = scratch("anew");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    store(&mut os, &dir, "kept.txt", b"in both saves");
    os.dna_write("\u{fc}ber/\u{1f9ec}.txt", b"a name that others escape", 2).unwrap();
    os.dna_write("kept.txt", b"its second version", 1).unwrap();
    store(&mut os, &dir, "last.txt", b"only in the last save");
    let state = dir.join(STATE_FILE_NAME);
    let good = fs::read_to_string(&state).unwrap();
    assert!(good.contains(".0,"), "no number says its type");
    // As `jq -c` does it, in the order that the fields have, and with them sorted.
    let compact = good.replacen("{\n  \"sha256\": ", "{\"sha256\":", 1).replacen("\",\n", "\",", 1);
    assert_eq!(compact.lines().count(), 1);
    let value: serde_json::Value = serde_json::from_str(&good).unwrap();
    let sorted = value.to_string();
    let ascii: String = compact.chars().map(|c| if c.is_ascii() { c.to_string() } else { c.encode_utf16(&mut [0; 2]).iter().map(|unit| format!("\\u{unit:04x}")).collect() }).collect();
    let no_types = |text: &str| text.replace(".0,", ",").replace(".0}", "}");
    let texts = [compact.clone(), sorted.clone(), serde_json::to_string_pretty(&value).unwrap(), ascii.clone(), format!("\u{feff}{ascii}\r\n"), no_types(&compact), no_types(&sorted)];
    let opened = |text: &str| {
        fs::write(&state, text).unwrap();
        NucleOS::open(&dir, 10).unwrap()
    };
    for text in &texts {
        let mut os = opened(text);
        assert_eq!(os.recovery_notice(), None, "{text}");
        assert_eq!(os.dna_read("last.txt").unwrap(), b"only in the last save");
        assert_eq!(os.dna_read("\u{fc}ber/\u{1f9ec}.txt").unwrap(), b"a name that others escape");
        // One base is another, or a name.
        let strand = value["strands"].as_object().unwrap().values().next().unwrap()[0][4].as_str().unwrap().to_string();
        let other = format!("{}{}", &strand[..strand.len() - 1], if strand.ends_with('A') { "C" } else { "A" });
        for (from, to) in [(strand.as_str(), other.as_str()), ("last.txt", "lost.txt")] {
            let changed = text.replace(from, to);
            assert_ne!(changed, *text);
            let os = opened(&changed);
            assert!(os.state_is_damaged() && os.recovery_notice().unwrap().contains("checksum"), "{from}: {:?}", os.recovery_notice());
        }
    }
    // The pool goes on from it, and what it replaces is no damaged file.
    let mut os = opened(&texts[6]);
    store(&mut os, &dir, "after.txt", b"after");
    let mut os = NucleOS::open(&dir, 10).unwrap();
    assert!(os.recovery_notice().is_none() && os.dna_read("last.txt").is_ok() && os.dna_read("after.txt").is_ok());
    assert!(!dir.join("state.json.damaged").exists());
    // And with no copy to go back to, or as that copy.
    fs::write(nucle_durable::previous_path(&state), &sorted).unwrap();
    fs::write(&state, "").unwrap();
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_read("last.txt").unwrap(), b"only in the last save");

    // Its maps in an order that this release does not write, which only the text has.
    let mut fields = value.clone();
    fields.as_object_mut().unwrap().remove("sha256");
    let older = String::from_utf8(nucle_durable::seal(&serde_json::to_string_pretty(&fields).unwrap())).unwrap();
    let anew: serde_json::Value = serde_json::from_str(&older).unwrap();
    for text in [older.clone(), anew.to_string(), older.replace("  ", "\t")] {
        assert_eq!(opened(&text).recovery_notice(), None, "{text}");
        assert!(opened(&text.replace("last.txt", "lost.txt")).state_is_damaged());
    }
    // The primer count and the key, too.
    for name in ["primers.json", "key.json"] {
        if name == "key.json" {
            opened(&good).enable_encryption(&dir, "a passphrase").unwrap();
        }
        let open = || if name == "key.json" { NucleOS::open_encrypted(&dir, 10, "a passphrase") } else { NucleOS::open(&dir, 10) };
        let value: serde_json::Value = serde_json::from_slice(&fs::read(dir.join(name)).unwrap()).unwrap();
        if name == "primers.json" {
            fs::write(&state, &good).unwrap();
        }
        fs::write(dir.join(name), value.to_string()).unwrap();
        let os = open().unwrap();
        assert!(!os.recovery_notice().unwrap_or_default().contains(name), "{name}: {:?}", os.recovery_notice());
    }
    let _ = fs::remove_dir_all(&dir);
}
