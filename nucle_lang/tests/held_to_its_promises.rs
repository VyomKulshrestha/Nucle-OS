//! The run holds itself to what the checker promised: that an operation carries
//! its own confirmation, is one `nucle explain` reports, stays within the
//! ceilings of the closures that are running, and that every value is of the
//! type its place says. These programs are run without being checked, so what
//! stops them is the run and nothing else, as it would be for a program the
//! checker is wrong about.

use nucle_lang::codegen::compile_program;
use nucle_lang::{check_source, execute_program, execute_test, take_run_trace, Declaration, Effect, Lexer, Parser, RunTrace, TypeReport};
use nucle_vfs::syscall::NucleOS;
use std::path::PathBuf;

const POOLS: &str = "pool hot: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\npool cold: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }\n";

struct Ran {
    /// Why the run ended, if it did not finish.
    stopped: Option<String>,
    trace: RunTrace,
    /// The files that are left.
    files: Vec<String>,
}

fn scratch() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nucle_held_{}_{id}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(dir.join(file), file).unwrap();
    }
    dir
}

/// Runs `body` with no word from the checker, or the `test` in it.
fn unchecked(body: &str) -> Ran {
    let source = format!("{POOLS}{body}");
    let program = Parser::new(Lexer::new(&source).tokenize().unwrap()).parse_program().unwrap_or_else(|e| panic!("{e}\n{source}"));
    let test = program.declarations.iter().position(|decl| matches!(decl, Declaration::Test(_)));
    let dir = scratch();
    let mut os = NucleOS::new(4);
    let ran = match test {
        Some(at) => execute_test(&mut os, &program, at, &dir).map(|_| ()),
        None => execute_program(&mut os, &mut compile_program(program, TypeReport::default()), &dir).map(|_| ()),
    };
    std::fs::remove_dir_all(dir).unwrap();
    let mut files: Vec<String> = os.dna_stat().files.into_iter().map(|file| file.filename).collect();
    files.sort();
    Ran { stopped: ran.err(), trace: take_run_trace(), files }
}

/// Runs `body`, which the checker refuses, and says what stopped it: before the
/// delete, with the file it is after still there.
fn stops(body: &str) -> String {
    assert!(!check_source(&format!("{POOLS}{body}")).ok, "the checker takes this\n{body}");
    let ran = unchecked(body);
    let stopped = ran.stopped.unwrap_or_else(|| panic!("ran to its end, and deleted: {:?}\n{body}", ran.trace.effects));
    assert!(ran.trace.effects.iter().all(|seen| seen.effect != Effect::Destructive), "{:?}\n{body}", ran.trace.effects);
    assert_eq!(ran.files, ["hot/a.txt"], "{body}");
    assert_eq!(ran.trace.faults.len(), 1, "{:?}\n{body}", ran.trace.faults);
    assert!(stopped.contains("Nothing") && stopped.contains("is a fault of the checker, so please report it"), "{stopped}");
    assert!(ran.trace.failed_at.is_some());
    stopped
}

const STORE: &str = "store \"a.txt\" into hot\n";
const WIPE: &str = "fn wipe() returns Void { delete \"a.txt\" from hot confirm physical_key }\n";

#[test]
fn an_operation_carries_its_own_confirmation() {
    for body in [
        "delete \"a.txt\" from hot\n",
        "let gone: Result<Void, Str> = delete \"a.txt\" from hot\n",
        "fn f() returns Void { delete \"a.txt\" from hot }\nlet x: Void = f()\n",
        // The program cannot go on from a stop as it can from a failure.
        "let gone: Str = match delete \"a.txt\" from hot { Ok(v) => \"gone\", Err(why) => why }\n",
        "fn f() returns Result<Void, Str> { let x: Void = (delete \"a.txt\" from hot)? }\nlet gone: Result<Void, Str> = f()\n",
        "for f in files of hot { delete f from hot }\n",
        "test \"t\" { delete \"a.txt\" from hot }\n",
    ] {
        let why = stops(&format!("{STORE}{body}"));
        assert!(why.starts_with("the run stopped before a delete of 'hot/a.txt': it does not carry the confirmation it needs. Nothing of that was done"), "{why}");
    }
    for (body, what) in [
        ("let n: Pool<Illumina> = synthesise hot via Illumina\n", "a synthesis of 'hot'"),
        ("let n: Pool<Illumina> = sequence hot via Illumina\n", "a sequencing of 'hot'"),
    ] {
        assert!(stops(&format!("{STORE}{body}")).contains(what), "{body}");
    }
}

