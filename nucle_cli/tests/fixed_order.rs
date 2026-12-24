//! One pool gives one answer: what the commands list for a script to read
//! comes in the same order every time.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_order_of_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn nucle(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

const FILES: [&str; 8] = ["h.txt", "c.txt", "a.txt", "g.txt", "e.txt", "b.txt", "f.txt", "d.txt"];

#[test]
fn a_pools_files_are_listed_in_one_order() {
    let dir = scratch("lists");
    for name in FILES {
        // The same content, so a search cannot tell them apart by it.
        std::fs::write(dir.join(name), "the same content").unwrap();
        nucle(&dir, &["--pool-dir", "pool", "store", name]);
    }
    let commands: [&[&str]; 6] = [&["list"], &["pool"], &["--json", "list"], &["--json", "pool"], &["--json", "scan"], &["--json", "search", "type:txt"]];
    for command in commands {
        let run = || nucle(&dir, &[&["--pool-dir", "pool"], command].concat());
        let first = run();
        for _ in 0..3 {
            assert!(run() == first, "{command:?} gave two answers");
        }
    }
    let list: serde_json::Value = serde_json::from_str(&nucle(&dir, &["--pool-dir", "pool", "--json", "list"])).unwrap();
    let names: Vec<&str> = list.as_array().unwrap().iter().map(|f| f["filename"].as_str().unwrap()).collect();
    assert_eq!(names, ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt", "h.txt"]);
}

/// `nucle run` starts from an empty pool each time, so nothing in its log may
/// depend on when it ran.
#[test]
fn a_program_logs_the_same_run_twice() {
    let dir = scratch("run");
    let mut program = "pool p: DnaPool { codec: Hedges, redundancy: 2x, profile: Twist }\n".to_string();
    for name in FILES {
        std::fs::write(dir.join(name), "the same content").unwrap();
        program.push_str(&format!("store \"{name}\" into p\n"));
    }
    program.push_str("retrieve from p where { type = \"txt\" }\n");
    std::fs::write(dir.join("p.nsl"), program).unwrap();
    // The ids of archives hold the second they were made in, so they are left
    // out, and the runs are more than a second apart to show that they are.
    let log = || {
        let log = nucle(&dir, &["run", "p.nsl"]);
        let mut parts = log.split("ID: archive-");
        let mut kept = parts.next().unwrap().to_string();
        for part in parts {
            kept.push_str(part.trim_start_matches(|c: char| c.is_ascii_hexdigit()));
        }
        kept
    };
    let first = log();
    assert!(first.contains("(, "), "no archive id was left out: {first}");
    for _ in 0..3 {
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(log(), first, "two runs logged differently");
    }
}
