//! What `nucle check` says about a program it accepts.

use std::process::Command;

const POOL: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\n";

/// The output of `nucle check` on `source`, and whether it succeeded.
fn check(name: &str, source: &str, json: bool) -> (String, bool) {
    let dir = std::env::temp_dir().join(format!("nucle-check-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("program.nsl");
    std::fs::write(&path, source).unwrap();
    let mut nucle = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    if json {
        nucle.arg("--json");
    }
    let out = nucle.arg("check").arg(&path).output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (String::from_utf8(out.stdout).unwrap(), out.status.success())
}

/// It used to print "OK (no errors or warnings)" for any program without an
/// error, whatever it had to warn about.
#[test]
fn check_prints_the_warnings_of_a_program_it_accepts() {
    let one = format!("{POOL}fn tidy() returns Void {{ }}\nif 1 < 2 {{\n    fn tidy() returns Void {{ }}\n}}\n");
    let (said, ok) = check("one", &one, false);
    assert!(ok, "{said}");
    assert!(said.contains("warning [E-FUNCTION-NESTED]") && said.contains("    fn tidy() returns Void { }"), "{said}");
    assert!(said.contains("Check status: OK (1 warning)"), "{said}");

    let two = format!("{POOL}store \"a.txt\" into archive\nstore \"b.txt\" into archive\n");
    let (said, ok) = check("two", &two, false);
    assert!(ok && said.matches("warning [").count() == 2 && said.contains("Check status: OK (2 warnings)"), "{said}");
    let (json, ok) = check("json", &two, true);
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(ok && report["ok"] == true && report["diagnostics"].as_array().unwrap().len() == 2, "{json}");
}

#[test]
fn check_says_so_when_there_is_nothing_to_warn_about() {
    let (said, ok) = check("none", POOL, false);
    assert!(ok);
    assert_eq!(said.trim(), "Check status: OK (no errors or warnings)");
}