/// `confirm` on every closure that is running counts, however far out.
#[test]
fn an_operation_stays_within_every_ceiling() {
    for body in [
        "let c: Fn() -> Void confirm hardware = fn() -> Void { let x: Void = wipe() }\nlet x: Void = c()\n",
        "let c: Fn() -> Void = fn() -> Void { let x: Void = wipe() }\nlet d: Fn() -> Void confirm hardware = c\nlet x: Void = d()\n",
        "fn f(c: Fn() -> Void confirm hardware) returns Void { let x: Void = c() }\nlet x: Void = f(fn() -> Void { let x: Void = wipe() })\n",
        "fn f() returns Fn() -> Void confirm hardware { let c: Fn() -> Void = fn() -> Void { let x: Void = wipe() } }\nlet c: Fn() -> Void = f()\nlet x: Void = c()\n",
        "enum E { Held(Fn() -> Void confirm hardware) }\nlet e: E = E::Held(fn() -> Void { let x: Void = wipe() })\nlet x: Void = match e { Held(c) => c() }\n",
        "let c: Result<Fn() -> Void confirm hardware, Str> = Ok(fn() -> Void { let x: Void = wipe() })\nlet x: Void = match c { Ok(c) => c(), Err(why) => wipe() }\n",
    ] {
        let why = stops(&format!("{WIPE}{STORE}{body}"));
        assert!(why.starts_with("the run stopped before a delete of 'hot/a.txt': "), "{why}\n{body}");
        assert!(why.contains("a closure that is running was held to `confirm hardware`") || why.contains("does not report a Destructive effect"), "{why}\n{body}");
    }
}

/// What each of these holds is not what its place says, and a call of it would
/// run something no report has.
#[test]
fn a_value_is_of_the_type_its_place_says() {
    let closure = "fn() -> Void { delete \"a.txt\" from hot confirm physical_key }";
    for (body, what) in [
        (format!("let s: Str = {closure}\nlet x: Void = s()\n"), "stopped at 's': it is a closure, where the program says Str"),
        (format!("fn f() returns Sequence {{\n    let c: Fn() -> Void = {closure}\n}}\nfn take(s: Sequence) returns Void {{ let x: Void = s() }}\nlet x: Void = take(f())\n"), "stopped at the value 'f' returned: it is a closure, where the program says Sequence"),
        (format!("fn take(s: Strand) returns Void {{ let x: Void = s() }}\nlet x: Void = take({closure})\n"), "stopped at argument 's' of 'take': it is a closure, where the program says Strand"),
        (format!("fn take(s: Void) returns Void {{ let x: Void = s() }}\nlet x: Void = take({closure})\n"), "stopped at argument 's' of 'take': it is a closure, where the program says Void"),
        (format!("enum E {{ Text(Str) }}\nlet e: E = E::Text({closure})\n"), "stopped at what E::Text carries: it is a closure, where the program says Str"),
        ("let r: Result<Str, Str> = \"text\"\n".to_string(), "stopped at 'r': it is a text, where the program says Result<Str, Str>"),
        ("fn f(p: Pool<Illumina>) returns Void { delete \"a.txt\" from p confirm physical_key }\nlet x: Void = f(cold)\n".to_string(), "stopped at argument 'p' of 'f': it is the pool 'cold', where the program says Pool<Illumina>"),
        ("fn f(s: Str) returns Result<Void, Str> { let x: Void = s? }\nlet x: Result<Void, Str> = f(\"a\")\n".to_string(), "stopped at a `?` on a text"),
        ("let x: Str = match \"text\" { Ok(v) => \"a\", Err(w) => \"b\" }\n".to_string(), "stopped at a `match` on a text"),
        ("let x: Void = nowhere()\n".to_string(), "stopped at a call of 'nowhere', which is no function or closure here"),
    ] {
        let source = format!("{POOLS}{STORE}{body}");
        assert!(!check_source(&source).ok, "{source}");
        let ran = unchecked(&format!("{STORE}{body}"));
        let why = ran.stopped.unwrap_or_else(|| panic!("ran to its end\n{body}"));
        assert!(why.contains(what), "{why}\n{body}");
        assert_eq!((ran.files, ran.trace.faults.len()), (vec!["hot/a.txt".to_string()], 1), "{body}");
    }
}

