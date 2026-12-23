//! What a `nucle hardware export` batch asks for: the files a program
//! leaves stored, whichever way it stores them.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_export_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const POOL: &str = "pool cold: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n";

fn export(dir: &Path, files: &[&str], program: &str) -> Output {
    for file in files {
        std::fs::write(dir.join(file), file).unwrap();
    }
    std::fs::write(dir.join("p.nsl"), format!("{POOL}{program}")).unwrap();
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(["hardware", "export", "p.nsl", "--confirm", "-o", "batch.json"]).current_dir(dir).output().unwrap()
}

/// The batch as `<kind> <file>`, sorted.
fn batch(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("batch.json")).unwrap();
    let requests: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut batch: Vec<String> = requests.as_array().unwrap().iter().map(|r| format!("{} {}", r["effect"].as_str().unwrap(), r["target"].as_str().unwrap())).collect();
    batch.sort();
    batch
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn stores_in_functions_and_lets_are_in_the_batch() {
    let dir = scratch("hidden");
    let out = export(
        &dir,
        &["manifest.csv", "run1.csv", "run2.csv", "run3.csv", "run4.csv"],
        "fn save(name: File) returns Result<DnaFile, Str> { let r: Result<DnaFile, Str> = store name into cold }\n\
         store \"manifest.csv\" into cold\n\
         let one: Result<DnaFile, Str> = store \"run1.csv\" into cold\n\
         let two: Result<DnaFile, Str> = save(\"run2.csv\")\n\
         for name in [\"run3.csv\", \"run4.csv\"] { store name into cold }\n\
         delete \"run3.csv\" from cold confirm physical_key\n",
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(batch(&dir), ["Destructive cold/run3.csv", "Synthesis cold/manifest.csv", "Synthesis cold/run1.csv", "Synthesis cold/run2.csv", "Synthesis cold/run4.csv"]);
}

/// A program of plain statements is exported without its files at hand, as
/// before, but what it deletes is not made first.
#[test]
fn a_file_deleted_again_is_not_synthesized() {
    let dir = scratch("deleted");
    let out = export(
        &dir,
        &[],
        "store \"kept.bin\" into cold\nstore \"gone.bin\" into cold\ndelete \"gone.bin\" from cold confirm physical_key\n\
         delete \"older.bin\" from cold confirm physical_key\nif 1 < 2 { store \"taken.bin\" into cold } else { store \"untaken.bin\" into cold }\n",
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(batch(&dir), ["Destructive cold/gone.bin", "Destructive cold/older.bin", "Synthesis cold/kept.bin", "Synthesis cold/taken.bin"]);
}

#[test]
fn a_batch_that_cannot_be_known_is_not_exported() {
    let dir = scratch("unknown");
    let out = export(&dir, &[], "let one: Result<DnaFile, Str> = store \"missing.csv\" into cold\ndelete \"older.bin\" from cold confirm physical_key\n");
    assert!(!out.status.success());
    assert!(stderr(&out).contains("only a run of the program shows"), "{}", stderr(&out));
    assert!(!dir.join("batch.json").exists());
}

#[test]
fn a_store_that_fails_in_the_run_is_named() {
    let dir = scratch("failed");
    let out = export(&dir, &["a.csv"], "store \"a.csv\" into cold\nlet one: Result<DnaFile, Str> = store \"missing.csv\" into cold\n");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(batch(&dir), ["Synthesis cold/a.csv"]);
    assert!(stderr(&out).contains("missing.csv"), "{}", stderr(&out));
}

/// Sequencing asked for inside a function leaves nothing behind for a run to
/// find.
#[test]
fn sequencing_inside_a_function_is_not_left_out_silently() {
    let dir = scratch("sequencing");
    let out = export(
        &dir,
        &[],
        "fn read(source: Pool<Twist>) returns Pool<Illumina> { let reads: Pool<Illumina> = sequence source via Illumina confirm hardware }\n\
         let reads: Pool<Illumina> = read(cold)\n",
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("'reads'") && stderr(&out).contains("Sequencing"), "{}", stderr(&out));
}

/// Two pools can hold a file of one name; each request says which it is for.
#[test]
fn a_request_names_the_pool_its_file_is_in() {
    let dir = scratch("pools");
    let pools = "pool hot: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n";
    let program = "store \"a.txt\" into cold\nstore \"a.txt\" into hot\ndelete \"a.txt\" from hot confirm physical_key\n";
    for program in [program.to_string(), program.replace("store \"a.txt\" into hot", "let r: Result<DnaFile, Str> = store \"a.txt\" into hot")] {
        let out = export(&dir, &["a.txt"], &format!("{pools}{program}"));
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(batch(&dir), ["Destructive hot/a.txt", "Synthesis cold/a.txt"]);
    }
}
