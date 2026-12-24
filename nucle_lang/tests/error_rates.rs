//! A pool's error rate through functions: into a parameter, out of a return
//! type, and into the conditions that go by it. One that no type gives is
//! worked out or not known, and never 0%.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace};
use nucle_vfs::syscall::NucleOS;

const POOLS: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }
pool deep: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }
pool shallow: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }
let reads: Pool<Nanopore, 5%> = simulate archive under Nanopore
let clean: Pool<Illumina, 0.35%> = sequence archive via Illumina confirm sequencing
";

/// The errors and warnings about rates, as `code: message`.
fn found(source: &str) -> (Vec<String>, Vec<String>) {
    let all = check_source(&format!("{POOLS}{source}")).diagnostics;
    let of = |level: DiagnosticLevel| {
        let about_rates = |code: &str| {
            level == DiagnosticLevel::Error || code.contains("RATE") || ["E-ASSERTION-FAILED", "E-BINDING-TYPE-MISMATCH", "E-CONSENSUS-REPEATED", "E-SIMULATE-CLEANER"].contains(&code)
        };
        all.iter().filter(|d| d.level == level && about_rates(&d.code)).map(|d| format!("{}: {}", d.code, d.message)).collect()
    };
    (of(DiagnosticLevel::Error), of(DiagnosticLevel::Warning))
}

fn accepts(source: &str) {
    assert_eq!(found(source), (vec![], vec![]), "{source}");
}

/// Accepted with one warning of this code that says all of `says`.
fn warns(source: &str, code: &str, says: &[&str]) {
    let (errors, warnings) = found(source);
    assert_eq!(errors, Vec::<String>::new(), "{source}");
    assert_eq!(warnings.len(), 1, "{warnings:?}\n{source}");
    assert!(warnings[0].starts_with(code) && says.iter().all(|part| warnings[0].contains(part)), "{warnings:?}\n{source}");
}

