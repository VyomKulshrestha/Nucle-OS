//! What a `let` binds can be used by its type, wherever the value came from:
//! a call, `?`, a `match`, another name, or a constructor. Each of these
//! programs means something, and was refused.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace};
use nucle_vfs::syscall::NucleOS;

const PRELUDE: &str = "pool a: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina, storage: encapsulated at 4C }
enum Plan { Retry, Fallback, GiveUp(Str) }
fn note(s: Str) returns Void { }
";

/// Runs a program and gives back what it stored and deleted, and how it ended.
fn run(source: &str) -> (Vec<String>, Result<(), String>) {
    let source = format!("{PRELUDE}{source}");
    let mut plan = compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
    let dir = std::env::temp_dir().join(format!("nsl_bindings_{}_{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt", "retry.txt", "fallback.txt", "no.txt"] {
        std::fs::write(dir.join(file), "x").unwrap();
    }
    let ended = execute_program(&mut NucleOS::new(8), &mut plan, &dir).map(|_| ());
    let _ = std::fs::remove_dir_all(&dir);
    let trace = take_run_trace();
    assert_eq!(trace.faults, Vec::<String>::new(), "{source}");
    (trace.effects.into_iter().map(|seen| seen.target).collect(), ended)
}

fn does(source: &str, operations: &[&str]) {
    assert_eq!(run(source), (operations.iter().map(|o| o.to_string()).collect(), Ok(())), "{source}");
}

fn errors(source: &str) -> Vec<String> {
    let found = check_source(&format!("{PRELUDE}{source}")).diagnostics;
    found.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| format!("{}: {}", d.code, d.message)).collect()
}

#[test]
fn an_enum_from_a_match_or_a_question_mark_can_be_matched() {
    let named = "fn named(p: Plan) returns File {\n    let f: File = match p {\n        Retry => \"retry.txt\",\n        GiveUp(why) => \"no.txt\",\n        _ => \"fallback.txt\",\n    }\n}\n";
    does(
        &format!("{named}fn next(p: Plan) returns Void {{\n    let q: Plan = match p {{\n        Retry => Plan::Fallback,\n        _ => Plan::GiveUp(\"no\"),\n    }}\n    let f: File = match q {{\n        Retry => named(q),\n        Fallback => named(q),\n        GiveUp(why) => named(Plan::Retry),\n    }}\n    store f into a\n}}\nlet x: Void = next(Plan::Retry)\nlet y: Void = next(Plan::Fallback)\n"),
        &["a/fallback.txt", "a/retry.txt"],
    );
    does(
        "fn choose() returns Result<Plan, Str> {\n    let r: Result<Plan, Str> = Ok(Plan::GiveUp(\"no\"))\n}\nfn act() returns Result<DnaFile, Str> {\n    let p: Plan = choose()?\n    let kept: Result<DnaFile, Str> = match p {\n        GiveUp(why) => store \"no.txt\" into a,\n        _ => store \"a.txt\" into a,\n    }\n}\nlet r: Result<DnaFile, Str> = act()\n",
        &["a/no.txt"],
    );
}

#[test]
fn a_result_from_a_question_mark_can_be_unwrapped_again() {
    does(
        "fn inner() returns Result<Result<DnaFile, Str>, Str> {\n    let s: Result<DnaFile, Str> = store \"a.txt\" into a\n    let r: Result<Result<DnaFile, Str>, Str> = Ok(s)\n}\nfn act() returns Result<DnaFile, Str> {\n    let once: Result<DnaFile, Str> = inner()?\n    store \"b.txt\" into a\n    let twice: DnaFile = once?\n}\nlet r: Result<DnaFile, Str> = act()\n",
        &["a/a.txt", "a/b.txt"],
    );
}

