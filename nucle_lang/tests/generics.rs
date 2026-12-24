//! Generics over `Pool<T>`'s profile: `fn name<T>(params) returns T { body }`.
//! Type-check-time-only -- resolved via call-site unification against the
//! argument's real concrete state, with no runtime representation. A call
//! that fixes every type parameter re-checks the body with them concrete,
//! so warnings that depend on a real profile still fire. See the
//! "Generics" section of docs/grammar.md for the full semantics.

use nucle_lang::ast::*;
use nucle_lang::lexer::Lexer;
use nucle_lang::parser::Parser;
use nucle_lang::{check_source, format_source, Diagnostic};

fn parse(src: &str) -> Program {
    let tokens = Lexer::new(src).tokenize().unwrap_or_else(|e| panic!("lex error: {}", e));
    Parser::new(tokens).parse_program().unwrap_or_else(|e| panic!("parse error: {}", e))
}

fn diagnostic_codes(src: &str) -> Vec<String> {
    check_source(src).diagnostics.into_iter().map(|d| d.code).collect()
}

const POOLS: &str = "\
pool illumina_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool nanopore_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }
";

// ---------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------

#[test]
fn type_parameter_list_parses_into_function_decl() {
    let program = parse("fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> { let x: Pool<Recovered> = consensus_vote(source, coverage: 10x) }");
    let Declaration::Function(func) = &program.declarations[0] else { panic!("expected a function") };
    assert_eq!(func.type_params, vec!["P".to_string()]);
}

#[test]
fn pool_of_a_declared_type_param_parses_as_pool_state_var() {
    let program = parse("fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> { let x: Pool<Recovered> = consensus_vote(source, coverage: 10x) }");
    let Declaration::Function(func) = &program.declarations[0] else { panic!("expected a function") };
    assert!(matches!(&func.params[0].ty, TypeExpr::Pool(PoolType { state: PoolState::Var(name), .. }) if name == "P"));
}

#[test]
fn non_generic_function_has_an_empty_type_params_list() {
    let program = parse("fn archive_illumina_only(target: Pool<Illumina>) returns Void {}");
    let Declaration::Function(func) = &program.declarations[0] else { panic!("expected a function") };
    assert!(func.type_params.is_empty());
    assert!(matches!(&func.params[0].ty, TypeExpr::Pool(PoolType { state: PoolState::Profile(Profile::Illumina), .. })));
}

// ---------------------------------------------------------------------
// Typeck
// ---------------------------------------------------------------------

#[test]
fn generic_function_called_with_two_different_profiles_has_no_diagnostics() {
    // The actual motivating pain point: the SAME function, called with
    // Pool<Illumina> and Pool<Nanopore> -- fails to type-check today
    // without generics, since a non-generic Pool<Illumina> parameter
    // couldn't accept a Pool<Nanopore> argument.
    let src = format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered_a: Pool<Recovered> = recover_from(noisy_illumina)

let noisy_nanopore: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let recovered_b: Pool<Recovered> = recover_from(noisy_nanopore)
"
    );
    let report = check_source(&src);
    assert!(report.ok, "expected no diagnostics, got: {:?}", report.diagnostics);
}

