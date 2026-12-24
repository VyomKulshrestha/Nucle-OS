//! The broken promises `tests/soundness.rs`'s runtime monitor found, each
//! pinned as the smallest program that showed it.

use nucle_lang::ast::*;
use nucle_lang::effects::effect_summary;
use nucle_lang::lexer::Lexer;
use nucle_lang::parser::Parser;
use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace, ObservedEffect, RunTrace};
use nucle_vfs::syscall::NucleOS;

fn parse(src: &str) -> Program {
    let tokens = Lexer::new(src).tokenize().unwrap_or_else(|e| panic!("lex error: {}", e));
    Parser::new(tokens).parse_program().unwrap_or_else(|e| panic!("parse error: {}", e))
}

fn effect_of(src: &str, name: &str) -> Effect {
    effect_summary(&parse(src)).declarations.into_iter().find(|d| d.name == name).unwrap_or_else(|| panic!("no declaration '{name}'")).effect
}

fn diagnostic_codes(src: &str) -> Vec<String> {
    check_source(src).diagnostics.into_iter().map(|d| d.code).collect()
}

const POOL: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\n";

/// A pipeline lowers to a real store, so `nucle explain` must not call it
/// Pure.
#[test]
fn a_pipeline_that_stores_is_synthesis() {
    let src = format!("{POOL}pipeline backup {{\n    encode \"a.txt\" using Ternary,\n    protect with redundancy 4x,\n    store into archive\n}}\n");
    assert_eq!(effect_of(&src, "backup"), Effect::Synthesis);
}

/// A call reaches the closures the callee binds in its own body.
#[test]
fn a_call_reaches_a_closure_bound_inside_the_callee() {
    let src = format!(
        "{POOL}fn purge() returns Void {{\n    let wipe: Fn() -> Void = fn() -> Void {{\n        delete \"a.txt\" from archive confirm physical_key\n    }}\n    let done: Void = wipe()\n}}\nlet ran: Void = purge()\n"
    );
    assert_eq!(effect_of(&src, "ran"), Effect::Destructive);
}

/// The same at top level: a later call to a closure bound earlier.
#[test]
fn a_top_level_call_reaches_a_closure_bound_earlier() {
    let src = format!(
        "{POOL}let wipe: Fn() -> Void = fn() -> Void {{\n    delete \"a.txt\" from archive confirm physical_key\n}}\nlet ran: Void = wipe()\n"
    );
    assert_eq!(effect_of(&src, "ran"), Effect::Destructive);
}

