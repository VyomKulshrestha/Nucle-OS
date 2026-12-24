//! What a program is told about its mistakes: all of them that can be found,
//! the cause and not its consequences, and the way out that works.

use nucle_lang::{analyze, analyze_source, check_source, Lexer, Parser};

const POOL: &str = "pool a: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";

/// The errors, as `line code: message`.
fn errors(source: &str) -> Vec<String> {
    let report = check_source(source);
    let all: Vec<String> = report.diagnostics.iter().filter(|d| d.level == nucle_lang::DiagnosticLevel::Error).map(|d| format!("{} {}: {}", d.span.line, d.code, d.message)).collect();
    // The editor and the playground say the same.
    assert_eq!(analyze(source).report.diagnostics, report.diagnostics);
    let shown: Vec<String> = analyze_source(source).diagnostics.iter().filter(|d| d.level == "error").map(|d| format!("{} {}: {}", d.span.line, d.code, d.message)).collect();
    assert_eq!(shown, all);
    all
}

fn lines(source: &str) -> Vec<usize> {
    let found = errors(source);
    assert!(found.iter().all(|e| e.contains("E-PARSE-ERROR")), "{found:?}");
    found.iter().map(|e| e.split(' ').next().unwrap().parse().unwrap()).collect()
}

/// Only the first was shown, one run of the compiler at a time.
#[test]
fn every_statement_that_does_not_parse_is_reported() {
    let source = "pool a: DnaPool { codec: Ternery, redundancy: 4x, profile: Illumina }\npool b: DnaPool { codec: Ternary, redundancy: 4x, profile: Ilumina }\nstroe \"a.txt\" into a\nstore \"b.txt\" into b\n";
    assert_eq!(lines(source), [1, 2, 3]);
    // The first is the one the parser stops at by itself.
    let first = Parser::new(Lexer::new(source).tokenize().unwrap()).parse_program().unwrap_err();
    assert!(errors(source)[0].ends_with(&first.to_string()), "{first}");

    for (source, expected) in [
        // In blocks of every kind, and after them.
        ("fn f() returns Void {\n    stroe \"a\" into a\n    store \"b\" into a\n    delete \"b\" form a\n}\nlte x: Void = f()\nstore \"c\" into a\n", vec![2, 4, 6]),
        ("test \"t\" {\n    if 1 < 2 {\n        stor \"a\" into a\n    } else {\n        for f in [\"x\", \"y\"] {\n            let c: Fn() -> Void = fn() -> Void {\n                stor \"b\" into a\n            }\n            stor \"c\" into a\n        }\n    }\n}\nstor \"d\" into a\n", vec![3, 7, 9, 13]),
        // One that goes on over several lines is one mistake.
        ("pool a: DnaPool {\n    codec: Ternery,\n    redundancy: 4x,\n    profile: Ilumina\n}\nlet r: Result<DnaFile, Str> =\n    stroe \"a\"\n        into a\nlet s: Str = match r {\n    Ok(f) -> \"a\",\n    Err(why) => \"b\",\n}\nstore \"b\" into a\n", vec![2, 7, 10]),
        // What is missing at the end of a line shows there.
        ("let x: Str\nstore \"a\" into a\nlet y: = \"b\"\n", vec![1, 3]),
        // A bracket that is not closed ends with the statement, or the file.
        ("pool a: DnaPool { codec: Ternary, redundancy: 4x\npool b: DnaPool { codec: Ternary, redundancy: 4x, profile: Ilumina }\nstore \"a\" into a\n", vec![2, 2]),
        ("fn f() returns Void {\n    store \"a\" into a\nfn g() returns Void {\n    stroe \"b\" into a\n}\n", vec![4, 5]),
        ("fn f() returns Void {\n    if 1 < 2 {\n", vec![2]),
        // One too many is one mistake.
        ("store \"a\" into a\n}\nstore \"b\" into a\nstroe \"c\" into a\n", vec![2, 4]),
        // Without indentation.
        ("fn f() returns Void {\nstroe \"a\" into a\nstore \"b\" into a\nstroe \"c\" into a\n}\nstore \"d\" into a\n", vec![2, 4]),
    ] {
        assert_eq!(lines(source), expected, "{source}");
    }
    // A type parameter ends with its function, however that ends.
    assert_eq!(lines("fn f<P>(p: Pool<P>) returns Void {\n    stroe \"a\" into p\n}\nfn g(p: Pool<P>) returns Void { }\n"), [2, 4]);
}

