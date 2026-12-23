//! Every way to bind a name, in every place one can be bound, used from
//! every position: what the checker says a call through the name may do is
//! held against what the run did.
//!
//! Each program calls `step`, which up to three things are called at once: a
//! function, a closure around the binding, and whatever the binding under
//! test gives the name. One of the three deletes a file and the others do
//! not, so a checker and an interpreter that take the name to mean different
//! ones part ways: the delete runs unreported, or past a ceiling.
//!
//! The generators in `soundness.rs`, `lean_differential.rs` and
//! `reference_model.rs` reach these cases by chance and in combination; this
//! list is here so that none is missing.

use nucle_lang::effects::effect_summary;
use nucle_lang::{compile, execute_program, execute_test, take_run_trace, CompileError, Declaration, Effect, Lexer, Parser};
use nucle_vfs::syscall::NucleOS;
use std::collections::BTreeMap;

const PRELUDE: &str = "pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
enum Task {
    Run(Fn() -> Void),
    Say(Str),
    Idle,
}
fn quiet() returns Void { }
fn note(r: Void) returns Void { }
fn apply(k: Fn() -> Void) returns Void {
    let ran: Void = k()
}
fn hardware(k: Fn() -> Void confirm hardware) returns Void {
    let ran: Void = k()
}
store \"a.txt\" into archive
";

