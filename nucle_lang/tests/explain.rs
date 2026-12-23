use nucle_lang::{Lexer, Parser};
use nucle_lang::effects::effect_summary;
use nucle_lang::middle::lower_program;
use nucle_lang::diagnostics::generate_explanation;

#[test]
fn test_explain_redundancy_bump() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 1x, profile: Nanopore }
        store "data.bin" into archive
    "#;
    let tokens = Lexer::new(src).tokenize().unwrap();
    let program = Parser::new(tokens).parse_program().unwrap();
    let summary = effect_summary(&program);
    let mir_program = lower_program(&program);
    let notes = mir_program.notes;
    let explanation = generate_explanation(&notes, &summary);

    assert!(explanation.contains("raised redundancy"), "Expected explanation to mention redundancy bump, got:\n{}", explanation);
    assert!(explanation.contains("data.bin"), "Expected explanation to mention data.bin");
    assert!(explanation.contains("Nanopore"), "Expected explanation to mention Nanopore");
}

#[test]
fn test_explain_unconfirmed_delete() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        delete "critical.bin" from archive
    "#;
    let tokens = Lexer::new(src).tokenize().unwrap();
    let program = Parser::new(tokens).parse_program().unwrap();
    let summary = effect_summary(&program);
    let mir_program = lower_program(&program);
    let notes = mir_program.notes;
    let explanation = generate_explanation(&notes, &summary);

    assert!(explanation.contains("delete 'critical.bin'"), "Expected explanation to mention delete, got:\n{}", explanation);
    assert!(explanation.contains("REQUIRES CONFIRMATION"), "Expected explanation to mention REQUIRES CONFIRMATION, got:\n{}", explanation);
    assert!(explanation.contains("permanently destroys physical DNA tubes"), "Expected explanation to mention physical DNA destruction");
}

/// A store asks for no confirmation, and was listed as `[CONFIRMED]` when the
/// program had none. Only a `confirm` that is written confirms something.
#[test]
fn only_what_carries_a_confirmation_is_called_confirmed() {
    let pool = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\nfn put() returns Void {\n    store \"a.txt\" into archive\n}\nfn wipe() returns Void {\n    delete \"a.txt\" from archive confirm physical_key\n}\nfn run(act: Fn() -> Void confirm hardware) returns Void {\n    let x: Void = act()\n}\n";
    for (statement, status) in [
        ("store \"a.txt\" into archive", "NO CONFIRMATION NEEDED"),
        ("let r: Result<DnaFile, Str> = store \"a.txt\" into archive", "NO CONFIRMATION NEEDED"),
        ("pipeline p { encode \"a.txt\" using Ternary, protect with redundancy 4x, store into archive }", "NO CONFIRMATION NEEDED"),
        ("let x: Void = put()", "NO CONFIRMATION NEEDED"),
        ("simulate store \"a.txt\" into archive { coverage: 5x }", "SAFE (Pure)"),
        ("delete \"a.txt\" from archive confirm physical_key", "CONFIRMED"),
        ("let made: Pool<Twist> = synthesise archive via Twist confirm hardware", "CONFIRMED"),
        ("let x: Void = wipe()", "CONFIRMED"),
        ("fn both() returns Void {\n    let x: Void = put()\n    let y: Void = wipe()\n}", "CONFIRMED"),
        ("let x: Void = run(put)", "CONFIRMED"),
        ("delete \"a.txt\" from archive", "REQUIRES CONFIRMATION"),
        ("let made: Pool<Twist> = synthesise archive via Twist", "REQUIRES CONFIRMATION"),
    ] {
        let source = format!("{pool}{statement}\n");
        let program = Parser::new(Lexer::new(&source).tokenize().unwrap()).parse_program().unwrap();
        let explanation = generate_explanation(&lower_program(&program).notes, &effect_summary(&program));
        let line = explanation.lines().rfind(|line| line.starts_with("- ")).unwrap();
        assert!(line.ends_with(&format!("[{status}]")), "{statement}: {line}");
    }
}