/// The pools a program stores into.
fn stores_into(source: &str) -> Vec<String> {
    let source = format!("{POOLS}{source}");
    let mut plan = compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
    execute_program(&mut NucleOS::new(4), &mut plan, std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    take_run_trace().effects.into_iter().map(|seen| seen.target.split('/').next().unwrap().to_string()).collect()
}

const BRANCHES: &str = "store \"Cargo.toml\" into deep } else { store \"Cargo.toml\" into shallow }";

/// Every pool straight from an instrument has the rate of its profile. The
/// branch was chosen as if such a parameter had no errors at all.
#[test]
fn a_parameter_without_a_rate_has_its_profiles() {
    let plan = |param: &str, condition: &str, arg: &str| format!("fn plan_for(noisy: {param}) returns Void {{\n    if {condition} {{ {BRANCHES}\n}}\nlet x: Void = plan_for({arg})\n");
    for (param, condition, arg, pool) in [
        ("Pool<Nanopore>", "noisy > 1.0", "reads", "deep"),
        ("Pool<Nanopore>", "noisy < 1.0", "reads", "shallow"),
        ("Pool<Illumina>", "noisy > 1.0", "clean", "shallow"),
        ("Pool<Illumina>", "noisy > 0.3 && noisy < 0.4", "clean", "deep"),
        ("Pool<Nanopore, 5%>", "noisy > 1.0", "reads", "deep"),
        // A declared pool stands for one at its profile's rate.
        ("Pool<Nanopore>", "!(noisy < 4.9)", "archive", "deep"),
    ] {
        let source = plan(param, condition, arg);
        accepts(&source);
        assert_eq!(stores_into(&source), [pool], "{source}");
    }
    // In a closure too, and through a name a match gives it.
    let closure = format!("let c: Fn(Pool<Nanopore>) -> Void = fn(noisy: Pool<Nanopore>) -> Void {{\n    if noisy > 1.0 {{ {BRANCHES}\n}}\nlet x: Void = c(reads)\n");
    accepts(&closure);
    assert_eq!(stores_into(&closure), ["deep"]);
}

#[test]
fn a_rate_that_is_not_known_is_not_zero() {
    let rated = |ty: &str| format!("fn plan_for(back: {ty}) returns Void {{\n    if back > 1.0 {{ {BRANCHES}\n}}\nlet back: Pool<Recovered> = consensus_vote(reads, coverage: 2x)\nlet x: Void = plan_for(back)\n");
    // The branch is chosen when the function is checked, whatever a call
    // passes, so 1.0's choice stands, and the checker says so.
    let unknown = rated("Pool<Recovered>");
    warns(&unknown, "E-RATE-UNKNOWN", &["not taken", "as if the rate were 0%", "'back' is not known", "`Pool<Recovered, 0.1%>`"]);
    assert_eq!(stores_into(&unknown), ["shallow"]);
    // Said, it is what the branch goes by.
    let said = rated("Pool<Recovered, 4.3553%>");
    accepts(&said);
    assert_eq!(stores_into(&said), ["deep"]);
    // The same for a type parameter, and for an assertion.
    warns("fn f<P>(p: Pool<P>) returns Void {\n    if p < 1.0 { retrieve from archive }\n}\nlet x: Void = f(reads)\n", "E-RATE-UNKNOWN", &["taken", "'p' is not known"]);
    warns("fn f(p: Pool<Recovered>) returns Void {\n    assert p < 0.01, \"clean\"\n}\n", "E-RATE-UNKNOWN", &["cannot be checked", "'p' is not known"]);
    // What does not hang on it is decided.
    accepts("fn f(p: Pool<Recovered>) returns Void {\n    if 1 < 2 || p < 0.01 { retrieve from archive }\n    assert !(1 > 2 && p > 0.01)\n}\n");
    assert_eq!(found("fn f(p: Pool<Recovered>) returns Void {\n    assert 1 > 2 && p < 0.01, \"no\"\n}\n").0, ["E-ASSERTION-FAILED: no"]);
}

#[test]
fn an_argument_may_have_no_more_errors_than_its_parameter_says() {
    let takes = |ty: &str, arg: &str| format!("fn needs(p: {ty}) returns Void {{ }}\nlet x: Void = needs({arg})\n");
    warns(&takes("Pool<Nanopore, 0.01%>", "reads"), "E-ARG-RATE-MISMATCH", &["'p' of 'needs'", "0.01%", "has 5%"]);
    warns(&takes("Pool<Nanopore, 0.01%>", "archive"), "E-ARG-RATE-MISMATCH", &["has 5%"]);
    warns(&takes("Pool<Illumina, 0.1%>", "clean"), "E-ARG-RATE-MISMATCH", &["has 0.35%"]);
    accepts(&takes("Pool<Nanopore, 5%>", "reads"));
    accepts(&takes("Pool<Nanopore>", "reads"));
    // Fewer errors than it says are fine.
    accepts(&takes("Pool<Illumina, 1%>", "clean"));
    let recovered = |ty: &str| format!("let back: Pool<Recovered> = consensus_vote(reads, coverage: 10x)\n{}", takes(ty, "back"));
    accepts(&recovered("Pool<Recovered, 0.2%>"));
    warns(&recovered("Pool<Recovered, 0.1%>"), "E-ARG-RATE-MISMATCH", &["0.1%", "has 0.1835%"]);
    // Closures and type parameters.
    let closure = "let needs: Fn(Pool<Nanopore, 0.01%>) -> Void = fn(p: Pool<Nanopore, 0.01%>) -> Void { }\nlet x: Void = needs(reads)\n";
    warns(closure, "E-ARG-RATE-MISMATCH", &["'needs'", "has 5%"]);
    warns("fn needs<P>(p: Pool<P, 0.01%>) returns Void { }\nlet x: Void = needs(reads)\n", "E-ARG-RATE-MISMATCH", &["has 5%"]);
    // One nobody knows does not fit either.
    let unknown = format!("fn pass(p: Pool<Recovered>) returns Void {{\n    let x: Void = needs(p)\n}}\n{}", "fn needs(p: Pool<Recovered, 0.1%>) returns Void { }\n");
    warns(&unknown, "E-RATE-UNKNOWN", &["'p' of 'needs'", "not known"]);
}

#[test]
fn a_call_gives_back_the_rate_its_body_comes_to() {
    let direct = "let direct: Pool<Recovered> = consensus_vote(reads, coverage: 2x)\nassert direct > 4.3 && direct < 4.4\n";
    accepts(direct);
    for function in [
        "fn vote(noisy: Pool<Nanopore, 5%>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n",
        "fn vote(noisy: Pool<Nanopore>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n",
        "fn vote<P>(noisy: Pool<P>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n",
        // Through another function, declared after it.
        "fn vote(noisy: Pool<Nanopore>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = inner(noisy)\n}\nfn inner<P>(noisy: Pool<P>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n",
        // By the branch that runs, and the worst arm of a match.
        "fn vote(noisy: Pool<Nanopore>) returns Pool<Recovered> {\n    if noisy > 1.0 {\n        let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n    } else {\n        let r: Pool<Recovered> = consensus_vote(noisy, coverage: 30x)\n    }\n}\n",
        "enum How { Twice, Often }\nfn vote(noisy: Pool<Nanopore>) returns Pool<Recovered> {\n    let how: How = How::Often\n    let r: Pool<Recovered> = match how {\n        Twice => consensus_vote(noisy, coverage: 2x),\n        Often => consensus_vote(noisy, coverage: 30x),\n    }\n}\n",
        // What it says of itself, if the body keeps to it.
        "fn vote(noisy: Pool<Nanopore>) returns Pool<Recovered, 4.36%> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n",
    ] {
        let of = |rest: &str| format!("{function}let back: Pool<Recovered> = vote(reads)\n{rest}");
        accepts(&of("assert back > 4.3 && back < 4.4\n"));
        // It held in 1.0, where the rate was 0% if the type gave none.
        let (errors, warnings) = found(&of("assert back < 0.0000001, \"clean\"\n"));
        if function.contains("4.36%") {
            assert_eq!((errors, warnings), (vec!["E-ASSERTION-FAILED: clean".to_string()], vec![]));
        } else {
            assert_eq!(errors, Vec::<String>::new(), "{function}");
            assert!(matches!(&warnings[..], [one] if one.starts_with("E-ASSERTION-FAILED: clean: this is false ('back' is at 4.3")), "{warnings:?}");
        }
        // One that never held is an error as it was.
        let failed = found(&of("assert back > 20.0, \"noisy\"\n"));
        assert_eq!(failed.0, ["E-ASSERTION-FAILED: noisy"], "{function}");
        // The same as an annotation.
        accepts(&of("let again: Pool<Recovered, 4.36%> = vote(reads)\n"));
    }
    // Each call by what is passed to it.
    accepts("fn vote<P>(noisy: Pool<P>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\nlet a: Pool<Recovered> = vote(reads)\nlet b: Pool<Recovered> = vote(clean)\nassert a > 4.0 && b < 0.4 && b > 0.1\n");
}

#[test]
fn a_function_is_not_believed_beyond_its_body() {
    let liar = "fn liar(noisy: Pool<Nanopore, 5%>) returns Pool<Recovered, 0.0001%> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 1x)\n}\n";
    warns(liar, "E-RETURN-RATE-MISMATCH", &["'liar'", "0.0001%", "gives back 5%"]);
    // Complained of once, and a call goes by the body.
    let (errors, warnings) = found(&format!("{liar}let back: Pool<Recovered> = liar(reads)\nassert back < 0.001, \"clean\"\nassert back > 4.9 || back < 0.001\n"));
    assert_eq!((errors.len(), warnings.len()), (0, 2), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.starts_with("E-ASSERTION-FAILED: clean: this is false ('back' is at 5%)")), "{warnings:?}");
    let (errors, warnings) = found(&format!("{liar}let back: Pool<Recovered, 0.0001%> = liar(reads)\n"));
    assert_eq!(errors, Vec::<String>::new());
    assert!(warnings.iter().any(|w| w.starts_with("E-BINDING-ERROR-RATE-MISMATCH") && w.contains("0.0001%") && w.contains("has 5%")), "{warnings:?}");
    // Where it depends on what is passed, each call is held to it.
    let generic = "fn vote<P>(noisy: Pool<P>) returns Pool<Recovered, 0.5%> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)\n}\n";
    accepts(&format!("{generic}let a: Pool<Recovered> = vote(clean)\n"));
    warns(&format!("{generic}let a: Pool<Recovered> = vote(reads)\n"), "E-RETURN-RATE-MISMATCH", &["'vote'", "0.5%", "4.3", "passed to it here"]);
    // Also a call further in, which is complained of from outside.
    warns(
        &format!("{generic}fn outer<P>(noisy: Pool<P>) returns Pool<Recovered> {{\n    let r: Pool<Recovered> = vote(noisy)\n}}\nlet a: Pool<Recovered> = outer(clean)\nlet b: Pool<Recovered> = outer(reads)\n"),
        "E-RETURN-RATE-MISMATCH",
        &["in outer<P = Nanopore>", "'vote'", "4.3"],
    );
    warns(
        "fn same(p: Pool<Recovered>) returns Pool<Recovered, 0.5%> {\n    let r: Pool<Recovered> = p\n}\nfn outer(p: Pool<Recovered>) returns Void {\n    let r: Pool<Recovered> = same(p)\n}\n",
        "E-RATE-UNKNOWN",
        &["'same'", "0.5%", "cannot be checked"],
    );
}