#[test]
fn same_type_param_bound_to_two_different_profiles_in_one_call_is_rejected() {
    let src = format!(
        "{POOLS}
fn combine<P>(a: Pool<P, 0.35%>, b: Pool<P, 0.35%>) returns Void {{
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let noisy_nanopore: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let y: Void = combine(noisy_illumina, noisy_nanopore)
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-TYPE-PARAM-CONFLICT".to_string()));
}

#[test]
fn same_type_param_bound_consistently_across_two_params_is_accepted() {
    let src = format!(
        "{POOLS}
fn combine<P>(a: Pool<P, 0.35%>, b: Pool<P, 0.35%>) returns Void {{
}}

let a: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let b: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let y: Void = combine(a, b)
"
    );
    let report = check_source(&src);
    assert!(report.ok, "expected no diagnostics, got: {:?}", report.diagnostics);
}

#[test]
fn existing_non_generic_profile_mismatch_still_reports_arg_type_mismatch() {
    // Proves the concrete-vs-concrete path (pre-existing, unrelated to
    // generics) is completely untouched by the new Var-unification branch.
    let src = format!(
        "{POOLS}
fn archive_illumina_only(target: Pool<Illumina>) returns Void {{
}}

let noisy_nanopore: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let y: Void = archive_illumina_only(noisy_nanopore)
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-ARG-TYPE-MISMATCH".to_string()));
}

// ---------------------------------------------------------------------
// Explicit type-argument syntax: `name::<Illumina>(...)`
// ---------------------------------------------------------------------

const GENERIC_FN_WITH_UNRESOLVABLE_PARAM: &str = "
fn recover_generically<P>(source: Pool<Illumina, 0.35%>, recover_fn: Fn(Pool<P, 0.35%>) -> Pool<Recovered>) returns Pool<Recovered> {
    let recovered: Pool<Recovered> = recover_fn(source)
}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
";

#[test]
fn explicit_type_argument_parses_into_the_function_calls_own_field() {
    let program = parse(&format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered_a: Pool<Recovered> = recover_from::<Illumina>(noisy_illumina)
"
    ));
    let Declaration::Let(last) = program.declarations.last().unwrap() else { panic!("expected a let") };
    let Expr::FunctionCall { explicit_type_args, .. } = &last.expr else { panic!("expected a function call, got {:?}", last.expr) };
    assert_eq!(explicit_type_args, &vec![Profile::Illumina]);
}

#[test]
fn every_pre_existing_function_call_has_an_empty_explicit_type_args_list() {
    // The backward-compatibility guarantee this field's addition relies
    // on: an ordinary call with no `::<...>` at all parses to an empty
    // list, not `None`/some other sentinel.
    let program = parse("fn f() returns Void {\n    let x: Void = totally_bogus_fn()\n}\n");
    let Declaration::Function(func) = &program.declarations[0] else { panic!("expected a function") };
    let Declaration::Let(binding) = &func.body[0] else { panic!("expected a let") };
    let Expr::FunctionCall { explicit_type_args, .. } = &binding.expr else { panic!("expected a function call") };
    assert!(explicit_type_args.is_empty());
}

#[test]
fn explicit_type_argument_resolves_a_type_param_inference_alone_could_not() {
    // `P` appears only inside `recover_fn`'s own `Fn(...)`-typed
    // parameter, never as a directly `Pool<P>`-shaped argument -- the
    // named-function argument-checking loop only unifies a type
    // parameter from a `Pool<...>`-shaped argument, so inference alone
    // has nothing to resolve `P` from at this call site.
    let src = format!(
        "{POOLS}{GENERIC_FN_WITH_UNRESOLVABLE_PARAM}
let recovered: Pool<Recovered> = recover_generically::<Illumina>(noisy_illumina, fn<P>(source: Pool<P, 0.35%>) -> Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}})
"
    );
    let report = check_source(&src);
    assert!(report.ok, "expected no diagnostics, got: {:?}", report.diagnostics);
}

#[test]
fn omitting_the_explicit_type_argument_when_inference_cannot_resolve_it_is_rejected() {
    let src = format!(
        "{POOLS}{GENERIC_FN_WITH_UNRESOLVABLE_PARAM}
let recovered: Pool<Recovered> = recover_generically(noisy_illumina, fn<P>(source: Pool<P, 0.35%>) -> Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}})
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-TYPE-PARAM-UNRESOLVED".to_string()));
}

#[test]
fn explicit_type_argument_conflicting_with_an_inferred_one_is_rejected() {
    let src = format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered: Pool<Recovered> = recover_from::<Nanopore>(noisy_illumina)
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-TYPE-PARAM-CONFLICT".to_string()));
}

#[test]
fn wrong_number_of_explicit_type_arguments_is_rejected() {
    let src = format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered: Pool<Recovered> = recover_from::<Illumina, Nanopore>(noisy_illumina)
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-TYPE-PARAM-ARITY".to_string()));
}

