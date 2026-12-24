//! `nucle benchmark` without a file runs on the fixtures of `docs/examples`
//! wherever it is started. Outside the repository it used to run on 19
//! bytes of placeholder text under each fixture's name, and print PASS.

use std::process::Command;

#[test]
fn the_benchmark_runs_on_the_same_files_everywhere() {
    let dir = std::env::temp_dir().join(format!("nucle_cli_benchmark_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).current_dir(&dir).args(["--json", "benchmark", "-p", "pristine"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let results: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/examples/fixtures");
    for name in ["small_text.txt", "archive.bin", "sample.fasta", "image.png"] {
        let size = std::fs::metadata(fixtures.join(name)).unwrap().len();
        let result = results.iter().find(|r| r["file"] == name).unwrap_or_else(|| panic!("{name} is missing: {results:?}"));
        assert_eq!((result["size_bytes"].as_u64(), result["recovery_ok"].as_bool()), (Some(size), Some(true)), "{name}");
    }
    assert_eq!(results.len(), 4);
    let _ = std::fs::remove_dir_all(&dir);
}