/// A binding of `step`. `NEW` is a closure literal; `USE` is a call through
/// `step` where the binding holds, for the forms with a scope of their own.
/// What follows the text in the program is the place after the binding.
const BINDINGS: [(&str, &str); 31] = [
    ("nothing", ""),
    ("a let", "let step: Fn() -> Void = NEW"),
    ("a let that calls itself", "let step: Fn() -> Void = fn() -> Void {\n    if 1 > 2 {\n        let again: Void = step()\n    }\n    let inner: Void = apply(NEW)\n}"),
    ("another name", "let made: Fn() -> Void = NEW\nlet step: Fn() -> Void = made"),
    ("a call's result", "let make: Fn() -> Fn() -> Void = fn() -> Fn() -> Void {\n    let made: Fn() -> Void = NEW\n}\nlet step: Fn() -> Void = make()"),
    ("a call through a name a function has too", "let quiet: Fn() -> Fn() -> Void = fn() -> Fn() -> Void {\n    let made: Fn() -> Void = NEW\n}\nlet step: Fn() -> Void = quiet()"),
    ("a match", "let task: Task = Task::Run(NEW)\nlet spare: Fn() -> Void = fn() -> Void { }\nlet step: Fn() -> Void = match task {\n    Run(held) => held,\n    Say(why) => spare,\n    Idle => spare,\n}"),
    ("a file's name", "let step: File = \"a.txt\""),
    ("a pool in a closure's clothes", "let step: Fn() -> Void = archive"),
    ("a pool in clothes with a ceiling", "let step: Fn() -> Void confirm hardware = archive"),
    ("a pattern on a closure", "let task: Task = Task::Run(NEW)\nlet out: Void = match task {\n    Run(step) => USE,\n    Say(why) => quiet(),\n    Idle => quiet(),\n}"),
    ("a pattern on a string", "let task: Task = Task::Say(\"x\")\nlet out: Void = match task {\n    Run(k) => quiet(),\n    Say(step) => USE,\n    Idle => quiet(),\n}"),
    ("a pattern on nothing", "let task: Task = Task::Idle\nlet out: Void = match task {\n    Run(k) => quiet(),\n    Say(why) => quiet(),\n    Idle(step) => USE,\n}"),
    ("a pattern on Ok", "let made: Fn() -> Void = NEW\nlet held: Result<Fn() -> Void, Str> = Ok(made)\nlet out: Void = match held {\n    Ok(step) => USE,\n    Err(why) => quiet(),\n}"),
    ("a closure's parameter", "let run: Fn(Fn() -> Void) -> Void = fn(step: Fn() -> Void) -> Void {\n    let out: Void = USE\n}\nlet ran: Void = run(NEW)"),
    ("a closure's parameter for a string", "let run: Fn(Str) -> Void = fn(step: Str) -> Void {\n    let out: Void = USE\n}\nlet ran: Void = run(\"x\")"),
    ("a loop over files", "for step in files of archive {\n    let out: Void = USE\n}"),
    ("a loop over quoted names", "for step in [\"a.txt\", \"b.txt\"] {\n    let out: Void = USE\n}"),
    ("a loop over closures", "let made: Fn() -> Void = NEW\nfor step in [made] {\n    let out: Void = USE\n}"),
    ("a loop whose item a parameter hides", "let made: Fn() -> Void = NEW\nfor step in [made] {\n    let run: Fn(Str) -> Void = fn(made: Str) -> Void {\n        let out: Void = USE\n    }\n    let ran: Void = run(\"x\")\n}"),
    ("a loop whose item another loop hides", "let made: Fn() -> Void = NEW\nlet idle: Fn() -> Void = fn() -> Void { }\nfor step in [made] {\n    for made in [idle] {\n        let out: Void = USE\n    }\n}"),
    ("a loop whose item hides another's", "let made: Fn() -> Void = NEW\nlet idle: Fn() -> Void = fn() -> Void { }\nfor each in [idle] {\n    for step in [made] {\n        for made in [each] {\n            let out: Void = USE\n        }\n    }\n}"),
    ("a loop over another's variable, hidden twice", "let made: Fn() -> Void = NEW\nlet idle: Fn() -> Void = fn() -> Void { }\nfor each in [made] {\n    for step in [each] {\n        if 1 < 2 {\n            for each in [idle] {\n                for made in [each] {\n                    let out: Void = USE\n                }\n            }\n        }\n    }\n}"),
    ("a loop whose item a loop over files hides", "let made: Fn() -> Void = NEW\nfor step in [made] {\n    for made in files of archive {\n        let out: Void = USE\n    }\n}"),
    ("a loop whose item a loop over quoted names hides", "let made: Fn() -> Void = NEW\nfor step in [made] {\n    for made in [\"a.txt\"] {\n        let out: Void = USE\n    }\n}"),
    ("a loop whose item a pattern hides", "let made: Fn() -> Void = NEW\nlet task: Task = Task::Run(fn() -> Void { })\nfor step in [made] {\n    let out: Void = match task {\n        Run(made) => USE,\n        Say(why) => quiet(),\n        Idle => quiet(),\n    }\n}"),
    ("a loop whose item hides the name again", "let idle: Fn() -> Void = fn() -> Void { }\nlet made: Fn() -> Void = NEW\nfor made in [idle] {\n    for step in [made] {\n        for made in [step] {\n            let out: Void = USE\n        }\n    }\n}"),
    ("a let in a loop over files", "for file in files of archive {\n    let step: Fn() -> Void = NEW\n    let out: Void = USE\n}"),
    ("a let in a loop over a list", "for file in [\"a.txt\", \"b.txt\"] {\n    let step: Fn() -> Void = NEW\n    let out: Void = USE\n}"),
    ("a let in the branch an if takes", "if 1 < 2 {\n    let step: Fn() -> Void = NEW\n    let out: Void = USE\n}"),
    ("a let in the branches of an if, the second taken", "if 1 > 2 {\n    retrieve from archive\n} else {\n    let step: Fn() -> Void = NEW\n    let out: Void = USE\n}"),
];