#[test]
fn a_pool_from_a_question_mark_a_match_or_another_name_is_a_pool() {
    let sim = "fn sim() returns Result<Pool<Illumina>, Str> {\n    let n: Pool<Illumina> = simulate a under Illumina\n    let r: Result<Pool<Illumina>, Str> = Ok(n)\n}\n";
    for body in [
        "let n: Pool<Illumina> = sim()?",
        "let n: Pool<Illumina, 0.35%> = sim()?",
        "let m: Pool<Illumina> = simulate a under Illumina\n    let n: Pool<Illumina> = m",
        "let m: Pool<Illumina, 0.35%> = simulate a under Illumina\n    let n: Pool<Illumina> = m",
        "let n: Pool<Illumina> = match sim() {\n        Ok(p) => p,\n        Err(why) => simulate a under Illumina,\n    }",
    ] {
        // Its rate comes with it, and it can be voted on and given back.
        let source = format!("{sim}fn act() returns Result<Pool<Recovered>, Str> {{\n    {body}\n    assert n > 0.3 && n < 0.4\n    let q: Pool<Recovered> = consensus_vote(n, coverage: 5x)\n    let r: Result<Pool<Recovered>, Str> = Ok(q)\n}}\nlet x: Result<Pool<Recovered>, Str> = act()\n");
        assert_eq!(errors(&source), Vec::<String>::new(), "{source}");
        does(&source, &[]);
    }
    // A generic one, from a `Result` parameter.
    does("fn unwrap_or<P>(r: Result<Pool<P>, Str>, d: Pool<P>) returns Pool<P> {\n    let x: Pool<P> = match r {\n        Ok(p) => p,\n        Err(e) => d,\n    }\n}\n", &[]);
    // Another name for a rate is held to it.
    let wrong = errors("let m: Pool<Illumina> = simulate a under Illumina\nlet n: Pool<Illumina, 5%> = m\n");
    assert_eq!(wrong, ["E-BINDING-ERROR-RATE-MISMATCH: binding 'n' is annotated with 5% error but its expression has 0.35%"]);
}

#[test]
fn another_name_for_a_declared_pool_is_that_pool() {
    does("let again: Pool<Illumina> = a\nstore \"a.txt\" into again\ndelete \"a.txt\" from again confirm physical_key\n", &["a/a.txt", "a/a.txt"]);
    does("fn put(target: Pool<Illumina>) returns Void {\n    let again: Pool<Illumina> = target\n    store \"a.txt\" into again\n}\nlet again: Pool<Illumina> = a\nlet x: Void = put(again)\n", &["a/a.txt"]);
    // One of another profile was dropped without a word.
    let source = format!("{PRELUDE}let p: Pool<Nanopore> = a\n");
    let found = check_source(&source).diagnostics;
    assert!(matches!(&found[..], [one] if one.level == DiagnosticLevel::Warning && one.code == "E-BINDING-TYPE-MISMATCH" && one.message.contains("Pool<Illumina>")), "{found:?}");
    assert_eq!(errors("let p: Pool<Nanopore> = a\nstore \"a.txt\" into p\n").len(), 1);
}

#[test]
fn a_function_can_use_a_top_level_name_for_its_own() {
    let top = "let noisy: Pool<Illumina> = simulate a under Illumina\n";
    let source = format!("{top}fn act() returns Void {{\n    assert noisy < 0.4\n}}\nfn own() returns Void {{\n    let noisy: Pool<Nanopore> = simulate a under Nanopore\n    assert noisy > 4.0\n}}\nassert noisy < 0.4\nlet x: Void = own()\n");
    does(&source, &[]);
    // Also that of a declared pool, which it hides.
    does("fn put() returns Void {\n    let a: Pool<Illumina> = cold\n    store \"a.txt\" into a\n}\nlet x: Void = put()\nstore \"b.txt\" into a\n", &["cold/a.txt", "a/b.txt"]);
    // Not twice, nor that of a parameter.
    for body in ["let noisy: Pool<Illumina> = simulate a under Illumina\n    let noisy: Pool<Illumina> = simulate a under Illumina", "let p: Pool<Illumina> = simulate a under Illumina"] {
        let found = errors(&format!("{top}fn act(p: Pool<Illumina>) returns Void {{\n    {body}\n}}\n"));
        assert!(matches!(&found[..], [one] if one.starts_with("E-BINDING-DUPLICATE")), "{found:?}");
    }
}