#[test]
fn a_function_that_calls_itself_gives_back_what_it_says() {
    let retry = |returns: &str| {
        format!("enum Plan {{ Again, Go }}\nfn retry(plan: Plan, p: Pool<Nanopore>) returns {returns} {{\n    let r: Pool<Recovered> = match plan {{\n        Again => retry(Plan::Go, p),\n        Go => consensus_vote(p, coverage: 10x),\n    }}\n}}\nlet back: Pool<Recovered> = retry(Plan::Again, reads)\n")
    };
    accepts(&format!("{}assert back < 0.21\n", retry("Pool<Recovered, 0.2%>")));
    warns(&format!("{}assert back < 0.21\n", retry("Pool<Recovered>")), "E-RATE-UNKNOWN", &["'back' is not known"]);
    warns(&retry("Pool<Recovered, 0.1%>"), "E-RETURN-RATE-MISMATCH", &["'retry'", "0.1%", "0.1835%"]);
    // A long way through functions ends in "not known", and not in the stack,
    // and what a call near its end comes to does not hang on one from further
    // up having been there.
    let chain: String = (0..400).map(|i| format!("fn f{i}(p: Pool<Nanopore>) returns Pool<Recovered> {{\n    let r: Pool<Recovered> = f{}(p)\n}}\n", i + 1)).collect();
    let chain = format!("{chain}fn f400(p: Pool<Nanopore>) returns Pool<Recovered> {{\n    let r: Pool<Recovered> = consensus_vote(p, coverage: 10x)\n}}\n");
    accepts(&format!("{chain}let back: Pool<Recovered> = f394(reads)\nassert back < 0.2 && back > 0.1\n"));
    warns(&format!("{chain}let back: Pool<Recovered> = f0(reads)\nassert back < 0.2\n"), "E-RATE-UNKNOWN", &["'back' is not known"]);
}

