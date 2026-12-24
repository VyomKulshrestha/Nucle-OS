//! A program the checker accepts does what its source says when it runs:
//! every operation, in the order written, on the file and pool it names.
//!
//! Each test here is a program that once checked clean and then did
//! something else. `reference_model.rs` looks for more of them at random.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, run_tests, take_run_trace, Effect, Lexer, Parser};
use nucle_vfs::syscall::NucleOS;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

const POOLS: &str = "\
pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
let noisy: Pool<Illumina, 0.35%> = simulate hot under Illumina
";

/// A folder `prog` to run programs from, with every file these tests name
/// in it, each holding its own path; `../shared/report.txt` is beside it.
fn folder() -> PathBuf {
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("nucle_lang_run_{}_{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = root.join("prog");
    for file in ["a.txt", "b.txt", "c.txt", "keep", "genome", "report.txt", "2025/report.txt", "2026/report.txt", "../shared/report.txt"] {
        let path = base.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("the contents of {file}")).unwrap();
    }
    base
}

struct Run {
    os: NucleOS,
    /// `store hot/a.txt`, `simulate hot/a.txt` or `delete hot/a.txt` for
    /// each operation that reached the file system, in order.
    did: Vec<String>,
    outcome: Result<Vec<String>, String>,
}

impl Run {
    /// The names the pools hold at the end, sorted.
    fn holds(&self) -> Vec<String> {
        let mut names: Vec<String> = self.os.dna_list("").into_iter().map(|f| f.filename).collect();
        names.sort();
        names
    }
}

fn run_in(os: NucleOS, body: &str) -> Run {
    let source = format!("{POOLS}{body}");
    let mut plan = compile(&source).unwrap_or_else(|e| panic!("compile: {e}\n{source}"));
    let mut os = os;
    let outcome = execute_program(&mut os, &mut plan, &folder()).map(|report| report.steps);
    let did = take_run_trace()
        .effects
        .into_iter()
        .map(|e| {
            let verb = match e.effect {
                Effect::Destructive => "delete",
                Effect::Pure => "simulate",
                _ => "store",
            };
            format!("{verb} {}", e.target)
        })
        .collect();
    Run { os, did, outcome }
}

fn run(body: &str) -> Run {
    run_in(NucleOS::new(50), body)
}

fn diagnostics(body: &str, level: DiagnosticLevel) -> Vec<(String, String)> {
    check_source(&format!("{POOLS}{body}")).diagnostics.into_iter().filter(|d| d.level == level).map(|d| (d.code, d.message)).collect()
}

fn errors(body: &str) -> Vec<String> {
    diagnostics(body, DiagnosticLevel::Error).into_iter().map(|(code, _)| code).collect()
}

/// Warnings other than the one every real store gets.
fn warnings(body: &str) -> Vec<(String, String)> {
    diagnostics(body, DiagnosticLevel::Warning).into_iter().filter(|(code, _)| code != "E-STORE-SYNTHESIS-WITHOUT-SIMULATE").collect()
}

// `if` and `for` inside a closure.

