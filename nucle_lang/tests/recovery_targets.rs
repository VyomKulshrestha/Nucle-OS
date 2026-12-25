//! `expect recovery` on a store, and `protect ... for guarantee`: what a
//! program asks for is compared with what it does.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, check_source_in, compile, compile_in, execute_program};
use nucle_vfs::syscall::NucleOS;

const POOLS: &str = "pool lit: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool nano: DnaPool { codec: Ternary, redundancy: 4x, profile: Nanopore }
let reads: Pool<Nanopore, 5%> = simulate nano under Nanopore
let voted: Pool<Recovered> = consensus_vote(reads, coverage: 10x)
let clean: Pool<Illumina, 0.35%> = simulate lit under Illumina
let hardly: Pool<Recovered> = consensus_vote(clean, coverage: 2x)
let well: Pool<Recovered> = consensus_vote(clean, coverage: 10x)
";

/// The diagnostics with this code, which are all warnings.
fn warnings(source: &str, code: &str) -> Vec<String> {
    let found = check_source(&format!("{POOLS}{source}")).diagnostics;
    assert!(found.iter().all(|d| d.level == DiagnosticLevel::Warning), "{found:?}\n{source}");
    found.into_iter().filter(|d| d.code == code).map(|d| d.message).collect()
}

fn of_target(source: &str) -> Vec<String> {
    warnings(source, "E-STORE-UNSATISFIABLE-RECOVERY")
}

/// `expect recovery > 500%` was accepted in silence.
#[test]
fn no_recovery_is_above_all_of_the_file() {
    for target in ["100%", "100.5%", "500%"] {
        for store in ["store \"a.txt\" into lit", "simulate store \"a.txt\" into lit"] {
            let found = of_target(&format!("{store} {{ coverage: 10x, expect recovery > {target} }}\n"));
            assert!(matches!(&found[..], [one] if one.contains(target) && one.contains("never")), "{store} > {target}: {found:?}");
        }
        // Wherever the store goes.
        let found = of_target(&format!("fn put(p: Pool<Recovered>) returns Void {{\n    store \"a.txt\" into p {{ expect recovery > {target} }}\n}}\n"));
        assert_eq!(found.len(), 1, "{found:?}");
    }
}

/// Only Nanopore at 1x was warned of, and only above 99.5%. At one read per
/// strand every profile leaves some strands unread.
#[test]
fn a_target_the_channel_and_parity_cannot_reach_is_warned_of() {
    let store = |pool: &str, options: &str, target: &str| of_target(&format!("store \"a.txt\" into {pool} {{ {options}, expect recovery > {target} }}\n"));
    for (pool, options, target) in [("nano", "coverage: 1x", "99.9%"), ("nano", "coverage: 1x", "90%"), ("lit", "coverage: 1x", "99.9%"), ("lit", "coverage: 1x, redundancy: 6x", "99.9%")] {
        let found = store(pool, options, target);
        assert!(matches!(&found[..], [one] if one.contains(target) && one.contains("1x coverage") && one.contains("get no read") && (one.contains("for any file") || one.contains("so a smaller file can fall short too"))), "{pool} {options} {target}: {found:?}");
    }
    // Enough reads, or enough parity.
    for (pool, options, target) in [("nano", "coverage: 30x, redundancy: 60x", "99.9%"), ("lit", "coverage: 30x, redundancy: 60x", "99.9%"), ("nano", "coverage: 1x, redundancy: 250x", "99.9%")] {
        assert_eq!(store(pool, options, target), Vec::<String>::new(), "{pool} {options} {target}");
    }
    // One read per strand is what a store with 1x redundancy asks for.
    let thin = "pool thin: DnaPool { codec: Ternary, redundancy: 1x, profile: Twist }\nstore \"a.txt\" into thin { expect recovery > 99.9% }\n";
    assert_eq!(of_target(thin).len(), 1);
}