#[test]
fn a_program_of_mistakes_is_reported_up_to_a_point() {
    let source = "stroe \"a.txt\" into a\n".repeat(5_000);
    assert_eq!(lines(&source), (1..=20).collect::<Vec<_>>());
    let deep = format!("{}{}", "if 1 < 2 {\n".repeat(3_000), "}\n".repeat(3_000));
    assert!(lines(&deep).len() <= 20);
    for n in 0..200 {
        // Every way to break a program off is reported, and ends.
        let whole = "fn f<P>(p: Pool<P>) returns Result<Str, Str> {\n    let r: Str = match x { Ok(f) => \"a\", _ => g(fn() -> Void { store \"a\" into p { coverage: 3x } }) }\n    if a < 2 && !(b > 1) { retrieve where { x: 1 } from p } else { }\n}\n";
        let _ = check_source(&whole[..n.min(whole.len())]);
        let _ = check_source(&whole[n.min(whole.len())..]);
    }
}

/// A `let` that is wrong gives no value of the right type either, and saying so
/// first hid what was wrong.
#[test]
fn a_mistake_in_the_last_line_is_reported_once() {
    for (source, code) in [
        ("fn f() returns Result<Void, Str> {\n    let ok: Result<Void, Str> = Ok(\"done\")\n}\n", "3 E-BINDING-TYPE-MISMATCH"),
        ("fn f() returns Result<DnaFile, Str> {\n    let s: DnaFile = store \"a.txt\" into a\n}\n", "3 E-BINDING-RESULT-TYPE-MISMATCH"),
        ("fn f() returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(a, coverage: 5x)\n}\n", "3 E-CONSENSUS-INVALID-SOURCE"),
        ("fn f() returns Str {\n    let s: DnaFile = \"x\"\n}\n", "3 E-BINDING-TYPE-MISMATCH"),
        ("let c: Fn() -> Pool<Recovered> = fn() -> Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(b, coverage: 5x)\n}\n", "3 E-CONSENSUS-INVALID-SOURCE"),
    ] {
        let found = errors(&format!("{POOL}{source}"));
        assert!(matches!(&found[..], [one] if one.starts_with(code)), "{source}: {found:?}");
    }
    // One that is right, of the wrong type, still is.
    let found = errors("fn f() returns Pool<Recovered> {\n    let s: Str = \"x\"\n}\n");
    assert!(matches!(&found[..], [one] if one.starts_with("2 E-RETURN-TYPE-MISMATCH")), "{found:?}");
}

/// The `delete` that lacks a confirmation comes before the `let` around it.
#[test]
fn the_cause_comes_before_what_follows_from_it() {
    let found = errors(&format!("{POOL}fn act() returns Void {{\n    let g: Result<Void, Str> = delete \"a.txt\" from a\n}}\nlet z: Void = act()\n"));
    let codes: Vec<&str> = found.iter().map(|e| e.split(':').next().unwrap()).collect();
    assert_eq!(codes, ["3 E-DELETE-UNCONFIRMED", "3 E-SYNTHESIS-UNCONFIRMED", "5 E-SYNTHESIS-UNCONFIRMED"]);
    assert!(found[1].contains("`confirm physical_key`") && !found.iter().any(|e| e.contains("hardware")), "{found:?}");
}

