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
    Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(["hardware", "export", "p.nsl", "--confirm", "--force", "-o", "batch.json"]).current_dir(dir).output().unwrap()
}

/// The batch as `<kind> <file>`, sorted. A request names its file twice, and
/// both times in the same way.
fn batch(dir: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(dir.join("batch.json")).unwrap();
    let requests: serde_json::Value = serde_json::from_str(&text).unwrap();
    for request in requests.as_array().unwrap() {
        let detail = request["detail"].as_object().unwrap().values().next().unwrap();
        assert_eq!(detail["file_name"], request["target"], "{request}");
    }
    let mut batch: Vec<String> = requests.as_array().unwrap().iter().filter(|r| r["target"] != "archive header").map(|r| format!("{} {}", r["effect"].as_str().unwrap(), r["target"].as_str().unwrap())).collect();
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
    let program = "store \"a.txt\" into cold\nstore \"a.txt\" into hot\ndelete \"a.txt\" from hot confirm physical_key\n\
                   pipeline checked { encode \"b.txt\" using Hedges, store into cold, verify roundtrip }\n";
    for program in [program.to_string(), program.replace("store \"a.txt\" into hot", "let r: Result<DnaFile, Str> = store \"a.txt\" into hot")] {
        let out = export(&dir, &["a.txt", "b.txt"], &format!("{pools}{program}"));
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(batch(&dir), ["Destructive hot/a.txt", "Pure cold/b.txt", "Synthesis cold/a.txt", "Synthesis cold/b.txt"]);
    }
}

/// A batch file is for a lab to act on, so it holds the strands: the same as
/// an order sheet, each file's with its request.
#[test]
fn a_batch_file_holds_the_strands_to_make() {
    let dir = scratch("strands");
    let program = "pool spare: DnaPool { codec: Hedges, redundancy: 3x, profile: IDT }\nstore \"a.txt\" into cold\nstore \"b.txt\" into spare\n";
    let out = export(&dir, &["a.txt", "b.txt"], program);
    assert!(out.status.success(), "{}", stderr(&out));
    let read = || std::fs::read_to_string(dir.join("batch.json")).unwrap();
    let requests: serde_json::Value = serde_json::from_str(&read()).unwrap();
    let strands = |r: &serde_json::Value| r["detail"]["Synthesis"]["strands"].as_array().unwrap().len();
    let summary: Vec<_> = requests.as_array().unwrap().iter().map(|r| (r["target"].as_str().unwrap(), r["profile"].as_str().unwrap(), strands(r))).collect();
    // Two vendors, two tubes, a header for each and no two alike.
    assert_eq!(summary, [("cold/a.txt", "Twist", 4), ("spare/b.txt", "IDT", 4), ("archive header", "Twist", 6), ("archive header", "IDT", 7)]);
    let mut sequences = std::collections::HashSet::new();
    let all = requests.as_array().unwrap().iter().flat_map(|r| r["detail"]["Synthesis"]["strands"].as_array().unwrap());
    assert!(all.clone().all(|s| sequences.insert(s["sequence"].as_str().unwrap())));

    // Both tubes mixed still give both files back.
    let fasta: String = all.map(|s| format!(">{}\n{}\n", s["name"].as_str().unwrap(), s["sequence"].as_str().unwrap())).collect();
    std::fs::write(dir.join("mixture.fasta"), fasta).unwrap();
    let restored = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(["restore", "mixture.fasta", "--out", "restored"]).current_dir(&dir).output().unwrap();
    assert!(restored.status.success(), "{}{}", String::from_utf8_lossy(&restored.stdout), stderr(&restored));
    assert_eq!(std::fs::read_to_string(dir.join("restored/spare/b.txt")).unwrap(), "b.txt");

    // The same every time.
    let first = read();
    assert!(export(&dir, &["a.txt", "b.txt"], program).status.success());
    assert_eq!(read(), first);
}

/// Where the program cannot run, the batch still says what to do, and that it
/// does not say what to make.
#[test]
fn a_batch_without_strands_says_so() {
    let dir = scratch("nostrands");
    let out = export(&dir, &[], "store \"a.txt\" into cold\ndelete \"older.bin\" from cold confirm physical_key\n");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(batch(&dir), ["Destructive cold/older.bin", "Synthesis cold/a.txt"]);
    assert!(stderr(&out).contains("does not hold all of the strands"), "{}", stderr(&out));
}