/// The `let` around a `match` says what its arms leave out, however deep.
#[test]
fn an_arm_can_leave_out_what_the_binding_says() {
    does(
        "fn act(p: Plan) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store \"missing.txt\" into a\n    let s: Result<DnaFile, Str> = match r {\n        Ok(f) => Ok(f),\n        Err(why) => match p {\n            Retry => Err(why),\n            GiveUp(m) => Err(m),\n            Fallback => store \"fallback.txt\" into a,\n        },\n    }\n}\nlet x: Result<DnaFile, Str> = act(Plan::Fallback)\nlet y: Result<DnaFile, Str> = act(Plan::Retry)\n",
        &["a/fallback.txt"],
    );
    // The error side of another `Result` than the one matched on.
    does("fn act(r: Result<DnaFile, Str>) returns Result<Str, Str> {\n    let s: Result<Str, Str> = match r {\n        Ok(f) => Ok(\"kept\"),\n        Err(why) => Err(why),\n    }\n}\nlet x: Result<Str, Str> = act(store \"a.txt\" into a)\n", &["a/a.txt"]);
    // It is for the arm and not for what is in it: an argument goes by its
    // parameter, and what is matched on by nothing.
    does("fn takes(r: Result<DnaFile, Str>) returns Result<Str, Str> {\n    let s: Result<Str, Str> = Ok(\"x\")\n}\nfn act(p: Plan) returns Void {\n    let s: Result<Str, Str> = match p {\n        Retry => takes(Err(\"no\")),\n        _ => Ok(\"x\"),\n    }\n}\n", &[]);
    let found = errors("fn act(p: Plan) returns Void {\n    let s: Result<Str, Str> = match p {\n        Retry => match Err(\"no\") { Ok(x) => Ok(\"y\"), Err(why) => Err(why) },\n        _ => Ok(\"x\"),\n    }\n}\n");
    assert!(found.iter().any(|e| e.starts_with("E-ERR-CONSTRUCTOR-AMBIGUOUS")), "{found:?}");
}

/// A quoted path is a file where a file is expected, as in a `let` or an
/// argument.
#[test]
fn a_quoted_path_is_a_file_in_a_constructor_and_an_arm() {
    does(
        "enum Job { Put(File), Say(Str), None }\nfn put(j: Job) returns Void {\n    let x: Void = match j {\n        Put(f) => keep(f),\n        Say(s) => note(s),\n        None => note(\"none\"),\n    }\n}\nfn keep(f: File) returns Void {\n    store f into a\n}\nfn find() returns Result<File, Str> {\n    let r: Result<File, Str> = Ok(\"b.txt\")\n}\nfn both() returns Result<Void, Str> {\n    let f: File = find()?\n    store f into a\n    let r: Result<Void, Str> = delete \"b.txt\" from a confirm physical_key\n}\nlet x: Void = put(Job::Put(\"a.txt\"))\nlet y: Void = put(Job::Say(\"a.txt\"))\nlet z: Result<Void, Str> = both()\n",
        &["a/a.txt", "a/b.txt", "a/b.txt"],
    );
    let found = errors("enum Job { Put(DnaFile) }\nlet j: Job = Job::Put(\"a.txt\")\n");
    assert!(matches!(&found[..], [one] if one.starts_with("E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH")), "{found:?}");
}

/// How long a file keeps depends on the pool, which a parameter only stands
/// for: the run looks at the one it is given, and says so before it writes.
#[test]
fn a_store_into_a_parameter_can_ask_how_long_the_file_keeps() {
    let put = "fn put(target: Pool<Illumina>) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store \"a.txt\" into target { retain: 10y }\n}\n";
    does(&format!("{put}let x: Result<DnaFile, Str> = put(cold)\n"), &["cold/a.txt"]);
    // Under the name of a declared pool that has no conditions, too.
    does("fn put(a: Pool<Illumina>) returns Void {\n    store \"a.txt\" into a { retain: 10y }\n}\nlet x: Void = put(cold)\n", &["cold/a.txt"]);
    let (stored, ended) = run("fn put(target: Pool<Illumina>) returns Void {\n    store \"a.txt\" into target { retain: 10y }\n}\nlet x: Void = put(a)\n");
    assert_eq!(stored, Vec::<String>::new());
    assert!(ended.unwrap_err().contains("pool 'a' declares no storage conditions"));
    assert!(errors("store \"a.txt\" into a { retain: 10y }\n")[0].starts_with("E-RETAIN-WITHOUT-STORAGE"));
}

