//! Pools of older releases, and one pool used by two releases in turn.
//!
//! Releases up to v0.1.98 know nothing of the copies beside the state and the
//! key, of the state's checksum, or of the version a log entry was saved in:
//! they save `state.json` without them and leave the copies as they are. They
//! can do that to a pool that is in state format 1, as the first releases
//! with copies left it.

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

/// Stores a file as a release does that keeps copies and writes format 1.
fn store(dir: &Path, name: &str) {
    let mut os = open(dir);
    os.dna_write(name, name.as_bytes(), 2).unwrap();
    os.persist(dir).unwrap();
    in_format_1(dir);
}

/// Rewrites the state and its copy, where they are not encrypted.
fn in_format_1(dir: &Path) {
    use serde_json::{json, Map, Value};
    for path in [dir.join(STATE_FILE_NAME), dir.join("state.json.previous")] {
        let Some(new) = fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) else { continue };
        if new["format"] != 2 {
            continue;
        }
        let (mut strands, mut file_index) = (Map::new(), Map::new());
        for (file_id, of_file) in new["strands"].as_object().unwrap() {
            for strand in of_file.as_array().unwrap() {
                let bases: Vec<String> = strand[4].as_str().unwrap().chars().map(String::from).collect();
                let entry = json!({
                    "strand": {"bases": bases}, "file_id": file_id, "strand_index": strand[1], "source_index": strand[2], "is_parity": strand[3] == 1,
                });
                strands.insert(strand[0].to_string(), entry);
            }
            let ids: Vec<Value> = of_file.as_array().unwrap().iter().map(|strand| strand[0].clone()).collect();
            file_index.insert(file_id.clone(), ids.into());
        }
        let old = json!({
            "version": new["saves"],
            "pool": {"strands": strands, "next_id": new["next_strand"], "file_index": file_index},
            "catalog": new["catalog"],
            "primers_used": new["primers_used"],
            "max_nucleotides": new["max_nucleotides"],
        });
        fs::write(&path, nucle_durable::seal(&serde_json::to_string_pretty(&old).unwrap())).unwrap();
    }
}

/// Runs `change`, and leaves the directory as v0.1.98 would have.
fn by_an_older_release(dir: &Path, change: impl FnOnce(&Path)) {
    let copies = ["state.json.previous", "state.json.damaged", "key.json.previous"].map(|name| (dir.join(name), fs::read(dir.join(name)).ok()));
    let log = dir.join("audit.log");
    let logged = fs::read_to_string(&log).unwrap_or_default().lines().count();
    change(dir);
    in_format_1(dir);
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
    state["version"].as_u64().or(state["saves"].as_u64()).unwrap()
}

/// A pool v0.1.98 saved: `a.txt` in two versions, and `b.txt` with HEDGES.
#[test]
fn a_pool_of_v0_1_98_opens_and_is_saved_in_less_space() {
    let old = include_bytes!("fixtures/state_v0_1_98.json");
    let dir = scratch("v0_1_98");
    fs::create_dir_all(&dir).unwrap();
    let state = dir.join(STATE_FILE_NAME);
    fs::write(&state, old).unwrap();
    let check = |dir: &Path| {
        let mut os = open(dir);
        assert!(os.recovery_notice().is_none());
        for (name, version, content) in [("a.txt", 1, &b"first"[..]), ("a.txt", 2, b"second"), ("b.txt", 1, b"by HEDGES")] {
            assert_eq!(os.dna_read_version(name, version).unwrap(), content);
        }
    };
    check(&dir);
    assert!(fs::read(&state).unwrap() == old, "opening a pool does not save it");
    open(&dir).persist(&dir).unwrap();
    check(&dir);
    let size = fs::metadata(&state).unwrap().len() as usize;
    assert!(size * 4 < old.len(), "{size} bytes, {} before", old.len());

    // The old state is still there, whole, until the next save.
    let copy = dir.join("state.json.previous");
    assert!(fs::read(&copy).unwrap() == old);
    cut_short(&state);
    let os = open(&dir);
    assert!(os.recovery_notice().unwrap().contains("earlier save") && os.dna_list("").len() == 2);
    let _ = fs::remove_dir_all(&dir);
}

