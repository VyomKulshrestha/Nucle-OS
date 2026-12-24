//! `nucle run` on a pool that is kept, and on one that is not.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_run_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.join(file), format!("content of {file}")).unwrap();
    }
    dir
}

fn nucle(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).current_dir(dir).env_remove("NUCLEOS_POOL_DIR").args(args).output().unwrap()
}

fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

fn program(dir: &Path, name: &str, body: &str) -> String {
    std::fs::write(dir.join(name), format!("pool hot: DnaPool {{ codec: Ternary, redundancy: 2x, profile: Illumina }}\n{body}\n")).unwrap();
    name.to_string()
}

fn names(dir: &Path) -> Vec<String> {
    let listed = nucle(dir, &["--pool-dir", "kept", "--json", "list"]);
    let files: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&listed)));
    let mut names: Vec<String> = files.as_array().unwrap().iter().map(|f| f["filename"].as_str().unwrap().to_string()).collect();
    names.sort();
    names
}

/// The folder was ignored: every line said "Stored", and nothing was.
#[test]
fn a_run_with_a_pool_directory_stores_there() {
    let dir = scratch("kept");
    let store = program(&dir, "store.nsl", "store \"a.txt\" into hot\nstore \"b.txt\" into hot { tag: \"second\" }");
    let ran = nucle(&dir, &["--pool-dir", "kept", "run", &store]);
    assert!(ran.status.success(), "{}", text(&ran));
    assert!(text(&ran).contains("saved in the pool at 'kept'"), "{}", text(&ran));
    assert_eq!(names(&dir), ["hot/a.txt", "hot/b.txt"]);
    let retrieved = nucle(&dir, &["--pool-dir", "kept", "retrieve", "hot/a.txt"]);
    assert_eq!(retrieved.stdout, b"content of a.txt");

    // The next program finds what this one left.
    let next = program(&dir, "next.nsl", "retrieve from hot where { tag = second }\ndelete \"a.txt\" from hot confirm physical_key\nstore \"b.txt\" into hot");
    let ran = nucle(&dir, &["run", "--pool-dir", "kept", &next]);
    assert!(ran.status.success() && text(&ran).contains("1 match(es)"), "{}", text(&ran));
    assert_eq!(names(&dir), ["hot/b.txt"]);
    let history = nucle(&dir, &["--pool-dir", "kept", "--json", "history", "hot/b.txt"]);
    let history: serde_json::Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(history.as_array().map(Vec::len), Some(2), "{history}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_run_without_one_says_that_nothing_is_kept() {
    let dir = scratch("memory");
    let store = program(&dir, "store.nsl", "store \"a.txt\" into hot\nstore \"b.txt\" into hot");
    // The variable is for commands on a pool, and has never been for `run`.
    let ran = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).current_dir(&dir).env("NUCLEOS_POOL_DIR", "other").args(["run", &store]).output().unwrap();
    assert!(ran.status.success());
    let said = String::from_utf8_lossy(&ran.stdout).trim_end().to_string();
    let last = said.lines().last().unwrap();
    assert!(last.contains("in memory only") && last.contains("2 file(s)") && last.contains("--pool-dir"), "{said}");
    assert!(last.ends_with("; NUCLEOS_POOL_DIR is set, and does not count for `run`."), "{said}");
    let unset = text(&nucle(&dir, &["run", &store]));
    assert!(unset.contains("in memory only") && !unset.contains("NUCLEOS_POOL_DIR"), "{unset}");
    assert!(!dir.join("other").exists() && !dir.join(".nucleos").exists());
    let nothing = program(&dir, "nothing.nsl", "retrieve from hot");
    let ran = nucle(&dir, &["run", &nothing]);
    assert!(ran.status.success() && !text(&ran).contains("in memory only"), "{}", text(&ran));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run is saved as a whole or not at all.
#[test]
fn a_run_that_fails_leaves_the_pool_as_it_was() {
    let dir = scratch("fails");
    let store = program(&dir, "store.nsl", "store \"a.txt\" into hot");
    assert!(nucle(&dir, &["--pool-dir", "kept", "run", &store]).status.success());
    let state = dir.join("kept").join("state.json");
    let before = std::fs::read(&state).unwrap();
    let fails = program(&dir, "fails.nsl", "store \"b.txt\" into hot\ndelete \"a.txt\" from hot confirm physical_key\nstore \"missing.txt\" into hot\nstore \"c.txt\" into hot");
    let ran = nucle(&dir, &["--pool-dir", "kept", "run", &fails]);
    assert!(!ran.status.success());
    let said = text(&ran);
    assert!(said.contains("missing.txt") && said.contains("as it was before the run"), "{said}");
    assert!(std::fs::read(&state).unwrap() == before);
    assert_eq!(names(&dir), ["hot/a.txt"]);
    let audit = text(&nucle(&dir, &["--pool-dir", "kept", "audit"]));
    assert!(audit.contains("not saved"), "{audit}");

    // A program that does not compile does not make a pool.
    let broken = program(&dir, "broken.nsl", "store \"a.txt\" into nowhere");
    assert!(!nucle(&dir, &["--pool-dir", "new", "run", &broken]).status.success());
    assert!(!dir.join("new").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runs_on_one_pool_take_turns() {
    let dir = scratch("turns");
    let runs: Vec<_> = ["a", "b", "c"]
        .map(|name| program(&dir, &format!("{name}.nsl"), &format!("store \"{name}.txt\" into hot")))
        .iter()
        .map(|source| {
            Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
                .current_dir(&dir)
                .args(["--pool-dir", "kept", "run", source])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for run in runs {
        let done = run.wait_with_output().unwrap();
        assert!(done.status.success(), "{}", text(&done));
    }
    assert_eq!(names(&dir), ["hot/a.txt", "hot/b.txt", "hot/c.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every file in the pool's directory, with its contents.
fn everything_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.is_file()).collect();
    files.sort();
    files.into_iter().map(|path| (path.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&path).unwrap())).collect()
}

/// A simulated store became the file's second version in the pool on disk,
/// noise included, and the current one.
#[test]
fn nothing_simulated_is_written_to_a_kept_pool() {
    let dir = scratch("simulated");
    let store = program(&dir, "store.nsl", "store \"a.txt\" into hot\nstore \"b.txt\" into hot");
    assert!(nucle(&dir, &["--pool-dir", "kept", "run", &store]).status.success());
    let mut before = everything_in(&dir.join("kept"));
    assert!(before.iter().any(|(name, _)| name == "state.json"));
    for (i, body) in [
        "simulate store \"a.txt\" into hot { coverage: 5x }",
        "simulate store \"a.txt\" into hot { coverage: 1x }\nsimulate store \"c.txt\" into hot { coverage: 5x }\nretrieve from hot",
        "simulate store \"a.txt\" into hot { coverage: 5x }\ndelete \"a.txt\" from hot confirm physical_key",
        "simulate store \"c.txt\" into hot { coverage: 5x }\nfor f in files of hot {\n    simulate store f into hot { coverage: 5x }\n}",
        "retrieve from hot",
    ]
    .iter()
    .enumerate()
    {
        let simulates = program(&dir, &format!("{i}.nsl"), body);
        let ran = nucle(&dir, &["--pool-dir", "kept", "run", &simulates]);
        assert!(ran.status.success(), "{}", text(&ran));
        let after = everything_in(&dir.join("kept"));
        for ((name, was), (_, is)) in before.iter().zip(&after) {
            // Reading a real file to simulate a store of it is a read, which
            // the log has. Nothing else is there.
            let added = is.strip_prefix(&was[..]).map(|added| String::from_utf8_lossy(added).into_owned());
            let only_reads = i == 3 && name.starts_with("audit") && added.is_some_and(|added| added.lines().count() == 2 && added.lines().all(|line| line.contains("\"read\"")));
            assert!(is == was || only_reads, "{name} is not what it was after {body}: {}", text(&ran));
        }
        assert_eq!(after.len(), before.len());
        before = after;
        let said = String::from_utf8_lossy(&ran.stdout).trim_end().to_string();
        let last: Vec<&str> = said.lines().rev().take(3).collect();
        assert!(last[0].contains("changed nothing in the pool at 'kept'"), "{said}");
        let named = last.iter().find(|line| line.starts_with("Only simulated, and not in the pool: "));
        let expected = match i {
            0 => Some("hot/a.txt"),
            1 => Some("hot/a.txt, hot/c.txt"),
            3 => Some("hot/a.txt, hot/b.txt, hot/c.txt"),
            _ => None,
        };
        assert_eq!(named.map(|line| line.rsplit_once(": ").unwrap().1), expected, "{said}");
    }

    // A program that also stores is saved, without what it simulated.
    let both = program(&dir, "both.nsl", "simulate store \"a.txt\" into hot { coverage: 5x }\nsimulate store \"b.txt\" into hot { coverage: 5x }\nstore \"c.txt\" into hot\nstore \"b.txt\" into hot");
    let ran = nucle(&dir, &["--pool-dir", "kept", "run", &both]);
    assert!(ran.status.success() && text(&ran).contains("Only simulated, and not in the pool: hot/a.txt\n") && text(&ran).contains("saved in the pool at 'kept'"), "{}", text(&ran));
    assert_eq!(names(&dir), ["hot/a.txt", "hot/b.txt", "hot/c.txt"]);
    for (file, versions) in [("hot/a.txt", 1), ("hot/b.txt", 2), ("hot/c.txt", 1)] {
        let history = nucle(&dir, &["--pool-dir", "kept", "--json", "history", file]);
        let history: serde_json::Value = serde_json::from_slice(&history.stdout).unwrap();
        assert_eq!(history.as_array().map(Vec::len), Some(versions), "{file}: {history}");
        assert_eq!(nucle(&dir, &["--pool-dir", "kept", "retrieve", file]).stdout, format!("content of {}", &file[4..]).into_bytes());
    }
    // Neither the log nor the primer pairs know of a simulation.
    let audit = text(&nucle(&dir, &["--pool-dir", "kept", "audit"]));
    let written: Vec<&str> = audit.lines().filter(|line| line.contains("hot/a.txt") && line.contains("write")).collect();
    assert_eq!(written.len(), 1, "{audit}");
    let _ = std::fs::remove_dir_all(&dir);
}
