//! Closures that come from a call, a `?` or a `match`, and go into a `Result`,
//! an enum, an argument or a return: every way in, for every closure, under
//! every ceiling. Whether the checker takes a program is worked out here from
//! what is known of the closure where it goes in, and what is taken runs under
//! the monitor.

use nucle_lang::effects::effect_summary;
use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace, Effect, Lexer, Parser};
use nucle_vfs::syscall::NucleOS;

const PRELUDE: &str = "pool p0: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
enum Side { Left, Right }
fn quiet() returns Void { }
store \"a.txt\" into p0
let side: Side = Side::Left
";

/// What a closure's body does, by kind: storing, reading on a sequencer,
/// deleting.
type Does = [bool; 3];

const BODIES: [(&str, Does); 5] = [
    ("", [false, false, false]),
    ("store \"a.txt\" into p0", [true, false, false]),
    ("let r: Pool<Illumina> = sequence p0 via Illumina confirm sequencing", [false, true, false]),
    ("delete \"a.txt\" from p0 confirm physical_key", [false, false, true]),
    ("store \"a.txt\" into p0\ndelete \"a.txt\" from p0 confirm physical_key", [true, false, true]),
];

const ANYTHING: Does = [true, true, true];

/// The ceilings, and what each allows.
const CEILINGS: [(&str, Does); 5] = [
    ("", ANYTHING),
    (" confirm hardware", [true, true, false]),
    (" confirm synthesis", [true, false, false]),
    (" confirm sequencing", [false, true, false]),
    (" confirm physical_key", [false, false, true]),
];

fn within(does: Does, allowed: Does) -> bool {
    does.iter().zip(allowed).all(|(does, allowed)| !does || allowed)
}

/// Where a closure comes from.
struct Source {
    name: &'static str,
    /// The type of the expression, which a `let` has to repeat. `None` for a
    /// literal, whose type says nothing of what it may do.
    ty: Option<String>,
    /// Functions it needs at the top level.
    needs: String,
    /// Statements before it is used, and the expression.
    first: String,
    expr: String,
    /// What is known of it: from its body, or from the type it comes through.
    known: Does,
}

/// `through` is the type it comes through if it does not come from its literal.
fn sources(literal: &str, does: Does, through: &str, allowed: Does) -> Vec<Source> {
    let make = format!("fn make() returns {through} {{\n    let c: {through} = {literal}\n}}\n");
    let maybe = format!("fn maybe() returns Result<{through}, Str> {{\n    let c: {through} = {literal}\n    let r: Result<{through}, Str> = Ok(c)\n}}\n");
    let straight = format!("fn straight() returns Result<{through}, Str> {{\n    let r: Result<{through}, Str> = Ok({literal})\n}}\n");
    let of = |name, needs: &str, first: &str, expr: &str, known| {
        let ty = if name == "name" { "Fn() -> Void" } else { through };
        Source { name, ty: Some(ty.to_string()), needs: needs.to_string(), first: first.to_string(), expr: expr.to_string(), known }
    };
    vec![
        of("name", "", &format!("let c: Fn() -> Void = {literal}\n"), "c", does),
        of("held name", "", &format!("let c: {through} = {literal}\n"), "c", does),
        of("second name", "", &format!("let b: {through} = {literal}\nlet c: {through} = b\n"), "c", does),
        of("call", &make, "", "make()", allowed),
        of("name of a call", &make, &format!("let c: {through} = make()\n"), "c", allowed),
        of("closure's call", "", &format!("let make: Fn() -> {through} = fn() -> {through} {{\n    let c: {through} = {literal}\n}}\n"), "make()", allowed),
        of("try", &maybe, "", "maybe()?", allowed),
        of("name of a try", &maybe, &format!("let c: {through} = maybe()?\n"), "c", allowed),
        of("straight", &straight, "", "straight()?", allowed),
        of("match", &format!("{maybe}{make}"), "", "match maybe() { Ok(x) => x, Err(why) => make() }", allowed),
        of("either side", &make, "", "match side { Left => make(), Right => make() }", allowed),
    ]
}

/// Every way for the closure `given` to get into a slot of type `slot` and be
/// called out of it: (name, functions and enums it needs, statements).
fn slots(given: &str, slot: &str) -> Vec<(&'static str, String, String)> {
    let open = format!("fn open(r: Result<{slot}, Str>) returns Void {{\n    let x: Void = match r {{ Ok(a) => a(), Err(why) => quiet() }}\n}}\n");
    let run = format!("fn run(a: {slot}) returns Void {{\n    let x: Void = a()\n}}\n");
    vec![
        ("let", String::new(), format!("let v: {slot} = {given}\nlet x: Void = v()\n")),
        ("argument", run.clone(), format!("let x: Void = run({given})\n")),
        ("closure's argument", String::new(), format!("let run: Fn({slot}) -> Void = fn(a: {slot}) -> Void {{\n    let x: Void = a()\n}}\nlet x: Void = run({given})\n")),
        ("ok", String::new(), format!("let r: Result<{slot}, Str> = Ok({given})\nlet v: {slot} = r?\nlet x: Void = v()\n")),
        ("ok, matched", open.clone(), format!("let r: Result<{slot}, Str> = Ok({given})\nlet x: Void = open(r)\n")),
        ("ok as argument", open.clone(), format!("let x: Void = open(Ok({given}))\n")),
        ("ok in an arm", open.clone(), format!("let r: Result<{slot}, Str> = match side {{ Left => Ok({given}), Right => Err(\"no\") }}\nlet x: Void = open(r)\n")),
        (
            "ok in an ok",
            open.clone(),
            format!("let r: Result<Result<{slot}, Str>, Str> = Ok(Ok({given}))\nlet inner: Result<{slot}, Str> = r?\nlet x: Void = open(inner)\n"),
        ),
        (
            "payload",
            format!("enum Full {{ With({slot}), Empty }}\n"),
            format!("let f: Full = Full::With({given})\nlet x: Void = match f {{ With(a) => a(), Empty => quiet() }}\n"),
        ),
        (
            "ok as payload",
            format!("enum Full {{ With(Result<{slot}, Str>), Empty }}\n{open}"),
            format!("let f: Full = Full::With(Ok({given}))\nlet x: Void = match f {{ With(r) => open(r), Empty => quiet() }}\n"),
        ),
        (
            "return",
            run.clone(),
            format!("let give: Fn() -> Result<{slot}, Str> = fn() -> Result<{slot}, Str> {{\n    let v: {slot} = {given}\n    let r: Result<{slot}, Str> = Ok(v)\n}}\nlet x: Void = run(give()?)\n"),
        ),
        (
            "ok as return",
            run,
            format!("let give: Fn() -> Result<{slot}, Str> = fn() -> Result<{slot}, Str> {{\n    let r: Result<{slot}, Str> = Ok({given})\n}}\nlet v: {slot} = give()?\nlet x: Void = run(v)\n"),
        ),
    ]
}