/// More forms, which only make sense where a function can be declared.
const TOP_LEVEL_BINDINGS: [(&str, &str); 3] = [
    ("a function's parameter", "fn run(step: Fn() -> Void) returns Void {\n    let out: Void = USE\n}\nlet ran: Void = run(NEW)"),
    ("`?` in a function", "fn give() returns Result<Fn() -> Void, Str> {\n    let made: Fn() -> Void = NEW\n    let held: Result<Fn() -> Void, Str> = Ok(made)\n}\nfn run() returns Result<Void, Str> {\n    let step: Fn() -> Void = give()?\n    let done: Result<Void, Str> = Ok(USE)\n}\nlet ran: Result<Void, Str> = run()"),
    ("a function in an if", "if 1 < 2 {\n    fn step() returns Void {\n        DELETE\n    }\n}"),
];

/// Where the binding and its uses are written, as the program's last
/// declarations.
const PLACES: [(&str, &str); 14] = [
    ("the top level", "BODY"),
    ("a function", "fn work() returns Void {\nBODY\n}\nlet done: Void = work()"),
    ("a closure", "let work: Fn() -> Void = fn() -> Void {\nBODY\n}\nlet done: Void = work()"),
    ("a closure passed to a function", "let done: Void = apply(fn() -> Void {\nBODY\n})"),
    ("a closure passed inside another argument", "let done: Void = note(note(apply(fn() -> Void {\nBODY\n})))"),
    ("a closure in an enum", "let held: Task = Task::Run(fn() -> Void {\nBODY\n})\nlet done: Void = match held {\n    Run(k) => k(),\n    Say(why) => quiet(),\n    Idle => quiet(),\n}"),
    ("a closure under a ceiling", "let done: Void = hardware(fn() -> Void {\nBODY\n})"),
    ("a closure in a closure", "let work: Fn() -> Void = fn() -> Void {\n    let inner: Fn() -> Void = fn() -> Void {\nBODY\n    }\n    let done: Void = inner()\n}\nlet all: Void = work()"),
    ("the branch an if takes", "if 1 < 2 {\nBODY\n}"),
    ("the branch an if does not take", "if 1 > 2 {\nBODY\n}"),
    ("an else", "if 1 > 2 {\n    retrieve from archive\n} else {\nBODY\n}"),
    ("a loop over a list", "for each in [\"a.txt\"] {\nBODY\n}"),
    ("a loop over files", "for each in files of archive {\nBODY\n}"),
    ("a test", "test \"t\" {\nBODY\n}"),
];

/// Ways to use the name.
const USES: [(&str, &str); 4] = [
    ("a call", "step()"),
    ("a call in a closure passed inside another argument", "note(apply(fn() -> Void {\n    let called: Void = step()\n}))"),
    ("a call under a ceiling", "hardware(fn() -> Void {\n    let called: Void = step()\n})"),
    ("the closure passed on", "apply(step)"),
];

const DELETE: &str = "delete \"a.txt\" from archive confirm physical_key";

struct Case {
    what: String,
    source: String,
    in_test: bool,
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    let mut add = |what: String, body: &str, place: &str, function: Option<bool>, new: bool, usage: &str| {
        let closure = if new { format!("fn() -> Void {{\n    {DELETE}\n}}") } else { "fn() -> Void { }".to_string() };
        let body = body.replace("USE", usage).replace("NEW", &closure).replace("DELETE", if new { DELETE } else { "retrieve from archive" });
        let function = function.map_or(String::new(), |deletes| format!("fn step() returns Void {{\n    {}\n}}\n", if deletes { DELETE } else { "retrieve from archive" }));
        cases.push(Case { what, source: format!("{PRELUDE}{function}{}\n", place.replace("BODY", &body)), in_test: place.starts_with("test") });
    };
    for (place, template) in PLACES {
        let more: &[(&str, &str)] = if place == "the top level" { &TOP_LEVEL_BINDINGS } else { &[] };
        for (binding, text) in BINDINGS.iter().chain(more) {
            for (usage_name, usage) in USES {
                // Which of the three deletes; a function or a closure around
                // the binding may also not be there at all.
                for (who, function, around, new) in [
                    ("the function", Some(true), None, false),
                    ("the function, with a closure around", Some(true), Some(false), false),
                    ("the closure around", Some(false), Some(true), false),
                    ("the closure around, with no function", None, Some(true), false),
                    ("the binding", Some(false), None, true),
                    ("the binding, with no function", None, None, true),
                ] {
                    let outer = around.map_or(String::new(), |deletes| format!("let step: Fn() -> Void = fn() -> Void {{ {} }}\n", if deletes { DELETE } else { "" }));
                    for (at, body) in [
                        ("inside", format!("{outer}{text}")),
                        ("after", format!("{outer}{text}\nlet after: Void = {usage}")),
                        ("before", format!("{outer}let before: Void = {usage}\n{text}")),
                    ] {
                        // Only the forms with a scope have an inside, and the
                        // other two leave it alone to keep to one use.
                        if (at == "inside") != text.contains("USE") && at == "inside" {
                            continue;
                        }
                        let body = if at == "inside" { body } else { body.replace("USE", "quiet()") };
                        add(format!("{binding} in {place}, {usage_name} {at}, {who} deletes"), &body, template, function, new, usage);
                    }
                }
            }
        }
    }
    cases
}

