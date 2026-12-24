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
