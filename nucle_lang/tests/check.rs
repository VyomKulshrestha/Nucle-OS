use nucle_lang::{check_source, Diagnostic, DiagnosticLevel};

/// Slice out the 1-based source line a diagnostic's span points at, so
/// tests can assert the span lands on the actual offending line instead
/// of just trusting that *some* span (possibly `Span::default()`, all
/// zeros -- meaning "no real position") is attached.
fn line_at<'a>(source: &'a str, diagnostic: &Diagnostic) -> &'a str {
    source.lines().nth(diagnostic.span.line.saturating_sub(1)).unwrap_or("")
}

#[test]
fn test_check_valid_program() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        store "README.md" into archive { redundancy: 4x, tag: ["medical", "critical"] }
    "#;
    let report = check_source(src);
    assert!(report.ok, "Expected valid program to pass check, got diagnostics: {:?}", report.diagnostics);
    let has_errors = report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error);
    assert!(!has_errors, "Expected no error diagnostics for a valid program, got: {:?}", report.diagnostics);
}

#[test]
fn test_check_lex_error() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        store "README.md into archive
    "#;
    let report = check_source(src);
    assert!(!report.ok, "Expected program with lex error to fail check");
    assert!(!report.diagnostics.is_empty(), "Expected diagnostics for lex error");
    let diagnostic = report.diagnostics.iter().find(|d| {
        d.level == DiagnosticLevel::Error && d.message.contains("lex error")
    });
    let diagnostic = diagnostic.expect("Expected diagnostics to contain 'lex error'");
    assert_eq!(diagnostic.code, "E-LEX-ERROR");
    assert_ne!(diagnostic.span.line, 0, "lex error diagnostic has no real source span");
    assert!(
        line_at(src, diagnostic).contains("README.md"),
        "lex error span should point at the unterminated string's line, got line {}: {:?}",
        diagnostic.span.line, line_at(src, diagnostic)
    );
}

#[test]
fn test_check_parse_error() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        store "README.md" archive
    "#;
    let report = check_source(src);
    assert!(!report.ok, "Expected program with parse error to fail check");
    assert!(!report.diagnostics.is_empty(), "Expected diagnostics for parse error");
    let diagnostic = report.diagnostics.iter().find(|d| {
        d.level == DiagnosticLevel::Error && d.message.contains("parse error")
    });
    let diagnostic = diagnostic.expect("Expected diagnostics to contain 'parse error'");
    assert_eq!(diagnostic.code, "E-PARSE-ERROR");
    assert_ne!(diagnostic.span.line, 0, "parse error diagnostic has no real source span");
    assert!(
        line_at(src, diagnostic).contains("archive"),
        "parse error span should point at the malformed store statement's line, got line {}: {:?}",
        diagnostic.span.line, line_at(src, diagnostic)
    );
}

#[test]
fn test_check_type_error() {
    let src = r#"
        store "README.md" into archive
    "#;
    let report = check_source(src);
    assert!(!report.ok, "Expected program with type error to fail check");
    assert!(!report.diagnostics.is_empty(), "Expected diagnostics for type error");
    let diagnostic = report.diagnostics.iter().find(|d| {
        d.level == DiagnosticLevel::Error && (d.message.contains("is not declared") || d.message.contains("undeclared"))
    });
    let diagnostic = diagnostic.expect("Expected diagnostics to contain 'is not declared'");
    assert_eq!(diagnostic.code, "E-STORE-POOL-UNDECLARED");
    assert_ne!(diagnostic.span.line, 0, "type error diagnostic has no real source span");
    assert!(
        line_at(src, diagnostic).contains("store"),
        "type error span should point at the store statement's line, got line {}: {:?}",
        diagnostic.span.line, line_at(src, diagnostic)
    );
}

#[test]
fn test_check_effect_confirmation_error() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }
        delete "old.bin" from archive
    "#;
    let report = check_source(src);
    assert!(!report.ok, "Expected program with missing effect confirmation to fail check");
    assert!(!report.diagnostics.is_empty(), "Expected diagnostics for effect error");
    let diagnostic = report.diagnostics.iter().find(|d| {
        d.level == DiagnosticLevel::Error && d.message.contains("requires explicit physical key confirmation")
    });
    let diagnostic = diagnostic.expect("Expected diagnostics to contain confirmation error");
    assert_eq!(diagnostic.code, "E-DELETE-UNCONFIRMED");
    assert_ne!(diagnostic.span.line, 0, "effect confirmation diagnostic has no real source span");
    assert!(
        line_at(src, diagnostic).contains("delete"),
        "confirmation error span should point at the delete statement's line, got line {}: {:?}",
        diagnostic.span.line, line_at(src, diagnostic)
    );
}