/// A pool that exists only while checking has a profile too, and the error rate
/// of that is what the checker goes by. The run knows it however the pool came
/// there.
#[test]
fn a_simulated_pool_is_of_the_profile_its_place_says() {
    let start = "let noisy: Pool<Nanopore> = simulate hot under Nanopore\nfn g(p: Pool<Illumina>) returns Void { let x: Void = wipe() }\nfn wipe() returns Void { delete \"a.txt\" from hot confirm physical_key }\nstore \"a.txt\" into hot\n";
    for (body, at) in [
        ("let a: Void = g(noisy)\n", "argument 'p' of 'g': it is a simulated Pool<Nanopore>, where the program says Pool<Illumina>"),
        // Its functions see the pools a program simulates.
        ("fn f() returns Void { let a: Void = g(noisy) }\nlet a: Void = f()\n", "argument 'p' of 'g': it is a simulated Pool<Nanopore>"),
        ("let a: Void = g(synthesise hot via Twist confirm hardware)\n", "argument 'p' of 'g': it is a simulated Pool<Twist>"),
        ("let a: Void = g(sequence hot via Nanopore confirm hardware)\n", "it is a simulated Pool<Nanopore>"),
        ("let a: Void = g(consensus_vote(noisy, coverage: 10x))\n", "it is a simulated Pool<Recovered>"),
        ("let p: Pool<Illumina> = noisy\nlet a: Void = wipe()\n", "'p': it is a simulated Pool<Nanopore>"),
        ("fn f() returns Pool<Illumina> { let p: Pool<Nanopore> = simulate hot under Nanopore }\nlet p: Pool<Illumina> = f()\nlet a: Void = wipe()\n", "the value 'f' returned: it is a simulated Pool<Nanopore>"),
        ("let r: Result<Pool<Illumina>, Str> = Ok(noisy)\nlet a: Void = wipe()\n", "'r': it is a Result that holds a simulated Pool<Nanopore>"),
        ("enum C { Has(Pool<Illumina>), Not }\nlet c: C = C::Has(noisy)\nlet a: Void = wipe()\n", "what C::Has carries: it is a simulated Pool<Nanopore>"),
        ("let k: Fn(Pool<Illumina>) -> Void = fn(p: Pool<Illumina>) -> Void { let x: Void = wipe() }\nlet a: Void = k(noisy)\n", "argument 'p' of closure 'k': it is a simulated Pool<Nanopore>"),
        // By way of a `Void`, which goes on knowing what it was given.
        ("fn f(x: Void) returns Void { let a: Void = g(x) }\nlet a: Void = f(noisy)\n", "argument 'p' of 'g': it is a simulated Pool<Nanopore>"),
        ("enum Side { Left, Right }\nfn f(x: Void) returns Void { let a: Void = g(x) }\nlet a: Void = f(Side::Left)\n", "argument 'p' of 'g': it is Side::Left"),
        ("fn f(x: Void) returns Void { let y: Void = x\nlet a: Void = g(y) }\nlet a: Void = f(Ok(\"b\"))\n", "argument 'p' of 'g': it is a Result that holds a text"),
    ] {
        let stopped = stops(&format!("{start}{body}"));
        assert!(stopped.contains(at), "{stopped}\n{body}");
    }
    // One of the same profile goes everywhere, and so does nothing at all.
    for body in [
        "let same: Pool<Illumina> = simulate hot under Illumina\nlet a: Void = g(same)\n",
        "fn any<P>(p: Pool<P>) returns Void { let x: Void = wipe() }\nlet a: Void = any(noisy)\n",
        "let same: Pool<Illumina> = simulate hot under Illumina\nfn f(x: Void) returns Void { let a: Void = g(x) }\nlet a: Void = f(same)\n",
        "fn quiet() returns Void { }\nfn f(x: Void) returns Void { let a: Void = g(x) }\nlet a: Void = f(quiet())\n",
    ] {
        let ran = unchecked(&format!("{start}{body}"));
        assert_eq!((ran.stopped, ran.trace.faults.len(), ran.files.len()), (None, 0, 0), "{body}");
    }
}

/// What NucleScript 1.0 ran with a value in a place of another type, where the
/// value can do nothing, still runs.
#[test]
fn a_value_that_can_do_nothing_does_not_stop_a_1_0_program() {
    for body in [
        "let x: Str = retrieve from hot where { type = \"txt\" }\nstore x into hot\n",
        "let x: Pool<Illumina> = cold\n",
        "fn f(x: Void) returns Void { store \"b.txt\" into hot }\nlet u: Void = f(\"a.txt\")\n",
    ] {
        let source = format!("{POOLS}{STORE}{body}");
        assert!(check_source(&source).ok, "{:?}", check_source(&source).diagnostics);
        let dir = scratch();
        std::fs::write(dir.join("x"), "x").unwrap();
        let mut plan = nucle_lang::compile(&source).unwrap();
        execute_program(&mut NucleOS::new(4), &mut plan, &dir).unwrap_or_else(|e| panic!("{e}\n{body}"));
        assert_eq!(take_run_trace().faults, Vec::<String>::new(), "{body}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