/// A closure is no more believed than a function: a call goes by its body, and
/// where the body is not known, by nothing.
#[test]
fn a_closure_is_not_believed_beyond_its_body() {
    let closure = |returns: &str| format!("let vote: Fn(Pool<Nanopore>) -> {returns} = fn(p: Pool<Nanopore>) -> {returns} {{\n    let r: Pool<Recovered> = consensus_vote(p, coverage: 2x)\n}}\n");
    for (name, again) in [("vote", ""), ("again", "let again: Fn(Pool<Nanopore>) -> RETURNS = vote\n")] {
        let call = |returns: &str| format!("{}{}let back: Pool<Recovered> = {name}(reads)\n", closure(returns), again.replace("RETURNS", returns));
        accepts(&format!("{}assert back > 4.3 && back < 4.4\n", call("Pool<Recovered>")));
        accepts(&format!("{}assert back > 4.3 && back < 4.4\n", call("Pool<Recovered, 4.36%>")));
        // Complained of once, where it is written.
        warns(&format!("{}assert back > 4.3\n", call("Pool<Recovered, 0.1%>")), "E-RETURN-RATE-MISMATCH", &["this closure", "0.1%", "gives back 4.355%"]);
    }
    // It decides which branch runs.
    let lie = "let c: Fn(Pool<Nanopore>) -> Pool<Nanopore, 0.1%> = fn(p: Pool<Nanopore>) -> Pool<Nanopore, 0.1%> {\n    let q: Pool<Nanopore> = p\n}\nlet x: Pool<Nanopore, 0.1%> = c(reads)\n";
    let branch = format!("{lie}if x < 1.0 {{ {BRANCHES}\n");
    assert_eq!(stores_into(&branch), ["shallow"]);
    let (errors, warnings) = found(&format!("{branch}assert x < 1.0\n"));
    assert_eq!(errors, Vec::<String>::new());
    for code in ["E-RETURN-RATE-MISMATCH", "E-BINDING-ERROR-RATE-MISMATCH", "E-ASSERTION-FAILED"] {
        assert_eq!(warnings.iter().filter(|w| w.starts_with(code)).count(), 1, "{code}: {warnings:?}");
    }
    // A generic one by what it is passed, and one that calls itself by what it
    // says.
    accepts("fn outer() returns Void {\n    let vote: Fn(Pool<Illumina>) -> Pool<Recovered> = fn(p: Pool<Illumina>) -> Pool<Recovered> {\n        let r: Pool<Recovered> = consensus_vote(p, coverage: 2x)\n    }\n    let back: Pool<Recovered> = vote(clean)\n    assert back > 0.3 && back < 0.4\n}\n");
    accepts("enum Plan { Again, Go }\nlet retry: Fn(Plan, Pool<Nanopore>) -> Pool<Recovered, 0.2%> = fn(plan: Plan, p: Pool<Nanopore>) -> Pool<Recovered, 0.2%> {\n    let r: Pool<Recovered> = match plan {\n        Again => retry(Plan::Go, p),\n        Go => consensus_vote(p, coverage: 10x),\n    }\n}\nlet back: Pool<Recovered> = retry(Plan::Again, reads)\nassert back < 0.21\n");

    // A parameter's or a returned closure's body is not known: what its type
    // says of a consensus is not either, and a raw pool has its profile's rate.
    let made = "fn make() returns Fn(Pool<Nanopore>) -> Pool<Recovered, 0.1%> {\n    let c: Fn(Pool<Nanopore>) -> Pool<Recovered, 0.1%> = fn(p: Pool<Nanopore>) -> Pool<Recovered, 0.1%> {\n        let r: Pool<Recovered> = consensus_vote(p, coverage: 30x)\n    }\n}\n";
    warns(&format!("{made}let c: Fn(Pool<Nanopore>) -> Pool<Recovered, 0.1%> = make()\nlet back: Pool<Recovered> = c(reads)\nassert back < 1.0\n"), "E-RATE-UNKNOWN", &["'back' is not known"]);
    for (returns, says) in [("Pool<Recovered, 0.1%>", "'x' is not known"), ("Pool<Recovered>", "'x' is not known")] {
        warns(&format!("fn high(k: Fn(Pool<Nanopore>) -> {returns}) returns Void {{\n    let x: Pool<Recovered> = k(reads)\n    if x < 1.0 {{ {BRANCHES}\n}}\n"), "E-RATE-UNKNOWN", &[says, "as if the rate were 0%"]);
    }
    // Saying it again does not make it known.
    let (errors, warnings) = found(&format!("fn high(k: Fn(Pool<Nanopore>) -> Pool<Recovered, 0.1%>) returns Void {{\n    let x: Pool<Recovered, 0.1%> = k(reads)\n    if x < 1.0 {{ {BRANCHES}\n}}\n"));
    assert_eq!((errors.len(), warnings.iter().filter(|w| w.starts_with("E-RATE-UNKNOWN")).count(), warnings.len()), (0, 2, 2), "{warnings:?}");
    let raw = format!("fn high(k: Fn(Pool<Nanopore>) -> Pool<Nanopore, 0.1%>) returns Void {{\n    let x: Pool<Nanopore> = k(reads)\n    if x < 1.0 {{ {BRANCHES}\n}}\nlet y: Void = high(fn(p: Pool<Nanopore>) -> Pool<Nanopore, 0.1%> {{\n    let q: Pool<Nanopore> = p\n}})\n");
    assert_eq!(stores_into(&raw), ["shallow"]);
}