#[test]
fn test_check_suggests_similar_pool_name_on_typo() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        store "README.md" into archiv
    "#;
    let report = check_source(src);
    assert!(!report.ok);
    let diagnostic = report.diagnostics.iter().find(|d| d.code == "E-STORE-POOL-UNDECLARED");
    let diagnostic = diagnostic.expect("Expected an E-STORE-POOL-UNDECLARED diagnostic");
    assert!(
        diagnostic.message.contains("did you mean 'archive'?"),
        "Expected a same-scope near-match suggestion, got: {:?}",
        diagnostic.message
    );
}

#[test]
fn test_check_suggests_similar_import_name_on_typo() {
    let src = r#"import { medical_archiv } from "nuclescript/presets""#;
    let report = check_source(src);
    assert!(!report.ok);
    let diagnostic = report.diagnostics.iter().find(|d| d.code == "E-IMPORT-UNKNOWN-ITEM");
    let diagnostic = diagnostic.expect("Expected an E-IMPORT-UNKNOWN-ITEM diagnostic");
    assert!(
        diagnostic.message.contains("did you mean 'medical_archive'?"),
        "Expected a same-scope near-match suggestion, got: {:?}",
        diagnostic.message
    );
}

#[test]
fn test_check_suggests_similar_function_name_on_typo() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        fn archiv_it(source: Pool<Illumina>) -> Pool<Recovered> {
            let result: Pool<Recovered> = consensus_vote(source, coverage: 10x)
        }
        let out: Pool<Recovered> = archive_it(archive)
    "#;
    let report = check_source(src);
    assert!(!report.ok);
    let diagnostic = report.diagnostics.iter().find(|d| d.code == "E-FUNCTION-UNDECLARED");
    let diagnostic = diagnostic.expect("Expected an E-FUNCTION-UNDECLARED diagnostic");
    assert!(
        diagnostic.message.contains("did you mean 'archiv_it'?"),
        "Expected a same-scope near-match suggestion, got: {:?}",
        diagnostic.message
    );
}

/// The last of two values counts, as it always has, and the others are said to
/// be lost.
#[test]
fn an_option_given_twice_is_warned_of() {
    let repeated = |source: &str| -> Vec<(usize, String)> {
        nucle_lang::check_source(source).diagnostics.into_iter().filter(|d| d.code == "E-OPTION-REPEATED").map(|d| (d.span.line, d.message)).collect()
    };
    let says = |option: &str, values: &str, last: &str| format!("'{option}' is given {values} and {last}; the last one counts, {last}");
    let pool = "pool p: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";
    for (source, line, message) in [
        ("pool p: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina, redundancy: 5x }\n".to_string(), 1, says("redundancy", "2 times, as 3x", "5x")),
        ("pool p: DnaPool { codec: Ternary,\n codec: Hedges, redundancy: 3x, profile: Illumina }\n".to_string(), 2, says("codec", "2 times, as Ternary", "Hedges")),
        ("pool p: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina, profile: Twist, profile: IDT }\n".to_string(), 1, says("profile", "3 times, as Illumina, Twist", "IDT")),
        ("pool p: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina, storage: silica at 4C, storage: bone at -20C }\n".to_string(), 1, says("storage", "2 times, as silica at 4C", "bone at -20C")),
        (format!("{pool}store \"a.txt\" into p {{ coverage: 4x, coverage: 9x }}\n"), 2, says("coverage", "2 times, as 4x", "9x")),
        (format!("{pool}let r: Result<DnaFile, Str> = store \"a.txt\" into p {{ retain: 10y, retain: 5y }}\n"), 2, says("retain", "2 times, as 10y", "5y")),
        (format!("{pool}store \"a.txt\" into p {{ expect recovery > 90%, expect recovery > 99% }}\n"), 2, says("expect recovery", "2 times, as 90%", "99%")),
        ("decode reads \"r\" against \"s\" { limit: 5, limit: 9 }\n".to_string(), 1, says("limit", "2 times, as 5", "9")),
    ] {
        assert_eq!(repeated(&source), [(line, message)], "{source}");
    }
    // Nothing is lost of one that is given the same value again.
    assert!(repeated("pool p: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina, redundancy: 3x }\n").is_empty());
}
