//! What a `nucle hardware order` sheet holds: the files a program has
//! stored when it ends, whichever way it stored them, and nothing else.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_contents_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const POOL: &str = "pool cold: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n";

/// Orders `program`, with a file for each of `files` beside it that holds
/// its own name three times.
fn order(dir: &Path, files: &[&str], program: &str, sheet: &str) -> Output {
    for file in files {
        std::fs::write(dir.join(file), format!("{file} {file} {file}\n")).unwrap();
    }
    std::fs::write(dir.join("p.nsl"), format!("{POOL}{program}")).unwrap();
    nucle().args(["hardware", "order"]).arg(dir.join("p.nsl")).args(["--vendor", "twist", "--out"]).arg(dir.join(sheet)).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The files the sheet's own header lists.
fn listed(sheet: &Path) -> Vec<String> {
    let out = nucle().arg("--json").args(["bootstrap", "inspect"]).arg(sheet).output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let header: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    header["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect()
}

/// The files whose strands are on the sheet, by the names of the oligos.
fn ordered(sheet: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(sheet).unwrap();
    let mut files: Vec<String> = text
        .lines()
        .filter_map(|l| l.strip_prefix('>'))
        .filter(|name| !name.starts_with("header_"))
        .map(|name| name.rsplit_once('_').unwrap().0.to_string())
        .collect();
    files.dedup();
    files.sort();
    files
}

#[test]
fn a_sheet_holds_what_the_program_leaves_stored() {
    let dir = scratch("survivors");
    let out = order(
        &dir,
        &["manifest.csv", "run1.csv", "run2.csv", "run3.csv"],
        "fn save(name: File) returns Result<DnaFile, Str> { let r: Result<DnaFile, Str> = store name into cold }\n\
         store \"manifest.csv\" into cold\n\
         let one: Result<DnaFile, Str> = store \"run1.csv\" into cold\n\
         let two: Result<DnaFile, Str> = save(\"run2.csv\")\n\
         store \"run3.csv\" into cold\n\
         delete \"run3.csv\" from cold confirm physical_key\n",
        "order.fasta",
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let sheet = dir.join("order.fasta");
    assert_eq!(listed(&sheet), ["cold/manifest.csv", "cold/run1.csv", "cold/run2.csv"]);
    assert_eq!(ordered(&sheet), ["cold_manifest.csv", "cold_run1.csv", "cold_run2.csv"]);
}

#[test]
fn closures_loops_and_pipelines_reach_the_sheet() {
    let dir = scratch("shapes");
    let out = order(
        &dir,
        &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"],
        "for name in [\"a.txt\", \"b.txt\"] { store name into cold }\n\
         let save: Fn() -> Void = fn() returns Void { store \"c.txt\" into cold }\n\
         let done: Void = save()\n\
         pipeline last { encode \"d.txt\" using Hedges, protect with redundancy 3x, store into cold }\n\
         pool attic: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n\
         store \"e.txt\" into attic\n\
         for f in files of attic { delete f from attic confirm physical_key }\n",
        "order.fasta",
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/a.txt", "cold/b.txt", "cold/c.txt", "cold/d.txt"]);
}

#[test]
fn a_file_stored_twice_is_ordered_once_and_the_older_one_is_named() {
    let dir = scratch("twice");
    let out = order(&dir, &["a.txt"], "store \"a.txt\" into cold\nstore \"a.txt\" into cold\n", "order.fasta");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let sheet = std::fs::read_to_string(dir.join("order.fasta")).unwrap();
    assert_eq!(sheet.lines().filter(|l| l.starts_with(">cold_a.txt_d0")).count(), 1);
    assert!(text(&out.stderr).contains("cold/a.txt was stored 2 times"), "{}", text(&out.stderr));
}

#[test]
fn a_store_that_failed_is_named() {
    let dir = scratch("failed");
    let out = order(&dir, &["a.txt"], "store \"a.txt\" into cold\nlet gone: Result<DnaFile, Str> = store \"missing.txt\" into cold\n", "order.fasta");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/a.txt"]);
    assert!(text(&out.stderr).contains("missing.txt"), "{}", text(&out.stderr));
}

#[test]
fn a_program_that_stops_writes_no_sheet() {
    let dir = scratch("stops");
    let out = order(&dir, &["a.txt"], "store \"a.txt\" into cold\ndelete \"other.txt\" from cold confirm physical_key\n", "order.fasta");
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("other.txt"), "{}", text(&out.stderr));
    assert!(!dir.join("order.fasta").exists());
}

/// A program written for the whole experiment decodes reads that do not
/// exist when the strands are ordered.
#[test]
fn reads_yet_to_come_do_not_stop_an_order() {
    let dir = scratch("reads");
    let out = order(&dir, &["a.txt"], "store \"a.txt\" into cold\ndecode reads \"reads.fastq\" against \"order.fasta\" { blind, expect recovery > 95% }\n", "order.fasta");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/a.txt"]);
    assert!(text(&out.stderr).contains("decode reads"), "{}", text(&out.stderr));
}

#[test]
fn one_program_gives_one_sheet() {
    let dir = scratch("same");
    let files = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt"];
    let program: String = files.iter().map(|f| format!("store \"{f}\" into cold\n")).collect();
    let mut sheets = (0..3).map(|i| {
        let out = order(&dir, &files, &program, &format!("order{i}.fasta"));
        assert!(out.status.success(), "{}", text(&out.stderr));
        std::fs::read_to_string(dir.join(format!("order{i}.fasta"))).unwrap()
    });
    let first = sheets.next().unwrap();
    assert!(sheets.all(|sheet| sheet == first), "three runs of one program gave different sheets");
}

/// Vendors take plain characters in an oligo's name, so different file names
/// can come out the same. They are kept apart, and nothing in a table can be
/// read as a formula.
#[test]
fn files_with_awkward_names_can_be_ordered_together() {
    let dir = scratch("names");
    let files = ["a b.txt", "a_b.txt", "données.csv", "=1+2.csv", "+x.csv", "@y.csv", "-z.csv"];
    let program: String = files.iter().map(|f| format!("store \"{f}\" into cold\n")).collect();
    let out = order(&dir, &files, &program, "order.csv");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let mut expected: Vec<String> = files.iter().map(|f| format!("cold/{f}")).collect();
    let mut listed = listed(&dir.join("order.csv"));
    expected.sort();
    listed.sort();
    assert_eq!(listed, expected);

    let sheet = std::fs::read_to_string(dir.join("order.csv")).unwrap();
    let mut names = std::collections::HashSet::new();
    for line in sheet.lines().skip(1) {
        let (name, sequence) = line.split_once(',').unwrap();
        assert!(names.insert(name), "{name} is there twice");
        assert!(name.starts_with(|c: char| c.is_ascii_alphanumeric()), "{name}");
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)), "{name}");
        assert!(sequence.chars().all(|c| "ACGT".contains(c)));
    }
}