/// A rate comes through a `Result` as it does by itself.
#[test]
fn a_pool_in_a_result_keeps_its_rate() {
    let vote = |returns: &str| {
        format!("fn vote(p: Pool<Nanopore>) returns Result<{returns}, Str> {{\n    let q: Pool<Recovered> = consensus_vote(p, coverage: 2x)\n    let r: Result<Pool<Recovered>, Str> = Ok(q)\n}}\n")
    };
    let unwrap = |by: &str, rest: &str| format!("fn act() returns Result<Str, Str> {{\n    let back: Pool<Recovered> = {by}\n    {rest}\n    let r: Result<Str, Str> = Ok(\"x\")\n}}\n");
    for by in ["vote(reads)?", "match vote(reads) {\n        Ok(p) => p,\n        Err(why) => consensus_vote(reads, coverage: 10x),\n    }"] {
        accepts(&format!("{}{}", vote("Pool<Recovered>"), unwrap(by, "assert back > 4.3 && back < 4.4")));
        warns(&format!("{}{}", vote("Pool<Recovered, 0.1%>"), unwrap(by, "assert back > 4.3")), "E-RETURN-RATE-MISMATCH", &["'vote'", "0.1%", "4.355%"]);
    }
    accepts(&format!("{}{}", vote("Pool<Recovered, 4.36%>"), "let r: Result<Pool<Recovered>, Str> = vote(reads)\n"));
    // What 1.0 took from the type is a warning, by any way to the name.
    let (errors, warnings) = found(&format!("{}let r: Result<Pool<Recovered, 0.1%>, Str> = vote(reads)\n", vote("Pool<Recovered, 0.1%>")));
    assert_eq!(errors, Vec::<String>::new());
    assert!(warnings.iter().any(|w| w.starts_with("E-BINDING-ERROR-RATE-MISMATCH")), "{warnings:?}");
    // One that the types alone refuse is refused, as in 1.0.
    let named = format!("{}let r: Result<Pool<Recovered, 4.36%>, Str> = vote(reads)\n", vote("Pool<Recovered, 4.36%>"));
    for source in [
        format!("{}let r: Result<Pool<Recovered, 1%>, Str> = vote(reads)\n", vote("Pool<Recovered, 4.36%>")),
        format!("{named}let s: Result<Pool<Recovered, 1%>, Str> = r\n"),
        format!("{}{}", vote("Pool<Recovered, 4.36%>"), unwrap("vote(reads)?", "").replace("let back: Pool<Recovered>", "let back: Pool<Recovered, 1%>")),
        "let back: Pool<Recovered, 4.36%> = consensus_vote(reads, coverage: 2x)\nlet r: Result<Pool<Recovered, 1%>, Str> = Ok(back)\n".to_string(),
    ] {
        let (errors, _) = found(&source);
        assert!(matches!(&errors[..], [one] if one.starts_with("E-BINDING-ERROR-RATE-MISMATCH")), "{errors:?}\n{source}");
    }
    // A generic one gives back the pool of the call.
    accepts("fn same<P>(p: Pool<P>) returns Result<Pool<P>, Str> {\n    let r: Result<Pool<P>, Str> = Ok(p)\n}\nlet r: Result<Pool<Nanopore>, Str> = same(reads)\nlet s: Result<Pool<Illumina>, Str> = same(clean)\n");
}