/// A pool that is passed can have more parity than the store asks for, so all
/// that is known is the least it gets, and its coverage only if it is written.
#[test]
fn a_pool_that_is_passed_is_held_to_what_is_known_of_it() {
    let put = |ty: &str, options: &str| of_target(&format!("fn put(p: {ty}) returns Void {{\n    store \"a.txt\" into p {{ {options}expect recovery > 99.9% }}\n}}\n"));
    let found = put("Pool<Nanopore>", "coverage: 1x, ");
    assert!(matches!(&found[..], [one] if one.contains("at least")), "{found:?}");
    assert_eq!(put("Pool<Nanopore>", ""), Vec::<String>::new());
    assert_eq!(put("Pool<Recovered>", "coverage: 1x, "), Vec::<String>::new());
    // A generic function's, at the call that says what pool it is.
    let generic = "fn put<P>(p: Pool<P>) returns Void {\n    store \"a.txt\" into p { coverage: 1x, expect recovery > 99.9% }\n}\n";
    assert_eq!(of_target(generic), Vec::<String>::new());
    let found = of_target(&format!("{generic}let x: Void = put(nano)\n"));
    assert!(matches!(&found[..], [one] if one.starts_with("in put<P = Nanopore>, line ")), "{found:?}");
}

fn unlikely(source: &str) -> Vec<String> {
    warnings(source, "E-STORE-UNLIKELY-RECOVERY")
}