/// One sheet is one order from one vendor, whatever vendors the program's
/// pools name.
#[test]
fn a_pool_declared_for_another_vendor_is_named() {
    let dir = scratch("vendor");
    let program = "pool spare: DnaPool { codec: Hedges, redundancy: 3x, profile: IDT }\nstore \"a.txt\" into cold\nstore \"a.txt\" into spare\n";
    let out = order(&dir, &["a.txt"], program, "order.fasta");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/a.txt", "spare/a.txt"]);
    assert!(text(&out.stderr).contains("pool 'spare' for IDT") && !text(&out.stderr).contains("'cold'"), "{}", text(&out.stderr));
}

/// A pool keeps a file's folders, so files of one base name are files of
/// their own, on the sheet and in what it says it holds.
#[test]
fn two_files_of_one_name_in_different_folders_are_both_ordered() {
    let dir = scratch("folders");
    for year in ["2025", "2026"] {
        std::fs::create_dir_all(dir.join(year)).unwrap();
        std::fs::write(dir.join(year).join("report.txt"), format!("the report of {year}")).unwrap();
    }
    let program = "store \"2025/report.txt\" into cold\nstore \"2026/report.txt\" into cold\n";
    std::fs::write(dir.join("p.nsl"), format!("{POOL}{program}")).unwrap();
    let out = nucle().args(["hardware", "order"]).arg(dir.join("p.nsl")).args(["--vendor", "twist", "--out"]).arg(dir.join("order.fasta")).output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/2025/report.txt", "cold/2026/report.txt"]);
    assert_eq!(ordered(&dir.join("order.fasta")), ["cold_2025_report.txt", "cold_2026_report.txt"]);
}

/// A real store after a simulated one is a real file: the noise of the
/// simulation is its own.
#[test]
fn a_simulated_store_before_a_real_one_does_not_spoil_the_sheet() {
    let dir = scratch("simulated");
    let program = "simulate store \"draft.txt\" into cold { coverage: 5x }\nstore \"final.txt\" into cold\n";
    let out = order(&dir, &["draft.txt", "final.txt"], program, "order.fasta");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(listed(&dir.join("order.fasta")), ["cold/final.txt"]);

    // One file both simulated and stored for real is ordered as it is stored.
    let both = order(&dir, &["a.txt"], "simulate store \"a.txt\" into cold { coverage: 5x }\nstore \"a.txt\" into cold\n", "both.fasta");
    assert!(both.status.success(), "{}", text(&both.stderr));
    assert_eq!(listed(&dir.join("both.fasta")), ["cold/a.txt"]);
    let sheet = std::fs::read_to_string(dir.join("both.fasta")).unwrap();
    let strands: Vec<&str> = sheet.lines().filter(|l| !l.starts_with('>')).collect();
    assert_eq!(strands.len(), strands.iter().collect::<std::collections::HashSet<_>>().len(), "a noisy copy reached the sheet");
    nucle().args(["restore", "both.fasta", "--out", "restored"]).current_dir(&dir).output().unwrap();
    assert_eq!(std::fs::read_to_string(dir.join("restored/cold/a.txt")).unwrap(), "a.txt a.txt a.txt\n");
}
