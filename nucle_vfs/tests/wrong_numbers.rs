//! Every number in a pool's state is set to one that cannot be right, one at
//! a time. Counts used to be allocated for on the state's word, and one of
//! 4,000,000,000 strands ended the program. It costs at most the file it is
//! about, which is named, and the others are read as before.

use nucle_ecc::parallel::parallel_map;
use nucle_vfs::syscall::{CodecKind, NucleOS, STATE_FILE_NAME};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const FILES: [(&str, CodecKind); 6] = [
    ("t.txt", CodecKind::Ternary),
    ("y.txt", CodecKind::YinYang),
    ("h.txt", CodecKind::Hedges),
    ("f.txt", CodecKind::Fountain),
    ("ys.txt", CodecKind::YinYangScreened),
    ("ts.txt", CodecKind::TernaryScreened),
];

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_vfs_numbers_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn content(name: &str) -> Vec<u8> {
    format!("what is in {name}, in two versions").into_bytes()
}

/// A file of every codec, one of them in two versions, all of them read since.
fn pool(dir: &Path) -> Value {
    let mut os = NucleOS::open(dir, 10).unwrap();
    os.dna_write("t.txt", b"older", 1).unwrap();
    for (name, codec) in FILES {
        os.dna_write_with_codec(name, &content(name), 2, codec).unwrap();
        os.dna_read(name).unwrap();
    }
    os.persist(dir).unwrap();
    let mut state: Value = serde_json::from_slice(&fs::read(dir.join(STATE_FILE_NAME)).unwrap()).unwrap();
    state.as_object_mut().unwrap().remove("sha256");
    state
}

/// Where the numbers are, each kind once: of a strand of data and one of
/// parity, and of a manifest, which only says how a file was stored and read,
/// the Fountain file's.
fn numbers(value: &Value, at: &str, found: &mut Vec<String>) {
    match value {
        Value::Number(_) => found.push(at.to_string()),
        Value::Object(object) => object.iter().for_each(|(key, value)| numbers(value, &format!("{at}/{}", key.replace('~', "~0").replace('/', "~1")), found)),
        Value::Array(list) => {
            let few = if at.starts_with("/strands") && list.len() > 5 { vec![0, list.len() - 1] } else { (0..list.len().min(5)).collect() };
            few.into_iter().for_each(|i| numbers(&list[i], &format!("{at}/{i}"), found));
        }
        _ => {}
    }
}

/// The file a number is about, by its entry or its strands.
fn about(state: &Value, at: &str) -> Option<String> {
    let files = state["catalog"]["files"].as_object().unwrap();
    files.iter().find(|(id, _)| at.contains(id.as_str())).map(|(_, file)| file["filename"].as_str().unwrap().to_string())
}

#[test]
fn a_wrong_number_costs_at_most_its_own_file() {
    let dir = scratch("each");
    let state = pool(&dir);
    let mut places = Vec::new();
    numbers(&state, "", &mut places);
    places.retain(|at| {
        let of_its_own = |kind: &str| at.contains(kind) && about(&state, at).as_deref() != Some("f.txt");
        at != "/format" && !of_its_own("/manifest/") && !of_its_own("/strands/") && !["/content_hash/1", "/content_hash/2", "/content_hash/3", "/content_hash/4"].iter().any(|byte| at.ends_with(byte))
    });
    assert!(places.len() > 60, "{places:?}");
    let wrong = [json!(0), json!(4_000_000_000u64), json!(u64::MAX), json!(-1)];
    let cases: Vec<(usize, &String, &Value)> = places.iter().flat_map(|at| wrong.iter().map(move |wrong| (at, wrong))).enumerate().map(|(i, (at, wrong))| (i, at, wrong)).collect();
    let refused: usize = parallel_map(&cases, |&(i, at, wrong)| refused_with(&state, &dir.join(i.to_string()), at, wrong)).into_iter().sum();
    println!("{} numbers: of {} reads {refused} were refused", places.len(), 4 * cases.len());
    assert!(refused > 20 && refused < cases.len() / 2, "{refused} of {}", cases.len());
    let _ = fs::remove_dir_all(&dir);
}

