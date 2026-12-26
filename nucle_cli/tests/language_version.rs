//! The NucleScript language version the CLI implements, as `--version` and
//! `check --json` report it.

use std::process::Command;

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

#[test]
fn the_cli_reports_the_language_version_it_implements() {
    let version = nucle().arg("--version").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&version.stdout).trim(), format!("nucle {} (NucleScript {})", env!("CARGO_PKG_VERSION"), nucle_lang::LANGUAGE_VERSION));
    assert_ne!(env!("CARGO_PKG_VERSION"), "0.1.0", "the release number, not the one that every release up to v0.1.99 had");

    let minimal = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("docs").join("examples").join("minimal.nsl");
    let out = nucle().args(["--json", "check"]).arg(&minimal).output().unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["language"], nucle_lang::LANGUAGE_VERSION);
}
