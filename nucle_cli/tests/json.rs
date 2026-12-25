//! `--json` for the commands that read a NucleScript file: always one JSON value
//! on stdout with `ok` and `language`, whatever became of the program.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_json_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    dir
}

fn nucle(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).current_dir(dir).env_remove("NUCLEOS_POOL_DIR").args(args).output().unwrap()
}

/// The value `args` print, and whether the command succeeded.
fn json(dir: &Path, args: &[&str]) -> (Value, bool) {
    let out = nucle(dir, args);
    let text = String::from_utf8_lossy(&out.stdout);
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{args:?}: {e}\n{text}{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(value["language"], nucle_lang::LANGUAGE_VERSION, "{args:?}");
    assert_eq!(value["ok"], out.status.success(), "{args:?}: {value}");
    assert!(out.stderr.is_empty(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    (value, out.status.success())
}

const POOL: &str = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";

fn program(dir: &Path, name: &str, body: &str) -> String {
    std::fs::write(dir.join(name), format!("{POOL}{body}")).unwrap();
    name.to_string()
}

#[test]
fn a_run_is_one_json_value() {
    let dir = scratch("run");
    let store = program(&dir, "store.nsl", "store \"a.txt\" into hot\n");
    let (ran, ok) = json(&dir, &["--json", "run", &store]);
    assert!(ok);
    assert!(ran["steps"].as_array().unwrap().iter().any(|step| step.as_str().unwrap().contains("a.txt")), "{ran}");
    assert_eq!((&ran["pool"]["file_count"], &ran["files_in_memory_only"], &ran["saved"], &ran["pool_dir"]), (&1.into(), &1.into(), &false.into(), &Value::Null));
    assert!(ran["diagnostics"].as_array().unwrap().iter().any(|d| d["code"] == "E-STORE-SYNTHESIS-WITHOUT-SIMULATE"));
    let (kept, _) = json(&dir, &["run", &store, "--json", "--pool-dir", "kept"]);
    assert_eq!((&kept["saved"], &kept["pool_dir"], &kept["files_in_memory_only"]), (&true.into(), &"kept".into(), &0.into()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// What stopped a run, and the line of the statement that did, which the text
/// says too.
#[test]
fn a_run_that_fails_says_why_and_where() {
    let dir = scratch("fails");
    for (name, body, line) in [
        ("top.nsl", "store \"a.txt\" into hot\nstore \"none.txt\" into hot\n", 3),
        // In a function, where it is, and not where it is called.
        ("within.nsl", "fn work() returns Void {\n    store \"a.txt\" into hot\n    store \"none.txt\" into hot\n}\nfn calls() returns Void {\n    let x: Void = work()\n}\nlet x: Void = calls()\n", 4),
        // One that is dealt with is not where the run stops.
        ("caught.nsl", "fn tries() returns Result<DnaFile, Str> {\n    let f: DnaFile = (store \"none.txt\" into hot)?\n}\nlet r: Result<DnaFile, Str> = tries()\ndelete \"none.txt\" from hot confirm physical_key\n", 6),
        ("closure.nsl", "let c: Fn() -> Void = fn() -> Void {\n    delete \"none.txt\" from hot confirm physical_key\n}\nlet x: Void = c()\n", 3),
    ] {
        let source = program(&dir, name, body);
        for args in [vec!["--json", "run", &source], vec!["--json", "--pool-dir", "kept", "run", &source]] {
            let (failed, ok) = json(&dir, &args);
            assert!(!ok);
            assert_eq!(failed["error"]["line"], line, "{args:?}: {failed}");
            assert!(failed["error"]["message"].as_str().unwrap().contains("none.txt"), "{failed}");
            assert_eq!(failed["saved"], false);
        }
        for args in [vec!["run", &source], vec!["--pool-dir", "kept", "run", &source]] {
            let text = String::from_utf8_lossy(&nucle(&dir, &args).stderr).to_string();
            assert!(text.contains(&format!("NucleScript failed: line {line}: ")) && text.contains("none.txt"), "{text}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_plan_and_an_explanation_are_one_json_value() {
    let dir = scratch("plan");
    let source = program(&dir, "both.nsl", "let r: Result<DnaFile, Str> = store \"a.txt\" into hot\nlet s: Result<Void, Str> = match r {\n    Ok(f) => delete f from hot confirm physical_key,\n    Err(why) => Err(why),\n}\n");
    let (plan, ok) = json(&dir, &["--json", "plan", &source]);
    assert!(ok);
    let steps: Vec<(&str, usize)> = plan["steps"].as_array().unwrap().iter().map(|step| (step["step"].as_str().unwrap(), step["when"].as_array().unwrap().len())).collect();
    assert_eq!(steps, [("pool", 0), ("store", 0), ("delete", 1)], "{plan}");
    assert_eq!((&plan["steps"][2]["file"], &plan["steps"][2]["pool"], &plan["steps"][2]["when"][0]), (&"a.txt".into(), &"hot".into(), &"if `store a.txt into hot` succeeds".into()));
    let (explained, ok) = json(&dir, &["--json", "explain", &source]);
    assert!(ok);
    let last = &explained["declarations"][2];
    assert_eq!((&last["name"], &last["effect"], &last["effects"], &last["confirmed"]), (&"s".into(), &"Destructive".into(), &serde_json::json!(["Destructive"]), &true.into()), "{explained}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_program_that_is_wrong_is_one_json_value_too() {
    let dir = scratch("wrong");
    let untyped = program(&dir, "type.nsl", "delete \"a.txt\" from hot\n");
    let unparsed = program(&dir, "parse.nsl", "let x = store \"a.txt\" into hot\n");
    for command in ["run", "plan", "explain", "check", "test"] {
        let (wrong, ok) = json(&dir, &["--json", command, &untyped]);
        assert!(!ok, "{command}");
        let found = if command == "test" { &wrong["compile_errors"] } else { &wrong["diagnostics"] };
        assert_eq!((&found[0]["code"], &found[0]["span"]["line"]), (&"E-DELETE-UNCONFIRMED".into(), &2.into()), "{command}: {wrong}");
        for (file, code) in [(unparsed.as_str(), "E-PARSE-ERROR"), ("nowhere.nsl", "")] {
            let (wrong, ok) = json(&dir, &["--json", command, file]);
            assert!(!ok, "{command} {file}");
            let found = if command == "test" { &wrong["compile_errors"] } else { &wrong["diagnostics"] };
            if !code.is_empty() {
                assert_eq!(found[0]["code"], code, "{command}: {wrong}");
            } else {
                assert!(wrong.to_string().contains("nowhere.nsl"), "{command}: {wrong}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// `--json` is a flag of every command, and seven that write a file or a text
/// printed that text.
#[test]
fn every_command_that_succeeds_prints_one_json_value() {
    let dir = scratch("every");
    let source = program(&dir, "p.nsl", "store \"a.txt\" into hot\n");
    // One that formatting changes.
    std::fs::write(dir.join("loose.nsl"), format!("{POOL}store   \"a.txt\"   into hot\n")).unwrap();
    let printed = |args: &[&str]| -> Value {
        let out = nucle(&dir, &[&["--json", "--pool-dir", "pool"], args].concat());
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}\n{}", String::from_utf8_lossy(&out.stdout)))
    };
    let encoded = printed(&["encode", "a.txt"]);
    assert!(encoded["file"] == "a.txt" && encoded["bytes"] == 5 && encoded["strands"].as_u64().unwrap() > 0, "{encoded}");
    std::fs::write(dir.join("printed.dna"), encoded["content"].as_str().unwrap()).unwrap();
    let written = printed(&["encode", "a.txt", "-o", "a.dna"]);
    assert!(written["output"] == "a.dna" && written["strands"] == encoded["strands"] && written.get("content").is_none(), "{written}");
    assert_eq!(std::fs::read(dir.join("a.dna")).unwrap(), std::fs::read(dir.join("printed.dna")).unwrap());

    let decoded = printed(&["decode", "a.dna", "--size", "5"]);
    assert_eq!((&decoded["content"], &decoded["is_text"], &decoded["bytes"]), (&"alpha".into(), &true.into(), &5.into()));
    let decoded = printed(&["decode", "a.dna", "--size", "5", "-o", "back.txt"]);
    assert!(decoded["output"] == "back.txt" && decoded.get("content").is_none(), "{decoded}");

    let formatted = printed(&["fmt", "loose.nsl"]);
    assert!(formatted["formatted"] == false && formatted["content"].as_str().unwrap().contains("store \"a.txt\" into hot"), "{formatted}");
    assert_eq!(printed(&["fmt", "loose.nsl", "--write"])["written"], true);
    assert_eq!(printed(&["fmt", "loose.nsl", "--check"])["formatted"], true);
    let unformatted = program(&dir, "loose.nsl", "store   \"a.txt\"   into hot\n");
    let (value, ok) = json(&dir, &["--json", "fmt", &unformatted, "--check"]);
    assert!(!ok && value["formatted"] == false, "{value}");
    // Those that read a program say what is wrong with it like the others.
    let broken = program(&dir, "broken.nsl", "store store\n");
    for args in [&["--json", "fmt", &broken][..], &["--json", "doc", &broken], &["--json", "fmt", "none.nsl"], &["--json", "doc", "none.nsl"]] {
        let (value, ok) = json(&dir, args);
        assert!(!ok && !value["error"]["message"].as_str().unwrap().is_empty(), "{args:?}: {value}");
    }

    assert!(printed(&["doc", &source])["content"].as_str().unwrap().contains("hot"));
    assert_eq!(printed(&["doc", &source, "--output", "doc.md"])["output"], "doc.md");
    let made = printed(&["new", "proj"]);
    assert_eq!((&made["project"], made["files"].as_array().unwrap().len()), (&"proj".into(), 3), "{made}");
    assert!(printed(&["packages"]).as_array().unwrap().iter().any(|package| package["name"] == "@nuclescript/presets"));
    assert!(printed(&["tools"])["commands"].as_array().unwrap().len() > 40);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A script that reads the answer got nothing where a command failed: why was
/// on standard error only, as text.
#[test]
fn every_command_that_fails_prints_one_json_value_that_says_so() {
    let dir = scratch("failures");
    let source = program(&dir, "p.nsl", "store \"a.txt\" into hot\n");
    std::fs::write(dir.join("one.txt"), "one").unwrap();
    for args in [&["store", "a.txt", "-c", "hedges"][..], &["store", "one.txt", "-c", "hedges"], &["encode", "a.txt", "-o", "a.dna"], &["bootstrap", "export", "a.fasta"]] {
        assert!(nucle(&dir, &[&["--pool-dir", "pool"], args].concat()).status.success(), "{args:?}");
    }
    assert!(nucle(&dir, &["block", "create", "d.img", "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4"]).status.success());
    std::fs::write(dir.join("other.lock"), "").unwrap();
    // A file that lost too many strands, for `scan` and for `restore`.
    let fasta = std::fs::read_to_string(dir.join("a.fasta")).unwrap();
    let kept: Vec<&str> = fasta.split('>').filter(|record| !record.contains(" data one.txt ")).collect();
    std::fs::write(dir.join("lost.fasta"), kept.join(">")).unwrap();
    std::fs::write(dir.join("nothing.nsl"), "store \"none.txt\" into nowhere\n").unwrap();

    let failing: &[&[&str]] = &[
        &["store", "none.txt"], &["store", "a.txt", "-c", "morse"], &["store", "."], &["retrieve", "none.txt"], &["retrieve", "a.txt", "-o", "a.txt"], &["retrieve", "a.txt", "--version", "9"],
        &["history", "none.txt"], &["rename", "none.txt", "x"], &["rename", "a.txt", ".."], &["delete", "none.txt", "--confirm"], &["delete", "a.txt"], &["migrate", "none.txt", "-r", "3"],
        &["extend-fountain", "a.txt", "--droplets", "2"], &["decrypt-pool"], &["encrypt-pool"], &["encode", "none.txt"], &["encode", "a.txt", "-o", "a.dna"], &["decode", "a.txt", "--size", "5"],
        &["decode", "a.dna", "--size", "5", "-o", "pool/state.json"], &["bootstrap", "export", "a.fasta"], &["bootstrap", "inspect", "a.txt"], &["restore", "a.txt", "--out", "r"],
        &["restore", "lost.fasta", "--out", "r"], &["block", "info", "none.img"], &["block", "write", "d.img", "0", "none.txt"], &["block", "read", "d.img", "0", "-o", "x"],
        &["block", "create", "d.img", "--backend", "synthesis-array"], &["simulate", "none.txt"], &["simulate", "a.txt", "--profile", "morse"], &["cost", "none.txt"], &["parity", "none.txt"],
        &["reads", "none", "none"], &["shelf-life", "--stored", "none.txt"], &["shelf-life", "--medium", "paper"], &["bench", "none.txt"], &["benchmark", "none.txt"], &["check", "none.nsl"],
        &["check", "nothing.nsl"], &["explain", "none.nsl"], &["fmt", "none.nsl"], &["test", "none.nsl"], &["run", "nothing.nsl"], &["doc", "none.nsl"], &["new", "pool"], &["plan", "none.nsl"],
        &["package", "install", "none"], &["package", "verify", "none"], &["package", "inspect", "none"], &["hardware", "capabilities", "none"], &["hardware", "export", "p.nsl"],
        &["hardware", "export", "p.nsl", "--provider", "none"], &["hardware", "order", "p.nsl", "--vendor", "none", "-o", "x.csv"], &["hardware", "status", "none", "--config", "none"],
        &["agent", "juggle"], &["agent", "retrieve", "none.txt"], &["--pool-key", "k", "list"], &["--tenant", "..", "list"], &["--pool-dir", "nowhere", "list"], &["--pool-dir", "nowhere", "agent", "list files"],
        // Which the command line is refused for.
        &["store"], &["juggle"], &["capacity", "many"],
    ];
    let mut wrong = Vec::new();
    for args in failing {
        let place: &[&str] = if args.contains(&"--pool-dir") { &[] } else { &["--pool-dir", "pool"] };
        let out = nucle(&dir, &[&["--json"], place, args].concat());
        let (printed, said) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let value: Value = serde_json::from_str(&printed).unwrap_or_default();
        let message = value["error"]["message"].as_str().unwrap_or_default();
        // `check` and `test` have their errors as diagnostics.
        let has_why = !message.is_empty() || ["diagnostics", "compile_errors"].iter().any(|key| value[*key].as_array().is_some_and(|errors| !errors.is_empty()));
        if out.status.success() || value["ok"] != false || !has_why {
            wrong.push(format!("{args:?}: exit {:?}, {printed}{said}", out.status.code()));
        }
    }
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), failing.len(), wrong.join("\n"));

    // One that has more to say has it beside that.
    let restored: Value = serde_json::from_slice(&nucle(&dir, &["--json", "restore", "lost.fasta", "--out", "r", "--force"]).stdout).unwrap();
    assert!(restored["ok"] == false && restored["files"].as_array().unwrap().len() == 2, "{restored}");
    // A lock file that says something else of a package.
    let locked = nucle(&dir, &["--json", "package", "lock"]);
    assert!(locked.status.success());
    let lock = std::fs::read_to_string(dir.join("nucle.lock")).unwrap();
    let checksum = lock.split('"').find(|part| part.len() == 64).unwrap().to_string();
    std::fs::write(dir.join("nucle.lock"), lock.replace(&checksum, &"0".repeat(64))).unwrap();
    let out = nucle(&dir, &["--json", "package", "verify", "@nuclescript/presets"]);
    let verified: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!out.status.success() && verified["ok"] == false && verified["verified"] == false, "{verified}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().filter(|entry| entry.as_ref().unwrap().file_name() == "nowhere").count(), 0);
    let _ = source;
    std::fs::remove_dir_all(dir).unwrap();
}

/// A strand list of an earlier release has no checksums. One changed base gave
/// other bytes, and `decode` said "✓ Decoded".
#[test]
fn a_strand_list_without_a_checksum_is_not_said_to_be_right() {
    let dir = scratch("unchecked");
    assert!(nucle(&dir, &["encode", "a.txt", "-o", "a.dna"]).status.success());
    let written = std::fs::read_to_string(dir.join("a.dna")).unwrap();
    let is_checksum = |line: &&str| line.starts_with('>') || line.contains("SHA-256") || line.to_lowercase().contains("sha256");
    let older = written.lines().filter(|line| !is_checksum(line)).collect::<Vec<_>>().join("\n");
    let decode = |more: &[&str]| nucle(&dir, &[more, &["decode", "old.dna", "-s", "5", "-o", "back.txt"]].concat());
    // Every base in turn, until one gives other bytes.
    let bases: Vec<usize> = older.match_indices(|c| "ACGT".contains(c)).map(|(at, _)| at).filter(|&at| !older[..at].rsplit('\n').next().unwrap().starts_with('#')).collect();
    let mut texts = vec![older.clone()];
    texts.extend(bases.iter().flat_map(|&at| ["A", "C", "G", "T"].map(|base| format!("{}{base}{}", &older[..at], &older[at + 1..]))).filter(|text| *text != older));
    let mut given = std::collections::BTreeSet::new();
    for text in texts {
        std::fs::write(dir.join("old.dna"), text).unwrap();
        let _ = std::fs::remove_file(dir.join("back.txt"));
        let out = decode(&[]);
        if !out.status.success() {
            continue;
        }
        let (printed, said) = (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned());
        assert!(printed.contains("Decoded, not checked: this list has no checksum") && !printed.contains('✓') && printed.lines().count() == 1, "{printed}");
        assert!(printed.contains("back.txt") && printed.contains("5 bytes") && said.contains("Warning"), "{printed}{said}");
        given.insert(std::fs::read(dir.join("back.txt")).unwrap());
        if given.len() == 2 {
            break;
        }
    }
    assert_eq!(given.len(), 2, "no base gave other bytes");
    let out = decode(&["--json"]);
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.success() && answer["verified"] == false && answer["bytes"] == 5, "{answer}");
    // One with its checksums is what it was.
    let out = nucle(&dir, &["decode", "a.dna", "-s", "5", "-o", "back.txt"]);
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("✓ Decoded"));
    std::fs::remove_dir_all(dir).unwrap();
}