/// How many files a pool does not give with the number `at` this place wrong.
fn refused_with(state: &Value, dir: &Path, at: &str, wrong: &Value) -> usize {
    let mut changed = state.clone();
    *changed.pointer_mut(at).unwrap() = wrong.clone();
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(STATE_FILE_NAME), changed.to_string()).unwrap();
    let mut os = NucleOS::open(dir, 10).unwrap_or_else(|e| panic!("{at} = {wrong}: {e}"));
    let mut refused = 0;
    for (name, _) in FILES {
        match os.dna_read(name) {
            Ok(bytes) => assert!(bytes == content(name), "{at} = {wrong}: {name} was read as other bytes"),
            Err(e) => {
                assert_eq!(about(state, at).as_deref(), Some(name), "{at} = {wrong}: {e}");
                refused += 1;
            }
        }
    }
    let _ = os.dna_read_version("t.txt", 1);
    // What is saved from it opens again, with the same files.
    if !at.contains("/manifest/") && os.dna_write("new.txt", b"stored after", 1).is_ok() {
        os.persist(dir).unwrap_or_else(|e| panic!("{at} = {wrong}: {e}"));
        let mut again = NucleOS::open(dir, 10).unwrap_or_else(|e| panic!("{at} = {wrong}, saved: {e}"));
        assert_eq!(again.dna_read("new.txt").unwrap(), b"stored after", "{at} = {wrong}");
        assert_eq!(again.dna_list("").len(), FILES.len() + 1, "{at} = {wrong}");
    }
    refused
}

#[test]
fn a_wrong_number_is_named_with_its_file() {
    let dir = scratch("named");
    let state = pool(&dir);
    let entry = |name: &str| state["catalog"]["files"].as_object().unwrap().iter().find(|(_, file)| file["filename"] == name).unwrap().0.clone();
    let opened = |at: String, wrong: Value| {
        let mut changed = state.clone();
        *changed.pointer_mut(&at).unwrap() = wrong;
        fs::write(dir.join(STATE_FILE_NAME), changed.to_string()).unwrap();
        NucleOS::open(&dir, 10).unwrap()
    };
    let file = |name: &str, field: &str| format!("/catalog/files/{}/{field}", entry(name));
    for (name, field, wrong, said) in [
        ("t.txt", "data_strand_count", json!(4_000_000_000u64), "4000000000 data and 2 parity strands, and 4 are there"),
        ("h.txt", "parity_strand_count", json!(4_000_000_000u64), "and 4000000000 parity strands"),
        ("y.txt", "rs_parity_per_stripe", json!(4_000_000_000u64), "4000000000 parity strands for each stripe, and 2 in all"),
        ("t.txt", "size", json!(1u64 << 40), "1099511627776 bytes, and its 2 data strands"),
        ("f.txt", "manifest/fountain_config/segment_size", json!(0), "0 bytes for each droplet"),
    ] {
        let mut os = opened(file(name, field), wrong);
        let err = os.dna_read(name).unwrap_err();
        assert!(err.contains(&format!("'{name}' cannot be right")) && err.contains(said), "{field}: {err}");
        assert!(os.recovery_notice().is_none());
    }
    // What only writing a Fountain file again goes by does not end it either.
    let mut os = opened(file("f.txt", "manifest/fountain_config/overhead"), json!(1e300));
    assert!(os.dna_extend_fountain("f.txt", 3).unwrap_err().contains("overhead is between 0 and 1000"));
    let mut os = opened(file("f.txt", "manifest/fountain_config/constraint_config/max_palindrome"), json!(u64::MAX));
    os.dna_extend_fountain("f.txt", 3).unwrap();
    assert_eq!(os.dna_read("f.txt").unwrap(), content("f.txt"));
    // One that is no count at all is said on opening.
    let os = opened(file("y.txt", "size"), json!(-1));
    assert!(os.recovery_notice().unwrap().contains("`size` of 'y.txt' cannot be -1"), "{:?}", os.recovery_notice());
    // A pool cannot have given out this many primer pairs: it is read, and
    // nothing is stored in it or noted beside it.
    let mut os = opened("/primers_used".into(), json!(4_000_000_000u64));
    assert_eq!(os.dna_read("t.txt").unwrap(), content("t.txt"));
    let err = os.dna_write("new.txt", b"new", 1).unwrap_err();
    assert!(err.contains("4000000000 primer pairs") && err.contains("--pool-dir") && err.contains("nucle retrieve"), "{err}");
    os.persist(&dir).unwrap();
    assert!(!fs::read_to_string(dir.join("primers.json")).unwrap().contains("4000000000"));
    let _ = fs::remove_dir_all(&dir);
}
