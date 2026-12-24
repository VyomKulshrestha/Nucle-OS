//! `simulate store`: the program goes on with the noisy file, and the pool never
//! holds it. A file it really holds under that name stays what it was.

use nucle_lang::{compile, execute_program, take_simulated_files, ExecutionReport};
use nucle_vfs::syscall::NucleOS;
use std::path::{Path, PathBuf};

const POOLS: &str = "pool a: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\npool b: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";

struct Files(PathBuf);

impl Files {
    /// `large.bin`, which one read per strand and four parity strands a stripe
    /// do not bring back, and `small.txt`, which many reads do.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("nucle_simulated_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("large.bin"), (0..12_000u32).map(|i| (i * 31 % 251) as u8).collect::<Vec<_>>()).unwrap();
        std::fs::write(dir.join("small.txt"), b"thirty bytes, or not much more").unwrap();
        Files(dir)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(source: &str, dir: &Path) -> (NucleOS, Result<Vec<String>, String>) {
    let mut os = NucleOS::new(4);
    let ran = run_on(&mut os, source, dir).map(|report| report.steps);
    (os, ran)
}

fn run_on(os: &mut NucleOS, source: &str, dir: &Path) -> Result<ExecutionReport, String> {
    let mut plan = compile(&format!("{POOLS}{source}")).unwrap_or_else(|e| panic!("{e}\n{source}"));
    execute_program(os, &mut plan, dir)
}

const ONE_READ: &str = "simulate store \"large.bin\" into a { coverage: 1x }\n";

/// The noisy strands became the file's current version, so a `Pure` statement
/// took a stored file away.
#[test]
fn a_file_that_is_really_stored_outlives_a_simulated_store_of_it() {
    let files = Files::new("real");
    let large = std::fs::read(files.0.join("large.bin")).unwrap();
    let store = "store \"large.bin\" into a\n";
    let (mut os, ran) = run(&format!("{store}{ONE_READ}"), &files.0);
    assert!(ran.unwrap().iter().any(|step| step.contains("the pool keeps the file it really holds")));
    assert_eq!(os.dna_read("a/large.bin").unwrap(), large);
    assert_eq!(os.dna_stat().total_strands, run(store, &files.0).0.dna_stat().total_strands);
    // What the program goes on with is that file.
    let copy = format!("{store}let f: Result<DnaFile, Str> = simulate store \"large.bin\" into a {{ coverage: 1x }}\nfn copy(f: DnaFile) returns Result<DnaFile, Str> {{\n    let r: Result<DnaFile, Str> = store f into b\n}}\nlet g: Result<DnaFile, Str> = match f {{ Ok(x) => copy(x), Err(why) => Err(why) }}\n");
    let (mut os, ran) = run(&copy, &files.0);
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(os.dna_read("b/large.bin").unwrap(), large);
    // In a loop too, and in either order.
    let (mut os, ran) = run(&format!("for i in [\"1\", \"2\"] {{\n    {ONE_READ}    {store}    {ONE_READ}}}\n"), &files.0);
    assert!(ran.is_ok(), "{ran:?}");
    assert_eq!(os.dna_read("a/large.bin").unwrap(), large);
}

/// Without a real one, the program goes on with the simulated file.
#[test]
fn a_simulated_file_can_be_used_like_any_other() {
    let files = Files::new("used");
    let many = "simulate store \"small.txt\" into a { coverage: 10x }\n";
    let (mut os, ran) = run(&format!("{many}retrieve from a\nfor f in files of a {{\n    store f into b\n    delete f from a confirm physical_key\n}}\n"), &files.0);
    assert!(ran.unwrap().iter().any(|step| step.contains("1 match(es)")));
    assert_eq!(os.dna_read("b/small.txt").unwrap(), b"thirty bytes, or not much more");
    assert_eq!(os.dna_list("a/").len(), 0);
    // A real store of the file replaces it, and leaves no noisy version behind.
    let (mut os, ran) = run(&format!("{many}store \"small.txt\" into a\n"), &files.0);
    assert!(ran.unwrap().iter().any(|step| step.starts_with("✓ store into a: ") && step.contains("version=1")));
    assert_eq!(os.dna_history("a/small.txt").len(), 1);
    assert_eq!(os.dna_read("a/small.txt").unwrap(), b"thirty bytes, or not much more");
    // What did not come back cannot be stored on.
    let (_, ran) = run(&format!("{ONE_READ}for f in files of a {{\n    store f into b\n}}\n"), &files.0);
    assert!(ran.unwrap_err().contains("failed to read 'a/large.bin' back"));
}

/// The noisy strands went into the pool, and with them a primer pair and lines
/// in its log. A pool can be one that is kept.
#[test]
fn the_pool_never_holds_a_simulated_file() {
    let files = Files::new("never");
    let program = "simulate store \"small.txt\" into a { coverage: 10x }\nfn copy() returns Void {\n    for f in files of a {\n        simulate store f into b { coverage: 10x }\n    }\n}\nlet x: Void = copy()\nretrieve from b\n";
    let mut os = NucleOS::new(4);
    let report = run_on(&mut os, program, &files.0).unwrap();
    assert_eq!((os.dna_list("").len(), os.dna_stat().total_strands, os.primers_used(), report.changed), (0, 0, 0, false));
    assert_eq!(report.simulated, ["a/small.txt", "b/small.txt"]);
    let shown = report.to_string();
    assert_eq!(shown.trim_end().lines().last().unwrap(), "Only simulated, and not in the pool: a/small.txt, b/small.txt");
    let aside = take_simulated_files().unwrap();
    assert_eq!(aside.dna_list("").len(), 2);
    // Nothing is said of one that is gone, or really stored after all.
    let report = run_on(&mut os, &format!("{program}delete \"small.txt\" from a confirm physical_key\nstore \"small.txt\" into b\n"), &files.0).unwrap();
    assert!(report.changed && report.simulated.is_empty() && !report.to_string().contains("Only simulated"));
    assert_eq!(os.dna_list("").len(), 1);
}

/// A program that simulates a file and deletes it says nothing of a real one
/// that another run has left under its name.
#[test]
fn a_file_from_before_the_run_outlives_whatever_is_done_with_a_simulated_one() {
    let files = Files::new("before");
    let simulate = "let f: Result<DnaFile, Str> = simulate store \"small.txt\" into a { coverage: 10x }\n";
    let take = |act: &str| format!("{simulate}fn act(f: DnaFile) returns Void {{\n    {act}\n}}\nlet done: Void = match f {{ Ok(x) => act(x), Err(why) => act(\"nothing\") }}\n").replace("act(\"nothing\")", "quiet()") + "fn quiet() returns Void { }\n";
    for program in [
        "simulate store \"small.txt\" into a { coverage: 10x }\ndelete \"small.txt\" from a confirm physical_key\n".to_string(),
        take("delete f from a confirm physical_key"),
        take("simulate store f into b { coverage: 10x }"),
        format!("{simulate}retrieve from a\nfor f in files of a {{\n    simulate store f into b {{ coverage: 10x }}\n}}\n"),
    ] {
        let mut os = NucleOS::new(4);
        run_on(&mut os, "store \"large.bin\" into a\nstore \"small.txt\" into a\n", &files.0).unwrap();
        // The file the other run stored, with other contents.
        std::fs::write(files.0.join("small.txt"), b"something else since then").unwrap();
        let (strands, primers) = (os.dna_stat().total_strands, os.primers_used());
        let report = run_on(&mut os, &program, &files.0).unwrap();
        assert!(!report.changed, "{program}");
        assert_eq!((os.dna_stat().total_strands, os.primers_used()), (strands, primers), "{program}");
        std::fs::write(files.0.join("small.txt"), b"thirty bytes, or not much more").unwrap();
        assert_eq!(os.dna_read("a/small.txt").unwrap(), b"thirty bytes, or not much more", "{program}");
        assert_eq!(report.steps.iter().any(|step| step.contains("not the file the pool really holds")), program.contains("delete"), "{:?}", report.steps);
    }
    // One the run has really stored itself is what its name means.
    let mut os = NucleOS::new(4);
    let report = run_on(&mut os, "store \"small.txt\" into a\nsimulate store \"small.txt\" into a { coverage: 10x }\ndelete \"small.txt\" from a confirm physical_key\nretrieve from a\n", &files.0).unwrap();
    assert!(report.steps.iter().any(|step| step.contains("no matches")) && os.dna_list("").is_empty(), "{:?}", report.steps);
}

/// A real store of a file that a simulated one gave stores what came back from
/// the simulation, and nothing if it did not.
#[test]
fn a_real_store_of_a_simulated_file_stores_what_came_back() {
    let files = Files::new("onward");
    let onward = |file: &str, coverage: &str| {
        format!("let f: Result<DnaFile, Str> = simulate store \"{file}\" into a {{ coverage: {coverage} }}\nfn copy(f: DnaFile) returns Result<DnaFile, Str> {{\n    let r: Result<DnaFile, Str> = store f into b\n}}\nlet g: Result<DnaFile, Str> = match f {{ Ok(x) => copy(x), Err(why) => Err(why) }}\n")
    };
    let stored = |os: &mut NucleOS, program: &str| {
        let steps = run_on(os, program, &files.0).unwrap().steps;
        (os.dna_read("b/small.txt").or_else(|_| os.dna_read("b/large.bin")).ok(), steps)
    };
    let small = std::fs::read(files.0.join("small.txt")).unwrap();
    assert_eq!(stored(&mut NucleOS::new(4), &onward("small.txt", "10x")).0, Some(small));
    let (nothing, steps) = stored(&mut NucleOS::new(4), &onward("large.bin", "1x"));
    assert!(nothing.is_none() && steps.iter().any(|step| step.contains("✗ store into b: failed to read 'a/large.bin' back")), "{steps:?}");
    // The pool's own file of that name has other contents: it is not the one.
    let mut os = NucleOS::new(4);
    run_on(&mut os, "store \"large.bin\" into a\n", &files.0).unwrap();
    std::fs::write(files.0.join("large.bin"), vec![3u8; 12_000]).unwrap();
    let (nothing, _) = stored(&mut os, &onward("large.bin", "1x"));
    assert!(nothing.is_none());
    // With the same contents it is.
    let mut os = NucleOS::new(4);
    run_on(&mut os, "store \"large.bin\" into a\n", &files.0).unwrap();
    assert_eq!(stored(&mut os, &onward("large.bin", "1x")).0, Some(vec![3u8; 12_000]));
}

/// The run says how the simulation went.
#[test]
fn a_run_says_whether_a_simulated_file_came_back() {
    let files = Files::new("says");
    let after = |source: &str| {
        let steps = run(source, &files.0).1.unwrap();
        let at = steps.iter().position(|step| step.starts_with("✓ simulate store into a: ")).unwrap_or_else(|| panic!("{steps:?}"));
        steps[at + 1].clone()
    };
    let good = after("simulate store \"small.txt\" into a { coverage: 10x }\n");
    assert!(good.contains("10 reads per strand") && good.contains("'a/small.txt' came back") && good.contains("no real strand was written"), "{good}");
    for before in ["", "store \"large.bin\" into a\n"] {
        let bad = after(&format!("{before}{ONE_READ}"));
        assert!(bad.contains("1 read per strand") && bad.contains("'a/large.bin' did not come back") && bad.contains("missing") && bad.contains("no real strand was written"), "{bad}");
        assert_eq!(bad.contains("the pool keeps the file it really holds"), !before.is_empty(), "{bad}");
    }
}

/// `coverage: 100000x` did not come to an end, for a file of thirty bytes.
#[test]
fn a_simulated_store_makes_only_so_many_reads() {
    let files = Files::new("reads");
    let started = std::time::Instant::now();
    let (_, steps) = run("simulate store \"small.txt\" into a { coverage: 100000x }\n", &files.0);
    let steps = steps.unwrap().join("\n");
    assert!(steps.contains("simulated with 300 reads per strand (of the 100000 asked for: the simulator makes no more): 'a/small.txt' came back"), "{steps}");
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
    let high = |coverage: &str| {
        let report = nucle_lang::check_source(&format!("{POOLS}simulate store \"small.txt\" into a {{ coverage: {coverage} }}\nstore \"small.txt\" into a {{ coverage: 100000x }}\n"));
        report.diagnostics.into_iter().filter(|d| d.code == "E-STORE-COVERAGE-HIGH").map(|d| d.span.line).collect::<Vec<_>>()
    };
    assert_eq!((high("301x"), high("300x")), (vec![3], vec![]));
}
