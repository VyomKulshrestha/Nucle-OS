use nucle_lang::typeck::check_and_desugar;
use nucle_lang::{check_source, Declaration, Operation, Program};

fn parse(src: &str) -> Program {
    let tokens = nucle_lang::Lexer::new(src).tokenize().unwrap();
    nucle_lang::Parser::new(tokens).parse_program().unwrap()
}

#[test]
fn if_true_branch_is_taken_and_desugared_away() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 0.1 {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        } else {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "expected no errors, got: {:?}", report.diagnostics);
    assert!(!desugared.declarations.iter().any(|d| matches!(d, Declaration::If(_))));

    let recovered = desugared
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Let(binding) if binding.name == "recovered" => Some(binding),
            _ => None,
        })
        .expect("expected a 'recovered' binding to survive desugaring");
    match &recovered.expr {
        nucle_lang::Expr::FunctionCall { name, args, .. } if name == "consensus_vote" => {
            assert_eq!(args[1], nucle_lang::Expr::Number(10.0));
        }
        other => panic!("expected consensus_vote call, got {:?}", other),
    }
}

#[test]
fn if_false_branch_falls_through_to_else() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 10.0 {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        } else {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "expected no errors, got: {:?}", report.diagnostics);

    let recovered = desugared
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Let(binding) if binding.name == "recovered" => Some(binding),
            _ => None,
        })
        .expect("expected a 'recovered' binding to survive desugaring");
    match &recovered.expr {
        nucle_lang::Expr::FunctionCall { name, args, .. } if name == "consensus_vote" => {
            assert_eq!(args[1], nucle_lang::Expr::Number(2.0));
        }
        other => panic!("expected consensus_vote call, got {:?}", other),
    }
}

#[test]
fn if_without_else_produces_nothing_when_condition_is_false() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 10.0 {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "expected no errors, got: {:?}", report.diagnostics);
    assert!(!desugared.declarations.iter().any(|d| matches!(d, Declaration::Let(binding) if binding.name == "recovered")));
}

#[test]
fn boolean_operators_combine_comparisons() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 0.1 && noisy < 1.0 {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        }
        if noisy > 10.0 || !(noisy > 1.0) {
            let recovered2: Pool<Recovered> = consensus_vote(noisy, coverage: 5x)
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "expected no errors, got: {:?}", report.diagnostics);
    assert!(desugared.declarations.iter().any(|d| matches!(d, Declaration::Let(b) if b.name == "recovered")));
    assert!(desugared.declarations.iter().any(|d| matches!(d, Declaration::Let(b) if b.name == "recovered2")));
}

#[test]
fn for_loop_unrolls_over_pool_names() {
    let src = r#"
        pool archive1: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        pool archive2: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        for target in [archive1, archive2] {
            store "genome.fasta" into target { redundancy: 4x }
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "expected no errors, got: {:?}", report.diagnostics);
    assert!(!desugared.declarations.iter().any(|d| matches!(d, Declaration::For(_))));

    let store_pools: Vec<&str> = desugared
        .declarations
        .iter()
        .filter_map(|d| match d {
            Declaration::Operation(Operation::Store(store)) => Some(store.pool.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(store_pools, vec!["archive1", "archive2"]);
}

#[test]
fn condition_referencing_undeclared_binding_is_rejected() {
    let src = r#"
        if missing_pool > 0.1 {
            pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        }
    "#;
    let report = check_source(src);
    assert!(!report.ok, "expected undeclared condition binding to fail");
    assert!(report.diagnostics.iter().any(|d| d.code == "E-CONDITION-UNDECLARED"));
}

#[test]
fn non_boolean_condition_is_rejected() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
        }
    "#;
    let report = check_source(src);
    assert!(!report.ok, "expected a bare (non-comparison) condition to fail");
    assert!(report.diagnostics.iter().any(|d| d.code == "E-CONDITION-NOT-BOOLEAN"));
}

/// A mistake in the branch an `if` does not take used to vanish: that
/// branch was never checked. It is now checked on a copy of the checker
/// and reported as a warning, so the program still compiles (NucleScript
/// 1.x adds no new errors) but the mistake is visible.
#[test]
fn an_error_in_the_untaken_branch_is_a_warning() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 10.0 {
            let recovered: Pool<Recovered> = consensus_vote(missing_pool, coverage: 10x)
        } else {
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
        }
    "#;
    let program = parse(src);
    let (report, desugared) = check_and_desugar(&program);
    assert!(!report.has_errors(), "the untaken branch must not add errors: {:?}", report.diagnostics);
    let warnings: Vec<_> = report.diagnostics.iter().filter(|d| d.code == "E-IF-UNTAKEN-BRANCH").collect();
    assert_eq!(warnings.len(), 1, "{:?}", report.diagnostics);
    assert!(warnings[0].message.contains("missing_pool"), "{}", warnings[0].message);
    // Only the taken branch survives desugaring, as before.
    let recovered = desugared.declarations.iter().filter(|d| matches!(d, Declaration::Let(b) if b.name == "recovered")).count();
    assert_eq!(recovered, 1);
}