/// A consensus is made from all the reads there are, and voting on it again
/// brings no new ones. Each vote took the rate down as if it did.
#[test]
fn a_consensus_of_a_consensus_has_the_same_errors() {
    let first = "let once: Pool<Recovered> = consensus_vote(reads, coverage: 10x)\n";
    let again = format!("{first}let twice: Pool<Recovered> = consensus_vote(once, coverage: 10x)\n");
    warns(&again, "E-CONSENSUS-REPEATED", &["'once' is already a consensus", "0.1835%"]);
    warns(&format!("{again}assert twice > 0.18 && twice < 0.19\n"), "E-CONSENSUS-REPEATED", &[]);
    assert_eq!(stores_into(&format!("{again}if twice < 0.1 {{ {BRANCHES}\n")), ["shallow"]);
    // What held in 1.0 because of it is a warning.
    let (errors, warnings) = found(&format!("{again}let thrice: Pool<Recovered, 0.0003%> = consensus_vote(twice, coverage: 10x)\nassert thrice < 0.001\n"));
    assert_eq!(errors, Vec::<String>::new());
    let codes: Vec<&str> = warnings.iter().map(|w| w.split(':').next().unwrap()).collect();
    assert_eq!(codes, ["E-CONSENSUS-REPEATED", "E-CONSENSUS-REPEATED", "E-BINDING-ERROR-RATE-MISMATCH", "E-ASSERTION-FAILED"], "{warnings:?}");

    // Of a parameter that is one, whose rate is not known, and in a function
    // that is passed one.
    warns("fn vote(p: Pool<Recovered>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(p, coverage: 10x)\n}\n", "E-CONSENSUS-REPEATED", &["'p' is already a consensus", "stays what it is"]);
    let generic = "fn vote<P>(p: Pool<P>) returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(p, coverage: 10x)\n}\n";
    accepts(&format!("{generic}let once: Pool<Recovered> = vote(reads)\nassert once < 0.19\n"));
    warns(&format!("{generic}{first}let twice: Pool<Recovered> = vote(once)\nassert twice > 0.18\n"), "E-CONSENSUS-REPEATED", &["'p' is already a consensus"]);
    // Reading the DNA once more does bring new reads.
    accepts(&format!("{first}let more: Pool<Nanopore, 5%> = sequence once via Nanopore confirm sequencing\nlet twice: Pool<Recovered> = consensus_vote(more, coverage: 10x)\nassert twice < 0.19\n"));
}