/// A `synthesise` in a function gave an empty batch and no word.
#[test]
fn synthesis_that_is_not_in_the_batch_is_named() {
    let dir = scratch("synthesise");
    const MAKE: &str = "synthesise cold via Twist confirm hardware";
    let body = format!("{{\n    let n: Pool<Twist> = {MAKE}\n}}\n");
    let takes = "fn takes(p: Pool<Twist>) returns Void { }\n";
    for (program, line) in [
        (format!("fn f() returns Void {body}let x: Void = f()\n"), 3),
        (format!("let f: Fn() -> Void = fn() -> Void {body}let x: Void = f()\n"), 3),
        ("fn f(p: Pool<Twist>) returns Void {\n    let n: Pool<Twist> = synthesise p via Twist confirm hardware\n}\nlet x: Void = f(cold)\n".to_string(), 3),
        (format!("{takes}let x: Void = takes({MAKE})\n"), 3),
        (format!("let r: Result<Pool<Twist>, Str> = Ok({MAKE})\n"), 2),
        (format!("pool spare: DnaPool {{ codec: Hedges, redundancy: 3x, profile: IDT }}\nstore \"a.txt\" into spare\nfor f in files of spare {{\n    let n: Pool<Twist> = {MAKE}\n}}\n"), 5),
    ] {
        let out = export(&dir, &["a.txt"], &program);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(!batch(&dir).iter().any(|request| request.contains("cold")), "{program}");
        assert_eq!(stderr(&out).matches(&format!("the `synthesise` of 'cold' on line {line} is not in the batch")).count(), 1, "{}\n{program}", stderr(&out));
    }
    // One for a pool whose files are in the batch asks for nothing more.
    let out = export(&dir, &["a.txt"], &format!("fn f() returns Void {body}store \"a.txt\" into cold\nlet x: Void = f()\n"));
    assert_eq!(batch(&dir), ["Synthesis cold/a.txt"]);
    assert!(!stderr(&out).contains("is not in the batch"), "{}", stderr(&out));
    // One at the top level has a request.
    let out = export(&dir, &[], &format!("let n: Pool<Twist> = {MAKE}\n"));
    assert_eq!(batch(&dir), ["Synthesis n"]);
    assert!(!stderr(&out).contains("is not in the batch"), "{}", stderr(&out));
}

/// Nor was anything said of a `test`, which no order is made for, or of a
/// pipeline's check in a function.
#[test]
fn a_test_and_a_check_in_a_function_are_not_left_out_silently() {
    let dir = scratch("tests");
    for program in ["test \"t\" { store \"a.txt\" into cold }\n", "test \"t\" { let n: Pool<Twist> = synthesise cold via Twist confirm hardware }\nlet r: Result<DnaFile, Str> = store \"b.txt\" into cold\n"] {
        let out = export(&dir, &["a.txt", "b.txt"], program);
        assert!(stderr(&out).contains("what the test 't' stores, deletes or orders, which only `nucle test` does, is not in the batch"), "{}", stderr(&out));
    }
    let quiet = export(&dir, &[], "test \"t\" { assert 1 < 2 }\n");
    assert!(!stderr(&quiet).contains("the test"), "{}", stderr(&quiet));
    let out = export(&dir, &["a.txt"], "fn f() returns Void {\n    pipeline p { encode \"a.txt\" using Hedges, store into cold, verify roundtrip }\n}\nlet x: Void = f()\n");
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(batch(&dir), ["Pure cold/a.txt", "Synthesis cold/a.txt"]);
}