/// "undeclared pool binding 'a' (did you mean 'b'?)", of two declared pools.
#[test]
fn a_declared_pool_has_no_error_rate_and_no_reads() {
    let two = format!("{POOL}pool b: DnaPool {{ codec: Ternary, redundancy: 4x, profile: Nanopore }}\n");
    for (statement, code) in [("if a > 0.1 { }", "E-CONDITION-UNDECLARED"), ("assert 1 < a", "E-CONDITION-UNDECLARED"), ("let q: Pool<Recovered> = consensus_vote(a, coverage: 5x)", "E-CONSENSUS-INVALID-SOURCE")] {
        let found = errors(&format!("{two}{statement}\n"));
        assert!(matches!(&found[..], [one] if one.contains(code) && one.contains("'a' is a declared pool") && one.contains("simulate a under Illumina") && !one.contains("did you mean")), "{found:?}");
    }
    let file = "let r: Result<DnaFile, Str> = store \"a.txt\" into a\n";
    for statement in ["assert r > 1", "let q: Pool<Recovered> = consensus_vote(r, coverage: 5x)"] {
        let found = errors(&format!("{two}{file}{statement}\n"));
        assert!(matches!(&found[..], [one] if one.contains("'r' is a Result<DnaFile, Str>")), "{found:?}");
    }
    // One that is not there is likely one that is.
    let found = errors(&format!("{two}let reads: Pool<Illumina> = simulate a under Illumina\nassert raeds < 1\nlet q: Pool<Recovered> = consensus_vote(raeds, coverage: 5x)\n"));
    assert!(found.len() == 2 && found.iter().all(|e| e.contains("did you mean 'reads'?")), "{found:?}");
}

/// Functions can be called above their declaration, and pools not used.
/// A pool that stands above is not "declared further down" because a `let` has
/// taken its name, whether or not that went well.
#[test]
fn a_pool_whose_name_a_let_has_taken_is_not_declared_too_late() {
    let hot = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";
    let uses = [
        "store \"a.txt\" into hot",
        "delete \"a.txt\" from hot confirm physical_key",
        "retrieve from hot",
        "for f in files of hot { }",
        "let n: Pool<Illumina> = simulate hot under Illumina",
        "let n: Pool<Illumina> = sequence hot via Illumina confirm sequencing",
        "let n: Pool<Twist> = synthesise hot via Twist confirm synthesis",
        "pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into hot }",
    ];
    for used in uses {
        // The `let` has an error, and that is the first one.
        let found = errors(&format!("{hot}fn f() returns Void {{\n    let hot: Str = 3\n    {used}\n}}\n"));
        assert!(matches!(&found[..], [_, one] if one.contains("'hot' is not the pool declared on line 1 here: a `let` has taken the name, and that has an error")), "{used}: {found:?}");
        let found = errors(&format!("{hot}fn f() returns Void {{\n    let hot: Str = \"b\"\n    {used}\n}}\n"));
        assert!(matches!(&found[..], [one] if one.contains("'hot' is a Str here")), "{used}: {found:?}");
        // On one line with it.
        let found = errors(&format!("{used} {hot}"));
        assert!(matches!(&found[..], [one] if one.contains("'hot' is declared further down, on line 1")), "{used}: {found:?}");
    }
}

#[test]
fn a_pool_that_is_declared_too_late_is_said_to_be() {
    let late = "pool late: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";
    for statement in [
        "store \"a.txt\" into late",
        "delete \"a.txt\" from late confirm physical_key",
        "retrieve from late",
        "for f in files of late { }",
        "let n: Pool<Illumina> = simulate late under Illumina",
        "let n: Pool<Illumina> = sequence late via Illumina confirm sequencing",
        "let n: Pool<Twist> = synthesise late via Twist confirm synthesis",
        "pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into late }",
        "fn put() returns Void { store \"a.txt\" into late }",
        "let n: Pool<Illumina> = same(late)\nfn same(p: Pool<Illumina>) returns Pool<Illumina> { let q: Pool<Illumina> = p }",
    ] {
        let source = format!("{statement}\n{late}");
        let line = statement.lines().count() + 1;
        let found = errors(&source);
        assert!(found.len() == 1 && found[0].contains(&format!("'late' is declared further down, on line {line}")), "{statement}: {found:?}");
    }
    let found = errors(&format!("{POOL}store \"a.txt\" into b\n"));
    assert!(matches!(&found[..], [one] if one.contains("'b' is not declared (did you mean 'a'?)")), "{found:?}");
}

