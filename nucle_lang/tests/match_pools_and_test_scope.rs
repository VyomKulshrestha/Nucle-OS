//! Pool-valued `match` expressions and `test` block scoping.
//!
//! Each case here was found by writing larger NucleScript programs that
//! combine features the smaller per-feature tests exercise one at a time:
//! a `match` whose arms recover a pool at different coverages, a generic
//! function returning that match's pool, and a `test` asserting on a pool
//! the program simulated at top level.

use nucle_lang::check_source;

fn errors(src: &str) -> Vec<String> {
    check_source(src)
        .diagnostics
        .into_iter()
        .filter(|d| d.level == nucle_lang::typeck::DiagnosticLevel::Error)
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect()
}

const PRELUDE: &str = "\
pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
enum Depth {
    Shallow,
    Deep(Str),
}
let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
";

#[test]
fn consensus_vote_in_a_match_arm_is_a_recovered_pool() {
    let src = format!(
        "{PRELUDE}
let plan: Depth = Depth::Shallow
let recovered: Pool<Recovered> = match plan {{
    Shallow => consensus_vote(noisy, coverage: 10x),
    Deep(note) => consensus_vote(noisy, coverage: 10x),
}}
"
    );
    assert!(errors(&src).is_empty(), "{:?}", errors(&src));
}

#[test]
fn arms_at_different_coverages_join_at_the_worse_error_rate() {
    // 2x coverage leaves more residual error than 30x; the match can only
    // promise the worse of the two, so annotating the better rate fails
    // and annotating the worse one passes.
    let worse = check_source(&format!("{PRELUDE}let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n"));
    assert!(worse.diagnostics.iter().all(|d| d.level != nucle_lang::typeck::DiagnosticLevel::Error));
    let better_src = format!(
        "{PRELUDE}
let plan: Depth = Depth::Shallow
let r: Pool<Recovered, 0.0001%> = match plan {{
    Shallow => consensus_vote(noisy, coverage: 2x),
    Deep(note) => consensus_vote(noisy, coverage: 30x),
}}
"
    );
    let errs = errors(&better_src);
    assert!(errs.iter().any(|e| e.starts_with("E-BINDING-TYPE-MISMATCH")), "{errs:?}");
}

#[test]
fn match_arms_in_different_pool_states_still_mismatch() {
    let src = format!(
        "{PRELUDE}
let plan: Depth = Depth::Shallow
let r: Pool<Recovered> = match plan {{
    Shallow => consensus_vote(noisy, coverage: 10x),
    Deep(note) => simulate archive under Illumina,
}}
"
    );
    let errs = errors(&src);
    assert!(errs.iter().any(|e| e.starts_with("E-MATCH-ARM-TYPE-MISMATCH")), "{errs:?}");
}

#[test]
fn a_generic_function_can_return_a_pool_valued_match() {
    let src = format!(
        "{PRELUDE}
fn polish<P>(reads: Pool<P>, depth: Depth) returns Pool<Recovered> {{
    let out: Pool<Recovered> = match depth {{
        Shallow => consensus_vote(reads, coverage: 10x),
        Deep(note) => consensus_vote(reads, coverage: 30x),
    }}
}}
let recovered: Pool<Recovered> = polish(noisy, Depth::Deep(\"R10.4.1\"))
"
    );
    assert!(errors(&src).is_empty(), "{:?}", errors(&src));
}

#[test]
fn a_pool_valued_match_binding_can_drive_a_condition() {
    let src = format!(
        "{PRELUDE}
let plan: Depth = Depth::Shallow
let r: Pool<Recovered> = match plan {{
    Shallow => consensus_vote(noisy, coverage: 10x),
    _ => consensus_vote(noisy, coverage: 20x),
}}
assert r < noisy, \"consensus must lower the error rate\"
"
    );
    assert!(errors(&src).is_empty(), "{:?}", errors(&src));
}

#[test]
fn a_test_block_sees_top_level_simulated_pools() {
    let src = format!(
        "{PRELUDE}
let deep: Pool<Recovered> = consensus_vote(noisy, coverage: 20x)
test \"consensus helps\" {{
    assert deep < noisy, \"recovered pool must be cleaner than raw reads\"
}}
"
    );
    assert!(errors(&src).is_empty(), "{:?}", errors(&src));
}

#[test]
fn a_test_block_still_cannot_see_another_tests_locals() {
    let src = format!(
        "{PRELUDE}
test \"first\" {{
    let local: Pool<Recovered> = consensus_vote(noisy, coverage: 20x)
}}
test \"second\" {{
    assert local < 1.0
}}
"
    );
    let errs = errors(&src);
    assert!(errs.iter().any(|e| e.starts_with("E-CONDITION-UNDECLARED")), "{errs:?}");
}

