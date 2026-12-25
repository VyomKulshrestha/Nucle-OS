//! `nucle --pool-dir DIR` with `plan`, `hardware export` and `hardware order`:
//! they say what `run` does on that pool, and leave it as it is.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const POOLS: &str = "pool p: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }\npool q: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n";
const MOVES: &str = "for g in files of p {\n    store g into q\n    delete g from p confirm physical_key\n}\n";

/// A folder with files, and in `kept` a pool of an earlier run that has `held`.
fn scratch(name: &str, held: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_kept_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("2025")).unwrap();
    for name in ["a.txt", "b.txt", "2025/report.txt"] {
        std::fs::write(dir.join(name), format!("what is in {name}")).unwrap();
    }
    if !held.is_empty() {
        write(&dir, "first.nsl", held);
        done(&dir, &["--pool-dir", "kept", "run", "first.nsl"]);
    }
    dir
}

fn write(dir: &Path, name: &str, program: &str) {
    std::fs::write(dir.join(name), format!("{POOLS}{program}")).unwrap();
}

fn nucle_with(dir: &Path, vars: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    for name in ["NUCLEOS_POOL_DIR", "NUCLEOS_TENANT", "NUCLEOS_POOL_PASSPHRASE"] {
        command.env_remove(name);
    }
    command.envs(vars.iter().copied()).current_dir(dir).args(args).output().unwrap()
}

fn nucle(dir: &Path, args: &[&str]) -> Output {
    nucle_with(dir, &[], args)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn done(dir: &Path, args: &[&str]) -> Output {
    let out = nucle(dir, args);
    assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    out
}

/// Every file of a folder, with its bytes.
fn bytes_of(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap()).map(|entry| (entry.file_name().to_string_lossy().into_owned(), std::fs::read(entry.path()).unwrap())).collect()
}

/// `<effect> <target>` of every request of the batch that `args` export, sorted,
/// and what was said beside it. Each request to make something holds its strands.
fn batch(dir: &Path, pool: &[&str], program: &str) -> (Vec<String>, String) {
    let out = done(dir, &[pool, &["hardware", "export", program, "--confirm", "--force", "-o", "batch.json"]].concat());
    let requests: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("batch.json")).unwrap()).unwrap();
    let mut batch = Vec::new();
    for request in requests.as_array().unwrap().iter().filter(|r| r["target"] != "archive header") {
        assert!(request["effect"] != "Synthesis" || !request["detail"]["Synthesis"]["strands"].as_array().unwrap().is_empty(), "{request}");
        batch.push(format!("{} {}", request["effect"].as_str().unwrap(), request["target"].as_str().unwrap()));
    }
    batch.sort();
    (batch, text(&out.stderr))
}

/// The files that `args` put on an order sheet, and what was said beside it.
fn ordered(dir: &Path, pool: &[&str], program: &str) -> (Vec<String>, String) {
    let out = done(dir, &[pool, &["--json", "hardware", "order", program, "--vendor", "twist", "--force", "--out", "order.csv"]].concat());
    let order: Value = serde_json::from_slice(&out.stdout).unwrap();
    (order["files"].as_array().unwrap().iter().map(|file| file.as_str().unwrap().to_string()).collect(), text(&out.stderr))
}

/// The stores and deletes of a plan, and its notes.
fn planned(dir: &Path, pool: &[&str], program: &str) -> (Vec<String>, String) {
    let out = done(dir, &[pool, &["--json", "plan", program]].concat());
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    let steps = plan["steps"].as_array().unwrap().iter().filter(|step| step["step"] == "store" || step["step"] == "delete");
    (steps.map(|step| format!("{} {}/{}", step["step"].as_str().unwrap(), step["pool"].as_str().unwrap(), step["file"].as_str().unwrap())).collect(), plan["notes"].to_string())
}

/// What `run` leaves in a pool.
fn listed(dir: &Path, pool: &str) -> Vec<String> {
    let files: Value = serde_json::from_slice(&done(dir, &["--pool-dir", pool, "--json", "list"]).stdout).unwrap();
    files.as_array().unwrap().iter().map(|file| file["filename"].as_str().unwrap().to_string()).collect()
}

