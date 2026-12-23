//! What a program is told about its mistakes: all of them that can be found,
//! the cause and not its consequences, and the way out that works.

use nucle_lang::{analyze, analyze_source, check_source, Lexer, Parser};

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
        // What is missing at the end of a line shows at the start of the next.
        ("let x: Str\nstore \"a\" into a\nlet y: = \"b\"\n", vec![2, 3]),
        // A bracket that is not closed ends with the statement, or the file.
        ("pool a: DnaPool { codec: Ternary, redundancy: 4x\npool b: DnaPool { codec: Ternary, redundancy: 4x, profile: Ilumina }\nstore \"a\" into a\n", vec![2, 2]),
        ("fn f() returns Void {\n    store \"a\" into a\nfn g() returns Void {\n    stroe \"b\" into a\n}\n", vec![4, 6]),
        ("fn f() returns Void {\n    if 1 < 2 {\n", vec![3]),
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