#[test]
fn a_failing_assertion_on_a_top_level_pool_is_reported() {
    let src = format!(
        "{PRELUDE}
test \"wrong expectation\" {{
    assert noisy < 0.01, \"illumina reads are not that clean\"
}}
"
    );
    let errs = errors(&src);
    assert!(errs.iter().any(|e| e.starts_with("E-ASSERTION-FAILED")), "{errs:?}");
}

/// A pool of a `test` took the place of the program's own of the same name, for
/// the program's own statements too.
#[test]
fn a_pool_of_a_test_is_not_the_programs() {
    let dir = std::env::temp_dir().join(format!("nucle_test_pools_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    let run = |source: &str| {
        let plan = nucle_lang::compile(source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        let ran = nucle_lang::execute_test(&mut nucle_vfs::syscall::NucleOS::new(4), &plan.program, 0, &dir);
        (ran, nucle_lang::take_run_trace())
    };
    let program = "pool a: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina, storage: encapsulated at 4C }\nfn keep(p: Pool<Illumina>) returns Void { store \"a.txt\" into p { retain: 10y } }\nfn own() returns Void { store \"a.txt\" into a { retain: 10y } }\n";
    let of_test = "pool a: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }\n";
    for (test, statements) in [
        // The statements of the program store into the pool it declares, and
        // hold it to its storage.
        ("", "let x: Void = keep(a)\nlet y: Void = own()\nlet c: Fn() -> Void = fn() -> Void { store \"a.txt\" into a { retain: 10y } }\nlet z: Void = c()\n"),
        // So does a function of the program that the test calls, and the test
        // means its own.
        ("fn takes(p: Pool<Nanopore>) returns Void { store \"a.txt\" into p }\nfn mine() returns Void { store \"a.txt\" into a }\nlet x: Void = own()\nlet y: Void = takes(a)\nlet z: Void = mine()\nlet c: Fn() -> Void = fn() -> Void { store \"a.txt\" into a }\nlet w: Void = calls(c)\n", "fn calls(c: Fn() -> Void) returns Void { let x: Void = c() }\n"),
    ] {
        let source = format!("test \"t\" {{\n{of_test}{test}}}\n{program}{statements}");
        let (ran, trace) = run(&source);
        let steps = ran.unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert_eq!(trace.faults, Vec::<String>::new());
        assert_eq!(trace.effects.len(), if test.is_empty() { 3 } else { 4 }, "{steps:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Of a pool declared in a function and one of the program's by the same name,
/// further down, the run passed on the program's.
#[test]
fn a_pool_in_a_body_is_not_the_programs() {
    let takes = "fn takes(p: Pool<Illumina>) returns Void { retrieve from p }\n";
    let own = "pool v: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\n    let x: Void = takes(v)\n";
    let programs = "pool v: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }\n";
    for body in [format!("fn f() returns Void {{\n    {own}}}\n"), format!("let f: Fn() -> Void = fn() -> Void {{\n    {own}}}\n")] {
        let source = format!("{takes}{body}{programs}let y: Void = f()\n");
        let mut plan = nucle_lang::compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        let ran = nucle_lang::execute_program(&mut nucle_vfs::syscall::NucleOS::new(1), &mut plan, std::path::Path::new("."));
        assert_eq!((ran.err(), nucle_lang::take_run_trace().faults), (None, vec![]), "{source}");
        let steps = nucle_lang::compile_for_simulation(&source).unwrap().steps;
        assert!(!steps.iter().any(|step| step.to_string().contains("retrieve from v")), "{steps:?}");
    }
}

/// An arm can do something with the pool its pattern binds, which is the one
/// that was put there: not one of that name that the program declares.
#[test]
fn an_arm_stores_in_and_deletes_from_the_pool_its_pattern_binds() {
    let dir = std::env::temp_dir().join(format!("nucle_pattern_pools_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(dir.join(file), file).unwrap();
    }
    let start = "pool hot: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
enum Of { Has(Pool<Illumina>), Not }
fn quiet() returns Void { }
fn kept() returns Result<Pool<Illumina>, Str> { let r: Result<Pool<Illumina>, Str> = Ok(hot) }
fn wipe(p: Pool<Illumina>) returns Void { delete \"a.txt\" from p confirm physical_key }
store \"a.txt\" into hot
store \"a.txt\" into cold
";
    for name in ["p", "cold"] {
        for (body, did) in [
            ("let o: Of = Of::Has(hot)\nlet r: Result<DnaFile, Str> = match o { Has(P) => store \"b.txt\" into P, Not => Err(\"no\") }\n", "store hot/b.txt"),
            ("let o: Of = Of::Has(hot)\nlet r: Result<Void, Str> = match o { Has(P) => delete \"a.txt\" from P confirm physical_key, Not => Err(\"no\") }\n", "delete hot/a.txt"),
            ("let r: Result<DnaFile, Str> = match kept() { Ok(P) => store \"b.txt\" into P, Err(why) => Err(why) }\n", "store hot/b.txt"),
            // In a function, a closure and an arm of another.
            ("fn f(o: Of) returns Void { let r: Result<DnaFile, Str> = match o { Has(P) => store \"b.txt\" into P, Not => Err(\"no\") } }\nlet x: Void = f(Of::Has(hot))\n", "store hot/b.txt"),
            ("let k: Fn(Of) -> Void = fn(o: Of) -> Void { let r: Result<Void, Str> = match o { Has(P) => delete \"a.txt\" from P confirm physical_key, Not => Err(\"no\") } }\nlet x: Void = k(Of::Has(hot))\n", "delete hot/a.txt"),
            ("let r: Result<DnaFile, Str> = match kept() { Ok(P) => match Of::Has(P) { Has(q) => store \"b.txt\" into q, Not => Err(\"no\") }, Err(why) => Err(why) }\n", "store hot/b.txt"),
            ("let s: Result<DnaFile, Str> = store \"b.txt\" into cold\nlet r: Result<DnaFile, Str> = match s { Ok(f) => match kept() { Ok(P) => store f into P, Err(why) => Err(why) }, Err(why) => Err(why) }\n", "store cold/b.txt, store hot/b.txt"),
            ("let o: Of = Of::Has(hot)\nlet r: Void = match o { Has(P) => retrieve from P, Not => quiet() }\n", ""),
        ] {
            let source = format!("{start}{}", body.replace("(P)", &format!("({name})")).replace(" P", &format!(" {name}")));
            assert_eq!(errors(&source), Vec::<String>::new(), "{source}");
            // The plan has it, and so has the run, which reports what it did.
            let planned: Vec<String> = nucle_lang::compile_for_simulation(&source)
                .unwrap()
                .steps
                .iter()
                .filter_map(|step| match step.operation() {
                    nucle_lang::SimulationStep::Store { file, pool, .. } => Some(format!("store {pool}/{}", file.rsplit('/').next().unwrap())),
                    nucle_lang::SimulationStep::Delete { file, pool, .. } => Some(format!("delete {pool}/{file}")),
                    _ => None,
                })
                .skip(2)
                .collect();
            assert_eq!(planned.join(", "), did, "{source}");
            let mut os = nucle_vfs::syscall::NucleOS::new(2);
            nucle_lang::execute_program(&mut os, &mut nucle_lang::compile(&source).unwrap(), &dir).unwrap_or_else(|why| panic!("{why}\n{source}"));
            let trace = nucle_lang::take_run_trace();
            assert!(trace.faults.is_empty(), "{:?}\n{source}", trace.faults);
            let seen: Vec<String> = trace.effects.iter().skip(2).map(|seen| format!("{} {}", if seen.effect == nucle_lang::Effect::Destructive { "delete" } else { "store" }, seen.target)).collect();
            assert_eq!(seen.join(", "), did, "{source}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();

    // It is held to all that any other is.
    for (body, says) in [
        ("let o: Of = Of::Has(hot)\nlet r: Result<Void, Str> = match o { Has(p) => delete \"a.txt\" from p, Not => Err(\"no\") }\n", "E-DELETE-UNCONFIRMED"),
        ("fn held(k: Fn() -> Void confirm hardware) returns Void { let x: Void = k() }\nfn f(o: Of) returns Void { let x: Void = held(fn() -> Void { let r: Result<Void, Str> = match o { Has(p) => delete \"a.txt\" from p confirm physical_key, Not => Err(\"no\") } }) }\n", "E-FN-EFFECT-ARG-MISMATCH"),
        // Beyond its arm there is none.
        ("let o: Of = Of::Has(hot)\nlet r: Result<DnaFile, Str> = match o { Has(p) => Err(\"no\"), Not => store \"a.txt\" into p }\n", "E-STORE-POOL-UNDECLARED"),
        ("let o: Of = Of::Has(hot)\nlet r: Result<DnaFile, Str> = match o { Has(p) => store \"a.txt\" into p, Not => Err(\"no\") }\nstore \"a.txt\" into p\n", "E-STORE-POOL-UNDECLARED"),
        ("enum Text { Says(Str), Not }\nlet o: Text = Text::Says(\"x\")\nlet r: Result<DnaFile, Str> = match o { Says(p) => store \"a.txt\" into p, Not => Err(\"no\") }\n", "E-STORE-POOL-UNDECLARED: store target pool 'p' is a Str here, and no pool"),
    ] {
        let found = errors(&format!("{start}{body}"));
        assert!(found.iter().any(|one| one.starts_with(says)), "{found:?}\n{body}");
    }
}