// ---------------------------------------------------------------------
// Formatter
// ---------------------------------------------------------------------

#[test]
fn generic_function_signature_formats_with_no_space_before_angle_brackets() {
    let src = format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}
"
    );
    let formatted = format_source(&src).unwrap_or_else(|e| panic!("failed to format: {}", e));
    assert!(
        formatted.contains("fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {"),
        "got:\n{}",
        formatted
    );
    let twice = format_source(&formatted).unwrap_or_else(|e| panic!("failed to re-format its own output: {}", e));
    assert_eq!(formatted, twice, "formatting is not idempotent");
}

#[test]
fn explicit_type_argument_formats_with_no_space_before_or_inside_angle_brackets() {
    let src = format!(
        "{POOLS}
fn recover_from<P>(source: Pool<P, 0.35%>) returns Pool<Recovered> {{
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered: Pool<Recovered> = recover_from::<Illumina>(noisy_illumina)
"
    );
    let formatted = format_source(&src).unwrap_or_else(|e| panic!("failed to format: {}", e));
    assert!(formatted.contains("recover_from::<Illumina>(noisy_illumina)"), "got:\n{}", formatted);
    let twice = format_source(&formatted).unwrap_or_else(|e| panic!("failed to re-format its own output: {}", e));
    assert_eq!(formatted, twice, "formatting is not idempotent");
}

#[test]
fn comparison_expressions_are_not_mistaken_for_a_generic_open() {
    // The exact regression a naive "any identifier before `<`" fix would
    // introduce: `noisy < 0.1` has an identifier immediately followed by
    // `<`, the same shape as `fn foo<T>` -- only the `fn`-keyword lookback
    // tells them apart.
    let src = "\
pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }

let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina

if noisy > 0.1 {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
} else {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
}
";
    let formatted = format_source(src).unwrap_or_else(|e| panic!("failed to format: {}", e));
    assert!(formatted.contains("if noisy > 0.1 {"), "comparison lost its spacing, got:\n{}", formatted);
}

// ---------------------------------------------------------------------
// Instantiation: profile-specific diagnostics inside a generic body
// ---------------------------------------------------------------------

/// A store that a Nanopore pool cannot satisfy at 1x coverage, written
/// once against an abstract profile.
const GENERIC_SIMULATION: &str = "fn archive<P>(target: Pool<P>) returns Void {
    let seen: Pool<Illumina> = simulate target under Illumina
}
";

fn diagnostics(src: &str) -> Vec<Diagnostic> {
    check_source(src).diagnostics
}

#[test]
fn a_profile_specific_warning_fires_where_a_generic_function_is_called_with_that_profile() {
    let src = format!("{POOLS}{GENERIC_SIMULATION}let stored: Void = archive(nanopore_archive)
");
    let found: Vec<Diagnostic> = diagnostics(&src).into_iter().filter(|d| d.code == "E-SIMULATE-CLEANER").collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].span.line, 6, "reported at the call, where the profile is chosen");
    assert!(found[0].message.starts_with("in archive<P = Nanopore>, line 4: "), "{}", found[0].message);
}

#[test]
fn the_same_generic_body_is_quiet_for_a_profile_that_can_meet_it() {
    let src = format!("{POOLS}{GENERIC_SIMULATION}let stored: Void = archive(illumina_archive)
");
    assert!(!diagnostic_codes(&src).contains(&"E-SIMULATE-CLEANER".to_string()));
}

#[test]
fn an_explicit_type_argument_instantiates_the_body_too() {
    let src = format!(
        "{POOLS}fn archive_one<P>(target: Pool<P>) returns Void {{
    let seen: Pool<Illumina> = simulate target under Illumina
}}
let noisy: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let stored: Void = archive_one::<Nanopore>(noisy)
"
    );
    assert!(diagnostic_codes(&src).contains(&"E-SIMULATE-CLEANER".to_string()));
}