const HELD: &str = "store \"a.txt\" into p\nstore \"b.txt\" into p\n";
const KEPT: &[&str] = &["--pool-dir", "kept"];

/// They worked against empty pools in memory, whichever was named, and said
/// that there was nothing to do.
#[test]
fn a_loop_over_the_files_of_a_pool_that_is_named_is_over_what_it_holds() {
    let dir = scratch("loop", HELD);
    let before = bytes_of(&dir.join("kept"));
    let apart = "for g in files of p {\n    store g into q\n}\nfor g in files of p {\n    delete g from p confirm physical_key\n}\n";
    let called = "fn moves(from: Pool<Twist>, to: Pool<Twist>) returns Void {\n    for g in files of from {\n        store g into to\n        delete g from from confirm physical_key\n    }\n}\nlet done: Void = moves(p, q)\n";
    for (program, plan) in [
        (MOVES, ["store q/a.txt", "delete p/a.txt", "store q/b.txt", "delete p/b.txt"]),
        (apart, ["store q/a.txt", "store q/b.txt", "delete p/a.txt", "delete p/b.txt"]),
        (called, ["store q/a.txt", "delete p/a.txt", "store q/b.txt", "delete p/b.txt"]),
    ] {
        write(&dir, "moves.nsl", program);
        let (asked, said) = batch(&dir, KEPT, "moves.nsl");
        assert_eq!(asked, ["Destructive p/a.txt", "Destructive p/b.txt", "Synthesis q/a.txt", "Synthesis q/b.txt"], "{program}");
        assert!(!said.contains("files of p"), "{said}");
        let (steps, notes) = planned(&dir, KEPT, "moves.nsl");
        assert_eq!(steps, plan, "{program}");
        assert!(!notes.contains("files of"), "{notes}");
        // What the tube holds from before is not ordered again.
        assert_eq!(ordered(&dir, KEPT, "moves.nsl").0, ["q/a.txt", "q/b.txt"], "{program}");
        assert_eq!(bytes_of(&dir.join("kept")), before, "the pool has changed");
    }
    done(&dir, &["--pool-dir", "kept", "run", "moves.nsl"]);
    assert_eq!(listed(&dir, "kept"), ["q/a.txt", "q/b.txt"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Without a pool nobody knows what is in it, so what is said is of the files
/// that the program stores, and that it is. `run` does not go by the variable.
#[test]
fn a_loop_over_a_pool_that_is_not_read_is_named() {
    let dir = scratch("unread", HELD);
    write(&dir, "moves.nsl", &format!("store \"2025/report.txt\" into p\n{MOVES}"));
    for (pool, vars) in [(&[][..], &[][..]), (&[][..], &[("NUCLEOS_POOL_DIR", "kept")][..]), (&["--pool-dir", "none"][..], &[][..])] {
        let run = |args: &[&str]| {
            let out = nucle_with(&dir, vars, &[pool, args].concat());
            assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
            format!("{}{}", text(&out.stdout), text(&out.stderr))
        };
        for args in [&["plan", "moves.nsl"][..], &["hardware", "export", "moves.nsl", "--confirm", "--force", "-o", "batch.json"], &["hardware", "order", "moves.nsl", "--vendor", "twist", "--force", "--out", "order.csv"]] {
            let said = run(args);
            assert!(said.contains("`for g in files of p` on line 4") && said.contains("--pool-dir"), "{pool:?} {args:?}: {said}");
        }
        assert!(!dir.join("none").exists());
    }
    // One that is over a list, or in a program without any, needs no such word.
    write(&dir, "plain.nsl", "for f in [\"a.txt\", \"b.txt\"] {\n    store f into p\n}\n");
    for args in [&["plan", "plain.nsl"][..], &["hardware", "export", "plain.nsl", "--confirm", "--force", "-o", "batch.json"]] {
        let out = done(&dir, args);
        assert!(!format!("{}{}", text(&out.stdout), text(&out.stderr)).contains("files of"), "{args:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The key is asked for as it is for a run.
#[test]
fn a_pool_that_cannot_be_read_is_an_error() {
    let dir = scratch("key", HELD);
    write(&dir, "moves.nsl", MOVES);
    let commands = [&["plan", "moves.nsl"][..], &["hardware", "export", "moves.nsl", "--confirm", "--force", "-o", "batch.json"], &["hardware", "order", "moves.nsl", "--vendor", "twist", "--force", "--out", "order.csv"], &["run", "moves.nsl"]];
    let refused = |more: &[&str], says: &str| {
        for args in commands {
            let out = nucle(&dir, &[KEPT, more, args].concat());
            assert!(out.status.code() == Some(1) && text(&out.stderr).contains(says), "{more:?} {args:?}: {}{}", text(&out.stdout), text(&out.stderr));
            assert!(!dir.join("batch.json").exists() && !dir.join("order.csv").exists(), "{args:?}");
        }
    };
    refused(&["--pool-key", "secret"], "not encrypted");
    done(&dir, &["--pool-dir", "kept", "--pool-key", "secret", "encrypt-pool"]);
    let before = bytes_of(&dir.join("kept"));
    refused(&[], "encrypted");
    refused(&["--pool-key", "wrong"], "Failed to open pool");
    assert_eq!(bytes_of(&dir.join("kept")), before);
    let opened = ["--pool-dir", "kept", "--pool-key", "secret"];
    assert_eq!(planned(&dir, &opened, "moves.nsl").0.len(), 4);
    assert_eq!(batch(&dir, &opened, "moves.nsl").0.len(), 4);
    assert_eq!(ordered(&dir, &opened, "moves.nsl").0.len(), 2);
    assert_eq!(bytes_of(&dir.join("kept")), before);
    std::fs::remove_dir_all(dir).unwrap();
}

/// `report.txt` is `2025/report.txt` where that is the only one it can be, for
/// a run, and so for a batch, a plan and an order of the same program.
#[test]
fn a_name_without_its_folder_means_one_file_to_all_of_them() {
    let dir = scratch("bare", "store \"2025/report.txt\" into p\n");
    let gone = "delete \"report.txt\" from p confirm physical_key\n";
    let of_its_own = format!("store \"2025/report.txt\" into p\nstore \"a.txt\" into p\n{gone}");
    for (pool, program, asked, plan) in [
        // Read off the statements, and from a run for the `let`.
        (&[][..], of_its_own.clone(), ["Destructive p/2025/report.txt", "Synthesis p/a.txt"], ["store p/2025/report.txt", "store p/a.txt", "delete p/2025/report.txt"]),
        (&[], of_its_own.replace("store \"a.txt\"", "let r: Result<DnaFile, Str> = store \"a.txt\""), ["Destructive p/2025/report.txt", "Synthesis p/a.txt"], ["store p/2025/report.txt", "store p/a.txt", "delete p/2025/report.txt"]),
        (KEPT, format!("store \"a.txt\" into p\nstore \"b.txt\" into p\nsimulate store \"b.txt\" into q\n{gone}"), ["Destructive p/2025/report.txt", "Synthesis p/a.txt"], ["store p/a.txt", "store p/b.txt", "store q/b.txt"]),
    ] {
        write(&dir, "bare.nsl", &program);
        let (batch, _) = batch(&dir, pool, "bare.nsl");
        assert_eq!(batch.iter().filter(|r| !r.ends_with("p/b.txt")).collect::<Vec<_>>(), asked.iter().collect::<Vec<_>>(), "{program}");
        let (steps, _) = planned(&dir, pool, "bare.nsl");
        assert_eq!(steps[..3], plan, "{program}");
        assert_eq!(steps.last().unwrap(), "delete p/2025/report.txt", "{program}");
        assert!(ordered(&dir, pool, "bare.nsl").0.contains(&"p/a.txt".to_string()), "{program}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
