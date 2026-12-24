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