#[test]
fn a_generic_function_calling_another_passes_its_profile_through() {
    let src = format!(
        "{POOLS}{GENERIC_SIMULATION}fn archive_twice<Q>(target: Pool<Q>) returns Void {{
    let first: Void = archive(target)
}}
let stored: Void = archive_twice(nanopore_archive)
"
    );
    let found: Vec<Diagnostic> = diagnostics(&src).into_iter().filter(|d| d.code == "E-SIMULATE-CLEANER").collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.starts_with("in archive_twice<Q = Nanopore>, line 7: in archive<P = Nanopore>, line 4: "), "{}", found[0].message);
}

#[test]
fn a_recursive_generic_function_is_instantiated_once() {
    let src = format!(
        "{POOLS}fn again<P>(target: Pool<P>) returns Void {{
    let seen: Pool<Illumina> = simulate target under Illumina
    let next: Void = again(target)
}}
let stored: Void = again(nanopore_archive)
"
    );
    let found = diagnostics(&src).into_iter().filter(|d| d.code == "E-SIMULATE-CLEANER").count();
    assert_eq!(found, 1);
}

#[test]
fn a_generic_closure_is_instantiated_when_its_enclosing_function_is() {
    let src = format!(
        "{POOLS}fn archive_via<P>(source: Pool<P>) returns Void {{
    let archive_any: Fn(Pool<P>) -> Void = fn<P>(target: Pool<P>) -> Void {{
        let seen: Pool<Illumina> = simulate target under Illumina
    }}
    let stored: Void = archive_any(source)
}}
let stored: Void = archive_via(nanopore_archive)
let quiet: Void = archive_via(illumina_archive)
"
    );
    let found: Vec<Diagnostic> = diagnostics(&src).into_iter().filter(|d| d.code == "E-SIMULATE-CLEANER").collect();
    assert_eq!(found.len(), 1, "{:?}", diagnostics(&src));
    assert!(found[0].message.starts_with("in archive_via<P = Nanopore>, line 7: in archive_any<P = Nanopore>, line 5: "), "{}", found[0].message);
}

#[test]
fn a_let_annotated_with_a_type_parameter_takes_each_instance_profile() {
    // Checked again for each profile it is called with, the body used to
    // compare the substituted parameter with the annotation as written, so
    // `held` was reported as a `Pool<P>` holding a `Pool<Illumina>`.
    let src = format!(
        "{POOLS}fn keep<P>(source: Pool<P>) returns Void {{
    let held: Pool<P> = source
    retrieve from held
}}
let kept: Void = keep(illumina_archive)
let also: Void = keep(nanopore_archive)
"
    );
    assert!(diagnostic_codes(&src).is_empty(), "{:?}", diagnostics(&src));
}