/// A pool a pattern takes out is one: it can be stored into, passed on and
/// compared, under the name of another pool too.
#[test]
fn a_pool_from_a_pattern_is_a_pool() {
    does(
        "enum Tier { In(Pool<Illumina>), Nowhere }\nfn put(p: Pool<Illumina>) returns Result<DnaFile, Str> {\n    let r: Result<DnaFile, Str> = store \"b.txt\" into p\n}\nfn keep(t: Tier) returns Void {\n    let r: Result<DnaFile, Str> = match t {\n        In(a) => store \"a.txt\" into a,\n        Nowhere => Err(\"nowhere\"),\n    }\n    let s: Result<DnaFile, Str> = match t {\n        In(p) => put(p),\n        Nowhere => Err(\"nowhere\"),\n    }\n}\nlet x: Void = keep(Tier::In(cold))\nlet y: Void = keep(Tier::Nowhere)\n",
        &["cold/a.txt", "cold/b.txt"],
    );
}

/// Every `let` at top level is evaluated, whatever its type and whatever else
/// has the name of what it calls.
#[test]
fn a_top_level_let_is_evaluated_whatever_its_type() {
    let put = "fn put(r: Result<File, Str>) returns Void {\n    let x: Void = match r {\n        Ok(f) => keep(f),\n        Err(why) => note(why),\n    }\n}\nfn keep(f: File) returns Void {\n    store f into a\n}\n";
    for value in ["let r: Result<File, Str> = Ok(\"a.txt\")", "let f: File = \"a.txt\"\nlet r: Result<File, Str> = Ok(f)", "let q: Result<File, Str> = Ok(\"a.txt\")\nlet r: Result<File, Str> = q"] {
        does(&format!("{put}{value}\nlet x: Void = put(r)\n"), &["a/a.txt"]);
    }
    does("fn act() returns File {\n    let name: File = \"b.txt\"\n}\nlet act: Fn() -> Void = fn() -> Void {\n    store \"a.txt\" into a\n}\nlet x: Void = act()\n", &["a/a.txt"]);
}

#[test]
fn a_function_can_give_back_a_sequence_it_writes() {
    does("fn pick() returns Sequence {\n    let s: Sequence = seq\"ACCTGATTGCAG\"\n}\nfn use_it(s: Sequence) returns Void { }\nlet x: Void = use_it(pick())\n", &[]);
}

/// 1.0 dropped a second name for a declared pool, so a later `let` could have
/// the name.
#[test]
fn a_second_name_for_a_pool_can_be_bound_again() {
    let pool = "pool a: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\nlet n: Pool<Illumina> = a\n";
    let duplicates = |source: &str| -> Vec<(DiagnosticLevel, usize)> {
        nucle_lang::check_source(source).diagnostics.into_iter().filter(|d| d.code == "E-BINDING-DUPLICATE").map(|d| (d.level, d.span.line)).collect()
    };
    for again in ["let n: Pool<Illumina> = a", "let n: Result<DnaFile, Str> = store \"a.txt\" into a", "let n: Fn() -> Void = fn() -> Void { }", "let n: Pool<Nanopore> = simulate a under Nanopore"] {
        for source in [format!("{pool}{again}\n"), format!("{}fn f() returns Void {{\n    let n: Pool<Illumina> = a\n    {again}\n}}\nlet x: Void = f()\n", pool.replace("let n: Pool<Illumina> = a\n", ""))] {
            assert_eq!(duplicates(&source).iter().map(|(level, _)| *level).collect::<Vec<_>>(), [DiagnosticLevel::Warning], "{source}");
            assert!(nucle_lang::check_source(&source).ok, "{:?}\n{source}", nucle_lang::check_source(&source).diagnostics);
        }
        // Only the first one was dropped.
        if !again.ends_with("= a") {
            assert_eq!(duplicates(&format!("{pool}{again}\n{again}\n")), [(DiagnosticLevel::Warning, 3), (DiagnosticLevel::Error, 4)], "{again}");
        }
    }
    // The name is the new one's for everything that follows.
    let source = format!("{pool}let n: Fn() -> Void = fn() -> Void {{ delete \"a.txt\" from a confirm physical_key }}\nstore \"a.txt\" into a\nlet x: Void = n()\n");
    let summary = nucle_lang::effects::effect_summary(&nucle_lang::compile(&source).unwrap().program);
    assert_eq!(summary.declarations.last().unwrap().effect, nucle_lang::Effect::Destructive);
    let gone = format!("{pool}let n: Str = \"a.txt\"\nstore \"a.txt\" into n\n");
    assert!(!nucle_lang::check_source(&gone).ok, "{gone}");
}
