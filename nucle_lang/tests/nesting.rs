//! Programs nested deeper than a pass has stack for. Every one of them is
//! refused with an ordinary error, and one just within the limit goes through
//! everything there is without running out.

use nucle_lang::effects::effect_summary;
use nucle_lang::parser::{MAX_HEIGHT, MAX_NESTING};
use nucle_lang::{
    analyze, analyze_source, check_source, compile, compile_for_simulation, execute_program, format_source, generate_docs, run_tests, Declaration, Lexer, Operation,
    Parser, Program, QueryValue,
};
use nucle_vfs::syscall::NucleOS;

const PRELUDE: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
enum M { One(M), Two }
fn quiet() returns Void { }
fn note(r: Void) returns Void { }
fn run(k: Fn() -> Void) returns Void { let x: Void = k() }
";

type Form = (&'static str, usize, Box<dyn Fn(usize) -> String>);

/// Ways to nest something `n` times, with how much deeper each time goes, or
/// 0 for an operator, which piles up on one expression without nesting it.
fn forms() -> Vec<Form> {
    fn wrapped(before: &'static str, open: &'static str, middle: &'static str, close: &'static str, after: &'static str) -> Box<dyn Fn(usize) -> String> {
        Box::new(move |n| format!("{before}{}{middle}{}{after}\n", open.repeat(n), close.repeat(n)))
    }
    vec![
        ("parentheses", 1, wrapped("let t: Void = ", "(", "quiet()", ")", "")),
        ("calls", 1, wrapped("let t: Void = ", "note(", "quiet()", ")", "")),
        ("enum values", 1, wrapped("let t: M = ", "M::One(", "M::Two", ")", "")),
        ("Ok", 1, wrapped("let t: Result<Str, Str> = ", "Ok(", "\"a\"", ")", "")),
        ("matches in arms", 1, wrapped("let m: M = M::Two\nlet t: Void = ", "match m { One(a) => quiet(), Two => ", "quiet()", " }", "")),
        ("matches on matches", 1, wrapped("let t: M = ", "match ", "M::Two", " { One(a) => a, Two => M::Two }", "")),
        ("closures in calls", 3, wrapped("let t: Void = ", "run(fn() -> Void { let a: Void = ", "quiet()", " })", "")),
        ("nots", 0, wrapped("if ", "!", "1 < 2", "", " { }")),
        ("ands in brackets", 1, wrapped("if ", "(1 < 2 || ", "1 < 2", ")", " { }")),
        ("question marks", 0, wrapped("fn f() returns Result<Void, Str> {\n    let t: Void = note(quiet())", "?", "", "", "\n}")),
        ("ifs", 1, wrapped("", "if 1 < 2 {\n", "", "}\n", "")),
        ("elses", 1, wrapped("", "if 1 > 2 { } else {\n", "", "}\n", "")),
        ("loops over a list", 1, wrapped("", "for a in [\"x\"] {\n", "", "}\n", "")),
        ("loops over files", 1, wrapped("", "for a in files of archive {\n", "", "}\n", "")),
        ("ifs in a test", 1, wrapped("test \"t\" {\n", "if 1 < 2 {\n", "", "}\n", "}")),
        ("ifs in a function", 1, wrapped("fn f() returns Void {\n", "if 1 < 2 {\n", "", "}\n", "}\nlet t: Void = f()")),
        ("functions", 1, Box::new(|n| (0..n).map(|i| format!("fn f{i}() returns Void {{\n")).collect::<String>() + &"}\n".repeat(n))),
        ("closure types", 1, wrapped("fn f(k: ", "Fn(", "Void", ") -> Void", ") returns Void { }")),
        ("closure returns", 1, wrapped("fn f(k: ", "Fn() -> ", "Void", "", ") returns Void { }")),
        ("results", 1, wrapped("fn f(k: ", "Result<", "Void", ", Str>", ") returns Void { }")),
    ]
}

fn parse(source: &str) -> Result<Program, String> {
    Parser::new(Lexer::new(source).tokenize().unwrap()).parse_program().map_err(|e| e.to_string())
}

/// The smallest stack there is, in KB: the 1 MB that a browser gives.
///
/// The GNU toolchain on Windows gets less. Built with it, nothing here takes more
/// than 640 KB, and the same code takes more with Microsoft's, which has larger
/// frames in a build without optimisations: what took 910 KB with the one, and
/// passed, ran out of 1 MB with the other. With 768 KB it is seen here first, with
/// a third to spare.
const SMALLEST_STACK: usize = if cfg!(all(windows, target_env = "gnu")) { 768 } else { 1024 };

fn in_a_stack_of(kilobytes: usize, run: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(kilobytes << 10).spawn(run).unwrap().join().unwrap();
}

/// A build without optimisations has to do with the smallest stack too, though
/// it takes several times what one with takes: see `parser::MAX_NESTING`. What it
/// takes is not the same everywhere, so it is held to that on Windows, where it is
/// measured, and has elsewhere the 2 MB that every test gets.
fn in_the_smallest_stack(run: impl FnOnce() + Send + 'static) {
    in_a_stack_of(if cfg!(debug_assertions) && !cfg!(windows) { 2048 } else { SMALLEST_STACK }, run);
}

/// Brackets with nothing to say, as a fuzzer or a broken generator writes
/// them. Any one of these ended the process.
///
/// They have the smallest stack, in a build without optimisations too. The tests
/// of such a build get 2 MB each, and the same parser takes more on some machines
/// than on others: it had grown to 1.95 MB here, and ended the tests on a Mac.
#[test]
fn nesting_without_end_is_an_ordinary_error() {
    in_a_stack_of(SMALLEST_STACK, || {
        let says = |message: &str| {
            message.contains(&format!("nested more than {MAX_NESTING} deep")) || message.contains(&format!("more than {MAX_HEIGHT} operators and levels of nesting"))
        };
        for (what, _, form) in forms() {
            let found = check_source(&format!("{PRELUDE}{}", form(100_000)));
            let [error] = &found.diagnostics[..] else { panic!("{what}: {:?}", found.diagnostics) };
            assert_eq!(error.code, "E-PARSE-ERROR", "{what}");
            assert!(says(&error.message), "{what}: {}", error.message);
        }
        // Nothing closes these.
        for open in ["(", "f(", "Ok(", "M::One(", "match ", "if 1 < 2 {", "let a = run(fn() -> Void { ", "run(fn() -> Void { let a: Void = ", "match m { One(a) => "] {
            let source = if open.starts_with("if") || open.starts_with("let") { open.repeat(100_000) } else { format!("let t: Void = {}", open.repeat(100_000)) };
            assert!(says(&parse(&source).unwrap_err()), "{open}");
        }
        // Both together are as high as one on top of the other.
        let nots = |inner: &str| format!("({}{inner} < 2)", "!".repeat(100));
        let condition = (0..100).fold("1".to_string(), |condition, _| nots(&condition));
        assert!(says(&parse(&format!("if {condition} {{ }}")).unwrap_err()));
    });
}

/// The parser and the formatter have room in the smallest stack for the deepest program they
/// take, in a build without optimisations as well.
#[test]
fn the_deepest_program_is_read_in_a_megabyte() {
    in_a_stack_of(SMALLEST_STACK, || {
        for (what, step, form) in forms() {
            let source = |n: usize| format!("{PRELUDE}{}", form(n));
            let limit = MAX_NESTING.checked_div(step).unwrap_or(MAX_HEIGHT);
            let source = (0..=limit).rev().map(source).find(|source| parse(source).is_ok()).unwrap();
            assert!(format_source(&source).is_ok(), "{what}");
        }
        // The type that a `let` lacks is looked up from the bottom of one deep
        // program, in a function that is as deep.
        let (ifs, ends) = ("if 1 < 2 { ".repeat(124), " }".repeat(124));
        let why = parse(&format!("fn deep() returns Str {{ {ifs}{ends} }}\n{ifs}let a = deep(){ends}\n")).unwrap_err();
        assert!(why.contains("'a' needs a type"), "{why}");
    });
}

/// The terms of a chain are a list and nest nothing, so a program that another
/// one writes can have as many as it likes, in no more stack than two.
#[test]
fn a_chain_can_have_thousands_of_terms() {
    in_a_stack_of(SMALLEST_STACK, || {
        let terms = |link: &str, term: &str| vec![term; 5_000].join(link);
        let store = "store \"Cargo.toml\" into archive";
        for (condition, holds) in [
            (terms(" && ", "1 < 2"), true),
            (format!("{} && 1 > 2", terms(" && ", "1 < 2")), false),
            (terms(" || ", "1 > 2"), false),
            (format!("{} || 1 < 2", terms(" || ", "1 > 2")), true),
            (terms(" || ", "1 < 2 && 2 > 1"), true),
            (terms(" && ", "noisy < 1.0"), true),
            (format!("!({})", terms(" && ", "(1 < 2 || noisy > 1.0)")), false),
        ] {
            let noisy = "let noisy: Pool<Illumina> = simulate archive under Illumina\n";
            let source = format!("{PRELUDE}{noisy}if {condition} {{ {store} }}\nassert {}{condition}{}\n", if holds { "" } else { "!(" }, if holds { "" } else { ")" });
            let found = check_source(&source);
            assert!(found.ok, "{:?}", found.diagnostics.first());
            assert_eq!(analyze(&source).report.diagnostics, found.diagnostics);
            assert!(analyze_source(&source).ok);
            let program = parse(&source).unwrap();
            assert_eq!(program.clone(), program);
            effect_summary(&program);
            generate_docs(&program);
            serde_json::to_string(&program).unwrap();
            let formatted = format_source(&source).unwrap();
            assert_eq!(parse(&formatted).unwrap().declarations.len(), program.declarations.len());
            let stores = |plan: nucle_lang::SimulationPlan| plan.steps.iter().filter(|step| matches!(step.operation(), nucle_lang::SimulationStep::Store { .. })).count();
            assert_eq!(stores(compile_for_simulation(&source).unwrap()), usize::from(holds));
            execute_program(&mut NucleOS::new(1), &mut compile(&source).unwrap(), std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
            assert_eq!(nucle_lang::take_run_trace().effects.len(), usize::from(holds));
        }
    });
}

/// `(a && b) && c` is the chain of three it reads as, and other brackets stay.
#[test]
fn a_chain_is_the_same_with_brackets_around_its_start() {
    let condition = |source: &str| {
        let program = parse(&format!("if {source} {{ }}\n")).unwrap();
        let Declaration::If(decl) = &program.declarations[0] else { panic!("{source}") };
        decl.condition.clone()
    };
    assert_eq!(condition("(1 < 2 && 2 < 3) && 3 < 4"), condition("1 < 2 && 2 < 3 && 3 < 4"));
    assert_eq!(condition("(1 < 2 || 2 < 3) || 3 < 4"), condition("1 < 2 || 2 < 3 || 3 < 4"));
    assert_eq!(condition("1 < 2 || (2 < 3 && 3 < 4)"), condition("1 < 2 || 2 < 3 && 3 < 4"));
    for (one, other) in [("1 < 2 && (2 < 3 && 3 < 4)", "1 < 2 && 2 < 3 && 3 < 4"), ("(1 < 2 || 2 < 3) && 3 < 4", "1 < 2 || 2 < 3 && 3 < 4")] {
        assert_ne!(condition(one), condition(other));
    }
}

/// A plan and the error rates of calls go into function after function, each
/// of which can be as deep as the parser takes.
#[test]
fn calls_from_the_bottom_of_deep_expressions_are_followed_only_so_far() {
    in_the_smallest_stack(|| {
        let deep = |inner: &str| format!("{}{inner}{}", "match m { One(a) => quiet(), Two => ".repeat(115), " }".repeat(115));
        let mut source = PRELUDE.to_string();
        for i in 0..40 {
            source += &format!("fn f{i}(m: M) returns Void {{\n    let t: Void = {}\n}}\n", deep(&format!("f{}(m)", i + 1)));
        }
        source += "fn f40(m: M) returns Void {\n    store \"Cargo.toml\" into archive\n}\nlet t: Void = f0(M::Two)\n";
        assert!(analyze_source(&source).ok);
        let plan = compile_for_simulation(&source).unwrap();
        assert!(plan.optimiser_notes.iter().any(|note| note.contains("expressions deep")), "{:?}", plan.optimiser_notes);

        let deep = |inner: &str| format!("{}{inner}{}", "match m { One(a) => consensus_vote(p, coverage: 2x), Two => ".repeat(115), " }".repeat(115));
        let mut source = PRELUDE.to_string();
        for i in 0..40 {
            source += &format!("fn f{i}(m: M, p: Pool<Illumina>) returns Pool<Recovered> {{\n    let t: Pool<Recovered> = {}\n}}\n", deep(&format!("f{}(m, p)", i + 1)));
        }
        source += "fn f40(m: M, p: Pool<Illumina>) returns Pool<Recovered> {\n    let t: Pool<Recovered> = consensus_vote(p, coverage: 2x)\n}\nlet t: Pool<Recovered> = f0(M::Two, archive)\n";
        assert!(check_source(&source).ok);
    });
}

/// The deepest program the parser takes, in each form, through every pass.
#[test]
fn a_program_within_the_limit_goes_through_everything() {
    in_the_smallest_stack(|| {
        for (what, step, form) in forms() {
            let source = |n: usize| format!("{PRELUDE}{}", form(n));
            // `n` stops just short of the limit, whatever is around it.
            let limit = MAX_NESTING.checked_div(step).unwrap_or(MAX_HEIGHT);
            let n = (0..=limit).rev().find(|&n| parse(&source(n)).is_ok()).unwrap();
            assert!(n + 5 >= limit, "{what}: only {n}");
            let source = source(n);
            let found = check_source(&source);
            assert_eq!(analyze(&source).report.diagnostics, found.diagnostics, "{what}");
            assert_eq!(analyze_source(&source).ok, found.ok, "{what}");
            let program = parse(&source).unwrap();
            assert_eq!(program.clone(), program);
            effect_summary(&program);
            generate_docs(&program);
            serde_json::to_string(&program).unwrap();
            let formatted = format_source(&source).unwrap();
            assert_eq!(format_source(&formatted).unwrap(), formatted, "{what}");
            let _ = compile_for_simulation(&source);
            run_tests(&program, std::path::Path::new("."));
            match compile(&source) {
                // Closures nested in calls are nested calls too.
                Ok(mut plan) => match execute_program(&mut NucleOS::new(1), &mut plan, std::path::Path::new(".")) {
                    Ok(_) => {}
                    Err(why) => assert!(what == "closures in calls" && why.contains("maximum call depth"), "{what}: {why}"),
                },
                // What it is of is not a program that means something.
                Err(_) => assert!(["Ok", "question marks", "matches on matches"].contains(&what), "{what}: {:?}", found.diagnostics.first()),
            }
        }
    });
}

/// Functions that call themselves from the bottom of an expression, or of loops,
/// as deep as the parser takes.
fn endless(also: &[&str]) -> Vec<String> {
    let deep = |open: &str, inner: &str, close: &str, n: usize| format!("{}{inner}{}", open.repeat(n), close.repeat(n));
    let arms = |inner: &str, n: usize| deep("match m { One(a) => quiet(), Two => ", inner, " }", n);
    let mut bodies = vec![
        // One arm was enough in a build without optimisations.
        format!("let t: Void = {}", arms("again(m)", 1)),
        format!("let t: Void = {}", arms("again(m)", 120)),
        format!("let t: Void = {}", deep("note(", "again(m)", ")", 120)),
        format!("let t: Void = {}", arms("run(fn() -> Void { let u: Void = again(m) })", 60)),
        format!("let k: Fn(M) -> Void = fn(m: M) -> Void {{ let u: Void = {} }}\n    let t: Void = k(m)", arms("k(m)", 110)),
        deep("for f in files of archive { ", "let t: Void = again(m)", " }", 120),
    ];
    bodies.extend(also.iter().map(|before| format!("{before}\n    let t: Void = {}", arms("again(m)", 100))));
    bodies.iter().map(|body| format!("{PRELUDE}store \"Cargo.toml\" into archive\nfn again(m: M) returns Void {{\n    {body}\n}}\nlet t: Void = again(M::Two)\n")).collect()
}

/// A loop over files adds as much to the stack of a plan as anything, and what a
/// call it leaves out may do is not looked up from the bottom.
#[test]
fn a_plan_of_endless_recursion_from_deep_inside_is_one_that_stops() {
    in_the_smallest_stack(|| {
        // The check follows the calls of the last one as well, for what `y` is.
        for source in endless(&["let k: Fn(Void) -> Void = fn(y: Void) -> Void { store y into archive }\n    let u: Void = k(\"Cargo.toml\")"]) {
            let found = check_source(&source);
            assert!(found.ok, "{:?}\n{source}", found.diagnostics);
            let plan = compile_for_simulation(&source).unwrap();
            assert!(plan.optimiser_notes.iter().any(|note| note.starts_with("the plan ")), "{:?}\n{source}", plan.optimiser_notes);
        }
    });
}

/// The number of nested calls is limited, but not what each of them adds to
/// the stack: an expression as deep as the parser takes, for every call.
#[test]
fn endless_recursion_from_deep_inside_an_expression_is_an_ordinary_error() {
    for source in endless(&[]) {
        let mut plan = compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        let why = execute_program(&mut NucleOS::new(1), &mut plan, std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap_err();
        assert!(why.contains("exceeded the maximum call depth of 64"), "{why}\n{source}");
        // What it did up to there is on record.
        assert_eq!(nucle_lang::take_run_trace().effects.len(), 1);
    }
}

/// More bytes than a number holds are as many as it holds, which is more than
/// any file has. It ended a debug build, and wrapped around in another.
#[test]
fn a_size_past_the_largest_is_the_largest() {
    let size = |written: &str| {
        let program = parse(&format!("{PRELUDE}retrieve from archive where {{ size > {written} }}\n"))?;
        let Some(Declaration::Operation(Operation::Retrieve(op))) = program.declarations.last() else { panic!("{written}") };
        Ok::<_, String>(op.query[0].value.clone())
    };
    for written in ["18446744073709551615mb", "17592186044416mb", "18014398509481984KB"] {
        assert_eq!(size(written), Ok(QueryValue::SizeBytes(u64::MAX)), "{written}");
    }
    assert_eq!(size("17592186044415mb"), Ok(QueryValue::SizeBytes(17592186044415 << 20)));
    assert!(size("99999999999999999999kb").unwrap_err().contains("invalid size"));
}