/// The closures of a generic body kept `Pool<P>` in their types where the rest
/// of it had the call's profile, so every call was refused.
#[test]
fn closures_in_a_generic_body_take_the_profile_of_the_call() {
    let reads = "let one: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina\nlet other: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore\n";
    let called = |name: &str| format!("let x: Pool<Illumina> = {name}(one)\nlet y: Pool<Nanopore> = {name}(other)\nassert x < 0.4 && y > 4.9\n");
    for (what, body) in [
        ("one that gives back what it captures", "let c: Fn() -> Pool<P> = fn() -> Pool<P> { let r: Pool<P> = q }\n    let out: Pool<P> = c()"),
        ("one that takes a pool", "let c: Fn(Pool<P>) -> Pool<P> = fn(s: Pool<P>) -> Pool<P> { let r: Pool<P> = s }\n    let out: Pool<P> = c(q)"),
        ("one in another", "let c: Fn() -> Fn() -> Pool<P> = fn() -> Fn() -> Pool<P> { let d: Fn() -> Pool<P> = fn() -> Pool<P> { let r: Pool<P> = q } }\n    let d: Fn() -> Pool<P> = c()\n    let out: Pool<P> = d()"),
        ("a second name", "let c: Fn() -> Pool<P> = fn() -> Pool<P> { let r: Pool<P> = q }\n    let d: Fn() -> Pool<P> = c\n    let out: Pool<P> = d()"),
        ("a generic one", "let c: Fn(Pool<P>) -> Pool<P> = fn<P>(s: Pool<P>) -> Pool<P> { let r: Pool<P> = s }\n    let d: Fn(Pool<P>) -> Pool<P> = c\n    let out: Pool<P> = c(q)"),
        ("a second name for a generic one around it", "let c: Fn(Pool<P>) -> Pool<P> = fn<P>(s: Pool<P>) -> Pool<P> { let r: Pool<P> = s }\n    let h: Fn(Pool<P>) -> Pool<P> = fn<P>(s: Pool<P>) -> Pool<P> {\n        let d: Fn(Pool<P>) -> Pool<P> = c\n        let r: Pool<P> = d(s)\n    }\n    let out: Pool<P> = h(q)"),
        ("one that is passed on", "let c: Fn() -> Pool<P> = fn() -> Pool<P> { let r: Pool<P> = q }\n    let out: Pool<P> = apply(q, c)"),
        ("one that is passed on first", "let out: Pool<P> = apply_first(fn() -> Pool<P> { let r: Pool<P> = q }, q)"),
        ("one that a function makes", "let c: Fn() -> Pool<P> = making(q)\n    let out: Pool<P> = c()"),
        ("one in a `Result`", "let r: Result<Fn() -> Pool<P>, Str> = Ok(making(q))\n    let out: Pool<P> = match r { Ok(c) => c(), Err(why) => same(q) }"),
    ] {
        let source = format!(
            "{POOLS}fn same<P>(q: Pool<P>) returns Pool<P> {{\n    let r: Pool<P> = q\n}}\n\
             fn apply<Q>(q: Pool<Q>, k: Fn() -> Pool<Q>) returns Pool<Q> {{\n    let r: Pool<Q> = k()\n}}\n\
             fn apply_first<Q>(k: Fn() -> Pool<Q>, q: Pool<Q>) returns Pool<Q> {{\n    let r: Pool<Q> = k()\n}}\n\
             fn making<Q>(q: Pool<Q>) returns Fn() -> Pool<Q> {{\n    let c: Fn() -> Pool<Q> = fn() -> Pool<Q> {{ let r: Pool<Q> = q }}\n}}\n\
             fn keep<P>(q: Pool<P>) returns Pool<P> {{\n    {body}\n}}\n{reads}{}",
            called("keep")
        );
        let found = diagnostics(&source);
        assert!(found.iter().all(|d| d.code == "E-RATE-UNKNOWN"), "{what}: {found:?}\n{source}");
        let dir = std::env::temp_dir();
        nucle_lang::execute_program(&mut nucle_vfs::syscall::NucleOS::new(1), &mut nucle_lang::compile(&source).unwrap(), &dir).unwrap();
        assert!(nucle_lang::take_run_trace().faults.is_empty(), "{what}");
    }
}

/// 1.0 took a closure of a generic body for one that takes a pool of any
/// profile. Where a call passes it one of another, that is a warning, since the
/// program ran.
#[test]
fn a_pool_of_another_profile_for_a_closure_of_a_generic_body_is_warned_of() {
    let source = format!(
        "{POOLS}let clean: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina\nlet reads: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore\n\
         fn act<P>(q: Pool<P>) returns Void {{\n    let c: Fn(Pool<P>) -> Void = fn(s: Pool<P>) -> Void {{ }}\n    let x: Void = c(clean)\n}}\nlet fine: Void = act(clean)\nlet x: Void = act(reads)\n"
    );
    let found = diagnostics(&source);
    assert!(
        matches!(&found[..], [one] if one.level == nucle_lang::DiagnosticLevel::Warning && one.code == "E-ARG-TYPE-MISMATCH" && one.message.starts_with("in act<P = Nanopore>, line ")),
        "{found:?}"
    );
}