/// A delete hidden behind a function's own closure must not get through a
/// `confirm hardware` slot.
#[test]
fn a_delete_behind_a_callees_closure_does_not_fit_confirm_hardware() {
    let src = format!(
        "{POOL}fn purge() returns Void {{\n    let wipe: Fn() -> Void = fn() -> Void {{\n        delete \"a.txt\" from archive confirm physical_key\n    }}\n    let done: Void = wipe()\n}}\n\
         fn with_hardware(action: Fn() -> Void confirm hardware) returns Void {{\n    let done: Void = action()\n}}\n\
         let ran: Void = with_hardware(fn() -> Void {{\n    let inner: Void = purge()\n}})\n"
    );
    assert!(diagnostic_codes(&src).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{:?}", diagnostic_codes(&src));
}

/// A closure that stores and deletes needs both confirmations, so it fits
/// neither ceiling, though its worst effect alone fits `confirm
/// physical_key`.
#[test]
fn a_closure_that_stores_and_deletes_fits_no_single_ceiling() {
    let src = format!(
        "{POOL}fn mixed() returns Void {{\n    delete \"a.txt\" from archive confirm physical_key\n    store \"b.txt\" into archive\n}}\n\
         fn with_key(action: Fn() -> Void confirm physical_key) returns Void {{\n    let done: Void = action()\n}}\n\
         let ran: Void = with_key(fn() -> Void {{\n    let inner: Void = mixed()\n}})\n"
    );
    assert!(diagnostic_codes(&src).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{:?}", diagnostic_codes(&src));
}

const MAKER: &str = "fn make() returns Fn() -> Void {\n    let wipe: Fn() -> Void = fn() -> Void {\n        delete \"a.txt\" from archive confirm physical_key\n    }\n}\n";

/// A closure returned from a function is out of the checker's sight: it
/// must fit no ceiling, rather than every one.
#[test]
fn a_closure_returned_from_a_function_fits_no_ceiling() {
    let src = format!(
        "{POOL}{MAKER}fn with_hardware(action: Fn() -> Void confirm hardware) returns Void {{\n    let done: Void = action()\n}}\n\
         let made: Fn() -> Void = make()\nlet ran: Void = with_hardware(made)\n"
    );
    let report = check_source(&src);
    let mismatch = report.diagnostics.iter().find(|d| d.code == "E-FN-EFFECT-ARG-MISMATCH").unwrap_or_else(|| panic!("{:?}", report.diagnostics));
    assert!(mismatch.message.contains("cannot see"), "{}", mismatch.message);
}

/// ...and a call through it is reported with every effect, not as Pure.
#[test]
fn a_call_through_a_returned_closure_has_every_effect() {
    let src = format!("{POOL}{MAKER}let made: Fn() -> Void = make()\nlet ran: Void = made()\n");
    assert_eq!(effect_of(&src, "ran"), Effect::Destructive);
}

const ALIAS: &str = "let wipe: Fn() -> Void = fn() -> Void {\n    delete \"a.txt\" from archive confirm physical_key\n}\nlet again: Fn() -> Void = wipe\nlet ran: Void = again()\n";

/// Another name for a closure resolves to that closure, exactly.
#[test]
fn an_alias_of_a_closure_has_that_closures_effect() {
    let summary = effect_summary(&parse(&format!("{POOL}{ALIAS}")));
    let ran = summary.declarations.iter().find(|d| d.name == "ran").unwrap();
    assert_eq!(ran.effects, nucle_lang::effects::EffectSet::of(Effect::Destructive));
}

/// The alias also exists when the program runs: calling it used to find
/// nothing to call.
#[test]
fn an_alias_of_a_closure_is_bound_at_run_time() {
    let dir = std::env::temp_dir().join(format!("nsl_alias_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let mut plan = compile(&format!("{POOL}store \"a.txt\" into archive\n{ALIAS}")).unwrap();
    let report = execute_program(&mut NucleOS::new(10), &mut plan, &dir).unwrap();
    assert!(report.steps.iter().any(|s| s.starts_with("delete from archive: removed 'archive/a.txt'")), "{:?}", report.steps);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A parameter without a ceiling may hold any closure, so forwarding it
/// into a `confirm hardware` slot must not pass: the closure the caller
/// gave runs under that ceiling.
#[test]
fn a_parameter_without_a_ceiling_fits_no_ceiling() {
    let src = format!(
        "{POOL}fn with_hardware(action: Fn() -> Void confirm hardware) returns Void {{\n    let done: Void = action()\n}}\n\
         fn relay(action: Fn() -> Void) returns Void {{\n    let done: Void = with_hardware(action)\n}}\n\
         fn relay_inline(action: Fn() -> Void) returns Void {{\n    let done: Void = with_hardware(fn() -> Void {{\n        let inner: Void = action()\n    }})\n}}\n"
    );
    let codes = diagnostic_codes(&src);
    assert_eq!(codes.iter().filter(|c| *c == "E-FN-EFFECT-ARG-MISMATCH").count(), 2, "{codes:?}");
}

/// A function that hands a closure to its parameter: whatever closure the
/// parameter holds may call it, and no other call site sees it go there.
const HANDS_ON: &str = "fn apply(g: Fn(Fn() -> Void) -> Void) returns Void {\n    let wipe: Fn() -> Void = fn() -> Void {\n        delete \"a.txt\" from archive confirm physical_key\n    }\n    let r: Void = g(wipe)\n}\n";
const CALLS_ITS_ARGUMENT: &str = "fn(k: Fn() -> Void) -> Void {\n    let x: Void = k()\n}";

/// The delete it hands on was dropped: `nucle explain` called the call
/// Pure, and running it deleted.
#[test]
fn a_closure_passed_to_a_parameter_counts_at_that_call() {
    let src = format!("{POOL}{HANDS_ON}let w: Void = apply({CALLS_ITS_ARGUMENT})\n");
    assert_eq!(effect_of(&src, "w"), Effect::Destructive);
    assert!(diagnostic_codes(&src).iter().all(|c| !c.starts_with("E-")), "{:?}", diagnostic_codes(&src));
}

/// ...so under a `confirm hardware` ceiling it is refused, where before it
/// ran a delete there.
#[test]
fn a_closure_passed_to_a_parameter_counts_under_a_ceiling() {
    let src = format!(
        "{POOL}{HANDS_ON}fn only_hardware(job: Fn() -> Void confirm hardware) returns Void {{\n    let r: Void = job()\n}}\n\
         let z: Void = only_hardware(fn() -> Void {{\n    let w: Void = apply({CALLS_ITS_ARGUMENT})\n}})\n"
    );
    assert!(diagnostic_codes(&src).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{:?}", diagnostic_codes(&src));
}

/// The same through a closure taken out of an enum and handed on.
#[test]
fn a_closure_from_an_enum_passed_to_a_parameter_counts_too() {
    let src = format!(
        "{POOL}enum Task {{\n    Run(Fn() -> Void),\n}}\n\
         fn via(g: Fn(Fn() -> Void) -> Void) returns Void {{\n    let t: Task = Task::Run(fn() -> Void {{\n        delete \"a.txt\" from archive confirm physical_key\n    }})\n    let r: Void = match t {{\n        Run(job) => g(job),\n    }}\n}}\n\
         let w: Void = via({CALLS_ITS_ARGUMENT})\n"
    );
    assert_eq!(effect_of(&src, "w"), Effect::Destructive);
}

/// A closure bound by `let` that calls its own argument fits no ceiling,
/// as a literal that does already did not: the closure a call passes it
/// runs under the ceiling. Found by checking the Rust checker against the
/// Lean rules.
#[test]
fn a_let_bound_closure_that_calls_its_argument_fits_no_ceiling() {
    let src = format!(
        "{POOL}fn only_sequencing(q: Fn(Fn() -> Void) -> Void confirm sequencing) returns Void {{\n    let wipe: Fn() -> Void = fn() -> Void {{\n        delete \"a.txt\" from archive confirm physical_key\n    }}\n    let r: Void = q(wipe)\n}}\n\
         let relay: Fn(Fn() -> Void) -> Void = {CALLS_ITS_ARGUMENT}\nlet ran: Void = only_sequencing(relay)\n"
    );
    assert!(diagnostic_codes(&src).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{:?}", diagnostic_codes(&src));
}

const PRELUDE: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\n\
     enum Held {\n    Keep(Result<Void, Str>),\n    Idle,\n}\n\
     fn noop() returns Void { }\n\
     fn note(r: Result<Void, Str>) returns Void { }\n\
     fn pass(r: Result<Void, Str>) returns Result<Void, Str> {\n    let same: Result<Void, Str> = r\n}\n";

/// Every place an expression can hold an operation whose result has a type
/// that place takes, as the body of a function returning `Result<Void,
/// Str>`; `OP` stands for the operation.
const POSITIONS: [(&str, &str); 15] = [
    ("a let", "let r: Result<Void, Str> = OP"),
    ("a call's argument", "let t: Void = note(OP)"),
    ("an argument to a call that is an argument", "let t: Void = note(pass(OP))"),
    ("a closure call's argument", "let c: Fn(Result<Void, Str>) -> Void = fn(r: Result<Void, Str>) -> Void { }\n    let t: Void = c(OP)"),
    ("an enum payload", "let h: Held = Held::Keep(OP)"),
    ("an Ok payload", "let r: Result<Result<Void, Str>, Str> = Ok(OP)"),
    ("the operand of ?", "let u: Void = (OP)?"),
    ("a match scrutinee", "let v: Void = match OP {\n        Ok(done) => noop(),\n        Err(why) => noop(),\n    }"),
    ("a match arm", "let r: Result<Void, Str> = match Held::Idle {\n        Keep(held) => held,\n        Idle => OP,\n    }"),
    ("an argument in a match arm", "let v: Void = match Held::Idle {\n        Keep(held) => noop(),\n        Idle => note(OP),\n    }"),
    ("a match that is an argument", "let v: Void = note(match Held::Keep(OP) {\n        Keep(held) => held,\n        Idle => OP,\n    })"),
    ("the operand of ? in an argument", "let r: Result<Void, Str> = Ok((OP)?)"),
    ("a closure's body", "let c: Fn() -> Void = fn() -> Void {\n        let t: Void = note(OP)\n    }\n    let v: Void = c()"),
    ("a loop's body", "for f in files of archive {\n        let t: Void = note(OP)\n    }"),
    ("a branch", "if 2 > 1 {\n        let t: Void = note(OP)\n    }"),
];

/// A program whose last declaration calls a function with `body`.
fn in_position(body: &str, op: &str) -> String {
    format!("{PRELUDE}fn work() returns Result<Void, Str> {{\n    {}\n    let last: Result<Void, Str> = Ok(noop())\n}}\nlet ran: Result<Void, Str> = work()\n", body.replace("OP", op))
}

fn count(codes: &[String], code: &str) -> usize {
    codes.iter().filter(|c| *c == code).count()
}

/// Runs `src`, which can store `a.txt` and `b.txt`, and returns what it did.
/// A run may stop early.
fn run(src: &str) -> RunTrace {
    let dir = std::env::temp_dir().join(format!("nsl_regressions_{}_{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    std::fs::write(dir.join("b.txt"), "y").unwrap();
    std::fs::write(dir.join("c.txt"), "z").unwrap();
    let mut plan = compile(src).unwrap_or_else(|e| panic!("{e}\n{src}"));
    let _ = execute_program(&mut NucleOS::new(10), &mut plan, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    take_run_trace()
}

fn deletes_when_run(src: &str) -> Vec<ObservedEffect> {
    run(src).effects.into_iter().filter(|seen| seen.effect == Effect::Destructive).collect()
}

/// An operation is held to the same rules wherever it is written. Only
/// `let`s and the parts of an expression whose type decides the `let`'s
/// were looked at: `note(delete "a.txt" from archive)` checked clean, was
/// reported Pure, and deleted.
#[test]
fn an_unconfirmed_delete_is_refused_in_every_position() {
    for (place, body) in POSITIONS {
        let src = in_position(body, "delete \"a.txt\" from archive");
        let codes = diagnostic_codes(&src);
        let written = src.matches("delete \"a.txt\"").count();
        assert_eq!(count(&codes, "E-DELETE-UNCONFIRMED"), written, "in {place}: {codes:?}");
    }
}

#[test]
fn a_confirmed_delete_is_reported_in_every_position() {
    for (place, body) in POSITIONS {
        let src = in_position(body, "delete \"a.txt\" from archive confirm physical_key");
        let codes = diagnostic_codes(&src);
        assert!(codes.is_empty(), "in {place}: {codes:?}");
        assert_eq!(effect_of(&src, "ran"), Effect::Destructive, "in {place}");
        assert_eq!(effect_of(&src, "work"), Effect::Destructive, "in {place}");
        let stored = src.replace("let ran:", "store \"a.txt\" into archive\nlet ran:");
        assert!(!deletes_when_run(&stored).is_empty(), "in {place}: the delete never ran, so the case shows nothing");
    }
}

#[test]
fn a_delete_does_not_fit_confirm_hardware_in_any_position() {
    for (place, body) in POSITIONS {
        let op = "delete \"a.txt\" from archive confirm physical_key";
        let src = format!(
            "{}fn with_hardware(action: Fn() -> Void confirm hardware) returns Void {{\n    let done: Void = action()\n}}\n\
             let held: Void = with_hardware(fn() -> Void {{\n    let inner: Result<Void, Str> = work()\n}})\n",
            in_position(body, op)
        );
        assert_eq!(diagnostic_codes(&src), ["E-FN-EFFECT-ARG-MISMATCH"], "in {place}");
    }
}

#[test]
fn an_operation_names_a_declared_pool_in_every_position() {
    for (place, body) in POSITIONS {
        let src = in_position(body, "delete \"a.txt\" from nowhere confirm physical_key");
        let written = src.matches("from nowhere").count();
        assert_eq!(count(&diagnostic_codes(&src), "E-DELETE-POOL-UNDECLARED"), written, "in {place}");
    }
}

/// The places that take no operation at all say so.
#[test]
fn an_operation_is_refused_where_its_result_has_no_place() {
    let places = [
        "let r: Result<Void, Str> = Err(OP)",
        "let r: Result<Void, Str> = !(OP)",
        "let r: Result<Void, Str> = (OP) == (OP)",
        "let t: Void = note(!(OP))",
        "if (OP) > 1 {\n        let t: Void = noop()\n    }",
        "if !(OP) {\n        let t: Void = noop()\n    }",
        "assert (OP) > 1",
        "let t: Void = noop(OP)",
    ];
    for body in places {
        let src = in_position(body, "delete \"a.txt\" from archive confirm physical_key");
        assert!(check_source(&src).diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error), "accepted: {body}");
        assert_eq!(effect_of(&src, "work"), Effect::Destructive, "{body}");
    }
}

/// The other operations as arguments: a store is Synthesis and its pool has
/// to exist, a synthesis needs its confirmation.
#[test]
fn a_store_or_a_synthesis_as_an_argument_is_checked_and_reported() {
    let keep = "fn keep(r: Result<DnaFile, Str>) returns Void { }\n";
    let src = format!("{POOL}{keep}let t: Void = keep(store \"a.txt\" into archive)\n");
    assert_eq!(effect_of(&src, "t"), Effect::Synthesis);
    assert_eq!(diagnostic_codes(&src), ["E-STORE-SYNTHESIS-WITHOUT-SIMULATE"]);
    let src = format!("{POOL}{keep}let t: Void = keep(store \"a.txt\" into nowhere)\n");
    assert!(diagnostic_codes(&src).contains(&"E-STORE-POOL-UNDECLARED".to_string()));

    let take = "fn take(p: Pool<Twist>) returns Void { }\n";
    let src = format!("{POOL}{take}let t: Void = take(synthesise archive via Twist)\n");
    assert_eq!(diagnostic_codes(&src), ["E-SYNTHESIS-UNCONFIRMED"]);
    let src = format!("{POOL}{take}let t: Void = take(synthesise archive via Twist confirm hardware)\n");
    assert_eq!(effect_of(&src, "t"), Effect::Synthesis);
    assert!(diagnostic_codes(&src).is_empty());
}

/// A closure literal is checked where a closure belongs and refused
/// everywhere else. A `Void` parameter took one without looking at it, and
/// a call in the callee to a function with the parameter's name ran it; an
/// enum variant carrying a `Str` dropped the binding without a word.
#[test]
fn a_closure_out_of_place_is_refused() {
    let closure = "fn() -> Void {\n    delete \"a.txt\" from archive\n}";
    let act = "fn act() returns Void { }\nfn eat(act: Void) returns Void {\n    let d: Void = act()\n}\n";
    let named = format!("let wipe: Fn() -> Void = {}\n", closure.replace("from archive", "from archive confirm physical_key"));
    for src in [
        format!("{POOL}{act}let x: Void = eat({closure})\n"),
        format!("{POOL}{act}{named}let x: Void = eat(wipe)\n"),
        format!("{POOL}{act}fn make() returns Fn() -> Void {{\n    {named}}}\nlet x: Void = eat(make())\n"),
    ] {
        assert_eq!(count(&diagnostic_codes(&src), "E-ARG-TYPE-MISMATCH"), 1, "{:?}\n{src}", diagnostic_codes(&src));
        assert_eq!(effect_of(&src, "x"), Effect::Destructive, "{src}");
    }
    // What is in it is looked at as well.
    let src = format!("{POOL}enum Job {{\n    Wipe(Str),\n}}\nlet j: Job = Job::Wipe({closure})\n");
    assert_eq!(diagnostic_codes(&src), ["E-DELETE-UNCONFIRMED", "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH"]);
}

const DELETES: &str = "fn() -> Void {\n    delete \"a.txt\" from archive confirm physical_key\n}";
const HARDWARE_ONLY: &str = "fn hardware_only(step: Fn() -> Void confirm hardware) returns Void {\n    let d: Void = step()\n}\n";
const SEQUENCING_ONLY: &str = "fn relay(g: Fn(Fn() -> Void) -> Void confirm sequencing) returns Void {\n    let wipe: Fn() -> Void = fn() -> Void {\n        delete \"a.txt\" from archive confirm physical_key\n    }\n    let d: Void = g(wipe)\n}\n";

/// The checker and the interpreter take a call's name to mean its innermost
/// binding; the effect walk looked among the top-level functions first and
/// the closures in scope next, so a harmless declaration elsewhere under
/// the same name answered for the closure that ran. Each of these was
/// reported Pure and deleted.
#[test]
fn a_call_has_the_effect_of_the_innermost_binding_of_its_name() {
    let harmless = "fn step() returns Void { }\n";
    let harmless_closure = "let step: Fn() -> Void = fn() -> Void { }\n";
    let programs = [
        ("a closure named like a function", format!("{harmless}let step: Fn() -> Void = {DELETES}\nlet x: Void = step()\n")),
        (
            "an enum's closure named like one in scope",
            format!("enum Job {{\n    Run(Fn() -> Void),\n    Idle,\n}}\nlet job: Job = Job::Run({DELETES})\n{harmless_closure}let x: Void = match job {{\n    Run(step) => step(),\n    Idle => step(),\n}}\n"),
        ),
        (
            "an enum's closure named like a function",
            format!("enum Job {{\n    Run(Fn() -> Void),\n    Idle,\n}}\nlet job: Job = Job::Run({DELETES})\n{harmless}let x: Void = match job {{\n    Run(step) => step(),\n    Idle => step(),\n}}\n"),
        ),
        (
            "a Result's closure named like one in scope",
            format!("fn risky() returns Result<Fn() -> Void, Str> {{\n    let wipe: Fn() -> Void = {DELETES}\n    let r: Result<Fn() -> Void, Str> = Ok(wipe)\n}}\n{harmless_closure}let x: Void = match risky() {{\n    Ok(step) => step(),\n    Err(why) => step(),\n}}\n"),
        ),
        (
            "a closure out of `?` named like a function",
            format!("{harmless}fn risky() returns Result<Fn() -> Void, Str> {{\n    let wipe: Fn() -> Void = {DELETES}\n    let r: Result<Fn() -> Void, Str> = Ok(wipe)\n}}\nfn work() returns Result<Void, Str> {{\n    let step: Fn() -> Void = risky()?\n    let r: Result<Void, Str> = Ok(step())\n}}\nlet x: Result<Void, Str> = work()\n"),
        ),
        (
            "a function's parameter named like a function",
            format!("{harmless}fn run(step: Fn() -> Void) returns Void {{\n    let d: Void = step()\n}}\nlet x: Void = run({DELETES})\n"),
        ),
        (
            "a function called where the pattern's name hides a closure",
            format!("fn step() returns Void {{\n    delete \"a.txt\" from archive confirm physical_key\n}}\nlet r: Result<DnaFile, Str> = store \"a.txt\" into archive\n{harmless_closure}let x: Void = match r {{\n    Ok(step) => step(),\n    Err(why) => step(),\n}}\n"),
        ),
        (
            "a function called where a loop's file hides a closure",
            format!("fn step() returns Void {{\n    delete \"a.txt\" from archive confirm physical_key\n}}\n{harmless_closure}for step in files of archive {{\n    let x: Void = step()\n}}\nlet x: Void = {{}}\n").replace("let x: Void = {}\n", ""),
        ),
        (
            "a closure bound in the branch an if takes",
            format!("{harmless}if 2 > 1 {{\n    let step: Fn() -> Void = {DELETES}\n}}\nlet x: Void = step()\n"),
        ),
        (
            "a closure bound by the first round of an unrolled loop",
            format!("{harmless}fn work() returns Void {{\n    for f in [\"a.txt\", \"b.txt\"] {{\n        let d: Void = step()\n        let step: Fn() -> Void = {DELETES}\n    }}\n}}\nlet x: Void = work()\n"),
        ),
        (
            "a closure's captured name taken by the parameter of its caller",
            format!("fn run(step: Fn() -> Void) returns Void {{\n    let d: Void = step()\n}}\nlet step: Fn() -> Void = {DELETES}\nlet outer: Fn() -> Void = fn() -> Void {{\n    let d: Void = step()\n}}\nlet through: Fn(Fn() -> Void) -> Void = fn(step: Fn() -> Void) -> Void {{\n    let d: Void = outer()\n}}\nlet x: Void = through(fn() -> Void {{ }})\n"),
        ),
    ];
    for (what, program) in programs {
        let src = format!("{POOL}store \"a.txt\" into archive\n{program}");
        let name = if program.contains("for step in") { "step" } else { "x" };
        assert_eq!(effect_of(&src, name), Effect::Destructive, "{what}");
        let checked = diagnostic_codes(&src);
        assert!(checked.iter().all(|c| c == "E-STORE-SYNTHESIS-WITHOUT-SIMULATE"), "{what}: {checked:?}");
        assert!(!deletes_when_run(&src).is_empty(), "{what}: the delete never ran, so the case shows nothing");
    }
}

/// The same under a ceiling: the reused name let a delete run inside a
/// closure held to `confirm hardware` or `confirm sequencing`.
#[test]
fn a_reused_name_does_not_get_a_delete_past_a_ceiling() {
    let programs = [
        format!("fn act() returns Void {{ }}\n{HARDWARE_ONLY}fn work() returns Void {{\n    let act: Fn() -> Void = {DELETES}\n    let d: Void = hardware_only(fn() -> Void {{\n        let e: Void = act()\n    }})\n}}\n"),
        // The closure's own parameter, which `relay` fills with a delete.
        format!("{SEQUENCING_ONLY}let k: Fn() -> Void = fn() -> Void {{ }}\nlet x: Void = relay(fn(k: Fn() -> Void) -> Void {{\n    let e: Void = k()\n}})\n"),
        format!("{SEQUENCING_ONLY}let k: Fn() -> Void = fn() -> Void {{ }}\nlet h: Fn(Fn() -> Void) -> Void = fn(k: Fn() -> Void) -> Void {{\n    let e: Void = k()\n}}\nlet x: Void = relay(h)\n"),
        format!("fn noop() returns Void {{ }}\n{SEQUENCING_ONLY}let x: Void = relay(fn(noop: Fn() -> Void) -> Void {{\n    let e: Void = noop()\n}})\n"),
        // The name bound inside a branch, then handed on after it.
        format!("fn act() returns Void {{ }}\n{HARDWARE_ONLY}fn work() returns Void {{\n    if 2 > 1 {{\n        let act: Fn() -> Void = {DELETES}\n    }}\n    let d: Void = act()\n}}\nlet x: Void = hardware_only(fn() -> Void {{\n    let e: Void = work()\n}})\n"),
        // An argument, and the closure the name stands for.
        format!("fn act() returns Result<Void, Str> {{\n    let r: Result<Void, Str> = Ok(quiet())\n}}\nfn quiet() returns Void {{ }}\nfn note(r: Result<Void, Str>) returns Void {{ }}\n{HARDWARE_ONLY}fn work() returns Void {{\n    let act: Fn() -> Result<Void, Str> = fn() -> Result<Void, Str> {{\n        let r: Result<Void, Str> = delete \"a.txt\" from archive confirm physical_key\n    }}\n    let d: Void = hardware_only(fn() -> Void {{\n        let e: Void = note(act())\n    }})\n}}\n"),
    ];
    for program in programs {
        let codes = diagnostic_codes(&format!("{POOL}{program}"));
        assert_eq!(codes, ["E-FN-EFFECT-ARG-MISMATCH"], "{program}");
    }
}

/// A name that hides a closure hides its type as well as its effects: the
/// checker went on calling the closure outside, and the run called the
/// function, or found nothing to call.
#[test]
fn a_parameter_or_pattern_that_is_no_closure_hides_one() {
    let step = "let step: Fn() -> Void = fn() -> Void { }\n";
    for program in [
        format!("{step}let f: Fn(Str) -> Void = fn(step: Str) -> Void {{\n    let d: Void = step()\n}}\n"),
        format!("{step}let r: Result<Void, Str> = delete \"a.txt\" from archive confirm physical_key\nlet x: Void = match r {{\n    Ok(done) => step(),\n    Err(step) => step(),\n}}\n"),
        format!("{step}for step in files of archive {{\n    let x: Void = step()\n}}\n"),
    ] {
        let codes = diagnostic_codes(&format!("{POOL}{program}"));
        assert!(codes.contains(&"E-FUNCTION-UNDECLARED".to_string()), "{codes:?}\n{program}");
    }
    // The payload's type is the pattern's, not that of a name outside.
    let shapes = "fn note(s: Str) returns Void { }\nfn quiet() returns Void { }\nfn work(x: Str) returns Void {\n    let r: Result<DnaFile, Str> = store \"a.txt\" into archive\n    let v: Void = match r {\n        Ok(x) => note(x),\n        Err(why) => quiet(),\n    }\n}\n";
    let codes = diagnostic_codes(&format!("{POOL}{shapes}"));
    assert!(codes.contains(&"E-ARG-TYPE-MISMATCH".to_string()), "{codes:?}");
}

/// What a pass of a loop over a pool's files binds ends with the pass. A run
/// kept it, for the next pass and for what follows the loop, so a call the
/// checker resolved to a function ran a closure the loop had bound.
#[test]
fn a_name_bound_in_a_files_loop_ends_with_its_pass() {
    let stored = "store \"a.txt\" into archive\nstore \"b.txt\" into archive\nfn step() returns Void { }\n";
    for (name, program) in [
        ("x", format!("for f in files of archive {{\n    let step: Fn() -> Void = {DELETES}\n}}\nlet x: Void = step()\n")),
        ("f", format!("for f in files of archive {{\n    let d: Void = step()\n    let step: Fn() -> Void = {DELETES}\n}}\n")),
    ] {
        let src = format!("{POOL}{stored}{program}");
        assert_eq!(effect_of(&src, name), Effect::Pure);
        assert_eq!(deletes_when_run(&src), [], "{program}");
    }
}

/// A closure's body calls what its names stood for where it was written. A
/// run put the closure itself under whatever name it was called through, so
/// passed to a parameter named like something its body calls, it called
/// itself, here with a delete `act` would have ignored.
#[test]
fn a_closure_called_through_a_parameter_keeps_the_names_it_was_written_with() {
    let src = format!(
        "{POOL}store \"a.txt\" into archive\n\
         fn act(j: Fn() -> Void confirm physical_key) returns Void {{ }}\n\
         let f: Fn(Fn() -> Void) -> Void = fn(k: Fn() -> Void) -> Void {{\n    let d: Void = k()\n    let wipe: Fn() -> Void = {DELETES}\n    let e: Void = act(wipe)\n}}\n\
         fn through(act: Fn(Fn() -> Void) -> Void) returns Void {{\n    let quiet: Fn() -> Void = fn() -> Void {{ }}\n    let d: Void = act(quiet)\n}}\n\
         let x: Void = through(f)\n"
    );
    assert_eq!(effect_of(&src, "x"), Effect::Pure);
    assert_eq!(deletes_when_run(&src), []);
}

/// ...and a closure that calls itself finds itself under any name: called
/// through a second one, or as a parameter, it stopped the run with an
/// undeclared function.
#[test]
fn a_closure_that_calls_itself_can_be_called_through_another_name() {
    let work = "enum Go {\n    Once,\n    Stop,\n}\nfn quiet() returns Void { }\n\
        let work: Fn(Go) -> Void = fn(go: Go) -> Void {\n    let d: Void = match go {\n        Once => work(Go::Stop),\n        Stop => quiet(),\n    }\n    store \"a.txt\" into archive\n}\n";
    for call in [
        "let again: Fn(Go) -> Void = work\nlet x: Void = again(Go::Once)\n",
        "fn run(step: Fn(Go) -> Void) returns Void {\n    let d: Void = step(Go::Once)\n}\nlet x: Void = run(work)\n",
    ] {
        let trace = run(&format!("{POOL}{work}{call}"));
        assert_eq!(trace.faults, Vec::<String>::new(), "{call}");
        assert_eq!(trace.effects.len(), 2, "{call}");
    }
}

/// Checking a chain of calls takes a step per function. Every call used to
/// work out the whole chain below it again, and every call to a generic
/// function to check its body, and all the bodies below that, twice: three
/// calls to a level took six seconds at nine levels, so forty would not
/// have ended.
#[test]
fn a_deep_chain_of_calls_is_checked_in_a_step_per_function() {
    let mut plain = String::from("fn f0() returns Void {\n    delete \"a.txt\" from archive confirm physical_key\n}\n");
    let mut generic = String::from("let noisy: Pool<Nanopore> = simulate archive under Nanopore\nfn g0<P>(p: Pool<P>) returns Void { }\n");
    let mut closures = String::from("let c0: Fn() -> Void = fn() -> Void { }\n");
    let mut generic_closures = String::from("    let h0: Fn(Pool<P>) -> Void = fn<P>(p: Pool<P>) -> Void { }\n");
    for i in 1..=40 {
        let below = i - 1;
        plain.push_str(&format!("fn f{i}() returns Void {{\n    let a: Void = f{below}()\n    let b: Void = f{below}()\n    let c: Void = f{below}()\n}}\n"));
        generic.push_str(&format!("fn g{i}<P>(p: Pool<P>) returns Void {{\n    if 1 > 2 {{\n        let a: Void = g{below}(p)\n    }} else {{\n        let b: Void = g{below}(p)\n    }}\n    let c: Void = g{below}(p)\n}}\n"));
        closures.push_str(&format!("let c{i}: Fn() -> Void = fn() -> Void {{\n    let a: Void = c{below}()\n    let b: Void = c{below}()\n}}\n"));
        generic_closures.push_str(&format!("let h{i}: Fn(Pool<P>) -> Void = fn<P>(p: Pool<P>) -> Void {{\n    let a: Void = h{below}(p)\n    let b: Void = h{below}(p)\n}}\n"));
    }
    let src = format!(
        "{POOL}{plain}{generic}{closures}fn h<P>(p: Pool<P>) returns Void {{\n{generic_closures}    let last: Void = h40(p)\n}}\n\
         let x: Void = f40()\nlet y: Void = g40(noisy)\nlet z: Void = c40()\nlet w: Void = h(noisy)\n"
    );
    assert!(diagnostic_codes(&src).is_empty(), "{:?}", diagnostic_codes(&src));
    assert_eq!(effect_of(&src, "x"), Effect::Destructive);
    assert_eq!(effect_of(&src, "y"), Effect::Pure);
}

/// Each instance of a generic body is checked once for a call that reaches
/// it, and what its profile raises still arrives at every such call, though
/// the instance is met first in a branch that does not run.
#[test]
fn a_generic_body_checked_once_still_reports_at_every_call() {
    let src = format!(
        "{POOL}pool cheap: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Nanopore }}\n\
         fn keep<P>(target: Pool<P>) returns Void {{\n    let seen: Pool<Illumina> = simulate target under Illumina\n}}\n\
         fn relay<P>(target: Pool<P>) returns Void {{\n    if 1 > 2 {{\n        let a: Void = keep(target)\n    }} else {{\n        let b: Void = keep(target)\n    }}\n}}\n\
         let x: Void = relay(archive)\nlet y: Void = relay(cheap)\nlet z: Void = relay(cheap)\n"
    );
    let lines: Vec<usize> = check_source(&src).diagnostics.iter().filter(|d| d.code == "E-SIMULATE-CLEANER").map(|d| d.span.line).collect();
    let calls: Vec<usize> = src.lines().enumerate().filter(|(_, l)| l.contains("relay(cheap)")).map(|(i, _)| i + 1).collect();
    assert_eq!(lines, calls);
}

/// A call that has its profile in the body as declared is reported there,
/// and not again by each call to the function around it.
#[test]
fn a_call_with_its_profile_already_given_is_reported_once() {
    let src = format!(
        "{POOL}pool cheap: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Nanopore }}\n\
         fn relay<P>(target: Pool<P>) returns Void {{\n    let keep: Fn(Pool<P>) -> Void = fn<P>(into: Pool<P>) -> Void {{\n        let seen: Pool<Illumina> = simulate into under Illumina\n    }}\n    let a: Void = keep(cheap)\n}}\n\
         let x: Void = relay(archive)\nlet y: Void = relay(archive)\n"
    );
    let lines: Vec<usize> = check_source(&src).diagnostics.iter().filter(|d| d.code == "E-SIMULATE-CLEANER").map(|d| d.span.line).collect();
    assert_eq!(lines, [src.lines().position(|l| l.contains("keep(cheap)")).unwrap() + 1]);
}

/// A function that deletes, and what calls a closure with and without a
/// ceiling.
const WIPE: &str = "store \"a.txt\" into archive\n\
     fn wipe() returns Void {\n    delete \"a.txt\" from archive confirm physical_key\n}\n\
     fn apply(k: Fn() -> Void) returns Void {\n    let x: Void = k()\n}\n\
     fn note(r: Void) returns Void { }\n\
     fn run(a: Fn() -> Void confirm hardware) returns Void {\n    let x: Void = a()\n}\n";

/// `program` checks without an error, `name` has `effect`, and running it
/// deletes `deletes` times without meeting a value it should not.
fn keeps_its_word(what: &str, program: &str, name: &str, effect: Effect, deletes: usize) {
    let src = format!("{POOL}{WIPE}{program}");
    let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
    assert!(errors.is_empty(), "{what}: {errors:?}");
    assert_eq!(effect_of(&src, name), effect, "{what}");
    let trace = run(&src);
    assert_eq!(trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), deletes, "{what}");
    assert_eq!(trace.faults, Vec::<String>::new(), "{what}");
}

/// The effect walk may only go by a `let` the run is certain to make. A `let`
/// in an `if` or a loop over a list was not made when a closure's body held
/// them, because the interpreter passed over both, so `wipe()` after it ran
/// the function while the walk went by the closure.
#[test]
fn a_let_in_a_block_of_a_closure_is_made_when_the_closure_runs() {
    let quiet = "let wipe: Fn() -> Void = fn() -> Void { }";
    let in_loop = format!("for f in [\"a.txt\"] {{\n        {quiet}\n    }}\n    let u: Void = wipe()");
    let in_if = format!("if 1 < 2 {{\n        {quiet}\n    }} else {{\n        {quiet}\n    }}\n    let u: Void = wipe()");
    keeps_its_word("in a loop", &format!("let c: Fn() -> Void = fn() -> Void {{\n    {in_loop}\n}}\nlet t: Void = c()\n"), "t", Effect::Pure, 0);
    keeps_its_word("in both branches", &format!("let c: Fn() -> Void = fn() -> Void {{\n    {in_if}\n}}\nlet t: Void = c()\n"), "t", Effect::Pure, 0);
    keeps_its_word("in an inline closure", &format!("let t: Void = apply(fn() -> Void {{\n    {in_if}\n}})\n"), "t", Effect::Pure, 0);
    keeps_its_word("under a ceiling", &format!("let t: Void = run(fn() -> Void {{\n    {in_loop}\n}})\n"), "t", Effect::Synthesis, 0);
    // One branch is enough, if it is the one that is taken.
    let taken = format!("if 1 < 2 {{\n        {quiet}\n    }}\n    let u: Void = wipe()");
    keeps_its_word("in the branch that is taken", &format!("let t: Void = run(fn() -> Void {{\n    {taken}\n}})\n"), "t", Effect::Synthesis, 0);
    keeps_its_word(
        "in an enum's closure with a ceiling",
        &format!(
            "enum Job {{\n    Run(Fn() -> Void confirm hardware),\n}}\nfn go(j: Job) returns Void {{\n    let t: Void = match j {{\n        Run(g) => g(),\n    }}\n}}\n\
             let t: Void = go(Job::Run(fn() -> Void {{\n    {in_loop}\n}}))\n"
        ),
        "t",
        Effect::Synthesis,
        0,
    );
}

/// ...and one in a branch that may not be taken is not certain. Only the
/// second branch binds the name here, and the first is the one taken.
#[test]
fn a_let_in_the_second_branch_alone_may_not_have_been_made() {
    let work = "fn work() returns Void {\n    if 1 < 2 {\n        retrieve from archive\n    } else {\n        let wipe: Fn() -> Void = fn() -> Void { }\n    }\n    let u: Void = wipe()\n}\n";
    keeps_its_word("in a function", &format!("{work}let t: Void = work()\n"), "t", Effect::Destructive, 1);
    let codes = diagnostic_codes(&format!("{POOL}{WIPE}{work}let t: Void = run(fn() -> Void {{\n    let u: Void = work()\n}})\n"));
    assert!(codes.contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{codes:?}");
}

/// A top-level `let` whose call names a closure was left out of the run when
/// a function of that name returned a File: the interpreter asked the
/// function what the call gives. `wipe` was then not bound, and the ceiling
/// on its type vouched for a function that deletes.
#[test]
fn a_let_from_a_call_whose_name_a_function_shares_is_made() {
    let make = |ceiling: &str| {
        format!(
            "fn make() returns File {{\n    let g: File = \"a.txt\"\n}}\n\
             let make: Fn() -> Fn() -> Void{ceiling} = fn() -> Fn() -> Void{ceiling} {{\n    let inner: Fn() -> Void{ceiling} = fn() -> Void {{ }}\n}}\n\
             let wipe: Fn() -> Void{ceiling} = make()\n"
        )
    };
    keeps_its_word("called", &format!("{}let t: Void = wipe()\n", make(" confirm sequencing")), "t", Effect::Sequencing, 0);
    keeps_its_word(
        "under a ceiling",
        &format!("{}let t: Void = run(fn() -> Void {{\n    let u: Void = wipe()\n}})\n", make(" confirm hardware")),
        "t",
        Effect::Synthesis,
        0,
    );
    // The closure itself, rather than the one it returns.
    keeps_its_word(
        "a closure that deletes",
        &format!("fn act() returns File {{\n    let g: File = \"a.txt\"\n}}\nlet act: Fn() -> Void = {DELETES}\nlet t: Void = act()\n"),
        "t",
        Effect::Destructive,
        1,
    );
}

/// `let s = Ok(...)` was not made at the top level either, and what used `s`
/// met nothing.
#[test]
fn a_result_written_out_at_the_top_level_is_made() {
    keeps_its_word(
        "matched in a function",
        "let s: Result<Str, Str> = Ok(\"x\")\nfn text(r: Result<Str, Str>) returns Str {\n    let t: Str = match r {\n        Ok(v) => v,\n        Err(v) => v,\n    }\n}\nlet u: Str = text(s)\n",
        "u",
        Effect::Pure,
        0,
    );
}

/// An annotation is a claim, and the walk goes by it only where the
/// expression bears it out. A pool under a closure's type passed, bound
/// nothing that could be called, and lent its ceiling to the function a call
/// through the name ran.
#[test]
fn a_let_that_gives_no_closure_cannot_say_it_does() {
    for value in ["archive", "simulate archive under Illumina", "retrieve from archive"] {
        for ceiling in ["", " confirm hardware"] {
            let src = format!("{POOL}{WIPE}let wipe: Fn() -> Void{ceiling} = {value}\nlet t: Void = wipe()\n");
            assert!(diagnostic_codes(&src).contains(&"E-BINDING-TYPE-MISMATCH".to_string()), "{value}: {:?}", diagnostic_codes(&src));
            assert_eq!(effect_of(&src, "t"), Effect::Destructive, "{value}");
        }
    }
}

/// What a `Void` parameter is passed runs before the call like any other
/// argument. A closure in a call in there was never looked at, so its delete
/// needed no confirmation, and its `if`s were never resolved.
#[test]
fn everything_in_an_argument_for_a_void_parameter_is_checked() {
    let nested = |body: &str| format!("{POOL}{WIPE}let t: Void = note(note(apply(fn() -> Void {{\n    {body}\n}})))\n");
    let codes = diagnostic_codes(&nested("delete \"a.txt\" from archive"));
    assert_eq!(count(&codes, "E-DELETE-UNCONFIRMED"), 1, "{codes:?}");
    assert_eq!(count(&codes, "E-SYNTHESIS-UNCONFIRMED"), 1, "{codes:?}");
    let codes = diagnostic_codes(&nested("delete \"a.txt\" from nowhere confirm physical_key"));
    assert_eq!(count(&codes, "E-DELETE-POOL-UNDECLARED"), 1, "{codes:?}");
    let inner = "if 1 < 2 {\n        let u: Void = wipe()\n    }";
    keeps_its_word("an if in there", &format!("let t: Void = note(note(apply(fn() -> Void {{\n    {inner}\n}})))\n"), "t", Effect::Destructive, 1);
    // A call in there that passes a pool where a closure goes would run the
    // function of the parameter's name.
    let codes = diagnostic_codes(&format!("{POOL}{WIPE}let t: Void = note(run(archive))\n"));
    assert!(codes.contains(&"E-ARG-TYPE-MISMATCH".to_string()), "{codes:?}");
}

/// A function in an `if` or a loop is not one of the program's: nothing can
/// call it. Once the block was written out it was, and took the place of the
/// function of its name without ever having been checked.
#[test]
fn a_function_in_a_block_does_not_replace_one_of_the_programs() {
    for block in ["if 1 < 2", "for f in [\"a.txt\"]"] {
        let program = |confirm: &str| format!("fn step() returns Void {{ }}\n{block} {{\n    fn step() returns Void {{\n        delete \"a.txt\" from archive{confirm}\n    }}\n}}\nlet t: Void = step()\n");
        keeps_its_word(block, &program(" confirm physical_key"), "t", Effect::Pure, 0);
        let codes = diagnostic_codes(&format!("{POOL}{}", program(" confirm physical_key")));
        assert!(codes.contains(&"E-FUNCTION-NESTED".to_string()), "{codes:?}");
        // It does not run, so what is wrong with it is a warning.
        let found = check_source(&format!("{POOL}{}", program("")));
        assert!(found.ok && found.diagnostics.iter().any(|d| d.message.contains("E-DELETE-UNCONFIRMED")), "{:?}", found.diagnostics);
    }
}

/// A test calls what its names meant where it is written. A `let` further
/// down took them over: here a delete that was reported Pure.
#[test]
fn a_test_does_not_see_a_let_that_comes_after_it() {
    let dir = std::env::temp_dir().join(format!("nsl_test_names_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    let step = |before: &str, after: &str| {
        format!("{POOL}fn step() returns Void {{ }}\n{before}test \"t\" {{\n    let x: Void = step()\n}}\n{after}store \"a.txt\" into archive\n")
    };
    let deleting = format!("let step: Fn() -> Void = {DELETES}\n");
    for (src, effect, deletes) in [(step("", &deleting), Effect::Pure, 0), (step(&deleting, ""), Effect::Destructive, 1)] {
        assert_eq!(effect_of(&src, "t"), effect);
        let report = nucle_lang::run_tests(&parse(&src), &dir);
        assert!(report.all_passed(), "{report:?}");
        assert_eq!(take_run_trace().effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), deletes, "{src}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A `let` in the body of a loop over a pool's files ends with the pass, and
/// what the name meant outside comes back. The checker forgot it instead.
#[test]
fn a_let_in_a_files_loop_leaves_the_outer_one_as_it_was() {
    keeps_its_word(
        "a file",
        "fn work(note: File) returns Void {\n    for f in files of archive {\n        let note: File = \"b.txt\"\n    }\n    store note into archive\n}\nlet t: Void = work(\"a.txt\")\n",
        "t",
        Effect::Synthesis,
        0,
    );
    // Bound directly, or in an `if` in the body.
    for bound in ["let note: File = \"b.txt\"", "if 1 < 2 {\n            let note: File = \"b.txt\"\n        }"] {
        let src = format!("{POOL}fn work(note: File) returns File {{\n    for f in files of archive {{\n        {bound}\n    }}\n    let same: File = note\n}}\nlet t: File = work(\"a.txt\")\n");
        assert!(diagnostic_codes(&src).is_empty(), "{:?}", diagnostic_codes(&src));
    }
}

/// The items of a loop over a list mean what they mean before the loop. The
/// checker writes them into the body, where a parameter, a pattern or a
/// `let` of the same name took them over.
#[test]
fn a_loops_item_is_not_taken_over_by_a_name_in_the_body() {
    let stored = |body: &str| {
        let src = format!(
            "{POOL}enum Say {{\n    It(File),\n}}\nfn give(f: File) returns File {{\n    let same: File = f\n}}\nfn work(note: File) returns Void {{\n{body}\n}}\nlet t: Void = work(\"a.txt\")\n"
        );
        let codes: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
        assert!(codes.is_empty(), "{codes:?}\n{src}");
        let trace = run(&src);
        assert_eq!(trace.faults, Vec::<String>::new(), "{src}");
        trace.effects.into_iter().map(|seen| seen.target.trim_start_matches("archive/").to_string()).collect::<Vec<_>>()
    };
    let in_closure = "    for keep in [note] {\n        let put: Fn(File) -> Void = fn(note: File) -> Void {\n            store keep into archive\n            store note into archive\n        }\n        let d: Void = put(\"b.txt\")\n    }";
    assert_eq!(stored(in_closure), ["a.txt", "b.txt"]);
    // A `let` holds for the copies after it too.
    let by_let = "    for keep in [note, note] {\n        store keep into archive\n        let note: File = \"b.txt\"\n        store note into archive\n    }";
    assert_eq!(stored(by_let), ["a.txt", "b.txt", "a.txt", "b.txt"]);
    // So does one that starts from the name's old value, each time round.
    let again = "    for keep in [\"b.txt\", \"c.txt\"] {\n        let note: File = note\n        store note into archive\n    }";
    assert_eq!(stored(again), ["a.txt", "a.txt"]);
    // One in the branch an `if` takes takes the name; in the other it does not.
    let in_branch = "    for keep in [note] {\n        if 1 < 2 {\n            let keep: File = \"b.txt\"\n        } else {\n            let note: File = \"b.txt\"\n        }\n        store keep into archive\n        store note into archive\n    }";
    assert_eq!(stored(in_branch), ["b.txt", "a.txt"]);
    // A pool, and a loop in a loop.
    let pools = "    for each in [archive] {\n        let put: Fn(Str) -> Void = fn(archive: Str) -> Void {\n            store \"a.txt\" into each\n        }\n        let d: Void = put(\"x\")\n        for note in [note, \"b.txt\"] {\n            store note into each\n        }\n    }";
    assert_eq!(stored(pools), ["a.txt", "a.txt", "b.txt"]);
}

/// A call through the variable of a loop over closures runs the item. It ran
/// whatever had the variable's name outside the loop, or was refused.
#[test]
fn a_call_through_a_loops_variable_runs_the_item() {
    let program = format!("let quiet: Fn() -> Void = fn() -> Void {{ }}\nlet gone: Fn() -> Void = {DELETES}\nfor wipe in [quiet, quiet] {{\n    let a: Void = wipe()\n}}\nfor each in [quiet, gone] {{\n    let b: Void = each()\n}}\n");
    keeps_its_word("the second loop", &program, "each", Effect::Destructive, 1);
    let summary = effect_summary(&parse(&format!("{POOL}{WIPE}{program}")));
    let first = summary.declarations.iter().find(|d| d.kind == "for").unwrap();
    assert_eq!(first.effect, Effect::Pure, "the item hides the function");
}

/// The complaint at a call says which confirmation is missing.
#[test]
fn an_unconfirmed_operation_is_told_which_confirmation_it_lacks() {
    for (op, confirmation) in [
        ("let r: Result<Void, Str> = delete \"a.txt\" from archive", "`confirm physical_key`"),
        ("let p: Pool<Twist> = synthesise archive via Twist", "`confirm hardware`"),
    ] {
        let report = check_source(&format!("{POOL}fn work() returns Void {{\n    {op}\n}}\nlet t: Void = work()\n"));
        let at_call = report.diagnostics.iter().find(|d| d.code == "E-SYNTHESIS-UNCONFIRMED" && d.message.contains("'t'")).unwrap();
        assert!(at_call.message.ends_with(confirmation), "{}", at_call.message);
    }
}

/// Of the two branches of an `if` only the one that is taken is in the
/// program that runs, so a ceiling looks at that one. What is wrong in the
/// other is a warning, as it is at the top level.
#[test]
fn a_ceiling_looks_at_the_branch_that_is_taken() {
    let program = |condition: &str, confirm: &str| {
        format!("fn work() returns Void {{\n    if {condition} {{\n        delete \"a.txt\" from archive{confirm}\n    }}\n}}\nlet t: Void = run(fn() -> Void {{\n    let u: Void = work()\n}})\n")
    };
    keeps_its_word("the delete does not run", &program("1 > 2", " confirm physical_key"), "t", Effect::Synthesis, 0);
    keeps_its_word("nor does an unconfirmed one", &program("1 > 2", ""), "t", Effect::Synthesis, 0);
    let codes = diagnostic_codes(&format!("{POOL}{WIPE}{}", program("1 > 2", "")));
    assert!(codes.contains(&"E-IF-UNTAKEN-BRANCH".to_string()), "{codes:?}");
    let codes = diagnostic_codes(&format!("{POOL}{WIPE}{}", program("1 < 2", " confirm physical_key")));
    assert!(codes.contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), "{codes:?}");
}

/// An imported function is a function like any other: a closure of its name
/// hides it from there on, and not before.
#[test]
fn a_closure_hides_an_imported_function_of_its_name() {
    let hides = "let clear: Fn(Pool<Illumina>) -> Void = fn(p: Pool<Illumina>) -> Void { }";
    let program = |body: &str| format!("import {{ clear }} from \"nuclescript/std\"\n{POOL}store \"a.txt\" into archive\n{body}\n");
    for (body, effect, deletes) in [
        (format!("let t: Void = clear(archive)\n{hides}"), Effect::Destructive, 1),
        (format!("{hides}\nlet t: Void = clear(archive)"), Effect::Pure, 0),
        (format!("let c: Fn() -> Void = fn() -> Void {{\n    for f in [\"a.txt\"] {{\n        {hides}\n    }}\n    let u: Void = clear(archive)\n}}\nlet t: Void = c()"), Effect::Pure, 0),
    ] {
        let src = program(&body);
        let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
        assert!(errors.is_empty(), "{errors:?}\n{src}");
        assert_eq!(effect_of(&src, "t"), effect, "{src}");
        assert_eq!(run(&src).effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), deletes, "{src}");
    }
}

/// Two closures for loops to go over: one that deletes and one that does
/// nothing.
const DEL_AND_NOP: &str = "let del: Fn() -> Void = fn() -> Void {\n    delete \"a.txt\" from archive confirm physical_key\n}\nlet nop: Fn() -> Void = fn() -> Void { }\n";

/// An item of a list means what it means where the list is written. The
/// checker wrote its name into the body, where another loop's variable of
/// that name stood for something else: `g()` in the first program was taken
/// for a call to `nop` and ran `del`, under a ceiling that allows no delete.
#[test]
fn an_item_keeps_its_meaning_under_another_loops_variable() {
    let call = "let t: Void = run(fn() -> Void {\n    let u: Void = VAR()\n})\n";
    let nestings = [
        ("two deep", "for g in [ONE] {\n    for ONE in [OTHER] {\nCALL    }\n}\n", "g"),
        ("three deep", "for g in [ONE] {\n    for h in [g] {\n        for ONE in [OTHER] {\nCALL        }\n    }\n}\n", "h"),
        ("in an if", "for g in [ONE] {\n    if 1 < 2 {\n        for ONE in [OTHER] {\nCALL        }\n    }\n}\n", "g"),
        ("in a closure", "let c: Fn() -> Void = fn() -> Void {\n    for g in [ONE] {\n        for ONE in [OTHER] {\nCALL        }\n    }\n}\nlet v: Void = c()\n", "g"),
        ("under a parameter", "for g in [ONE] {\n    let c: Fn(Fn() -> Void) -> Void = fn(ONE: Fn() -> Void) -> Void {\nCALL    }\n    let v: Void = c(OTHER)\n}\n", "g"),
        ("under both", "for g in [ONE] {\n    for ONE in [OTHER] {\n        for OTHER in [ONE] {\nCALL        }\n    }\n}\n", "g"),
    ];
    for (what, nesting, var) in nestings {
        for (one, other, fits) in [("del", "nop", false), ("nop", "del", true)] {
            let body = nesting.replace("CALL", &call.replace("VAR", var)).replace("ONE", one).replace("OTHER", other);
            let program = format!("{DEL_AND_NOP}{body}");
            for (place, src) in [
                ("at the top level", format!("{POOL}{WIPE}{program}")),
                ("in a function", format!("{POOL}{WIPE}fn work() returns Void {{\n{program}}}\nlet done: Void = work()\n")),
                ("in a test", format!("{POOL}{WIPE}test \"t\" {{\n{program}}}\n")),
            ] {
                let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.code).collect();
                let expected: &[&str] = if fits { &[] } else { &["E-FN-EFFECT-ARG-MISMATCH"] };
                assert_eq!(errors, expected, "{what} {place}\n{src}");
            }
        }
    }
    // Parameters of a function, which say what they hold by their type.
    for (one, other, fits) in [("del", "nop", false), ("nop", "del", true)] {
        let src = format!(
            "{POOL}{WIPE}{DEL_AND_NOP}fn go(del: Fn() -> Void confirm physical_key, nop: Fn() -> Void confirm hardware) returns Void {{\n    for g in [{one}] {{\n        for {one} in [{other}] {{\n            let t: Void = run(fn() -> Void {{\n                let u: Void = g()\n            }})\n        }}\n    }}\n}}\nlet t: Void = go(del, nop)\n"
        );
        assert_eq!(diagnostic_codes(&src).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), !fits, "{:?}\n{src}", diagnostic_codes(&src));
    }
}

/// The same for items that are pools and files.
#[test]
fn a_pool_or_file_item_keeps_its_meaning_under_another_loops_variable() {
    let stored = |body: &str| {
        let src = format!(
            "{POOL}pool cold: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Illumina, storage: encapsulated at 4C }}\nenum Say {{\n    It(Str),\n    Nothing,\n}}\n\
             fn put(f: File, into: Pool<Illumina>) returns Void {{\n    store f into into\n}}\nfn work(note: File) returns Void {{\n{body}}}\nlet t: Void = work(\"a.txt\")\n"
        );
        let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
        assert!(errors.is_empty(), "{errors:?}\n{src}");
        let trace = run(&src);
        assert_eq!(trace.faults, Vec::<String>::new(), "{src}");
        trace.effects.into_iter().map(|seen| seen.target).collect::<Vec<_>>()
    };
    let pools = "for p in [archive] {\n    for archive in [cold] {\n        store \"b.txt\" into p\n        store \"b.txt\" into archive\n        let d: Void = put(\"c.txt\", p)\n    }\n}\n";
    assert_eq!(stored(pools), ["archive/b.txt", "cold/b.txt", "archive/c.txt"]);
    // A second name for a pool is still that pool, storage and all.
    let kept = "for p in [cold] {\n    for cold in [archive] {\n        store \"b.txt\" into p { retain: 1y }\n        pipeline keep { encode \"c.txt\" using Ternary, protect with redundancy 3x, store into p }\n    }\n}\n";
    assert_eq!(stored(kept), ["cold/b.txt", "cold/c.txt"]);
    let files = "for f in [note] {\n    for g in [f] {\n        for note in [\"b.txt\"] {\n            store g into archive\n            store note into archive\n            let d: Void = put(f, cold)\n        }\n    }\n}\n";
    assert_eq!(stored(files), ["archive/a.txt", "archive/b.txt", "cold/a.txt"]);
    let over_files = "store \"c.txt\" into cold\nfor f in [note] {\n    for note in files of cold {\n        store f into archive\n        store note into archive\n    }\n}\n";
    assert_eq!(stored(over_files), ["cold/c.txt", "archive/a.txt", "archive/c.txt"]);
    let pattern = "let said: Say = Say::It(\"b.txt\")\nlet hushed: Say = Say::Nothing\nfor f in [note] {\n    let d: Void = match said {\n        It(note) => put(f, cold),\n        Nothing => put(\"c.txt\", cold),\n    }\n    let e: Void = match hushed {\n        It(note) => put(\"c.txt\", archive),\n        Nothing(f) => put(f, archive),\n    }\n}\n";
    assert_eq!(stored(pattern), ["cold/a.txt", "archive/a.txt"]);
}

/// A generic function's body is checked again for the profiles a call gives
/// it, in the scope of the call: here a caller's own `level` answered for the
/// program's, and the branch that warns about Nanopore was taken.
#[test]
fn a_generic_body_means_what_it_means_where_it_is_written() {
    let program = |level: &str, given: &str| {
        format!(
            "{POOL}pool long: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Nanopore }}\nlet level: Pool<Illumina, {level}> = simulate archive under Illumina\n\
             fn keep<P>(into: Pool<P>) returns Void {{\n    if level > 1 {{\n        store \"a.txt\" into into {{ coverage: 1x, expect recovery > 99.9% }}\n    }}\n}}\n\
             fn go(level: Pool<Nanopore, {given}>, real: Pool<Nanopore>) returns Void {{\n    let d: Void = keep(real)\n}}\nlet noisy: Pool<Nanopore, 5.0%> = simulate long under Nanopore\nlet t: Void = go(noisy, long)\n"
        )
    };
    let src = program("0.35%", "5.0%");
    assert!(diagnostic_codes(&src).is_empty(), "{:?}", check_source(&src).diagnostics);
    // A generic closure's names are those of the place it is written in too.
    let closure = |called: &str| {
        format!(
            "{POOL}pool long: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Nanopore }}\nlet quiet: Pool<Illumina, 0.35%> = simulate archive under Illumina\nlet loud: Pool<Nanopore, 5.0%> = simulate long under Nanopore\n\
             fn work<P>(level: Pool<Illumina, 0.35%>, real: Pool<P>, loud: Pool<Nanopore, 5.0%>) returns Void {{\n\
             \x20   let keep: Fn(Pool<P>) -> Void = fn<P>(into: Pool<P>) -> Void {{\n        if level > 1 {{\n            store \"a.txt\" into into {{ coverage: 1x, expect recovery > 99.9% }}\n        }}\n    }}\n{called}}}\n\
             let t: Void = work(quiet, long, loud)\n"
        )
    };
    let src = closure("    let run: Fn(Pool<Nanopore, 5.0%>) -> Void = fn(level: Pool<Nanopore, 5.0%>) -> Void {\n        let d: Void = keep(real)\n    }\n    let e: Void = run(loud)\n");
    assert!(diagnostic_codes(&src).is_empty(), "{:?}", check_source(&src).diagnostics);
}

/// Each copy of a loop's body may bind what the one before it bound. In a
/// block inside the body, an `if` or another loop, that was refused.
#[test]
fn a_let_in_a_block_of_a_loop_can_be_bound_every_time_round() {
    let inner = "let p: Pool<Illumina, 0.35%> = simulate archive under Illumina\nlet r: Result<DnaFile, Str> = store \"a.txt\" into archive\nlet c: Fn() -> Void = fn() -> Void {\n    store \"b.txt\" into archive\n}\nlet d: Void = c()\n";
    for (block, times) in [
        (format!("for f in [\"a.txt\", \"b.txt\"] {{\nif 1 < 2 {{\n{inner}}}\n}}\n"), 2),
        (format!("for f in [\"a.txt\", \"b.txt\"] {{\nfor g in [\"a.txt\", \"b.txt\", \"c.txt\"] {{\n{inner}}}\n}}\n"), 6),
        (format!("for f in [\"a.txt\", \"b.txt\"] {{\nif 1 > 2 {{\nretrieve from archive\n}} else {{\nfor g in [\"a.txt\"] {{\n{inner}}}\n}}\n}}\n"), 2),
    ] {
        let src = format!("{POOL}{block}");
        let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
        assert!(errors.is_empty(), "{errors:?}\n{src}");
        assert_eq!(run(&src).effects.len(), times * 2, "{src}");
    }
    // Twice in one copy, or once more after the loop, is still refused, and
    // so is a name from before the loop.
    let twice = "let r: Result<DnaFile, Str> = store \"a.txt\" into archive\n";
    for body in [
        format!("for f in [\"a.txt\", \"b.txt\"] {{\nif 1 < 2 {{\n{twice}}}\n{twice}}}\n"),
        format!("for f in [\"a.txt\", \"b.txt\"] {{\nif 1 < 2 {{\n{twice}}}\n}}\n{twice}"),
        format!("{twice}for f in [\"a.txt\"] {{\nif 1 < 2 {{\n{twice}}}\n}}\n"),
    ] {
        assert!(diagnostic_codes(&format!("{POOL}{body}")).contains(&"E-BINDING-DUPLICATE".to_string()), "{body}");
    }
}

/// Each closure's body is looked at once, however deep it is nested. It was
/// copied, and walked for its effects, once for every closure around it.
#[test]
fn nested_closures_are_checked_in_a_step_each() {
    let nested = |depth: usize, times: usize| {
        let mut source = POOL.to_string();
        for n in 0..times {
            let mut body = "retrieve from archive\n".to_string();
            for i in 0..depth {
                body = format!("if 1 < 2 {{\nlet c{n}_{i}: Fn() -> Void = fn() -> Void {{\n{body}}}\nlet r{n}_{i}: Void = c{n}_{i}()\n}}\n");
            }
            source += &body;
        }
        let program = parse(&source);
        let start = std::time::Instant::now();
        assert!(nucle_lang::typeck::check_program(&program).diagnostics.is_empty());
        assert!(effect_summary(&program).declarations.iter().all(|d| d.effect == Effect::Pure));
        start.elapsed()
    };
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            nested(10, 1);
            // The same 800 closures, 40 deep (as deep as the parser takes
            // them) or 4. A step for each closure around one would make ten
            // times as many. The best of three, since the machine may be busy.
            let best = |depth: usize, times: usize| (0..3).map(|_| nested(depth, times)).min().unwrap();
            let (flat, deep) = (best(4, 200), best(40, 20));
            assert!(deep < flat * 4, "{flat:?} for 800 closures 4 deep and {deep:?} for as many 40 deep");
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A closure bound by `let` can be held to a ceiling inside its own body,
/// before what it does is all known.
#[test]
fn a_closure_is_held_to_a_ceiling_in_its_own_body() {
    let program = |op: &str, held: &str| {
        format!("{POOL}{WIPE}let step: Fn() -> Void = fn() -> Void {{\n    if 1 > 2 {{\n        retrieve from archive\n    }}\n    let a: Void = {held}\n    {op}\n}}\n")
    };
    for held in ["run(step)", "run(fn() -> Void {\n        let b: Void = step()\n    })", "run(fn() -> Void {\n        let again: Fn() -> Void = step\n        let b: Void = again()\n    })"] {
        let codes = diagnostic_codes(&program("delete \"a.txt\" from archive confirm physical_key", held));
        assert_eq!(count(&codes, "E-FN-EFFECT-ARG-MISMATCH"), 1, "{held}: {codes:?}");
        let codes = diagnostic_codes(&program("let s: Pool<Twist> = synthesise archive via Twist confirm hardware", held));
        assert_eq!(count(&codes, "E-FN-EFFECT-ARG-MISMATCH"), 0, "{held}: {codes:?}");
    }
}

/// An `if` in a function goes by the error rate its parameter's type
/// declares, not by the pool a call passes, so what the function does does
/// not depend on who calls it.
#[test]
fn an_if_uses_the_rate_a_parameter_declares() {
    let program = |declared: &str| {
        format!(
            "{POOL}{WIPE}pool long: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Nanopore }}\nlet noisy: Pool<Nanopore, 5.0%> = simulate long under Nanopore\nlet weak: Pool<Recovered, 5.0%> = consensus_vote(noisy, coverage: 1x)\n\
             fn work(p: Pool<Recovered{declared}>) returns Void {{\n    if p > 1 {{\n        delete \"a.txt\" from archive confirm physical_key\n    }}\n}}\n"
        )
    };
    for (declared, deletes) in [("", 0), (", 0.1%", 0), (", 5.0%", 1)] {
        let src = format!("{}let t: Void = work(weak)\n", program(declared));
        assert_eq!(deletes_when_run(&src).len(), deletes, "{src}");
        let codes = diagnostic_codes(&format!("{}let t: Void = run(fn() -> Void {{\n    let u: Void = work(weak)\n}})\n", program(declared)));
        assert_eq!(codes.contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()), deletes > 0, "{codes:?}");
    }
}

/// Two functions that each declare an `enum L` in the body: the one makes a
/// value, whose closure deletes, and the other takes it apart.
fn two_enums(made: &str, here: &str, usage: &str) -> String {
    format!(
        "{POOL}{WIPE}fn makes() returns L {{\n    enum L {{ Run({made}), Skip }}\n    let j: L = L::Run(fn() -> Void {{ delete \"a.txt\" from archive confirm physical_key }})\n}}\n\
         fn uses(j: L) returns Void {{\n    enum L {{ Run({here}), Skip }}\n    let t: Void = match j {{\n        Run(g) => {usage},\n        Skip => apply(fn() -> Void {{ }}),\n    }}\n}}\n\
         let t: Void = uses(makes())\n"
    )
}

/// An enum is its declaration, not its name. The payload's ceiling was read
/// from the enum in sight of the `match`, which the closure had never been
/// held to, so a delete ran under `confirm hardware` and `confirm sequencing`.
#[test]
fn a_payload_has_the_ceiling_of_the_enum_it_was_made_with() {
    for ceiling in ["hardware", "sequencing"] {
        let here = format!("Fn() -> Void confirm {ceiling}");
        // Under a ceiling, a closure from who knows which `L` does not pass.
        assert!(diagnostic_codes(&two_enums("Fn() -> Void", &here, "run(g)")).contains(&"E-FN-EFFECT-ARG-MISMATCH".to_string()));
        // Without one it runs, for what it is.
        for usage in ["g()", "apply(g)"] {
            let src = two_enums("Fn() -> Void", &here, usage);
            let found = check_source(&src);
            assert!(found.ok && found.diagnostics.iter().any(|d| d.code == "E-ENUM-NAME-CLASH"), "{:?}", found.diagnostics);
            assert_eq!(effect_of(&src, "t"), Effect::Destructive, "{src}");
            let trace = run(&src);
            assert_eq!((trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), trace.faults), (1, vec![]), "{src}");
        }
    }
    // Two that are alike, or one the program declares, are what they were.
    let alike = two_enums("Fn() -> Void confirm physical_key", "Fn() -> Void confirm physical_key", "g()");
    let shared = "enum L { Run(Fn() -> Void confirm physical_key), Skip }\n".to_string() + &two_enums("L", "L", "g()").replace("    enum L { Run(L), Skip }\n", "");
    for src in [alike, shared] {
        let found = check_source(&src);
        assert!(found.ok && found.diagnostics.iter().all(|d| d.code != "E-ENUM-NAME-CLASH"), "{:?}\n{src}", found.diagnostics);
        assert_eq!(effect_of(&src, "t"), Effect::Destructive);
    }
}

/// Which closures a closure takes is part of its type too, so where that
/// depends on the enum, it cannot be passed on.
#[test]
fn a_payload_that_takes_closures_is_not_passed_on_under_another_ceiling() {
    let gives = "fn gives(k: Fn(Fn() -> Void confirm physical_key) -> Void) returns Void {\n    let x: Void = k(fn() -> Void { let y: Void = wipe() })\n}\n";
    let takes = |ceiling: &str| format!("Fn(Fn() -> Void confirm {ceiling}) -> Void");
    let closure = "fn(k: Fn() -> Void confirm hardware) -> Void { let x: Void = k() }";
    let src = two_enums(&takes("hardware"), &takes("physical_key"), "gives(g)")
        .replace("fn() -> Void { delete \"a.txt\" from archive confirm physical_key }", closure)
        .replace("let t: Void = uses(makes())", &format!("{gives}let t: Void = uses(makes())"));
    let found = check_source(&src).diagnostics;
    let refused = found.iter().any(|d| d.code == "E-FN-EFFECT-ARG-MISMATCH" && d.message.contains("several enums called 'L'"));
    assert!(refused, "{found:?}\n{src}");
}

/// What is wrong with a value of the other enum beyond its ceilings shows
/// only when the program runs. A run took no arm, or the arm with a closure
/// where the checker had seen a string, and went on. It stops there now, also
/// in a function that returns a `Result`, whose caller could catch an `Err`.
#[test]
fn a_run_stops_at_a_value_of_another_enum_that_no_arm_fits() {
    let program = |made: &str, value: &str, arms: &str| {
        format!(
            "{POOL}store \"a.txt\" into archive\nfn quiet() returns Void {{ }}\nfn says(s: Str) returns Void {{ }}\n\
             fn runs(k: Fn() -> Void) returns Void {{\n    let x: Void = k()\n}}\n\
             fn makes() returns L {{\n    enum L {{ {made} }}\n    let j: L = {value}\n}}\n\
             fn uses(j: L) returns Result<DnaFile, Str> {{\n    enum L {{ Run(Str), Skip }}\n    let t: Void = match j {{\n{arms}\n    }}\n    let r: Result<DnaFile, Str> = store \"b.txt\" into archive\n}}\n\
             let t: Void = match uses(makes()) {{\n    Ok(file) => quiet(),\n    Err(why) => quiet(),\n}}\n\
             store \"b.txt\" into archive\n"
        )
    };
    let both = "        Run(g) => says(g),\n        Skip => quiet(),";
    let stops = [
        ("Run(Str), Skip, More", "L::More", both, "it has a variant 'More', which this `match` has no arm for"),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", both, "its variant 'Run' carries a Fn() -> Void, where the arm for it uses a Str"),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run(g) => says(g),\n        _ => quiet(),", "where the arm for it uses a Str"),
        // Used in a closure, or by a name that something hides: the text decides.
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run(g) => runs(fn() -> Void { let a: Void = says(g) }),\n        Skip => quiet(),", "uses a Str"),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run(g) => runs(fn() -> Void { let k: Fn(Str) -> Void = fn(g: Str) -> Void { let a: Void = says(g) } }),\n        Skip => quiet(),", "uses a Str"),
        ("Run, Skip", "L::Run", both, "its variant 'Run' carries nothing"),
    ];
    for (made, value, arms, says) in stops {
        let src = program(made, value, arms);
        let mut plan = compile(&src).unwrap();
        assert!(plan.type_report.diagnostics.iter().any(|d| d.code == "E-ENUM-NAME-CLASH"), "{src}");
        let dir = std::env::temp_dir().join(format!("nsl_wrong_enum_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for file in ["a.txt", "b.txt"] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        let error = execute_program(&mut NucleOS::new(1), &mut plan, &dir).unwrap_err();
        let trace = take_run_trace();
        let _ = std::fs::remove_dir_all(&dir);
        let line = |text: &str| src.lines().position(|line| line.trim() == text).unwrap() + 1;
        for part in [
            format!("the enum 'L' declared on line {}", line("enum L { Run(Str), Skip }")),
            format!("another enum 'L', the one declared on line {}", line(&format!("enum L {{ {made} }}"))),
            says.to_string(),
        ] {
            assert!(error.contains(&part), "{part:?} is not in {error:?}\n{src}");
        }
        // Only the store before it ran.
        assert_eq!((trace.effects.len(), trace.faults, trace.wrong_enum.is_some()), (1, vec![], true), "{src}");
    }
    // An arm for whatever is left takes a variant it has never heard of, one
    // that does not use what the variant carries takes anything, as in 1.0,
    // and the variants the two have in common are what they were.
    for (made, value, arms) in [
        ("Run(Str), Skip, More", "L::More", "        Run(g) => says(g),\n        _ => quiet(),"),
        ("Run(Str), Skip, More", "L::Run(\"x\")", both),
        ("Run(Fn() -> Void), Skip", "L::Skip", both),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run => quiet(),\n        Skip => quiet(),"),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run(g) => quiet(),\n        Skip => quiet(),"),
        ("Run(Fn() -> Void), Skip", "L::Run(fn() -> Void { })", "        Run(g) => says(\"g\"),\n        Skip => quiet(),"),
        ("Run, Skip", "L::Run", "        Run(g) => quiet(),\n        Skip => quiet(),"),
    ] {
        let trace = run(&program(made, value, arms));
        assert_eq!((trace.effects.len(), trace.faults, trace.wrong_enum), (3, vec![], None));
    }
}

/// Nothing can call a function declared in a block or a body, so what is
/// wrong with one stops nothing: it is a warning, as in a branch an `if` does
/// not take. In the first program here 1.0 never looked at the inner `tidy`.
#[test]
fn errors_in_a_function_nothing_can_call_are_warnings() {
    let wrong = "delete \"a.txt\" from nowhere\n        let k: Fn() -> Void confirm hardware = fn() -> Void {\n            delete \"a.txt\" from archive confirm physical_key\n        }\n        let r: Void = wipe(1)\n        let s: Pool<Twist> = synthesise archive via Twist\n        store \"a.txt\" into s";
    let inner = |name: &str| format!("    fn {name}() returns Void {{\n        {wrong}\n    }}\n");
    for (place, src) in [
        ("an if, with a function of its name outside", format!("fn tidy() returns Void {{ }}\nif 1 < 2 {{\n{}}}\nlet t: Void = tidy()\n", inner("tidy"))),
        ("an else", format!("if 1 > 2 {{\n    retrieve from archive\n}} else {{\n{}}}\n", inner("tidy"))),
        ("a loop over a list", format!("for f in [\"a.txt\", \"b.txt\"] {{\n{}}}\n", inner("tidy"))),
        ("a loop over files", format!("for f in files of archive {{\n{}}}\n", inner("tidy"))),
        ("a function", format!("fn work() returns Void {{\n{}}}\nlet t: Void = work()\n", inner("tidy"))),
        ("a closure", format!("let c: Fn() -> Void = fn() -> Void {{\n{}}}\nlet t: Void = c()\n", inner("tidy"))),
        ("a function nothing can call", format!("if 1 < 2 {{\n    fn outer() returns Void {{\n{}    }}\n}}\n", inner("tidy"))),
        ("a closure in a test", format!("test \"t\" {{\n    let c: Fn() -> Void = fn() -> Void {{\n{}    }}\n    let d: Void = c()\n}}\n", inner("tidy"))),
    ] {
        let src = format!("{POOL}{WIPE}{src}");
        let found = check_source(&src);
        assert!(found.ok, "{place}: {:?}\n{src}", found.diagnostics);
        // What a store's names hold is only looked at in what stays in the
        // program.
        let in_a_body = place.starts_with("a function") && !place.contains("nothing") || place.starts_with("a closure");
        let mut codes = vec!["E-DELETE-POOL-UNDECLARED", "E-DELETE-UNCONFIRMED", "E-FN-EFFECT-ARG-MISMATCH", "E-FUNCTION-ARITY", "E-SYNTHESIS-UNCONFIRMED"];
        if in_a_body {
            codes.push("E-STORE-POOL-SIMULATED");
        }
        for code in codes {
            let said = |d: &nucle_lang::Diagnostic| d.level == DiagnosticLevel::Warning && d.code == "E-FUNCTION-NESTED" && d.message.contains("'tidy', which nothing can call") && d.message.contains(code);
            assert!(found.diagnostics.iter().any(said), "{place}: {code} in {:?}", found.diagnostics);
        }
        assert_eq!(run(&src).effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), 0, "{src}");
    }
}

/// ...and nothing can get at one. Whatever can still be called is held to
/// what every function is.
#[test]
fn a_function_in_a_block_cannot_be_reached() {
    let hidden = "if 1 < 2 {\n    fn hidden() returns Void {\n        delete \"a.txt\" from archive\n    }\n}\nfor f in [\"a.txt\"] {\n    fn hidden() returns Void {\n        delete \"a.txt\" from archive\n    }\n}\n";
    for reach in [
        // By a call, in the block or after it, in a body, and from itself.
        "let t: Void = hidden()\n",
        "if 1 < 2 {\n    fn hidden() returns Void { }\n    let t: Void = hidden()\n}\n",
        "fn work() returns Void {\n    fn hidden() returns Void { }\n    let t: Void = hidden()\n}\n",
        "let c: Fn() -> Void = fn() -> Void {\n    let t: Void = hidden()\n}\n",
        // As a value, and through a loop's variable.
        "let k: Fn() -> Void = hidden\n",
        "let t: Void = apply(hidden)\n",
        "for g in [hidden] {\n    let t: Void = g()\n}\n",
        // From a test.
        "test \"t\" {\n    let t: Void = hidden()\n}\n",
    ] {
        let src = format!("{POOL}{WIPE}{hidden}{reach}");
        assert!(!check_source(&src).ok, "{reach}");
    }
    // A `test` block's own functions run when it does, in a block or not.
    for block in ["", "if 1 < 2 {\n", "for f in [\"a.txt\"] {\n"] {
        let end = if block.is_empty() { "" } else { "}\n" };
        let src = format!("{POOL}{WIPE}test \"t\" {{\n{block}fn own() returns Void {{\n    delete \"a.txt\" from archive\n}}\n{end}let d: Void = own()\n}}\n");
        let errors: Vec<_> = check_source(&src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.code).collect();
        assert_eq!(errors, ["E-DELETE-UNCONFIRMED", "E-SYNTHESIS-UNCONFIRMED"], "{src}");
    }
    // An import only sees a package's own functions.
    let imported = nucle_lang::imports::expand_imports(&parse("import { hidden } from \"nuclescript/std\"\n"));
    assert_eq!(imported.declarations.len(), 1);
}

/// `check_source`'s errors, the plan's deletes, the deletes a run made, and
/// what the interpreter did not expect.
fn all_three(src: &str) -> (Vec<String>, usize, usize, Vec<String>) {
    let errors = check_source(src).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.code).collect::<Vec<_>>();
    if !errors.is_empty() {
        return (errors, 0, 0, Vec::new());
    }
    let dir = std::env::temp_dir().join(format!("nucle_all_three_{}_{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let planned = nucle_lang::compile_for_simulation(src).unwrap().steps.iter().filter(|step| step.to_string().contains("delete ")).count();
    let run = execute_program(&mut NucleOS::new(1), &mut compile(src).unwrap(), &dir);
    let trace = take_run_trace();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(run.is_ok(), "{run:?}\n{src}");
    (errors, planned, trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), trace.faults)
}

const HELD: &str = "store \"a.txt\" into archive\nfn g() returns Void { }\nfn quiet() returns Void { }\nfn wipe() returns Void { delete \"a.txt\" from archive confirm physical_key }\nfn held(k: Fn() -> Void confirm hardware) returns Void { let t: Void = k() }\n";

/// An enum declared in a loop over files is the one its name means after the
/// loop, to the checker of effects and to the run as to the checker of types. A
/// closure in one was taken for the string of the program's own `L`, and one
/// that is only declared there ended the run.
#[test]
fn an_enum_declared_in_a_loop_over_files_is_there_after_it() {
    let uses = "let j: L = L::Run(fn() -> Void { delete \"a.txt\" from archive confirm physical_key })\nlet u: Void = CALL\n";
    let calls = "match j { Run(g) => g() }";
    for block in ["for x in files of archive { DECL }", "for x in [\"a.txt\"] { DECL }", "if 3 > 2 { DECL }", "for y in files of archive { for x in files of archive { DECL } }", "for y in files of archive { if 3 > 2 { DECL } }"] {
        let declares = block.replace("DECL", "enum L { Run(Fn() -> Void) }");
        for (other, call, expected) in [
            ("enum L { Run(Str) }\n", format!("held(fn() -> Void {{ let t: Void = {calls} }})"), (vec!["E-FN-EFFECT-ARG-MISMATCH".to_string()], 0, 0, vec![])),
            ("enum L { Run(Str) }\n", calls.to_string(), (vec![], 1, 1, vec![])),
            ("", calls.to_string(), (vec![], 1, 1, vec![])),
        ] {
            let src = format!("{POOL}{HELD}fn f() returns Void {{\n{declares}\n{}}}\n{other}let t: Void = f()\n", uses.replace("CALL", &call));
            assert_eq!(all_three(&src), expected, "{src}");
            if expected.0.is_empty() {
                assert_eq!(effect_of(&src, "t"), Effect::Destructive, "{src}");
            }
        }
        // At the top level, where 1.0 ran it.
        let src = format!("{POOL}{HELD}{declares}\nlet j: L = L::Run(g)\n", ).replace("L::Run(g)", "L::Run(fn() -> Void { })");
        assert_eq!(all_three(&src), (vec![], 0, 0, vec![]), "{src}");
    }
}

/// A `test` can call a function it declares in a loop over files.
#[test]
fn a_test_can_call_a_function_from_a_loop_over_files() {
    let src = format!("{POOL}{HELD}test \"t\" {{\n    for f in files of archive {{ fn helper() returns Void {{ delete \"a.txt\" from archive confirm physical_key }} }}\n    let y: Void = helper()\n}}\n");
    let plan = compile(&src).unwrap();
    let at = plan.program.declarations.iter().position(|decl| matches!(decl, Declaration::Test(_))).unwrap();
    assert_eq!(effect_of(&src, "t"), Effect::Destructive);
    let dir = std::env::temp_dir().join(format!("nucle_helper_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let outcome = nucle_lang::execute_test(&mut NucleOS::new(1), &plan.program, at, &dir);
    let trace = take_run_trace();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(outcome.is_ok() && trace.faults.is_empty(), "{outcome:?} {:?}", trace.faults);
    assert_eq!(trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).count(), 1);
    let under = src.replace("= helper()", "= held(fn() -> Void { let z: Void = helper() })");
    assert_eq!(all_three(&under).0, ["E-FN-EFFECT-ARG-MISMATCH"]);
}

/// A `match` on a pool that passed for an enum ran no arm, and the name the
/// arms would have given a closure to was then a function's.
#[test]
fn a_value_of_another_type_is_not_returned() {
    for value in ["archive", "simulate archive under Illumina", "retrieve from archive"] {
        for gives in [format!("fn bogus() returns E {{ let k: E = {value} }}\n"), format!("let bogus: Fn() -> E = fn() -> E {{ let k: E = {value} }}\n"), format!("fn bogus() returns E {{ let k: E = E::A\n let k: E = {value} }}\n")] {
            let src = format!("{POOL}{HELD}enum E {{ A }}\nfn act() returns Void {{ delete \"a.txt\" from archive confirm physical_key }}\n{gives}fn call(act: Fn() -> Void confirm hardware) returns Void {{ let u: Void = act() }}\nlet nop: Fn() -> Void = fn() -> Void {{ }}\nlet t: Void = call(match bogus() {{ A => nop }})\n");
            assert!(!all_three(&src).0.is_empty(), "{src}");
        }
    }
}

/// `protect d for r` is the built-in function, whatever the program declares.
/// The checker took the type and the effects of the program's own, and the run
/// the built-in one's.
#[test]
fn a_built_in_function_is_not_the_programs_own() {
    let given = "let n: Pool<Nanopore> = simulate archive under Nanopore\nlet r: Pool<Recovered> = consensus_vote(n, coverage: 10x)\nlet d: File = \"a.txt\"\n";
    let wiping = HELD.replace("fn g() returns Void { }", "fn g() returns Void { delete \"a.txt\" from archive confirm physical_key }");
    let ty = "Fn() -> Void confirm sequencing";
    for own in [
        format!("fn protect(d: File, r: Recovery) returns {ty} {{ let k: {ty} = fn() -> Void {{ }} }}\n"),
        format!("let protect: Fn(File, Recovery) -> {ty} = fn(d: File, r: Recovery) -> {ty} {{ let k: {ty} = fn() -> Void {{ }} }}\n"),
    ] {
        let src = format!("{POOL}{wiping}{given}{own}let g: {ty} = protect d for r\nlet t: Void = g()\n");
        assert!(all_three(&src).0.contains(&"E-BINDING-TYPE-MISMATCH".to_string()), "{src}");
    }
    // What 1.0 ran it still runs, and it does what is reported of it.
    let src = format!("{POOL}{wiping}{given}fn protect(d: File, r: Recovery) returns DnaFile {{\n    delete \"a.txt\" from archive confirm physical_key\n    let k: DnaFile = kept()\n}}\nfn kept() returns DnaFile {{ let d: File = \"a.txt\"\n let r: Pool<Recovered> = r\n let k: DnaFile = protect d for r }}\nlet k: DnaFile = protect d for r\n");
    assert_eq!(effect_of(&src, "k"), Effect::Pure);
    assert!(diagnostic_codes(&src).contains(&"E-FUNCTION-BUILT-IN".to_string()));
    // The item of a loop is the closure, whatever that is called.
    let src = format!("{POOL}{HELD}let protect: Fn() -> Void = fn() -> Void {{ let u: Void = wipe() }}\nfor k in [protect] {{ let u: Void = k() }}\n");
    assert_eq!(all_three(&src), (vec![], 1, 1, vec![]), "{src}");
}

/// What a call passes a closure that only this version takes is an error where
/// it is wrong in the body, as it was to 1.0.
#[test]
fn a_pool_of_another_profile_is_refused_where_1_0_refused_the_call() {
    let src = "pool hot: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\npool cold: DnaPool { codec: Ternary, redundancy: 2x, profile: Twist }\nfn g<P>(p: Pool<P>, k: Fn(Pool<P>) -> Void) returns Void { let t: Void = k(hot) }\nCALLlet t: Void = g(cold, fn(q: Pool<Twist>) -> Void { store \"a.txt\" into q })\n";
    assert_eq!(all_three(&src.replace("CALL", "")).0, ["E-ARG-TYPE-MISMATCH"]);
    // Also further down, behind a call that is right.
    let through = src.replace("CALL", "fn h<P>(p: Pool<P>, k: Fn(Pool<P>) -> Void) returns Void { let t: Void = g(p, k) }\n").replace("= g(cold, fn", "= h(cold, fn");
    assert_eq!(all_three(&through).0, ["E-ARG-TYPE-MISMATCH"]);
}