/// Checking the untaken branch must not leak its bindings into the
/// program, and an `assert` there is about the case where that branch
/// runs, so a failing one is not reported.
#[test]
fn the_untaken_branch_leaves_no_bindings_and_skips_its_asserts() {
    let src = r#"
        pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
        let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
        if noisy > 10.0 {
            let only_when_noisy: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
            assert noisy > 10.0, "this branch only runs on noisy pools"
        }
        let only_when_noisy: Pool<Recovered> = consensus_vote(noisy, coverage: 3x)
    "#;
    let program = parse(src);
    let (report, _) = check_and_desugar(&program);
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
}

/// Loops over lists, each inside the one before, around `body`.
fn nested(lists: &[usize], body: &str) -> String {
    let opens: String = lists.iter().enumerate().map(|(i, n)| format!("for v{i} in [{}] {{\n", (0..*n).map(|k| format!("\"f{k}\"")).collect::<Vec<_>>().join(", "))).collect();
    format!("pool p: DnaPool {{ codec: Ternary, redundancy: 4x, profile: Illumina }}\n{opens}{body}\n{}", "}\n".repeat(lists.len()))
}

/// A program of 2 KB could ask for millions of statements, and `nucle check`
/// went on until the memory was full.
#[test]
fn loops_that_write_out_too_much_are_refused() {
    let started = std::time::Instant::now();
    for (source, says) in [
        (nested(&[120, 120, 120], "store \"a.txt\" into p"), "the loop over 'v0' has 120 items and comes to 1742520 statements and expressions with the loops in it"),
        (nested(&[300, 300, 300, 300, 300, 300, 300, 300, 300], "store \"a.txt\" into p"), "the loop over 'v0' has 300 items"),
        // Expressions count, wherever they are.
        (nested(&[60, 60], &format!("let r: Void = note({})", "note(".repeat(80) + "x" + &")".repeat(80))), "the loop over 'v0' has 60 items"),
        (format!("fn act() returns Void {{\n{}}}\n", nested(&[100, 100, 100], "store \"a.txt\" into p").split_once('\n').unwrap().1), "the loop over 'v0' has 100 items"),
        (format!("let c: Fn() -> Void = fn() -> Void {{\n{}}}\n", nested(&[100, 100, 100], "store \"a.txt\" into p").split_once('\n').unwrap().1), "the loop over 'v0' has 100 items"),
    ] {
        let errors: Vec<_> = check_source(&source).diagnostics.into_iter().filter(|d| d.code == "E-FOR-TOO-LONG").collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].message.starts_with(says), "{}", errors[0].message);
        assert_eq!(errors[0].level, nucle_lang::DiagnosticLevel::Error);
    }
    // What a program writes out in all counts, and is refused where it is past
    // the limit.
    let one = nested(&[300, 300], "store \"a.txt\" into p");
    let (pool, rest) = one.split_once('\n').unwrap();
    assert!(check_source(&one).ok);
    let errors: Vec<_> = check_source(&format!("{pool}\n{}", rest.repeat(4))).diagnostics.into_iter().filter(|d| d.code == "E-FOR-TOO-LONG").collect();
    assert!(!errors.is_empty() && errors.iter().all(|d| d.span.line > 6 && d.message.contains("in the loops before it")), "{errors:?}");
    assert!(started.elapsed().as_secs() < 60, "{:?}", started.elapsed());
}

/// What is wrong with a loop's body was said once per copy, 97,336 times for
/// one line of this program.
#[test]
fn a_loop_says_once_what_is_wrong_with_its_body() {
    let report = check_source(&nested(&[20, 20], "store \"a.txt\" into p"));
    assert_eq!(report.diagnostics.iter().filter(|d| d.code == "E-STORE-SYNTHESIS-WITHOUT-SIMULATE").count(), 1);
    // Once for each item it says something else of.
    let report = check_source(&nested(&[20, 20], "store v0 into p"));
    assert_eq!(report.diagnostics.iter().filter(|d| d.code == "E-STORE-SYNTHESIS-WITHOUT-SIMULATE").count(), 20);
}