/// A pool in format 2 as the first release that wrote it saved it:
/// `notes.txt` in two versions, one with Yin-Yang, a Fountain file and one
/// with HEDGES. Every later release has to open it.
#[test]
fn a_pool_in_format_2_opens() {
    let dir = scratch("format_2");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(STATE_FILE_NAME), include_bytes!("fixtures/state_format_2.json")).unwrap();
    let mut os = open(&dir);
    assert!(os.recovery_notice().is_none() && os.primers_used() == 4);
    let files = [
        ("notes.txt", 1, &b"the first version"[..]),
        ("notes.txt", 2, b"the second version, a longer one"),
        ("run.csv", 1, b"id,yield\n1,42\n2,43\n"),
        ("data.bin", 1, b"sixteen bytes and a few more"),
    ];
    for (name, version, content) in files {
        assert_eq!(os.dna_read_version(name, version).unwrap(), content, "{name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The simulated files of the same release: one with its reads as a sequencer
/// gives them, and one with the reads labelled, as the builds before it left
/// them.
#[test]
fn simulated_files_in_format_2_open() {
    let dir = scratch("format_2_simulated");
    fs::create_dir_all(&dir).unwrap();
    let state = dir.join(STATE_FILE_NAME);
    fs::write(&state, include_bytes!("fixtures/state_format_2_simulated.json")).unwrap();
    let files = [("sequenced.txt", &b"reads in no order"[..], "molecules-1"), ("labelled.txt", b"reads with numbers", "independent-copies")];
    for (name, content, channel) in files {
        let mut os = open(&dir);
        assert_eq!(os.dna_read(name).unwrap(), content, "{name}");
        assert_eq!(os.catalog.get_by_name(name).unwrap().manifest.as_ref().unwrap().simulation_assumptions.as_ref().unwrap().channel, channel);
    }
    // Builds of format 2 from before any release did not have these fields.
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("sha256");
    for file in json["catalog"]["files"].as_object_mut().unwrap().values_mut() {
        for (of, fields) in [("simulation_assumptions", &["channel", "copies", "as_sequenced"][..]), ("recovery_manifest", &["reads_sorted_by"])] {
            let Some(of) = file["manifest"][of].as_object_mut() else { continue };
            assert!(fields.iter().all(|field| of.remove(*field).is_some()), "{fields:?}");
        }
    }
    fs::write(&state, json.to_string()).unwrap();
    for (name, content, _) in files {
        assert_eq!(open(&dir).dna_read(name).unwrap(), content, "{name} without the fields");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Writes the pool of the test above.
#[test]
#[ignore = "writes a fixture, which only a new format may change"]
fn write_the_simulated_files_in_format_2() {
    use nucle_vfs::syscall::CodecKind;
    use nucle_synth::noise::SimulationConfig;
    use nucle_synth::profiles::HardwareProfile;
    let dir = scratch("format_2_writer");
    let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(HardwareProfile::Illumina, 5, 3));
    os.dna_write_with_codec("sequenced.txt", b"reads in no order", 4, CodecKind::Ternary).unwrap();
    os.noise_config = SimulationConfig::independent_copies(HardwareProfile::Illumina, 5, 3);
    os.dna_write_with_codec("labelled.txt", b"reads with numbers", 4, CodecKind::Ternary).unwrap();
    os.dna_read("sequenced.txt").unwrap();
    os.dna_read("labelled.txt").unwrap();
    os.persist(&dir).unwrap();
    fs::copy(dir.join(STATE_FILE_NAME), concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/state_format_2_simulated.json")).unwrap();
    let _ = fs::remove_dir_all(&dir);
}

/// A release after this one can change the format again. Its pool is an
/// error, not a reason to open the older copy beside it.
#[test]
fn a_pool_of_a_later_release_is_refused() {
    let dir = scratch("later");
    for name in ["a.txt", "b.txt"] {
        let mut os = open(&dir);
        os.dna_write(name, b"content", 0).unwrap();
        os.persist(&dir).unwrap();
    }
    let state = dir.join(STATE_FILE_NAME);
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    json["format"] = 3.into();
    json.as_object_mut().unwrap().remove("sha256");
    let later = json.to_string();
    fs::write(&state, &later).unwrap();
    let err = NucleOS::open(&dir, 10).err().expect("a later format was opened");
    assert!(err.contains("format 3") && err.contains("update nucle"), "{err}");
    assert_eq!(fs::read_to_string(&state).unwrap(), later);
    let _ = fs::remove_dir_all(&dir);
}

/// A state of another build that lacks a field this one needs. It is whole, so
/// the older copy is no answer: it would hide the last save, and the next one
/// would replace it.
#[test]
fn a_state_that_lacks_a_field_is_refused_and_left_as_it_is() {
    let dir = scratch("field");
    for name in ["a.txt", "b.txt"] {
        let mut os = open(&dir);
        os.dna_write(name, b"content", 2).unwrap();
        os.persist(&dir).unwrap();
    }
    let state = dir.join(STATE_FILE_NAME);
    let previous = fs::read(nucle_durable::previous_path(&state)).unwrap();
    let good: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    let id = good["catalog"]["files"].as_object().unwrap().keys().next().unwrap().clone();
    for (field, of) in [("catalog", ""), ("next_strand", ""), ("primer_index", "/catalog"), ("data_strand_count", &format!("/catalog/files/{id}")), ("codec", &format!("/catalog/files/{id}/manifest"))] {
        let mut json = good.clone();
        json.as_object_mut().unwrap().remove("sha256");
        assert!(json.pointer_mut(of).unwrap().as_object_mut().unwrap().remove(field).is_some(), "{field}");
        let json = json.to_string();
        let sealed = nucle_durable::seal_with(json.len(), |out| out.write_all(json.as_bytes())).unwrap();
        for (what, bytes) in [("sealed", sealed), ("with no checksum", json.into_bytes())] {
            fs::write(&state, &bytes).unwrap();
            let err = NucleOS::open(&dir, 10).err().unwrap_or_else(|| panic!("{field}, {what}: opened"));
            assert!(err.contains(&format!("missing field `{field}`")) && err.contains("state.json.previous"), "{field}, {what}: {err}");
            assert!(fs::read(&state).unwrap() == bytes && fs::read(nucle_durable::previous_path(&state)).unwrap() == previous, "{field}, {what}");
        }
    }
    // Torn, it is damaged, whatever is missing in what is left.
    let text = fs::read(&state).unwrap();
    fs::write(&state, &text[..text.len() - 1]).unwrap();
    assert!(NucleOS::open(&dir, 10).unwrap().recovery_notice().is_some());
    let _ = fs::remove_dir_all(&dir);
}

/// No file in the pool but the log, which is plain text by design, has a
/// stored file's name in it.
fn assert_nothing_is_plain(dir: &Path, names: &[&str]) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let bytes = fs::read(&path).unwrap_or_default();
        let leaks = names.iter().any(|name| bytes.windows(name.len()).any(|w| w == name.as_bytes()));
        assert!(!leaks || path.ends_with("audit.log"), "{} is not encrypted", path.display());
    }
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
    // The older release counted its primer pairs nowhere but in the state.
    assert_eq!(os.catalog.get_by_name("e.txt").unwrap().primer_id, "P0004");
    let _ = fs::remove_dir_all(&dir);
}

/// The older release made the save the copy is of, so what it logged after
/// this release's last entry is there. It was named as lost all the same.
#[test]
fn what_an_older_release_saved_in_the_copy_is_not_lost() {
    let dir = scratch("in_the_copy");
    store(&dir, "a.txt");
    store(&dir, "gone.txt");
    store(&dir, "old.txt");
    by_an_older_release(&dir, |dir| store(dir, "b.txt"));
    by_an_older_release(&dir, |dir| {
        let mut os = open(dir);
        os.dna_delete("gone.txt").unwrap();
        os.dna_rename("old.txt", "new.txt").unwrap();
        os.persist(dir).unwrap();
    });
    store(&dir, "c.txt");
    cut_short(&dir.join(STATE_FILE_NAME));
    let os = open(&dir);
    let mut names: Vec<String> = os.dna_list("").into_iter().map(|f| f.filename).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt", "new.txt"]);
    let notice = os.recovery_notice().unwrap();
    assert!(notice.contains("at least: write 'c.txt'."), "{notice}");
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

#[test]
fn a_pool_an_older_release_decrypted_stays_decrypted() {
    let dir = scratch("decrypted");
    store(&dir, "a.txt");
    open(&dir).enable_encryption(&dir, PASSPHRASE).unwrap();
    store(&dir, "b.txt");
    by_an_older_release(&dir, |dir| open(dir).disable_encryption(dir).unwrap());

    assert!(!is_encrypted(&dir), "the key's copy was left behind, and the state is plain");
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_list("").len(), 2);
    // A passphrase that is still given changes nothing.
    let mut os = NucleOS::open_encrypted(&dir, 10, PASSPHRASE).unwrap();
    os.dna_write("c.txt", b"c", 0).unwrap();
    os.persist(&dir).unwrap();
    assert_eq!(NucleOS::open(&dir, 10).unwrap().dna_list("").len(), 3);
    assert!(!dir.join("key.json.previous").exists(), "the key of nothing is kept");

    // Before that save, the encrypted copy is still the one to go back to.
    let dir = scratch("decrypted_damaged");
    store(&dir, "a.txt");
    open(&dir).enable_encryption(&dir, PASSPHRASE).unwrap();
    by_an_older_release(&dir, |dir| open(dir).disable_encryption(dir).unwrap());
    fs::write(dir.join(STATE_FILE_NAME), [0; 64]).unwrap();
    assert!(NucleOS::open(&dir, 10).is_err());
    assert_eq!(NucleOS::open_encrypted(&dir, 10, PASSPHRASE).unwrap().dna_list("").len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_plain_copy_an_older_release_left_is_said_and_does_not_outlast_a_save() {
    for damaged in [false, true] {
        let dir = scratch("encrypted");
        store(&dir, "a-file.txt");
        store(&dir, "b-file.txt");
        fs::copy(dir.join(STATE_FILE_NAME), dir.join("state.json.damaged")).unwrap();
        by_an_older_release(&dir, |dir| open(dir).enable_encryption(dir, PASSPHRASE).unwrap());
        if damaged {
            cut_short(&dir.join(STATE_FILE_NAME));
        }
        if damaged {
            // Someone who has not the key could have put the copy there and
            // damaged the state, so it takes the owner's word. Then old data is
            // better than none.
            let refused = NucleOS::open_encrypted(&dir, 10, PASSPHRASE).err().expect("a plain copy was opened");
            assert!(refused.contains("is not encrypted") && refused.contains("--finish"), "{refused}");
            assert_eq!(NucleOS::finish_encryption(&dir, 10, PASSPHRASE).unwrap(), 1);
        }
        let mut os = open(&dir);
        if !damaged {
            let notice = os.recovery_notice().expect("said nothing");
            assert!(notice.contains("state.json.previous") && notice.contains("not encrypted"), "{notice}");
        }
        assert_eq!(os.dna_list("").len(), if damaged { 1 } else { 2 });
        os.dna_write("c-file.txt", b"c", 0).unwrap();
        os.persist(&dir).unwrap();
        assert_nothing_is_plain(&dir, &["a-file.txt", "b-file.txt", "c-file.txt"]);
        // Of the damage only what it cost is left to say.
        let lost = open(&dir).recovery_notice().map(str::to_string);
        assert!(if damaged { lost.as_ref().is_some_and(|notice| notice.contains("'b-file.txt' is not there any more")) } else { lost.is_none() }, "{lost:?}");
        // The copy can still be gone back to.
        cut_short(&dir.join(STATE_FILE_NAME));
        assert!(open(&dir).dna_read("a-file.txt").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Decrypted and encrypted again by the older release, so that the copy is
/// of a key that opens nothing.
#[test]
fn a_copy_of_an_earlier_key_is_not_kept_for_the_key() {
    let dir = scratch("two_keys");
    store(&dir, "a.txt");
    open(&dir).enable_encryption(&dir, PASSPHRASE).unwrap();
    by_an_older_release(&dir, |dir| open(dir).disable_encryption(dir).unwrap());
    by_an_older_release(&dir, |dir| open(dir).enable_encryption(dir, PASSPHRASE).unwrap());
    assert_ne!(fs::read(dir.join("key.json")).unwrap(), fs::read(dir.join("key.json.previous")).unwrap());
    open(&dir);
    assert_eq!(fs::read(dir.join("key.json")).unwrap(), fs::read(dir.join("key.json.previous")).unwrap());
    let _ = fs::remove_dir_all(&dir);
}

/// What a read finds out is a few numbers for a file, however large. It used
/// to be one for each strand, which the state carried from then on.
#[test]
fn a_read_adds_little_to_the_state_and_long_lists_are_dropped() {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_read_lists_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let state = dir.join("state.json");
    let size = || std::fs::metadata(&state).unwrap().len();
    let read_and_save = || {
        let mut os = NucleOS::open(&dir, 1).unwrap();
        os.dna_read("f").unwrap();
        os.persist(&dir).unwrap();
        os.catalog.get_by_name("f").unwrap().manifest.as_ref().unwrap().recovery_manifest.clone().unwrap()
    };
    let mut os = NucleOS::open(&dir, 1).unwrap();
    os.dna_write("f", &[7; 20_000], 2).unwrap();
    os.persist(&dir).unwrap();
    let stored = size();
    let found = read_and_save();
    assert!(size() < stored + 400, "a read of 801 strands added {} bytes", size() - stored);
    assert_eq!((found.observed_errors.strands, found.observed_errors.strands_with_errors), (801, 0));

    // A list as releases up to v0.1.98 kept it, three of its strands wrong.
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("sha256");
    let file = json["catalog"]["files"].as_object_mut().unwrap().values_mut().next().unwrap();
    let manifest = file["manifest"]["recovery_manifest"].as_object_mut().unwrap();
    manifest.remove("observed_errors").unwrap();
    let list: Vec<(usize, f64)> = (0..801).map(|i| (i, if i < 3 { 0.267 } else { 0.0 })).collect();
    manifest.insert("observed_error_distribution".into(), serde_json::json!(list));
    std::fs::write(&state, json.to_string()).unwrap();
    let with_the_list = size();
    let mut os = NucleOS::open(&dir, 1).unwrap();
    let kept = os.catalog.get_by_name("f").unwrap().manifest.as_ref().unwrap().recovery_manifest.clone().unwrap().observed_errors;
    assert_eq!((kept.strands, kept.strands_with_errors), (801, 3));
    assert!((kept.mismatch_rate - 0.001).abs() < 1e-9);
    // Any save drops it.
    os.dna_tag("f", vec!["kept".into()]).unwrap();
    os.persist(&dir).unwrap();
    assert!(size() + 5_000 < with_the_list && size() < stored + 500);
    assert_eq!(read_and_save().observed_errors, found.observed_errors);
    let _ = std::fs::remove_dir_all(&dir);
}