const BRANCH_AND_LOOP: &str = "\
    for p in [hot, cold] { store \"a.txt\" into p }
    if noisy > 0.1 { store \"b.txt\" into hot } else { store \"c.txt\" into hot }
";

#[test]
fn if_and_for_run_in_a_closure_as_they_do_in_a_function() {
    let expected = ["store hot/a.txt", "store cold/a.txt", "store hot/b.txt"];
    let function = run(&format!("fn save() returns Void {{\n{BRANCH_AND_LOOP}}}\nlet x: Void = save()\n"));
    assert_eq!(function.did, expected);
    let closure = run(&format!("let save: Fn() -> Void = fn() -> Void {{\n{BRANCH_AND_LOOP}}}\nlet x: Void = save()\n"));
    assert_eq!(closure.did, expected);
}

/// The other places a closure literal is accepted: an argument, an enum's
/// payload, another closure's body, a function's body, and a list loop,
/// where each pass has its own copy of the literal.
#[test]
fn if_and_for_run_in_a_closure_wherever_it_is_written() {
    let twice = ["store hot/a.txt", "store cold/a.txt", "store hot/b.txt"];
    let argument = format!(
        "fn go(action: Fn() -> Void) returns Void {{ let x: Void = action() }}\n\
         let x: Void = go(fn() -> Void {{\n{BRANCH_AND_LOOP}}})\n"
    );
    assert_eq!(run(&argument).did, twice);
    let payload = format!(
        "enum Task {{ Run(Fn() -> Void) }}\nlet task: Task = Task::Run(fn() -> Void {{\n{BRANCH_AND_LOOP}}})\n\
         let x: Void = match task {{ Run(step) => step() }}\n"
    );
    assert_eq!(run(&payload).did, twice);
    let nested = format!(
        "fn outer() returns Void {{\n  let c: Fn() -> Void = fn() -> Void {{\n    let inner: Fn() -> Void = fn() -> Void {{\n{BRANCH_AND_LOOP}}}\n    let x: Void = inner()\n  }}\n  let x: Void = c()\n}}\n\
         let x: Void = outer()\n"
    );
    assert_eq!(run(&nested).did, twice);
    let unrolled = "for f in [\"a.txt\", \"b.txt\"] {\n  let c: Fn() -> Void = fn() -> Void { if noisy > 0.1 { store f into hot } }\n  let x: Void = c()\n}\n";
    assert_eq!(run(unrolled).did, ["store hot/a.txt", "store hot/b.txt"]);
}

/// `nucle test` runs a block's closures the same way.
#[test]
fn if_and_for_run_in_a_closure_in_a_test_block() {
    let source = format!("{POOLS}test \"t\" {{\n  let c: Fn() -> Void = fn() -> Void {{ if noisy > 0.1 {{ store \"missing.txt\" into hot }} }}\n  let x: Void = c()\n}}\n");
    let program = Parser::new(Lexer::new(&source).tokenize().unwrap()).parse_program().unwrap();
    let report = run_tests(&program, &folder());
    assert!(report.compile_errors.is_empty(), "{:?}", report.compile_errors);
    assert!(!report.results[0].passed, "the store of a file that is not there never ran");
}

/// The name a closure is called through is the caller's, and says nothing
/// about what the closure's body means by it.
#[test]
fn a_closure_passed_to_a_parameter_keeps_its_own_names() {
    // Both functions call their parameter `action`.
    let forwarded = "\
fn go(action: Fn() -> Void) returns Void { let x: Void = action() }
fn wrap(action: Fn() -> Void) returns Void {
    let x: Void = go(fn() -> Void {
        store \"b.txt\" into hot
        let y: Void = action()
    })
}
let x: Void = wrap(fn() -> Void { store \"a.txt\" into hot })
";
    let r = run(forwarded);
    assert_eq!(r.did, ["store hot/b.txt", "store hot/a.txt"], "{:?}", r.outcome);
    // One that calls itself still can, by its own name, from anywhere.
    let recursive = "\
enum Left { One(Str), None }
fn go(action: Fn(Left) -> Void) returns Void { let x: Void = action(Left::One(\"a.txt\")) }
let again: Fn(Left) -> Void = fn(left: Left) -> Void {
    let r: Void = match left { One(file) => again(Left::None), None => done() }
    store \"a.txt\" into hot
}
fn done() returns Void { store \"b.txt\" into hot }
let alias: Fn(Left) -> Void = again
let x: Void = go(again)
let y: Void = alias(Left::None)
";
    let r = run(recursive);
    assert_eq!(r.did, ["store hot/b.txt", "store hot/a.txt", "store hot/a.txt", "store hot/b.txt", "store hot/a.txt"], "{:?}", r.outcome);
}

// Order.

#[test]
fn an_operation_keeps_its_place_after_a_pipeline_that_stores_nothing() {
    let r = run(
        "store \"a.txt\" into hot\n\
         pipeline check_only { encode \"b.txt\" using Ternary, verify roundtrip }\n\
         let gone: Result<Void, Str> = delete \"a.txt\" from hot confirm physical_key\n\
         store \"a.txt\" into hot\n",
    );
    assert_eq!(r.did, ["store hot/a.txt", "delete hot/a.txt", "store hot/a.txt"]);
    assert_eq!(r.holds(), ["hot/a.txt"]);
}

// Pipelines.

#[test]
fn a_pipeline_runs_every_store_and_verifies_each() {
    let r = run(
        "pipeline both {\n\
             encode \"a.txt\" using Ternary, protect with redundancy 4x, store into hot,\n\
             encode \"b.txt\" using YinYang, protect with redundancy 6x, store into cold,\n\
             verify roundtrip\n\
         }\n",
    );
    assert_eq!(r.did, ["store hot/a.txt", "store cold/b.txt"]);
    let (a, b) = (r.os.catalog.get_by_name("hot/a.txt").unwrap(), r.os.catalog.get_by_name("cold/b.txt").unwrap());
    assert_eq!((a.rs_parity_per_stripe, a.codec.as_str()), (4, "ternary-rotating-cipher"));
    assert_eq!((b.rs_parity_per_stripe, b.codec.as_str()), (6, "yin-yang"));
    let steps = r.outcome.unwrap();
    let verified: Vec<&String> = steps.iter().filter(|s| s.starts_with("✓ verify roundtrip")).collect();
    assert_eq!(verified.len(), 2, "{steps:?}");
}

/// One encoded file can go into several pools.
#[test]
fn a_pipeline_stores_one_encoded_file_into_each_pool_it_names() {
    let r = run("pipeline copies { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into hot, store into cold }\n");
    assert_eq!(r.did, ["store hot/a.txt", "store cold/a.txt"]);
}

/// A step written after the store it applies to still applies when nothing
/// before the store set it, which is the order 1.0 accepted.
#[test]
fn a_pipelines_only_encode_protect_and_verify_apply_in_any_order() {
    for steps in [
        "encode \"a.txt\" using YinYang, protect with redundancy 6x, store into hot, verify roundtrip",
        "store into hot, verify roundtrip, protect with redundancy 6x, encode \"a.txt\" using YinYang",
        "verify roundtrip, protect with redundancy 6x, encode \"a.txt\" using YinYang, store into hot",
    ] {
        let r = run(&format!("pipeline any_order {{ {steps} }}\n"));
        assert_eq!(r.did, ["store hot/a.txt"], "{steps}");
        let file = r.os.catalog.get_by_name("hot/a.txt").unwrap();
        assert_eq!((file.rs_parity_per_stripe, file.codec.as_str()), (6, "yin-yang"), "{steps}");
        assert!(r.outcome.unwrap().iter().any(|s| s.starts_with("✓ verify roundtrip: 'hot/a.txt'")), "{steps}");
    }
}

/// A pipeline names pools the way a store does: a parameter or a loop
/// variable as well as a declared pool, and the nearest one of that name.
#[test]
fn a_pipeline_stores_into_the_pool_its_name_means_there() {
    let pipeline = |pool: &str| format!("pipeline p {{ encode \"a.txt\" using Ternary, protect with redundancy 4x, store into {pool} }}");
    assert_eq!(run(&format!("fn f(target: Pool<Illumina>) returns Void {{ {} }}\nlet x: Void = f(cold)\n", pipeline("target"))).did, ["store cold/a.txt"]);
    assert_eq!(run(&format!("fn f(hot: Pool<Illumina>) returns Void {{ {} }}\nlet x: Void = f(cold)\n", pipeline("hot"))).did, ["store cold/a.txt"]);
    assert_eq!(run(&format!("for hot in [cold, hot] {{ {} }}\n", pipeline("hot"))).did, ["store cold/a.txt", "store hot/a.txt"]);
    assert_eq!(errors(&pipeline("nowhere")), ["E-PIPELINE-POOL-UNDECLARED"]);
}

#[test]
fn a_pipeline_inside_a_function_or_closure_runs() {
    let pipeline = "pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into hot }";
    assert_eq!(run(&format!("fn f() returns Void {{ {pipeline} }}\nlet x: Void = f()\n")).did, ["store hot/a.txt"]);
    assert_eq!(run(&format!("let c: Fn() -> Void = fn() -> Void {{ {pipeline} }}\nlet x: Void = c()\n")).did, ["store hot/a.txt"]);
}

// Quoted and unquoted names.

#[test]
fn a_quoted_name_is_never_a_variable() {
    let in_loop = run("store \"a.txt\" into hot\nstore \"keep\" into hot\nfor keep in [\"a.txt\"] { delete \"keep\" from hot confirm physical_key }\n");
    assert_eq!(in_loop.did, ["store hot/a.txt", "store hot/keep", "delete hot/keep"]);
    let in_function = run("fn put(genome: File) returns Void {\n  store \"genome\" into hot\n  let r: Result<DnaFile, Str> = store \"genome\" into cold\n}\nlet x: Void = put(\"a.txt\")\n");
    assert_eq!(in_function.did, ["store hot/genome", "store cold/genome"]);
    let in_expression = run("for keep in [\"a.txt\"] { let r: Result<DnaFile, Str> = store \"keep\" into hot }\n");
    assert_eq!(in_expression.did, ["store hot/keep"]);
}

/// A name a loop's body gives to something else is that thing in there.
#[test]
fn a_name_that_hides_a_loop_variable_is_not_the_loop_variable() {
    let hidden = "\
fn f() returns Void {
    for keep in [\"a.txt\"] {
        let by_parameter: Fn(File) -> Void = fn(keep: File) -> Void { store keep into hot }
        let x: Void = by_parameter(\"b.txt\")
        store keep into hot
        let keep: File = \"c.txt\"
        store keep into hot
    }
}
let x: Void = f()
";
    assert_eq!(run(hidden).did, ["store hot/b.txt", "store hot/a.txt", "store hot/c.txt"]);
    let by_pattern = "\
enum Job { Put(Str) }
fn put(job: Job) returns Void {
    for keep in [\"a.txt\"] {
        let r: Result<DnaFile, Str> = match job { Put(keep) => store keep into hot }
    }
}
let x: Void = put(Job::Put(\"b.txt\"))
";
    assert_eq!(run(by_pattern).did, ["store hot/b.txt"]);
}

/// Programs written for 1.0 do this, so it still works, with a warning that
/// quoting the name removes.
#[test]
fn an_unquoted_name_that_is_no_variable_is_a_file_of_that_name_and_warned_about() {
    assert_eq!(run("store genome into hot\ndelete genome from hot confirm physical_key\n").did, ["store hot/genome", "delete hot/genome"]);
    let found = warnings("store genome into hot\ndelete genome from hot confirm physical_key\n");
    assert_eq!(found.iter().map(|(code, _)| code.as_str()).collect::<Vec<_>>(), ["E-FILE-NAME-UNDECLARED", "E-FILE-NAME-UNDECLARED"], "{found:?}");
    assert!(warnings("store \"genome\" into hot\n").is_empty());
}

#[test]
fn a_misspelt_file_variable_is_warned_about_with_the_name_it_resembles() {
    let found = warnings("fn put(genome: File) returns Void {\n  store genmoe into hot\n}\nlet x: Void = put(\"a.txt\")\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "E-FILE-NAME-UNDECLARED");
    assert!(found[0].1.contains("did you mean 'genome'?"), "{found:?}");
}

/// Every way a name can hold a file, none of which is worth a warning; and
/// two names that exist but hold none here.
#[test]
fn only_names_that_hold_no_file_are_warned_about() {
    let fine = "\
enum Job { Put(Str), Skip }
let top: File = \"a.txt\"
store top into hot
let c: Fn(File) -> Void = fn(given: File) -> Void { store given into hot  store top into cold }
fn put(given: File, job: Job) returns Result<DnaFile, Str> {
    let saved: DnaFile = (store given into hot)?
    let second: Result<DnaFile, Str> = match job { Put(name) => store name into hot, Skip => store saved into cold }
    let third: DnaFile = match second { Ok(file) => (store file into cold)?, Err(why) => (store given into cold)? }
}
for f in [\"a.txt\", top] { store f into hot }
for f in files of hot { delete f from hot confirm physical_key }
test \"names\" { store top into hot }
";
    assert_eq!(errors(fine), Vec::<String>::new());
    assert_eq!(warnings(fine), Vec::new());
    // A function starts without the program's own variables, and a Result
    // is not a file until it is unwrapped.
    let hidden = "let top: File = \"a.txt\"\nfn put() returns Void { store top into hot }\n";
    assert_eq!(warnings(hidden).len(), 1, "{:?}", warnings(hidden));
    let wrapped = "let r: Result<DnaFile, Str> = store \"a.txt\" into hot\nstore r into cold\n";
    assert_eq!(warnings(wrapped).len(), 1, "{:?}", warnings(wrapped));
}

// Variables that hold a file.

#[test]
fn a_top_level_file_variable_names_its_file() {
    let r = run("let name: File = \"a.txt\"\nlet again: File = name\nstore name into hot\nstore again into cold\ndelete name from hot confirm physical_key\n");
    assert_eq!(r.did, ["store hot/a.txt", "store cold/a.txt", "delete hot/a.txt"]);
}

#[test]
fn a_stored_file_is_stored_and_deleted_through_its_variable() {
    let mut r = run(
        "fn copy() returns Result<DnaFile, Str> {\n\
             let saved: DnaFile = (store \"a.txt\" into hot)?\n\
             let second: DnaFile = (store saved into cold)?\n\
             let gone: Void = (delete saved from hot confirm physical_key)?\n\
             let last: DnaFile = (store second into hot)?\n\
         }\n\
         let r: Result<DnaFile, Str> = copy()\n",
    );
    assert_eq!(r.did, ["store hot/a.txt", "store cold/a.txt", "delete hot/a.txt", "store hot/a.txt"]);
    for path in ["hot/a.txt", "cold/a.txt"] {
        assert_eq!(r.os.dna_read(path).unwrap(), b"the contents of a.txt", "{path}");
    }
}

/// The copy comes out of the pool, so it fails once the file has left it.
#[test]
fn a_deleted_files_variable_cannot_be_stored_again() {
    let r = run(
        "fn f() returns Result<DnaFile, Str> {\n\
             let saved: DnaFile = (store \"a.txt\" into hot)?\n\
             let gone: Void = (delete saved from hot confirm physical_key)?\n\
             let again: DnaFile = (store saved into cold)?\n\
         }\n\
         let r: Result<DnaFile, Str> = f()\n",
    );
    assert_eq!(r.did, ["store hot/a.txt", "delete hot/a.txt"]);
    assert!(r.outcome.unwrap().iter().any(|s| s.starts_with("✗ store into cold") && s.contains("hot/a.txt")));
}

/// A loop over a pool's files hands each one over as the pool holds it,
/// whatever folder it came from.
#[test]
fn a_file_from_a_loop_over_a_pool_can_be_copied_and_deleted() {
    let r = run("store \"../shared/report.txt\" into hot\nstore \"2025/report.txt\" into hot\nfor f in files of hot {\n  store f into cold\n  delete f from hot confirm physical_key\n}\n");
    assert!(r.outcome.is_ok(), "{:?}", r.outcome);
    let holds = r.holds();
    assert_eq!(holds.len(), 2, "{holds:?}");
    assert!(holds.iter().all(|name| name.starts_with("cold/") && name.ends_with("/report.txt")), "{holds:?}");
}

// Noise.

/// How many strands `files` holds of `name`, and how many it would with one
/// clean copy of each.
fn strands(files: &NucleOS, name: &str) -> (usize, usize) {
    let file = files.catalog.get_by_name(name).unwrap_or_else(|| panic!("{name} is not stored"));
    (files.pool.get_file_strands(&file.file_id).len(), file.total_strands())
}

#[test]
fn noise_ends_with_the_simulated_store_that_asked_for_it() {
    let r = run(
        "simulate store \"a.txt\" into hot { coverage: 5x }\nstore \"b.txt\" into hot\n\
         let s: Result<DnaFile, Str> = simulate store \"a.txt\" into cold { coverage: 5x }\nlet t: Result<DnaFile, Str> = store \"b.txt\" into cold\n",
    );
    let simulated = nucle_lang::take_simulated_files().unwrap();
    for pool in ["hot", "cold"] {
        let (held, clean) = strands(&simulated, &format!("{pool}/a.txt"));
        assert!(held > clean, "{pool}: the simulated store wrote {held} strands of {clean}");
        let (held, clean) = strands(&r.os, &format!("{pool}/b.txt"));
        assert_eq!(held, clean, "{pool}: the real store is noisy");
    }
    assert!(!r.os.simulate_noise);
}

// Functions whose value is not a `Result`.

#[test]
fn a_function_runs_whatever_it_returns() {
    let r = run(
        "fn name_it() returns File {\n  store \"a.txt\" into hot\n  let f: File = \"b.txt\"\n}\n\
         fn pick(target: Pool<Illumina>) returns Pool<Illumina> {\n  store \"c.txt\" into target\n  let same: Pool<Illumina> = target\n}\n\
         let name: File = name_it()\nstore name into cold\nlet where_to: Pool<Illumina> = pick(hot)\nstore \"keep\" into where_to\n\
         let found: Void = retrieve from hot where { name = \"a.txt\" }\n",
    );
    assert_eq!(r.did, ["store hot/a.txt", "store cold/b.txt", "store hot/c.txt", "store hot/keep"]);
    assert!(r.outcome.unwrap().iter().any(|s| s.starts_with("✓ retrieve from hot")));
}

// Names inside a pool.

#[test]
fn files_with_one_base_name_do_not_overwrite_each_other() {
    let mut r = run("store \"2025/report.txt\" into hot\nstore \"2026/report.txt\" into hot\nstore \"report.txt\" into hot\nstore \"../shared/report.txt\" into hot\n");
    let holds = r.holds();
    assert_eq!(holds.len(), 4, "{holds:?}");
    for name in &holds {
        assert_eq!(r.os.catalog.get_by_name(name).unwrap().version, 1, "{name}");
    }
    assert_eq!(r.os.dna_read("hot/2025/report.txt").unwrap(), b"the contents of 2025/report.txt");
    assert_eq!(r.os.dna_read("hot/2026/report.txt").unwrap(), b"the contents of 2026/report.txt");
    assert_eq!(r.os.dna_read("hot/report.txt").unwrap(), b"the contents of report.txt");
}

#[test]
fn a_file_is_deleted_by_the_path_it_was_stored_by() {
    let r = run(
        "store \"2025/report.txt\" into hot\nstore \"../shared/report.txt\" into hot\nstore \"report.txt\" into hot\n\
         delete \"./2025/report.txt\" from hot confirm physical_key\ndelete \"../shared/report.txt\" from hot confirm physical_key\n",
    );
    assert!(r.outcome.is_ok(), "{:?}", r.outcome);
    assert_eq!(r.holds(), ["hot/report.txt"]);
}

/// 1.0 kept the base name alone, so its programs delete by it. That still
/// works while it can only mean one file.
#[test]
fn a_base_name_alone_still_finds_the_one_file_that_has_it() {
    let one = run("store \"2025/report.txt\" into hot\ndelete \"report.txt\" from hot confirm physical_key\n");
    assert!(one.outcome.is_ok(), "{:?}", one.outcome);
    assert_eq!(one.holds(), Vec::<String>::new());

    let two = run("store \"2025/report.txt\" into hot\nstore \"2026/report.txt\" into hot\ndelete \"report.txt\" from hot confirm physical_key\n");
    let message = two.outcome.as_ref().unwrap_err();
    assert!(message.contains("hot/2025/report.txt") && message.contains("hot/2026/report.txt"), "{message}");
    assert_eq!(two.holds().len(), 2);

    // The program stored a file of exactly that name, so the name means it,
    // even after it is gone.
    let twice = run("store \"2025/report.txt\" into hot\nstore \"report.txt\" into hot\ndelete \"report.txt\" from hot confirm physical_key\ndelete \"report.txt\" from hot confirm physical_key\n");
    assert!(twice.outcome.is_err());
    assert_eq!(twice.holds(), ["hot/2025/report.txt"]);
}

/// A pool written before names kept their folders holds `hot/report.txt`.
/// It is found by that name, and never taken for `2025/report.txt`.
#[test]
fn a_file_an_earlier_version_stored_is_found_by_its_old_name() {
    let old_pool = || {
        let mut os = NucleOS::new(50);
        os.dna_write("hot/report.txt", b"stored long ago", 4).unwrap();
        os
    };
    let by_name = run_in(old_pool(), "delete \"report.txt\" from hot confirm physical_key\n");
    assert!(by_name.outcome.is_ok(), "{:?}", by_name.outcome);
    assert_eq!(by_name.holds(), Vec::<String>::new());

    let mut by_path = run_in(old_pool(), "delete \"2025/report.txt\" from hot confirm physical_key\n");
    let message = by_path.outcome.as_ref().unwrap_err();
    assert!(message.contains("hot/report.txt"), "the message does not name the file that is there: {message}");
    assert_eq!(by_path.os.dna_read("hot/report.txt").unwrap(), b"stored long ago");

    let mut copied = run_in(old_pool(), "for f in files of hot { store f into cold }\nstore \"2025/report.txt\" into hot\n");
    assert_eq!(copied.holds(), ["cold/report.txt", "hot/2025/report.txt", "hot/report.txt"]);
    assert_eq!(copied.os.dna_read("cold/report.txt").unwrap(), b"stored long ago");
}

// Programs that could never work.

#[test]
fn calling_a_function_declared_inside_another_is_rejected() {
    let nested = "fn outer() returns Void {\n  fn inner() returns Void { store \"a.txt\" into hot }\n  let x: Void = inner()\n}\nlet y: Void = outer()\n";
    let found = diagnostics(nested, DiagnosticLevel::Error);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "E-FUNCTION-UNDECLARED");
    assert!(found[0].1.contains("top level"), "{found:?}");
    let in_closure = "let c: Fn() -> Void = fn() -> Void {\n  fn inner() returns Void { store \"a.txt\" into hot }\n  let x: Void = inner()\n}\n";
    assert_eq!(errors(in_closure), ["E-FUNCTION-UNDECLARED"]);
    // Declared and never called, it did no harm, so it is only a warning.
    let unused = "fn outer() returns Void {\n  fn inner() returns Void { store \"a.txt\" into hot }\n  store \"b.txt\" into hot\n}\nlet y: Void = outer()\n";
    assert_eq!(errors(unused), Vec::<String>::new());
    assert_eq!(warnings(unused).iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>(), ["E-FUNCTION-NESTED"]);
    assert_eq!(run(unused).did, ["store hot/b.txt"]);
    // A `test` block is a program of its own, where one works.
    assert_eq!(errors("test \"t\" {\n  fn inner() returns Void { store \"a.txt\" into hot }\n  let x: Void = inner()\n}\n"), Vec::<String>::new());
}

/// A delete from a pool that exists only while checking never finds its file.
#[test]
fn a_delete_from_a_simulated_pool_is_rejected() {
    let wipe = "fn wipe(t: Pool<Illumina>) returns Void { delete \"a.txt\" from t confirm physical_key }\n";
    for body in [
        "delete \"a.txt\" from noisy confirm physical_key\n".to_string(),
        "let r: Result<Void, Str> = delete \"a.txt\" from noisy confirm physical_key\n".to_string(),
        "let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\ndelete \"a.txt\" from recovered confirm physical_key\n".to_string(),
        "fn f() returns Void { delete \"a.txt\" from noisy confirm physical_key }\n".to_string(),
        format!("{wipe}let x: Void = wipe(noisy)\n"),
        format!("{wipe}fn relay(t: Pool<Illumina>) returns Void {{ let x: Void = wipe(t) }}\nlet x: Void = relay(noisy)\n"),
        "let c: Fn(Pool<Illumina>) -> Void = fn(t: Pool<Illumina>) -> Void { delete \"a.txt\" from t confirm physical_key }\nlet x: Void = c(noisy)\n".to_string(),
    ] {
        assert_eq!(errors(&body), ["E-DELETE-POOL-SIMULATED"], "{body}");
    }
    // From a declared one, and from an arm that may not run.
    for body in [
        format!("{wipe}store \"a.txt\" into hot\nlet x: Void = wipe(hot)\n"),
        "enum E { A, B }\nfn f(e: E, t: Pool<Illumina>) returns Void { let r: Result<Void, Str> = match e { A => delete \"a.txt\" from t confirm physical_key, B => Err(\"no\") } }\nlet x: Void = f(E::B, noisy)\n".to_string(),
    ] {
        assert_eq!(errors(&body), Vec::<String>::new(), "{body}");
    }
    // Both are said of a function that does both.
    let both = "fn turn(t: Pool<Illumina>) returns Void { store \"a.txt\" into t delete \"a.txt\" from t confirm physical_key }\nlet x: Void = turn(noisy)\n";
    assert_eq!(errors(both), ["E-STORE-POOL-SIMULATED"]);
}

/// A pool is followed through functions, but not down any number of them: a long
/// enough chain ended the compiler. What is found does not hang on which end of
/// the chain is looked at first.
#[test]
fn a_pool_is_followed_through_functions_only_so_far() {
    let chain = |n: usize| -> String {
        (0..n).map(|i| format!("fn f{i}(t: Pool<Illumina>) returns Void {{ let x: Void = f{}(t) }}\n", i + 1)).collect::<String>()
            + &format!("fn f{n}(t: Pool<Illumina>) returns Void {{ store \"a.txt\" into t }}\n")
    };
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(move || {
            assert_eq!(errors(&format!("{}let x: Void = f0(noisy)\n", chain(10))), ["E-STORE-POOL-SIMULATED"]);
            let long = chain(3_000);
            assert_eq!(errors(&format!("{long}let x: Void = f0(noisy)\n")), Vec::<String>::new());
            // The first call goes as deep as it can, past the second's function.
            assert_eq!(errors(&format!("{long}let x: Void = f2970(noisy)\nlet y: Void = f2990(noisy)\n")), ["E-STORE-POOL-SIMULATED"]);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Only the program's own pools exist when it runs. One declared in a body
/// passed the check, and every store into it failed.
#[test]
fn a_pool_declared_in_a_function_holds_no_files() {
    let pool = "pool inner: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }";
    // It can be simulated, as in 1.0, with a warning.
    let simulated = format!("fn f() returns Void {{\n  {pool}\n  let n: Pool<Illumina> = simulate inner under Illumina\n  assert n < 0.4\n}}\nlet x: Void = f()\n");
    assert_eq!(errors(&simulated), Vec::<String>::new());
    assert_eq!(warnings(&simulated).iter().map(|(code, _)| code.as_str()).collect::<Vec<_>>(), ["E-POOL-NESTED"]);
    let put = "fn put(t: Pool<Illumina>) returns Void { store \"a.txt\" into t }\n";
    for (inside, code) in [
        ("store \"a.txt\" into inner", "E-STORE-POOL-SIMULATED"),
        ("let x: Void = put(inner)", "E-STORE-POOL-SIMULATED"),
        ("let again: Pool<Illumina> = inner\n  store \"a.txt\" into again", "E-STORE-POOL-SIMULATED"),
        ("delete \"a.txt\" from inner confirm physical_key", "E-DELETE-POOL-SIMULATED"),
        ("pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into inner }", "E-STORE-POOL-SIMULATED"),
    ] {
        for body in [format!("{put}fn f() returns Void {{\n  {pool}\n  {inside}\n}}\n"), format!("{put}let c: Fn() -> Void = fn() -> Void {{\n  {pool}\n  {inside}\n}}\n")] {
            assert_eq!(errors(&body), [code], "{body}");
            let says = diagnostics(&body, DiagnosticLevel::Error).remove(0).1;
            assert!(says.contains("declared inside a function or a closure"), "{says}");
        }
    }
    // One in an `if`, a loop or a `test` is the program's.
    for body in [
        format!("if 1 < 2 {{\n  {pool}\n}}\nstore \"a.txt\" into inner\n"),
        format!("test \"t\" {{\n  {pool}\n  store \"a.txt\" into inner\n}}\n"),
    ] {
        assert_eq!((errors(&body), warnings(&body)), (vec![], vec![]), "{body}");
    }
}

#[test]
fn a_store_into_a_simulated_pool_is_rejected() {
    let put = "fn put(t: Pool<Illumina>) returns Void { store \"a.txt\" into t }\n";
    for body in [
        "store \"a.txt\" into noisy\n".to_string(),
        "let r: Result<DnaFile, Str> = store \"a.txt\" into noisy\n".to_string(),
        "let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\nstore \"a.txt\" into recovered\n".to_string(),
        "fn put(t: Pool<Illumina>) returns Void { let again: Pool<Illumina> = t  store \"a.txt\" into again }\nlet x: Void = put(noisy)\n".to_string(),
        "fn put(t: Pool<Illumina>) returns Void { pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into t } }\nlet x: Void = put(noisy)\n".to_string(),
        "fn f() returns Void { store \"a.txt\" into noisy }\n".to_string(),
        "let c: Fn() -> Void = fn() -> Void { store \"a.txt\" into noisy }\n".to_string(),
        format!("{put}let x: Void = put(noisy)\n"),
        format!("{put}fn relay(t: Pool<Illumina>) returns Void {{ let x: Void = put(t) }}\nlet x: Void = relay(noisy)\n"),
        "let c: Fn(Pool<Illumina>) -> Void = fn(t: Pool<Illumina>) -> Void { store \"a.txt\" into t }\nlet x: Void = c(noisy)\n".to_string(),
        "fn polish(t: Pool<Illumina>) returns Pool<Recovered> { let r: Pool<Recovered> = consensus_vote(t, coverage: 10x) }\nlet p: Pool<Recovered> = polish(noisy)\nstore \"a.txt\" into p\n".to_string(),
    ] {
        assert_eq!(errors(&body), ["E-STORE-POOL-SIMULATED"], "{body}");
    }
}

/// None of these stores into a simulated pool, or not for certain.
#[test]
fn stores_that_can_work_are_not_taken_for_ones_into_a_simulated_pool() {
    for body in [
        "fn put(t: Pool<Illumina>) returns Void { store \"a.txt\" into t }\nlet x: Void = put(hot)\n",
        "fn put(t: Pool<Illumina>) returns Void { let again: Pool<Illumina> = t  store \"a.txt\" into again }\nlet x: Void = put(hot)\n",
        "fn look(t: Pool<Illumina>) returns Pool<Recovered> { let r: Pool<Recovered> = consensus_vote(t, coverage: 10x) }\nlet x: Pool<Recovered> = look(noisy)\n",
        "enum Job { Put, Skip }\nfn act(t: Pool<Illumina>, job: Job) returns Result<DnaFile, Str> {\n  let r: Result<DnaFile, Str> = match job { Put => store \"a.txt\" into t, Skip => store \"a.txt\" into hot }\n}\nlet x: Result<DnaFile, Str> = act(noisy, Job::Skip)\n",
    ] {
        assert_eq!(errors(body), Vec::<String>::new(), "{body}");
        assert!(run(body).outcome.is_ok(), "{body}");
    }
}

/// A parameter hides a declared pool of its own name, simulated or not.
#[test]
fn a_store_never_reaches_a_declared_pool_its_target_hides() {
    let r = run(
        "enum Job { Put, Skip }\nfn act(hot: Pool<Illumina>, job: Job) returns Result<DnaFile, Str> {\n  let r: Result<DnaFile, Str> = match job { Put => store \"a.txt\" into hot, Skip => store \"a.txt\" into cold }\n}\nlet x: Result<DnaFile, Str> = act(noisy, Job::Put)\n",
    );
    assert_eq!(r.did, Vec::<String>::new());
    assert_eq!(r.holds(), Vec::<String>::new());
}

// One parity rule.

#[test]
fn a_store_writes_the_same_parity_wherever_it_is_written() {
    let mut parity = Vec::new();
    for body in [
        "store \"a.txt\" into hot { redundancy: 1x }\n",
        "let r: Result<DnaFile, Str> = store \"a.txt\" into hot { redundancy: 1x }\n",
        "fn f() returns Void { store \"a.txt\" into hot { redundancy: 1x } }\nlet x: Void = f()\n",
        "let c: Fn() -> Void = fn() -> Void { store \"a.txt\" into hot { redundancy: 1x } }\nlet x: Void = c()\n",
        "pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 1x, store into hot }\n",
        "fn f() returns Void { pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 1x, store into hot } }\nlet x: Void = f()\n",
    ] {
        let r = run(body);
        parity.push(r.os.catalog.get_by_name("hot/a.txt").unwrap_or_else(|| panic!("{body}")).rs_parity_per_stripe);
    }
    assert_eq!(parity, [4; 6]);
}