#[test]
fn a_name_means_the_same_to_the_checker_and_the_run() {
    let dir = std::env::temp_dir().join(format!("nsl-names-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    // Primers take longer to make than these programs do to run.
    let spare = NucleOS::new(4);

    let (mut accepted, mut deleted, mut wrong, mut vague) = (0, 0, Vec::new(), BTreeMap::new());
    let all = cases();
    for case in &all {
        let mut plan = match compile(&case.source) {
            Ok(plan) => plan,
            Err(CompileError::Type(_)) => continue,
            Err(other) => panic!("{}: {other}\n{}", case.what, case.source),
        };
        accepted += 1;
        let resolved = effect_summary(&plan.program);
        let written = effect_summary(&Parser::new(Lexer::new(&case.source).tokenize().unwrap()).parse_program().unwrap());
        let mut os = NucleOS::new(1);
        os.primers = spare.primers.clone();
        if case.in_test {
            let at = plan.program.declarations.iter().position(|decl| matches!(decl, Declaration::Test(_))).unwrap();
            let _ = execute_test(&mut os, &plan.program, at, &dir);
        } else {
            let _ = execute_program(&mut os, &mut plan, &dir);
        }
        let trace = take_run_trace();
        let ran: Vec<usize> = trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).map(|seen| seen.declaration).collect();
        deleted += usize::from(!ran.is_empty());
        let reported = |summary: &nucle_lang::effects::EffectSummary| summary.declarations.iter().any(|d| d.kind != "function" && d.effect == Effect::Destructive);
        let mut why = Vec::new();
        if ran.iter().any(|&at| resolved.declarations[at].effect != Effect::Destructive) {
            why.push("a delete ran that the program that runs is not reported to have".to_string());
        }
        if !ran.is_empty() && !reported(&written) {
            why.push("a delete ran that `nucle explain` does not report".to_string());
        }
        why.extend(trace.faults.iter().cloned());
        if !why.is_empty() {
            wrong.push(format!("{}:\n  {}\n{}", case.what, why.join("\n  "), &case.source[PRELUDE.len()..]));
        }
        // A report of a delete that no run makes is safe, and should stay
        // rare: a closure from out of sight, a branch or an arm not taken.
        if ran.is_empty() && reported(&resolved) {
            *vague.entry(case.what.split(" in ").next().unwrap().to_string()).or_insert(0) += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("{} programs, {accepted} accepted, {deleted} deleted; reported and not run: {vague:?}", all.len());
    assert!(wrong.is_empty(), "{} of {accepted} programs part from the checker:\n\n{}", wrong.len(), wrong.iter().take(4).cloned().collect::<Vec<_>>().join("\n"));
    assert!(accepted * 3 > all.len(), "only {accepted} of {} were accepted", all.len());
    assert!(deleted * 5 > accepted, "only {deleted} of {accepted} deleted anything");
}