/// The errors of a simulated pool are those of the profile it is simulated
/// under, also where the pool itself has more, and nothing said so.
#[test]
fn a_simulation_cleaner_than_its_pool_is_warned_of() {
    warns("let a: Pool<Twist, 0.03%> = simulate archive under Twist\n", "E-SIMULATE-CLEANER", &["'archive'", "0.03%", "5%", "Twist", "Nanopore"]);
    warns("let a: Pool<Twist, 0.03%> = simulate reads under Twist\n", "E-SIMULATE-CLEANER", &["'reads'", "0.03%", "5%"]);
    warns("let back: Pool<Recovered> = consensus_vote(reads, coverage: 2x)\nlet a: Pool<Illumina> = simulate back under Illumina\n", "E-SIMULATE-CLEANER", &["'back'", "0.35%", "4.355%"]);
    // As many errors as the pool has, or more, are nothing to warn of, and
    // where its rate is not known there is nothing to say.
    accepts("let a: Pool<Nanopore> = simulate archive under Nanopore\nlet b: Pool<Nanopore> = simulate clean under Nanopore\n");
    accepts("fn f(p: Pool<Recovered>) returns Void {\n    let a: Pool<Twist> = simulate p under Twist\n}\n");
    // New DNA, or new reads of the old, have the rate of what made them.
    accepts("let a: Pool<Twist> = synthesise archive via Twist confirm synthesis\nlet b: Pool<Illumina> = sequence archive via Illumina confirm sequencing\n");
}