/// The file is made once however often the pipeline runs, and one check of it
/// is enough. A copy made after a delete is another.
#[test]
fn a_file_is_checked_once_for_each_time_it_is_made() {
    let dir = scratch("checks");
    let pipeline = "pipeline NAME { encode \"a.txt\" using Hedges, store into cold, verify roundtrip }\n";
    let (one, two) = (pipeline.replace("NAME", "one"), pipeline.replace("NAME", "two"));
    let delete = "delete \"a.txt\" from cold confirm physical_key\n";
    let f = format!("fn f() returns Void {{\n{one}}}\n");
    for (program, expected) in [
        (format!("{f}let x: Void = f()\nlet y: Void = f()\n"), vec!["Synthesis cold/a.txt", "Pure cold/a.txt"]),
        (format!("{one}{two}"), vec!["Synthesis cold/a.txt", "Pure cold/a.txt"]),
        (format!("{f}let x: Void = f()\n{delete}let y: Void = f()\n"), vec!["Destructive cold/a.txt", "Synthesis cold/a.txt", "Pure cold/a.txt"]),
        (format!("{one}{delete}{two}"), vec!["Destructive cold/a.txt", "Synthesis cold/a.txt", "Pure cold/a.txt"]),
    ] {
        let out = export(&dir, &["a.txt"], &program);
        assert!(out.status.success(), "{}", stderr(&out));
        let requests: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("batch.json")).unwrap()).unwrap();
        // In the order of the batch: a file is made before it is looked at.
        let asked: Vec<String> = requests.as_array().unwrap().iter().filter(|r| r["target"] != "archive header").map(|r| format!("{} {}", r["effect"].as_str().unwrap(), r["target"].as_str().unwrap())).collect();
        assert_eq!(asked, expected, "{program}");
    }
}

/// The batch asks for no copy to be made that is to be destroyed.
#[test]
fn a_file_that_is_deleted_again_is_named() {
    let dir = scratch("again");
    for delete in ["delete \"a.txt\" from cold confirm physical_key\n", "let gone: Result<Void, Str> = delete \"a.txt\" from cold confirm physical_key\n"] {
        let out = export(&dir, &["a.txt", "b.txt"], &format!("store \"a.txt\" into cold\nstore \"b.txt\" into cold\n{delete}"));
        assert_eq!(batch(&dir), ["Destructive cold/a.txt", "Synthesis cold/b.txt"]);
        let said = stderr(&out);
        assert!(said.contains("the program stores 'cold/a.txt' and deletes it again, so the batch asks for it to be destroyed and not to be made") && !said.contains("stores 'cold/b.txt'"), "{said}");
    }
    let out = export(&dir, &["a.txt"], "store \"a.txt\" into cold\ndelete \"a.txt\" from cold confirm physical_key\nstore \"a.txt\" into cold\n");
    assert!(!stderr(&out).contains("deletes it again"), "{}", stderr(&out));
}

/// An order sheet holds the strands of files, and says what else the program
/// asks for.
#[test]
fn an_order_sheet_names_what_it_does_not_hold() {
    let dir = scratch("sheet");
    let order = |program: &str| {
        std::fs::write(dir.join("a.txt"), "a.txt").unwrap();
        std::fs::write(dir.join("p.nsl"), format!("{POOL}{program}")).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_nucle-cli")).args(["hardware", "order", "p.nsl", "--vendor", "twist", "--out", "o.csv", "--force"]).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        stderr(&out)
    };
    let more = "pool spare: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\nstore \"a.txt\" into cold\nlet s: Pool<Twist> = synthesise spare via Twist confirm hardware\nlet m: Pool<Twist> = synthesise cold via Twist confirm hardware\nlet r: Pool<Illumina> = sequence cold via Illumina confirm hardware\ntest \"t\" { store \"a.txt\" into spare }\n";
    let said = order(more);
    assert!(said.contains("the `synthesise` of 'spare' on line 4 is not on the sheet: the pool holds no file"), "{said}");
    assert!(said.contains("the `sequence` of 'cold' on line 6 is left out") && said.contains("what the test 't' stores"), "{said}");
    assert!(!said.contains("the `synthesise` of 'cold'"), "{said}");
    let gone = order("store \"a.txt\" into cold\nstore \"p.nsl\" into cold\ndelete \"p.nsl\" from cold confirm physical_key\n");
    assert!(gone.contains("the program stores 'cold/p.nsl' and deletes it again, so it is not on the sheet"), "{gone}");
    let plain = order("store \"a.txt\" into cold\n");
    assert!(!plain.contains("not on the sheet") && !plain.contains("left out"), "{plain}");
}