/// The closure came through a type that had the ceiling the message asked for,
/// and an enum of the same name that had not.
#[test]
fn a_ceiling_is_asked_for_in_every_enum_of_the_name() {
    let found = errors(&format!(
        "{POOL}fn run(a: Fn() -> Void confirm hardware) returns Void {{\n    let x: Void = a()\n}}\nfn note() returns Void {{ }}\nfn mk() returns L {{\n    enum L {{ Run(Fn() -> Void), Skip }}\n    let j: L = L::Run(fn() -> Void {{ delete \"a.txt\" from a confirm physical_key }})\n}}\nfn use(j: L) returns Void {{\n    enum L {{ Run(Fn() -> Void confirm hardware), Skip }}\n    let t: Void = match j {{\n        Run(g) => run(g),\n        Skip => note(),\n    }}\n}}\nlet t: Void = use(mk())\n"
    ));
    assert!(matches!(&found[..], [one] if one.contains("in each enum of that name if there are several")), "{found:?}");
}

/// "but got an unsupported value", of a name that was misspelt.
#[test]
fn an_argument_that_does_not_fit_is_named() {
    let note = format!("{POOL}fn note(why: Str) returns Void {{ }}\nlet reason: Str = \"x\"\n");
    for (argument, says) in [
        ("raeson", "'raeson' is not declared (did you mean 'reason'?)"),
        ("a", "got the pool 'a'"),
        ("a < 1", "got a condition"),
        ("fn() -> Void { }", "got a closure"),
        ("store \"a.txt\" into a", "got Result<DnaFile, Str>"),
    ] {
        let found = errors(&format!("{note}let x: Void = note({argument})\n"));
        assert!(matches!(&found[..], [one] if one.ends_with(&format!("parameter 'why' expects Str, but {says}"))), "{argument}: {found:?}");
    }
    // What is wrong inside it is the mistake.
    let found = errors(&format!("{note}let x: Void = note(nowhere(reason))\n"));
    assert!(matches!(&found[..], [one] if one.contains("E-FUNCTION-UNDECLARED")), "{found:?}");
}

/// The message was "expected 'seq'", which is the one value that goes without
/// a type.
#[test]
fn a_let_without_a_type_is_told_which() {
    let program = "pool a: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nlet noisy: Pool<Illumina, 0.35%> = simulate a under Illumina\nenum Job { Keep, Wipe(Str) }\nfn later(k: Fn() -> Void) returns Result<Job, Str> { let r: Result<Job, Str> = Ok(Job::Keep) }\nfn any<P>(q: Pool<P>) returns Pool<P> { let r: Pool<P> = q }\nlet made: Fn() -> DnaFile = fn() -> DnaFile { let f: DnaFile = early() }\n";
    for (value, ty) in [
        ("store \"a.txt\" into a", Some("Result<DnaFile, Str>")),
        ("delete \"a.txt\" from a confirm physical_key", Some("Result<Void, Str>")),
        ("retrieve from a", Some("Void")),
        ("simulate a under Nanopore", Some("Pool<Nanopore>")),
        ("consensus_vote(noisy, coverage: 10x)", Some("Pool<Recovered>")),
        ("noisy", Some("Pool<Illumina, 0.35%>")),
        ("later(quiet)", Some("Result<Job, Str>")),
        ("made()", Some("DnaFile")),
        ("made", Some("Fn() -> DnaFile")),
        ("fn(s: Str) -> Void { }", Some("Fn(Str) -> Void")),
        ("Job::Wipe(\"x\")", Some("Job")),
        ("Ok(Job::Keep)", Some("Result<Job, Str>")),
        ("match later(quiet) { Ok(j) => j, Err(why) => Job::Keep }", Some("Job")),
        ("Err(\"no\")", None),
        ("any(noisy)", None),
    ] {
        let report = nucle_lang::check_source(&format!("{program}let x = {value}\n"));
        let says = ty.map_or("'x' needs a type: write `let x: T = ...`, where T is the type of its value".to_string(), |ty| format!("'x' needs a type: write `let x: {ty} = ...`"));
        let found: Vec<_> = report.diagnostics.iter().map(|d| (d.code.as_str(), d.span.line, d.span.column)).collect();
        assert_eq!(found, [("E-PARSE-ERROR", 7, 5)], "{:?}", report.diagnostics);
        assert!(report.diagnostics[0].message.contains(&says), "{value}: {}", report.diagnostics[0].message);
    }
    // In a function, `?` leaves what the `Result` holds.
    let inside = nucle_lang::check_source(&format!("{program}fn f() returns Result<Str, Str> {{\n    let x = later(quiet)?\n}}\n"));
    assert!(inside.diagnostics[0].message.contains("write `let x: Job = ...`"), "{:?}", inside.diagnostics);
    let text = nucle_lang::check_source("let x = \"a.txt\"\n");
    assert!(text.diagnostics[0].message.contains("write `let x: Str = ...`, or `let x: File = ...` for a path"), "{:?}", text.diagnostics);
    assert!(nucle_lang::check_source("let x = seq\"ACCTGATTGCAG\"\n").ok);
}

