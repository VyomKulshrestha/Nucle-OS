//! A program the checker accepts does what its source says when it runs:
//! every operation, in the order written, on the file and pool it names.
//!
//! Each test here is a program that once checked clean and then did
//! something else.

use nucle_lang::{compile, execute_program, run_tests, take_run_trace, Effect, Lexer, Parser};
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
    /// `store hot/a.txt`, `simulate hot/a.txt` or `delete hot/a.txt` for
    /// each operation that reached the file system, in order.
    did: Vec<String>,
}

fn run(body: &str) -> Run {
    let source = format!("{POOLS}{body}");
    let mut plan = compile(&source).unwrap_or_else(|e| panic!("compile: {e}\n{source}"));
    let mut os = NucleOS::new(50);
    let _ = execute_program(&mut os, &mut plan, &folder());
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
    Run { did }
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
