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

/// What came of checking and running a number of programs.
#[derive(Default)]
struct Outcome {
    accepted: usize,
    deleted: usize,
    /// Programs that did what the checker did not report.
    wrong: Vec<String>,
    /// How many reported a delete that no run made, by the start of `what`.
    vague: BTreeMap<String, usize>,
    /// How many stopped at a value of another enum than the one in sight,
    /// after a warning.
    stopped: usize,
}

fn check_and_run(all: &[Case], prelude: &str) -> Outcome {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!("nsl-names-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    // Primers take longer to make than these programs do to run.
    let spare = NucleOS::new(4);
    let mut outcome = Outcome::default();
    for case in all {
        let mut plan = match compile(&case.source) {
            Ok(plan) => plan,
            Err(CompileError::Type(_)) => continue,
            Err(other) => panic!("{}: {other}\n{}", case.what, case.source),
        };
        outcome.accepted += 1;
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
        outcome.deleted += usize::from(!ran.is_empty());
        let reported = |summary: &nucle_lang::effects::EffectSummary| summary.declarations.iter().any(|d| d.kind != "function" && d.effect == Effect::Destructive);
        let mut why = Vec::new();
        if ran.iter().any(|&at| resolved.declarations[at].effect != Effect::Destructive) {
            why.push("a delete ran that the program that runs is not reported to have".to_string());
        }
        if !ran.is_empty() && !reported(&written) {
            why.push("a delete ran that `nucle explain` does not report".to_string());
        }
        why.extend(trace.faults.iter().cloned());
        if let Some((line, stopped)) = &trace.wrong_enum {
            let warned = plan.type_report.diagnostics.iter().any(|d| d.code == "E-ENUM-NAME-CLASH" && (d.span.line..=d.span.end_line).contains(line));
            if warned {
                outcome.stopped += 1;
            } else {
                why.push(format!("stopped at line {line} without a warning: {stopped}"));
            }
        }
        if !why.is_empty() {
            outcome.wrong.push(format!("{}:\n  {}\n{}", case.what, why.join("\n  "), &case.source[prelude.len()..]));
        }
        // A report of a delete that no run makes is safe, and should stay
        // rare: a closure from out of sight, a branch or an arm not taken.
        if ran.is_empty() && reported(&resolved) {
            *outcome.vague.entry(case.what.split(" in ").next().unwrap().to_string()).or_insert(0) += 1;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    outcome
}

fn show(wrong: &[String]) -> String {
    wrong.iter().take(4).cloned().collect::<Vec<_>>().join("\n")
}

#[test]
fn a_name_means_the_same_to_the_checker_and_the_run() {
    let all = cases();
    let Outcome { accepted, deleted, wrong, vague, stopped } = check_and_run(&all, PRELUDE);
    assert_eq!(stopped, 0);
    eprintln!("{} programs, {accepted} accepted, {deleted} deleted; reported and not run: {vague:?}", all.len());
    assert!(wrong.is_empty(), "{} of {accepted} programs part from the checker:\n\n{}", wrong.len(), show(&wrong));
    assert!(accepted * 3 > all.len(), "only {accepted} of {} were accepted", all.len());
    assert!(deleted * 5 > accepted, "only {deleted} of {accepted} deleted anything");
}

/// Payload types for the variant `Run` of two enums called `L`; the empty one
/// is a variant that carries nothing. Those after `ON_EVERY_ROUTE` only go one
/// way from one body to the other.
const PAYLOADS: [&str; 12] = [
    "Fn() -> Void",
    "Fn() -> Void confirm hardware",
    "Fn() -> Void confirm sequencing",
    "Fn() -> Void confirm physical_key",
    "Str",
    "Fn(Fn() -> Void confirm hardware) -> Void",
    "",
    "Fn(Fn() -> Void) -> Void",
    "Fn() -> Str",
    "File",
    "Pool<Illumina>",
    "Pool<Twist>",
];
const ON_EVERY_ROUTE: usize = 7;

/// How a value goes from the function that makes it, which declares its own
/// `L`, to a `match` where another `L` is declared. `HERE` is that
/// declaration and `MATCH` the `match` on `j`; `OTHER` is the first one and
/// `VALUE` the value.
const ROUTES: [(&str, &str); 21] = [
    ("a parameter", "fn uses(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(mk())"),
    ("a parameter and a name", "fn uses(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet held: L = mk()\nlet out: Void = uses(held)"),
    ("a parameter and a name with the type", "fn uses(j0: L) returns Void {\n    HERE\n    let j: L = j0\n    MATCH\n}\nlet out: Void = uses(mk())"),
    ("two functions", "fn passes(j: L) returns L {\n    let k: L = j\n}\nfn uses(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(passes(mk()))"),
    ("a function with a third", "fn passes(j: L) returns L {\n    enum L { Run(Fn() -> Void), Skip }\n    let k: L = j\n}\nfn uses(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(passes(mk()))"),
    ("a Result", "fn wraps() returns Result<L, Str> {\n    let k: L = mk()\n    let r: Result<L, Str> = Ok(k)\n}\nfn uses(r: Result<L, Str>) returns Void {\n    HERE\n    let out: Void = match r {\n        Ok(j) => inner(j),\n        Err(why) => quiet(),\n    }\n}\nfn inner(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(wraps())"),
    ("`?`", "fn wraps() returns Result<L, Str> {\n    let k: L = mk()\n    let r: Result<L, Str> = Ok(k)\n}\nfn uses() returns Result<Void, Str> {\n    HERE\n    let j: L = wraps()?\n    MATCH\n    let r: Result<Void, Str> = Ok(quiet())\n}\nlet out: Result<Void, Str> = uses()"),
    ("a closure's parameter", "let uses: Fn(L) -> Void = fn(j: L) -> Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(mk())"),
    ("a closure's call", "let uses: Fn() -> Void = fn() -> Void {\n    HERE\n    let j: L = mk()\n    MATCH\n}\nlet out: Void = uses()"),
    ("a closure given to a function", "fn gives(k: Fn(L) -> Void) returns Void {\n    let x: Void = k(mk())\n}\nlet out: Void = gives(fn(j: L) -> Void {\n    HERE\n    MATCH\n})"),
    ("a closure whose parameter's type is the other", "HERE\nfn gives(k: Fn(L) -> Void) returns Void {\n    let x: Void = k(mk())\n}\nlet out: Void = gives(fn(j: L) -> Void {\n    MATCH\n})"),
    ("the top level", "HERE\nlet j: L = mk()\nMATCH"),
    ("an enum that holds one", "enum Box {\n    Hold(L),\n}\nfn uses(j: L) returns Void {\n    HERE\n    MATCH\n}\nlet box: Box = Box::Hold(mk())\nlet out: Void = match box {\n    Hold(j) => uses(j),\n}"),
    ("the branch an if takes", "if 1 < 2 {\n    HERE\n    let j: L = mk()\n    MATCH\n}"),
    ("a match", "fn uses(first: Task) returns Void {\n    HERE\n    let mine: L = L::Skip\n    let j: L = match first {\n        Idle => mk(),\n        Say(why) => mine,\n        Run(k) => mine,\n    }\n    MATCH\n}\nlet out: Void = uses(Task::Idle)"),
    ("an enum around it in both", "fn boxes() returns M {\n    OTHER\n    enum M { Hold(L) }\n    let j: L = VALUE\n    let m: M = M::Hold(j)\n}\nfn inner(j: L) returns Void {\n    HERE\n    MATCH\n}\nfn uses(m: M) returns Void {\n    HERE\n    enum M { Hold(L) }\n    let out: Void = match m {\n        Hold(i) => inner(i),\n    }\n}\nlet out: Void = uses(boxes())"),
    ("a generic function", "fn uses<L>(p: Pool<L>, j: L) returns Void {\n    HERE\n    MATCH\n}\nlet out: Void = uses(archive, mk())"),
    ("a loop over files", "fn uses(j: L) returns Void {\n    for f in files of archive {\n        HERE\n        MATCH\n    }\n}\nlet out: Void = uses(mk())"),
    ("a loop over a list", "for f in [\"a.txt\"] {\n    HERE\n    let j: L = mk()\n    MATCH\n}"),
    ("a function in a test", "test \"t\" {\n    HERE\n    fn uses(j: L) returns Void {\n        MATCH\n    }\n    let out: Void = uses(mk())\n}"),
    ("a test", "test \"t\" {\n    HERE\n    let j: L = mk()\n    MATCH\n}"),
];

/// Two enums in different bodies may have one name and different payloads,
/// and a type in a signature is only a name. A value of the first must not be
/// taken for one of the second: its closure was held to the ceiling the first
/// one's payload has, if any. What it carries can also be of another type,
/// or it can be of a variant no arm takes. The checker warns of that, and the
/// run stops there.
#[test]
fn an_enum_is_its_declaration_and_not_its_name() {
    let prelude = format!(
        "{PRELUDE}fn sequencing(k: Fn() -> Void confirm sequencing) returns Void {{\n    let ran: Void = k()\n}}\n\
         fn keyed(k: Fn() -> Void confirm physical_key) returns Void {{\n    let ran: Void = k()\n}}\n\
         pool twists: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Twist }}\n\
         fn twist(p: Pool<Twist>) returns Void {{\n    store \"a.txt\" into p\n}}\nfn keeps(f: File) returns Void {{\n    store f into archive\n}}\n\
         fn hands(k: Fn(Fn() -> Void) -> Void) returns Void {{\n    let ran: Void = k(fn() -> Void {{ {DELETE} }})\n}}\n\
         fn says(s: Str) returns Void {{\n    let ran: Void = s()\n}}\nfn s() returns Void {{ }}\nfn h() returns Void {{ }}\n\
         fn k() returns Void {{\n    {DELETE}\n}}\nfn g() returns Void {{\n    {DELETE}\n}}\n"
    );
    let (delete, store) = (format!("fn() -> Void {{\n        {DELETE}\n    }}"), "fn() -> Void {\n        store \"a.txt\" into archive\n    }".to_string());
    let takes = format!("fn(k: Fn() -> Void confirm hardware) -> Void {{\n        let ran: Void = k()\n        {DELETE}\n    }}");
    let runs = "fn(k: Fn() -> Void) -> Void {\n        let ran: Void = k()\n    }";
    let gives = "fn() -> Str {\n        let said: Str = \"x\"\n    }";
    let mut all = Vec::new();
    for (i, made) in PAYLOADS.into_iter().enumerate() {
        let values: Vec<&str> = match made {
            "Str" => vec!["\"x\""],
            "Fn() -> Void" => vec![&delete, &store],
            "Fn() -> Void confirm hardware" => vec![&store],
            "Fn() -> Void confirm sequencing" => vec!["fn() -> Void { }"],
            "Fn() -> Void confirm physical_key" => vec![&delete],
            "" => vec![""],
            "Fn(Fn() -> Void) -> Void" => vec![runs],
            "Fn() -> Str" => vec![gives],
            "File" => vec!["\"a.txt\""],
            "Pool<Illumina>" => vec!["archive"],
            "Pool<Twist>" => vec!["twists"],
            _ => vec![&takes],
        };
        let variant = |payload: &str| if payload.is_empty() { "Run".to_string() } else { format!("Run({payload})") };
        for (j, here) in PAYLOADS.into_iter().enumerate() {
            let routes = if i.max(j) < ON_EVERY_ROUTE { ROUTES.len() } else { 1 };
            for value in &values {
                for (route, text) in ROUTES.into_iter().take(routes) {
                    let other = match here {
                        "Str" | "File" => "\"y\"",
                        "Fn() -> Str" => gives,
                        "Fn(Fn() -> Void) -> Void" => runs,
                        "Pool<Illumina>" => "archive",
                        "Pool<Twist>" => "twists",
                        "Fn(Fn() -> Void confirm hardware) -> Void" => "fn(k: Fn() -> Void confirm hardware) -> Void { }",
                        _ => "fn() -> Void { }",
                    };
                    let mut usages: Vec<(String, String, &str)> =
                        ["g()", "apply(g)", "hardware(g)", "sequencing(g)", "keyed(g)", "hardware(fn() -> Void {\n        let ran: Void = g()\n    })", "g(fn() -> Void { })", "quiet()", "says(g)", "twist(g)", "keeps(g)", "hands(g)"]
                            .iter()
                            .map(|usage| (usage.to_string(), format!("let t: Void = match j {{\n        Run(g) => {usage},\n        Skip => quiet(),\n    }}"), "Skip"))
                            .collect();
                    // The payload as the value of the `match`, by itself or
                    // in a `Result`.
                    for then in ["h()", "apply(h)", "hardware(h)", "says(h)"].into_iter().filter(|_| !here.is_empty()) {
                        usages.push((format!("{then} after"), format!("let h: {here} = match j {{\n        Run(g) => g,\n        Skip => {other},\n    }}\n    let t: Void = {then}"), "Skip"));
                    }
                    if here == "Str" {
                        usages.push(("h() from a Result".to_string(), "let r: Result<Str, Str> = match j {\n        Run(g) => Ok(g),\n        Skip => Ok(\"y\"),\n    }\n    let t: Void = match r {\n        Ok(h) => h(),\n        Err(why) => quiet(),\n    }".to_string(), "Skip"));
                    }
                    // A variant the enum in sight does not have, and an arm
                    // for whatever is left.
                    usages.push(("quiet() for a third variant".to_string(), "let t: Void = match j {\n        Run(g) => quiet(),\n        Skip => quiet(),\n    }".to_string(), "More"));
                    usages.push(("quiet() for any other variant".to_string(), "let t: Void = match j {\n        Run(g) => quiet(),\n        _ => quiet(),\n    }".to_string(), "More"));
                    for (usage, matched, third) in usages {
                        let matched = if here.is_empty() { matched.replacen("Run(g)", "Run", 1) } else { matched };
                        let value = if third == "More" { "L::More".to_string() } else if value.is_empty() { "L::Run".to_string() } else { format!("L::Run({value})") };
                        let more = if third == "More" { ", More" } else { "" };
                        let first = format!("enum L {{ {}, Skip{more} }}", variant(made));
                        let made_by = format!("fn mk() returns L {{\n    {first}\n    let j: L = {value}\n}}\n");
                        let text = text.replace("OTHER", &first).replace("HERE", &format!("enum L {{ {}, Skip }}", variant(here))).replace("VALUE", &value).replace("MATCH", &matched);
                        all.push(Case { what: format!("{route} in a program with {made} and {here}, {usage}"), source: format!("{prelude}{made_by}{text}\n"), in_test: route.ends_with(" test") });
                    }
                }
            }
        }
    }
    let Outcome { accepted, deleted, wrong, vague, stopped } = check_and_run(&all, &prelude);
    eprintln!("{} programs with two enums, {accepted} accepted, {deleted} deleted, {stopped} stopped at a value of the other enum; reported and not run: {vague:?}", all.len());
    assert!(wrong.is_empty(), "{} of {accepted} programs with two enums part from the checker:\n\n{}", wrong.len(), show(&wrong));
    assert!(accepted * 8 > all.len(), "only {accepted} of {} were accepted", all.len());
    assert!(deleted * 8 > accepted - stopped, "only {deleted} of {} that did not stop deleted anything", accepted - stopped);
}