/// Something missing at the end of a line was looked for at the start of the
/// next, and the next statement went down with it.
#[test]
fn what_is_missing_at_the_end_of_a_line_is_missing_there() {
    let pool = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";
    for (source, expected) in [
        (format!("{pool}store \"a.txt\" into\nstore \"b.txt\" into nowhere\n"), vec![(2, "expected pool name")]),
        (format!("{pool}retrieve from\nlet x: Str = \"a\"\n"), vec![(2, "expected pool name")]),
        (format!("{pool}delete \"a.txt\"\nstore \"b.txt\" into hot\n"), vec![(2, "expected 'from'")]),
        (format!("{pool}store into hot\nlet y: Str =\n"), vec![(2, "expected 'into'"), (3, "expected expression")]),
        (format!("{pool}let x:\n"), vec![(2, "expected type")]),
        ("pool a: DnaPool { codec: Ternary, redundancy: 4x }\npool b: DnaPool { profile: Illumina }\nstore \"a.txt\" into a\n".to_string(), vec![(1, "pool missing profile"), (2, "pool missing codec")]),
        (format!("{pool}store \"a.txt\" into hot {{ expect recovery > 1e999% }}\n"), vec![(2, "invalid recovery percentage '1e999%'")]),
        ("fn f() returns Sequence { seq s: Sequence = \"ACCTGATTGCAG\" }\nlet z: Sequence = f()\n".to_string(), vec![(2, "a `let` of type Sequence takes only a literal")]),
        ("/// Of a let.\nlet z: Str = \"a\"\n".to_string(), vec![(2, "pool/strand/seq/fn/enum/pipeline")]),
    ] {
        let found: Vec<(usize, String)> = nucle_lang::check_source(&source).diagnostics.into_iter().map(|d| (d.span.line, d.message)).collect();
        assert_eq!(found.iter().map(|(line, _)| *line).collect::<Vec<_>>(), expected.iter().map(|(line, _)| *line).collect::<Vec<_>>(), "{found:?}\n{source}");
        assert!(found.iter().zip(&expected).all(|((_, message), (_, part))| message.contains(part)), "{found:?}\n{source}");
    }
    // A pool can be called what a statement starts with, and its name can be on
    // the next line, as in 1.0.
    for program in [
        "pool store: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nstore \"a.txt\" into\nstore\nstore \"b.txt\" into\n    store { tag: \"x\" }\nretrieve from\n    store where { tag = x }\ndelete \"a.txt\" from\n    store confirm physical_key\n",
        "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nstore \"a.txt\" into\n    hot\n",
    ] {
        assert!(nucle_lang::check_source(program).ok, "{:?}", nucle_lang::check_source(program).diagnostics);
    }
}

