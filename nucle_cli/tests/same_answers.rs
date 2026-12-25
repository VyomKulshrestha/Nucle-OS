//! The same program gives the same answer, from one process to the next. A hash
//! map has another order in each, and nothing that is printed or written is to
//! go by it.

use std::collections::BTreeSet;
use std::process::Command;

/// Everything there is several of, so that an order would show: declarations,
/// calls in a circle, stores in functions and names that are close.
fn program(wrong: bool) -> String {
    let mut out = String::new();
    for (i, profile) in ["Illumina", "Twist", "Nanopore", "Illumina", "Twist"].into_iter().enumerate() {
        out += &format!("/// Pool {i}.\npool p{i}: DnaPool {{ codec: Ternary, redundancy: {}x, profile: {profile} }}\nenum E{i} {{ A, B(Str) }}\n", i + 2);
        out += &format!("/// Goes round.\nfn f{i}(n: E{i}) returns Void {{ let x: Void = g{i}() }}\nfn g{i}() returns Void {{\n    store \"a.txt\" into p{i}\n    let x: Void = h{}()\n}}\n", (i + 1) % 5);
        out += &format!("fn h{i}() returns Void {{ store \"b.txt\" into p{i} }}\nlet n{i}: Pool<{profile}> = simulate p{i} under {profile}\n");
    }
    for i in 0..5 {
        out += &format!("let x{i}: Void = f{i}(E{i}::A)\n");
    }
    out += "let wipe: Fn() -> Void = fn() -> Void { for f in files of p0 { delete f from p0 confirm physical_key } }\nlet y: Void = wipe()\ntest \"holds\" { assert n0 < 1.0 }\n";
    if wrong {
        out += "let a: Void = k1()\nstore \"a.txt\" into q1\nlet b: F1 = E1::A\nlet c: E1 = E1::C\nif m1 < 1.0 { }\n";
    }
    out
}

#[test]
fn a_program_has_one_answer() {
    let dir = std::env::temp_dir().join(format!("nucle_same_answers_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(dir.join(file), file).unwrap();
    }
    std::fs::write(dir.join("right.nsl"), program(false)).unwrap();
    std::fs::write(dir.join("wrong.nsl"), program(true)).unwrap();
    let answer = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(args).current_dir(&dir).output().unwrap();
        let written = std::fs::read_to_string(dir.join("batch.json")).unwrap_or_default();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned(), written)
    };
    for source in ["right.nsl", "wrong.nsl"] {
        for args in [
            &["check", source][..],
            &["check", "--json", source],
            &["explain", source],
            &["explain", "--json", source],
            &["plan", source],
            &["plan", "--json", source],
            &["doc", source],
            &["fmt", source],
            &["test", source],
            &["hardware", "export", source, "--confirm", "--force", "--output", "batch.json"],
            &["packages"],
        ] {
            let answers: BTreeSet<_> = (0..20).map(|_| answer(args)).collect();
            assert_eq!(answers.len(), 1, "{args:?}: {:?}", answers.iter().take(2).collect::<Vec<_>>());
            let (code, printed, ..) = answers.first().unwrap();
            assert!(source == "wrong.nsl" || *code == Some(0) && !printed.is_empty(), "{args:?}: {answers:?}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