fn rank(effect: Effect) -> u8 {
    match effect {
        Effect::Pure => 0,
        Effect::Sequencing => 1,
        Effect::Synthesis => 2,
        Effect::Destructive => 3,
    }
}

#[test]
fn a_closure_is_held_to_every_ceiling_it_goes_under() {
    let dir = std::env::temp_dir().join(format!("nucle_closures_in_values_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let spare = NucleOS::new(4);
    let (mut taken, mut refused, mut ran, mut deleted) = (0, 0, 0, 0);
    let mut wrong = Vec::new();
    let indented = |text: &str| text.lines().map(|line| format!("    {line}\n")).collect::<String>();
    for (body, does) in BODIES {
        let literal = if body.is_empty() { "fn() -> Void { }".to_string() } else { format!("fn() -> Void {{ {} }}", body.replace('\n', " ")) };
        for (through, allowed) in CEILINGS {
            let through = format!("Fn() -> Void{through}");
            let mut from = sources(&literal, does, &through, allowed);
            from.push(Source { name: "literal", ty: None, needs: String::new(), first: String::new(), expr: literal.clone(), known: does });
            for Source { name, ty, needs, first, expr, known } in from {
                for (slot, ceiling) in CEILINGS {
                    for (place, place_needs, statements) in slots(&expr, &format!("Fn() -> Void{slot}")) {
                        let source = format!(
                            "{PRELUDE}{needs}{place_needs}fn go() returns Result<Str, Str> {{\n    let side: Side = Side::Left\n{}    let done: Result<Str, Str> = Ok(\"done\")\n}}\nlet went: Result<Str, Str> = go()\n",
                            indented(&format!("{first}{statements}"))
                        );
                        // It fits the type it comes through, and what is known
                        // of it fits the slot. A slot without a ceiling takes
                        // anything.
                        let through_fits = name == "name" || name == "literal" || within(does, allowed);
                        let slot_ty = format!("Fn() -> Void{slot}");
                        // A `let` that names the value itself repeats its type.
                        let named = matches!(place, "let" | "return") && ty.as_ref().is_some_and(|ty| *ty != slot_ty);
                        let fits = through_fits && !named && (slot.is_empty() || within(known, ceiling));
                        let errors: Vec<String> =
                            check_source(&source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| format!("{}: {}", d.code, d.message)).collect();
                        if errors.is_empty() != fits {
                            wrong.push(format!("{name} of {through}, {place} of {slot:?}: {errors:?}\n{source}"));
                            continue;
                        }
                        if !fits {
                            refused += 1;
                            assert!(named || errors.iter().all(|e| e.starts_with("E-FN-EFFECT-ARG-MISMATCH")), "{errors:?}\n{source}");
                            continue;
                        }
                        taken += 1;
                        // One in three runs.
                        if taken % 3 != 0 {
                            continue;
                        }
                        let program = Parser::new(Lexer::new(&source).tokenize().unwrap()).parse_program().unwrap();
                        let explained = effect_summary(&program).declarations.iter().filter(|d| d.kind != "function").map(|d| rank(d.effect)).max().unwrap();
                        let mut os = NucleOS::new(1);
                        os.primers = spare.primers.clone();
                        let _ = execute_program(&mut os, &mut compile(&source).unwrap(), &dir);
                        let trace = take_run_trace();
                        assert!(trace.faults.is_empty(), "{:?}\n{source}", trace.faults);
                        assert!(trace.effects.iter().all(|seen| rank(seen.effect) <= explained && (seen.confirmed || seen.effect != Effect::Destructive)), "{source}");
                        assert_eq!(trace.effects.iter().skip(1).any(|seen| seen.effect == Effect::Destructive), does[2], "{source}");
                        ran += 1;
                        deleted += usize::from(does[2]);
                    }
                }
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    eprintln!("{taken} taken, {refused} refused, {ran} ran, {deleted} of them deleting; {} otherwise than worked out", wrong.len());
    assert!(wrong.is_empty(), "{} programs, of which\n{}", wrong.len(), wrong[..wrong.len().min(3)].join("\n"));
    assert!(refused > 1_000 && deleted > 200);
}