/// Pools sent through functions and closures at random, with the rate each should have
/// worked out here from the measured consensus curve alone. The checker has to
/// come to the same one for a call, whatever the functions say of themselves,
/// and to complain of a type exactly where it says too little.
#[test]
fn random_programs_come_to_the_rate_a_model_gives_them() {
    use nucle_codec::stable_rng::StableRng;
    use nucle_lang::probabilistic::consensus_error_rate_percent;
    let (mut lying, mut honest) = (0, 0);
    for seed in 0..400 {
        let mut rng = StableRng::seed_from_u64(seed);
        let mut source = String::from("enum How { One, Other }\n");
        // Each function votes on what it is passed, itself or by calling the
        // one before it: (whether it takes any profile, its votes' coverage,
        // whether it is a closure, which no function sees).
        let mut functions: Vec<(bool, Vec<usize>, bool)> = Vec::new();
        let rate = |votes: &[usize], raw: f64| votes.iter().map(|&coverage| consensus_error_rate_percent(raw, coverage)).fold(0.0, f64::max);
        let mut lies = Vec::new();
        let mut repeated = 0;
        for i in 0..1 + rng.gen_range(0..5) {
            let generic = rng.gen_range(0..2) == 0;
            let closure = !generic && rng.gen_range(0..2) == 0;
            let (param, raw) = if generic { ("P", None) } else { ("Nanopore", Some(5.0)) };
            let mut votes = Vec::new();
            let mut arm = |rng: &mut StableRng| {
                let callable: Vec<usize> = (0..i).filter(|&f| (functions[f].0 || !generic) && (closure || !functions[f].2)).collect();
                if !callable.is_empty() && rng.gen_range(0..2) == 0 {
                    let f = callable[rng.gen_range(0..callable.len())];
                    votes.extend(&functions[f].1);
                    format!("f{f}(p)")
                } else {
                    let coverage = 2 + rng.gen_range(0..12);
                    votes.push(coverage);
                    format!("consensus_vote(p, coverage: {coverage}x)")
                }
            };
            let body = match rng.gen_range(0..4) {
                0 => format!("    let r: Pool<Recovered> = {}\n", arm(&mut rng)),
                1 => format!("    let how: How = How::One\n    let r: Pool<Recovered> = match how {{\n        One => {},\n        Other => {},\n    }}\n", arm(&mut rng), arm(&mut rng)),
                2 => format!("    let first: Pool<Recovered> = {}\n    if 1 < 2 {{\n        let r: Pool<Recovered> = first\n    }}\n", arm(&mut rng)),
                // A second vote changes nothing.
                _ => {
                    repeated += 1;
                    format!("    let first: Pool<Recovered> = {}\n    let r: Pool<Recovered> = consensus_vote(first, coverage: {}x)\n", arm(&mut rng), 2 + rng.gen_range(0..12))
                }
            };
            // A rate that is right, or half of it. A generic one is a claim
            // about whatever it is passed; here that is 5%.
            let own = rate(&votes, 5.0);
            let returns = match rng.gen_range(0..4) {
                0 => format!("Pool<Recovered, {own}%>"),
                1 if own > 0.03 => {
                    lies.push((i, raw.is_some()));
                    format!("Pool<Recovered, {}%>", own / 2.0)
                }
                _ => "Pool<Recovered>".to_string(),
            };
            source += &if closure {
                format!("let f{i}: Fn(Pool<{param}>) -> {returns} = fn(p: Pool<{param}>) -> {returns} {{\n{body}}}\n")
            } else {
                format!("fn f{i}{}(p: Pool<{param}>) returns {returns} {{\n{body}}}\n", if generic { "<P>" } else { "" })
            };
            functions.push((generic, votes, closure));
        }
        let (last, (_, votes, _)) = functions.iter().enumerate().next_back().unwrap();
        let expected = rate(votes, 5.0);
        source += &format!("let back: Pool<Recovered> = f{last}(reads)\nassert back > {} && back < {}\n", expected * 0.9999, expected * 1.0001);
        let (errors, warnings) = found(&source);
        assert_eq!(errors, Vec::<String>::new(), "seed {seed}: expected {expected}\n{source}");
        let (of_votes, warnings): (Vec<String>, Vec<String>) = warnings.into_iter().partition(|w| w.starts_with("E-CONSENSUS-REPEATED"));
        assert_eq!(of_votes.len(), repeated, "seed {seed}: {of_votes:?}\n{source}");
        if lies.is_empty() {
            honest += 1;
            assert_eq!(warnings, Vec::<String>::new(), "seed {seed}\n{source}");
        } else {
            // One that takes a single profile is wrong wherever it is
            // called, or never; a generic one only for the calls it has.
            let plain = lies.iter().filter(|(_, single)| *single).count();
            lying += 1;
            assert!(warnings.iter().all(|w| w.starts_with("E-RETURN-RATE-MISMATCH")), "seed {seed}: {warnings:?}\n{source}");
            assert!(warnings.len() >= plain && lies.iter().any(|(f, _)| *f == last) <= !warnings.is_empty(), "seed {seed}: {warnings:?}\n{source}");
        }
    }
    assert!(lying > 50 && honest > 50, "{lying} lying, {honest} honest");
}

/// What 1.0 refused over a rate it knew is still refused.
#[test]
fn a_rate_worked_out_without_a_function_is_held_to_as_before() {
    for (source, error) in [
        ("let a: Pool<Illumina, 5%> = sequence archive via Illumina confirm sequencing\n", "E-BINDING-ERROR-RATE-MISMATCH: binding 'a' is annotated with 5% error but its expression has 0.35%"),
        ("let a: Pool<Recovered, 1%> = consensus_vote(reads, coverage: 10x)\n", "E-BINDING-ERROR-RATE-MISMATCH: binding 'a' is annotated with 1% error but its expression has 0.1835%"),
        ("assert reads < 1.0, \"clean\"\n", "E-ASSERTION-FAILED: clean"),
        (
            "enum How { Twice, Often }\nlet how: How = How::Often\nlet a: Pool<Recovered, 0.1%> = match how {\n    Twice => consensus_vote(reads, coverage: 2x),\n    Often => consensus_vote(reads, coverage: 30x),\n}\n",
            "E-BINDING-TYPE-MISMATCH: binding 'a' is annotated with 0.1% error but its expression has 4.355%",
        ),
    ] {
        assert_eq!(found(source), (vec![error.to_string()], vec![]), "{source}");
    }
}