/// The end of the file was told "expected declaration", with a list of all there
/// are, and the block that has no end was not named.
#[test]
fn a_block_without_an_end_is_named() {
    let ends = |line: usize, more: &str| format!("a '}}' is missing: the file ends inside the block that opens on line {line}{more}");
    let one_more = ", and 1 more around it";
    for (source, line, message) in [
        ("fn f() returns Void {\n    let x: Str = \"a\"\n    if 1 < 2 {\n        let y: Str = \"b\"\n\n", 4, ends(3, one_more)),
        ("fn f() returns Void {\n    let x: Str = \"a\"\nfn g() returns Void {\n}\n", 4, ends(1, "")),
        ("let c: Fn() -> Void = fn() -> Void {\n", 1, ends(1, "")),
        ("test \"t\" {\n    for x in [\"a\"] {\n    }\n", 3, ends(1, "")),
        ("pool a: DnaPool {\n    codec: Ternary,\n", 2, ends(1, "")),
        ("enum E {\n    A,\n    B\n", 3, ends(1, "")),
        ("import { clear", 1, ends(1, "")),
        ("enum E { A, B }\nlet s: Str = match E::A {\n    A => \"a\",\n", 3, ends(2, "")),
        ("pipeline p {\n    encode \"a\" using Ternary,\n", 2, ends(1, "")),
    ] {
        let found: Vec<(usize, String)> = nucle_lang::check_source(source).diagnostics.into_iter().map(|d| (d.span.line, d.message)).collect();
        assert!(matches!(&found[..], [(at, said)] if *at == line && said.contains(&message)), "{found:?}\n{source}");
    }
    // What a statement still wants comes first.
    let wants = nucle_lang::check_source("fn f() returns Void {\n    let x: Str =\n").diagnostics;
    assert!(wants[0].message.contains("expected expression"), "{wants:?}");
}

/// Two names equally close to a misspelled one: the suggestion is the first of
/// them by the alphabet, whatever order a map has them in, which changes from
/// one map to the next.
#[test]
fn the_same_name_is_suggested_every_time() {
    let start = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\npool hat: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\npool hit: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nenum Tier { A }\nenum Tied { A }\nenum Ties { A }\nfn take() returns Void { }\nfn tape() returns Void { }\nfn tame() returns Void { }\nlet runs: Pool<Illumina> = simulate hot under Illumina\nlet rugs: Pool<Illumina> = simulate hot under Illumina\nlet rubs: Pool<Illumina> = simulate hot under Illumina\n";
    for (body, says) in [
        ("let x: Void = tare()\n", "function 'tare' is undeclared (did you mean 'take'?)"),
        ("store \"a.txt\" into hut\n", "'hut' is not declared (did you mean 'hat'?)"),
        ("let x: Tie = Tier::A\n", "(did you mean 'Tied'?)"),
        ("let v: Pool<Recovered> = consensus_vote(ruts, coverage: 10x)\n", "(did you mean 'rubs'?)"),
        ("if ruts < 1 { }\n", "(did you mean 'rubs'?)"),
        ("fn f(p: Pool<Illumina>) returns Void { }\nlet x: Void = f(ruts)\n", "(did you mean 'rubs'?)"),
        ("fn f(s: Str) returns Void { }\nlet x: Void = f(ruts)\n", "(did you mean 'rubs'?)"),
    ] {
        let said: std::collections::BTreeSet<Vec<String>> = (0..30).map(|_| nucle_lang::check_source(&format!("{start}{body}")).diagnostics.into_iter().map(|d| d.message).collect()).collect();
        assert!(said.len() == 1, "{body}: {} answers, {said:?}", said.len());
        assert!(said.iter().flatten().any(|message| message.contains(says)), "{body}: {said:?}");
    }
}