/// A file is lost if one of its stripes is, and a full stripe more often than
/// the 42 strands of 1 KB. The warning took every file for one of 1 KB: at 10x
/// and 4 parity strands 21 of 100 files of 8 KB were lost, and nothing was said.
#[test]
fn how_large_the_file_is_decides_whether_it_comes_back() {
    let folder = std::env::temp_dir().join(format!("nucle-recovery-size-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("in")).unwrap();
    for (name, bytes) in [("small.bin", 1_000), ("large.bin", 8 * 1024), ("in/huge.bin", 300 * 1024)] {
        std::fs::write(folder.join(name), vec![7u8; bytes]).unwrap();
    }
    let unlikely = |source: &str| -> Vec<String> {
        let found = check_source_in(&format!("{POOLS}{source}"), Some(&folder)).diagnostics;
        found.into_iter().filter(|d| d.code == "E-STORE-UNLIKELY-RECOVERY").map(|d| d.message).collect()
    };
    let store = |file: &str, options: &str| unlikely(&format!("simulate store {file} into lit {{ coverage: 10x{options} }}\n"));
    let says = |found: &[String], what: &str| matches!(found, [one] if one.contains(what));

    assert_eq!(store("\"small.bin\"", ""), Vec::<String>::new());
    assert!(says(&store("\"large.bin\"", ""), "A file of its size, 8.0 KB, comes back about "), "{:?}", store("\"large.bin\"", ""));
    assert!(says(&store("\"in/huge.bin\"", ""), "300 KB"));
    // The parity it names is for that size.
    for file in ["\"large.bin\"", "\"in/huge.bin\""] {
        let parity: String = store(file, "")[0].split("`redundancy: ").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect();
        assert_eq!(store(file, &format!(", redundancy: {parity}x")), Vec::<String>::new());
    }
    // By another name, at the top and in a function.
    assert!(says(&unlikely("let big: File = \"large.bin\"\nsimulate store big into lit { coverage: 10x }\n"), "8.0 KB"));
    assert!(says(&unlikely("let big: File = \"large.bin\"\nlet plan: DnaFile = protect big for well\nsimulate store plan into lit { coverage: 10x }\n"), "8.0 KB"));
    assert!(says(&unlikely("fn f() returns Void {\n    let big: Str = \"large.bin\"\n    simulate store big into lit { coverage: 10x }\n}\n"), "8.0 KB"));

    // Where it cannot be seen, the warning says up to which size one comes back.
    let not_here = "The file is not here to see how large it is: up to about ";
    assert!(says(&store("\"gone.bin\"", ""), not_here));
    assert!(says(&unlikely("let big: Str = \"small.bin\"\nfn f(big: Str) returns Void { simulate store big into lit { coverage: 10x } }\n"), not_here));
    // Nor is it looked for outside of the program's folder by a path of its own.
    let whole = folder.join("large.bin").display().to_string().replace('\\', "/");
    assert!(says(&store(&format!("\"{whole}\""), ""), not_here));
    // A program that is in no folder.
    let nowhere = warnings("simulate store \"large.bin\" into lit { coverage: 10x }\n", "E-STORE-UNLIKELY-RECOVERY");
    assert!(says(&nowhere, not_here), "{nowhere:?}");

    // The run knows the file.
    let ran = |file: &str| {
        let mut plan = compile_in(&format!("{POOLS}simulate store \"{file}\" into lit {{ coverage: 10x }}\n"), Some(&folder)).unwrap();
        execute_program(&mut NucleOS::new(4), &mut plan, &folder).unwrap().steps.join("\n").contains("may not come back")
    };
    assert_eq!((ran("small.bin"), ran("large.bin")), (false, true));
    let _ = std::fs::remove_dir_all(&folder);
}

/// The least parity a store gets was written whatever the channel lost, and
/// nothing said that a file stored so often does not come back.
#[test]
fn a_store_that_is_not_expected_to_come_back_is_warned_of() {
    let found = unlikely("simulate store \"a.txt\" into nano { coverage: 10x }\n");
    assert!(matches!(&found[..], [one] if one.contains("10x coverage") && one.contains("6 parity strands a stripe") && one.contains("at 100 KB") && one.contains("`redundancy: ")), "{found:?}");
    assert_eq!(unlikely("store \"a.txt\" into lit { coverage: 4x }\n").len(), 1);
    // The parity it names is enough.
    let parity: String = found[0].split("`redundancy: ").nth(1).unwrap().chars().take_while(char::is_ascii_digit).collect();
    assert_eq!(unlikely(&format!("simulate store \"a.txt\" into nano {{ coverage: 10x, redundancy: {parity}x }}\n")), Vec::<String>::new());
    assert_eq!(unlikely("store \"a.txt\" into lit { coverage: 10x, redundancy: 16x }\n"), Vec::<String>::new());
    // A real store that does not say how often it is read is not judged by it.
    assert_eq!(unlikely("store \"a.txt\" into nano\n"), Vec::<String>::new());
}

/// A Fountain file has no use of its parity once a droplet is lost. The checker
/// said that no parity made up for the strands without a read, or nothing at
/// all, and the run the same. It says how many files came back that were counted.
#[test]
fn a_fountain_file_is_judged_by_files_that_were_counted() {
    let folder = std::env::temp_dir().join(format!("nucle-recovery-fountain-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("ten.bin"), vec![7u8; 10_000]).unwrap();
    let store = |profile: &str, options: &str| format!("pool drops: DnaPool {{ codec: Fountain, redundancy: 2x, profile: {profile} }}\nsimulate store \"ten.bin\" into drops {{ {options} }}\n");
    let found = |source: &str| -> Vec<String> {
        let found = check_source_in(source, Some(&folder)).diagnostics;
        found.into_iter().filter(|d| d.code.ends_with("-RECOVERY")).map(|d| d.message).collect()
    };
    // Few reads leave 3% of the strands without one, and parity would not help.
    assert_eq!(found(&store("Illumina", "coverage: 5x, expect recovery > 99%")), Vec::<String>::new());
    let warned = found(&store("Nanopore", "coverage: 10x, redundancy: 200x"));
    assert!(matches!(&warned[..], [one] if one.contains("came back when they were counted") && one.contains("of 20 of 10 KB") && one.contains("raise `coverage`")), "{warned:?}");
    assert!(!warned[0].contains("redundancy") && !warned[0].contains("% of the time"), "{warned:?}");

    // The files were counted from 2 reads a strand to 20. Below, no more come
    // back than at 2, and above, what is said is of 20.
    let warned = found(&store("Nanopore", "coverage: 1x, expect recovery > 99%"));
    assert!(matches!(&warned[..], [one] if one.contains("counted at 2x")), "{warned:?}");
    std::fs::write(folder.join("fifty.bin"), vec![7u8; 50_000]).unwrap();
    let warned = found(&store("Nanopore", "coverage: 100x").replace("ten.bin", "fifty.bin"));
    assert!(matches!(&warned[..], [one] if one.contains("counted at 20x") && !one.contains("at 100x coverage (")), "{warned:?}");

    let ran = |source: &str| {
        let mut plan = compile_in(source, Some(&folder)).unwrap();
        execute_program(&mut NucleOS::new(4), &mut plan, &folder).unwrap().steps.join("\n")
    };
    let steps = ran(&store("Nanopore", "coverage: 10x"));
    assert!(steps.contains("may not come back: it has 9.8 KB, and of Fountain files ") && steps.contains("came back when they were counted"), "{steps}");
    let steps = ran(&store("Illumina", "coverage: 5x, expect recovery > 99%"));
    assert!(!steps.contains("may not come back") && !steps.contains("is not met"), "{steps}");
    let _ = std::fs::remove_dir_all(&folder);
}

/// One warning for a store, not two.
#[test]
fn a_target_that_cannot_be_met_is_the_only_thing_said() {
    let source = "simulate store \"a.txt\" into nano { coverage: 1x, expect recovery > 99.9% }\n";
    assert_eq!((of_target(source).len(), unlikely(source).len()), (1, 0));
    // Reads of each strand there are, but not right ones.
    let source = "simulate store \"a.txt\" into nano { coverage: 10x, expect recovery > 90% }\n";
    assert_eq!((of_target(source).len(), unlikely(source).len()), (0, 1));
}

/// The run knows how many strands the file has, and says so there.
#[test]
fn a_run_says_when_a_file_is_too_large_for_its_target() {
    let dir = std::env::temp_dir().join(format!("nucle_recovery_targets_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("small.txt"), b"thirty bytes, or not much more").unwrap();
    std::fs::write(dir.join("large.txt"), vec![7u8; 12_000]).unwrap();
    let run = |file: &str, options: &str| {
        let source = format!("{POOLS}store \"{file}\" into nano {{ {options}, expect recovery > 99% }}\n");
        let report = execute_program(&mut NucleOS::new(3), &mut compile(&source).unwrap(), &dir).unwrap();
        report.steps.into_iter().filter(|step| step.contains("expect recovery")).collect::<Vec<_>>()
    };
    let found = run("large.txt", "coverage: 1x");
    assert!(matches!(&found[..], [one] if one.contains("large.txt") && one.contains("99%") && one.contains("1x coverage")), "{found:?}");
    assert_eq!(run("small.txt", "coverage: 1x, redundancy: 60x"), Vec::<String>::new());
    assert_eq!(run("large.txt", "coverage: 30x, redundancy: 60x"), Vec::<String>::new());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The guarantee in `protect data for guarantee` was compared with nothing.
#[test]
fn a_store_that_falls_short_of_its_guarantee_is_warned_of() {
    let unmet = |source: &str| warnings(source, "E-PROTECT-UNMET");
    let protect = "let plan: DnaFile = protect path for well\n";
    let file = "let path: File = \"a.txt\"\n";
    let found = unmet(&format!("{file}{protect}store plan into lit {{ coverage: 2x }}\n"));
    assert!(matches!(&found[..], [one] if one.contains("'plan'") && one.contains("0.01285%") && one.contains("0.3049%")), "{found:?}");
    // By another name, in a `let`, and in a function that sees both.
    assert_eq!(unmet(&format!("{file}{protect}let same: DnaFile = plan\nlet r: Result<DnaFile, Str> = store same into lit {{ coverage: 2x }}\n")).len(), 1);
    assert_eq!(unmet(&format!("fn keep(path: File) returns Void {{\n    {protect}    store plan into nano {{ coverage: 10x }}\n}}\n")).len(), 1);
    // Read as often as the guarantee was voted, or more.
    for store in ["store plan into lit { coverage: 10x }", "store plan into lit { coverage: 30x }", "store \"a.txt\" into lit { coverage: 2x }"] {
        assert_eq!(unmet(&format!("{file}{protect}{store}\n")), Vec::<String>::new(), "{store}");
    }
    assert_eq!(unmet(&format!("{file}let plan: DnaFile = protect path for hardly\nstore plan into lit {{ coverage: 2x }}\n")), Vec::<String>::new());
    // Where the guarantee, the pool or the reads are not known, there is
    // nothing to compare.
    assert_eq!(unmet(&format!("{file}{protect}store plan into lit\n")), Vec::<String>::new());
    assert_eq!(unmet("fn keep(path: File, g: Recovery, p: Pool<Recovered>) returns Void {\n    let plan: DnaFile = protect path for g\n    store plan into lit { coverage: 2x }\n    let other: DnaFile = protect path for well\n    store other into p { coverage: 2x }\n}\n"), Vec::<String>::new());
    // A name taken over by another value has no guarantee.
    assert_eq!(unmet(&format!("{file}{protect}fn keep(plan: File) returns Void {{\n    store plan into lit {{ coverage: 2x }}\n}}\n")), Vec::<String>::new());
}
