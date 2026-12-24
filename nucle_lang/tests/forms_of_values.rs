//! A small program for every form a value can take in every place it can go: a
//! `let`, a payload, an argument, an arm of a `match`, what a body gives back.
//!
//! `conformance/1.0/values.txt` names the ones NucleScript 1.0 accepted, as the
//! v0.1.98 release checked them, and those that a later 1.x has come to accept.
//! All of them stay accepted. To record new ones, set `NSL_FORMS_DIR` to a
//! folder: the test writes every program there, for another checker to look at,
//! and `accepted.txt` with those this one accepts.
//!
//! A line of the file is a type, a value of it, how a program comes by it and
//! where in the program that is, and then the places it was accepted in.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace};
use nucle_vfs::syscall::NucleOS;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const PRELUDE: &str = "import { archive_with_guarantee, medical_archive, illumina_recovery } from \"nuclescript/presets\"
import { recommended_pool_for_illumina } from \"nuclescript/profiles\"
seq primer: Sequence = \"ATCGATCGGCTAGCTA\"
strand tag: Strand = \"TGATACATAGCATACGCAGCGTGCTCATACACATCAGCGACGATGTGTGCTCTATGCTGAGAGACATACGACATAGCGTCACACTCATACAGTGCGTCGCACTATCGTATGCTCAGATGCGTATGACGCTATGATGTGCGAGCAGTGCGTATGATACGCA\"
pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Nanopore }
let noisy: Pool<Illumina, 0.35%> = simulate hot under Illumina
let reads: Pool<Nanopore, 5%> = simulate cold under Nanopore
let good: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
enum Side { Left, Right }
enum Job { Named(Str), Kept(Result<DnaFile, Str>), Idle }
enum Task { Free(Fn() -> Void), Held(Fn() -> Void confirm hardware), Wipe(Fn() -> Void confirm physical_key), None }
fn quiet() returns Void { }
fn dna() returns DnaFile {
    let path: File = \"a.txt\"
    let kept: DnaFile = protect path for good
}
fn kept() returns Result<DnaFile, Str> {
    let r: Result<DnaFile, Str> = store \"a.txt\" into hot
}
";

/// A type, and expressions that give a value of it by themselves.
struct Type {
    ty: String,
    values: Vec<(&'static str, String)>,
}

/// `P` is the type parameter of the generic function some programs are in.
fn types() -> Vec<Type> {
    let ty = |ty: &str, values: &[(&'static str, &str)]| Type { ty: ty.to_string(), values: values.iter().map(|(name, value)| (*name, value.to_string())).collect() };
    let mut types = vec![
        ty("Str", &[("literal", "\"x\"")]),
        ty("File", &[("literal", "\"a.txt\"")]),
        ty("DnaFile", &[("made", "dna()"), ("imported", "archive_with_guarantee(\"a.txt\", medical_archive, illumina_recovery)")]),
        ty("Void", &[("made", "quiet()"), ("retrieved", "retrieve from hot")]),
        ty("Pool<Illumina>", &[("simulated", "simulate hot under Illumina"), ("declared", "hot"), ("sequenced", "sequence hot via Illumina confirm sequencing")]),
        ty("Pool<Illumina, 0.35%>", &[("imported", "recommended_pool_for_illumina(hot)")]),
        ty("Pool<Nanopore, 5%>", &[("simulated", "simulate cold under Nanopore"), ("named", "reads")]),
        ty("Pool<Recovered>", &[("voted", "consensus_vote(noisy, coverage: 10x)")]),
        ty("Recovery", &[("voted", "good"), ("imported", "illumina_recovery")]),
        ty("Sequence", &[("literal", "seq\"ACCTGATTGCAG\""), ("declared", "primer")]),
        ty("Strand", &[("declared", "tag")]),
        ty("Pool<P>", &[("parameter", "q")]),
        ty("Side", &[("variant", "Side::Left")]),
        ty("Job", &[("bare", "Job::Idle"), ("carrying", "Job::Named(\"x\")"), ("result", "Job::Kept(kept())")]),
        ty("Task", &[("bare", "Task::None"), ("closure", "Task::Free(fn() -> Void { store \"a.txt\" into hot })"), ("held", "Task::Held(fn() -> Void { store \"a.txt\" into hot })"), ("wipe", "Task::Wipe(fn() -> Void { delete \"a.txt\" from hot confirm physical_key })")]),
        ty("Result<DnaFile, Str>", &[("stored", "store \"a.txt\" into hot"), ("ok", "Ok(dna())"), ("err", "Err(\"why\")")]),
        ty("Result<Void, Str>", &[("deleted", "delete \"a.txt\" from hot confirm physical_key"), ("err", "Err(\"why\")")]),
        ty("Result<Str, Str>", &[("ok", "Ok(\"x\")"), ("err", "Err(\"why\")")]),
        ty("Result<Side, Str>", &[("ok", "Ok(Side::Right)"), ("err", "Err(\"why\")")]),
        ty("Result<Task, Str>", &[("ok", "Ok(Task::None)"), ("closure", "Ok(Task::Held(fn() -> Void { store \"a.txt\" into hot }))"), ("err", "Err(\"why\")")]),
        ty("Result<Pool<P>, Str>", &[("ok", "Ok(q)"), ("err", "Err(\"why\")")]),
        ty("Result<Result<DnaFile, Str>, Str>", &[("ok", "Ok(kept())"), ("err", "Err(\"why\")")]),
        ty("Fn() -> Pool<P>", &[("closure", "fn() -> Pool<P> { let r: Pool<P> = q }")]),
        ty("Fn(Pool<P>) -> Pool<P>", &[("closure", "fn(s: Pool<P>) -> Pool<P> { let r: Pool<P> = s }")]),
        ty("Fn(Str) -> Result<DnaFile, Str>", &[("closure", "fn(s: Str) -> Result<DnaFile, Str> { let r: Result<DnaFile, Str> = store \"a.txt\" into hot }")]),
    ];
    for (ceiling, does) in [
        ("", ""),
        (" confirm hardware", "store \"a.txt\" into hot"),
        (" confirm synthesis", "store \"a.txt\" into hot"),
        (" confirm sequencing", "let made: Pool<Illumina> = sequence hot via Illumina confirm hardware"),
        (" confirm physical_key", "delete \"a.txt\" from hot confirm physical_key"),
    ] {
        let closure = format!("fn() -> Void {{ {does} }}");
        types.push(Type { ty: format!("Fn() -> Void{ceiling}"), values: vec![("closure", closure.clone())] });
        types.push(Type { ty: format!("Result<Fn() -> Void{ceiling}, Str>"), values: vec![("ok", format!("Ok({closure})")), ("err", "Err(\"why\")".into())] });
        types.push(Type { ty: format!("Fn(Fn() -> Void{ceiling}) -> Void"), values: vec![("closure", format!("fn(k: Fn() -> Void{ceiling}) -> Void {{ let x: Void = k() }}"))] });
        if !ceiling.is_empty() {
            types.push(Type { ty: format!("Fn(Fn() -> Void) -> Void{ceiling}"), values: vec![("closure", format!("fn(k: Fn() -> Void) -> Void {{ {does} }}"))] });
        }
        types.push(Type { ty: format!("Fn() -> Fn() -> Void{ceiling}"), values: vec![("closure", format!("fn() -> Fn() -> Void{ceiling} {{ let c: Fn() -> Void{ceiling} = {closure} }}"))] });
    }
    types
}

struct Program {
    /// The type, the value, the form, and what the program is around it.
    row: String,
    place: &'static str,
    source: String,
}

/// A way to come by a value.
struct Form {
    name: &'static str,
    /// Declarations it needs.
    needs: String,
    /// What is written before the statement the value goes into, and after it.
    first: String,
    after: String,
    expr: String,
}

/// Every way to come by a value of `ty`, given one that says it by itself.
fn forms(ty: &str, value: &str) -> Vec<Form> {
    // What a function or a closure of its own gives back, a value of a generic
    // type only being there inside the function around it.
    let generic = ty.contains("<P>");
    let make = format!("let make: Fn() -> {ty} = fn() -> {ty} {{ let b: {ty} = {value} }}\n");
    let maybe = format!("let maybe: Fn() -> Result<{ty}, Str> = fn() -> Result<{ty}, Str> {{\n    let b: {ty} = {value}\n    let r: Result<{ty}, Str> = Ok(b)\n}}\n");
    let make_fn = if generic { String::new() } else { format!("fn make() returns {ty} {{ let b: {ty} = {value} }}\n") };
    let maybe_fn = if generic { String::new() } else { format!("fn maybe() returns Result<{ty}, Str> {{\n    let b: {ty} = {value}\n    let r: Result<{ty}, Str> = Ok(b)\n}}\n") };
    let side = "let side: Side = Side::Left\n";
    let mut forms = vec![
        ("itself", String::new(), String::new(), value.to_string()),
        ("name", String::new(), format!("let b: {ty} = {value}\n"), "b".to_string()),
        ("second_name", String::new(), format!("let a: {ty} = {value}\nlet b: {ty} = a\n"), "b".to_string()),
        ("closure_call", String::new(), make.clone(), "make()".to_string()),
        ("closure_try", String::new(), maybe.clone(), "maybe()?".to_string()),
        ("closure_match", String::new(), format!("{maybe}{make}"), "match maybe() { Ok(x) => x, Err(why) => make() }".to_string()),
        ("side_match", String::new(), format!("{make}{side}"), "match side { Left => make(), Right => make() }".to_string()),
        ("side_match_itself", String::new(), side.to_string(), format!("match side {{ Left => {value}, Right => {value} }}")),
    ];
    if !generic {
        forms.push(("call", make_fn.clone(), String::new(), "make()".to_string()));
        forms.push(("try", maybe_fn.clone(), String::new(), "maybe()?".to_string()));
        forms.push(("match", format!("{maybe_fn}{make_fn}"), String::new(), "match maybe() { Ok(x) => x, Err(why) => make() }".to_string()));
    }
    if ty.starts_with("Result<") {
        let named = format!("let r: {ty} = {value}\n");
        forms.push(("rewrapped", String::new(), named.clone(), "match r { Ok(x) => Ok(x), Err(why) => Err(why) }".to_string()));
        forms.push(("no_ok", String::new(), named.clone(), "match r { Ok(x) => Err(\"no\"), Err(why) => Err(why) }".to_string()));
        forms.push(("other_err", String::new(), named, "match r { Ok(x) => Ok(x), Err(why) => Err(\"other\") }".to_string()));
    }
    // What a pattern took out of a variant, and of an `Err`.
    if !generic {
        forms.push((
            "pattern",
            format!("enum Carrier {{ One({ty}), Not }}\n{make_fn}"),
            format!("let carried: Carrier = Carrier::One({value})\n"),
            "match carried { One(x) => x, Not => make() }".to_string(),
        ));
    }
    if ty == "Str" {
        forms.push(("message", String::new(), format!("let r: Result<DnaFile, Str> = Err({value})\n"), "match r { Ok(x) => \"none\", Err(why) => why }".to_string()));
    }
    let mut forms: Vec<Form> = forms.into_iter().map(|(name, needs, first, expr)| Form { name, needs, first, after: String::new(), expr }).collect();
    // The names a statement can stand inside of.
    let mut inside = |name, first: String, after: String, expr: &str| forms.push(Form { name, needs: String::new(), first, after, expr: expr.to_string() });
    inside("closure_parameter", format!("let act: Fn({ty}) -> Void = fn(p: {ty}) -> Void {{\n"), format!("}}\nlet acted: Void = act({value})\n"), "p");
    inside("list_item", format!("let item: {ty} = {value}\nfor each in [item] {{\n"), "}\n".to_string(), "each");
    if matches!(ty, "Str" | "File" | "DnaFile") {
        inside("stored_file", "for each in files of hot {\n".to_string(), "}\n".to_string(), "each");
    }
    forms
}

/// Every place a value of `ty` can go: as (place, declarations it needs, the
/// statement).
fn places(ty: &str, value: &str) -> Vec<(&'static str, String, String)> {
    let mut places = vec![
        ("let", String::new(), format!("let v: {ty} = {value}\n")),
        ("ok", String::new(), format!("let v: Result<{ty}, Str> = Ok({value})\n")),
        ("closure_argument", String::new(), format!("let take: Fn({ty}) -> Void = fn(v: {ty}) -> Void {{ }}\nlet done: Void = take({value})\n")),
        ("closure_return", String::new(), format!("let give: Fn() -> {ty} = fn() -> {ty} {{ let v: {ty} = {value} }}\n")),
        ("closure_return_ok", String::new(), format!("let give: Fn() -> Result<{ty}, Str> = fn() -> Result<{ty}, Str> {{ let v: Result<{ty}, Str> = Ok({value}) }}\n")),
        ("arm", String::new(), format!("let which: Side = Side::Right\nlet v: {ty} = match which {{ Left => {value}, Right => {value} }}\n")),
    ];
    if !ty.contains("<P>") {
        places.push(("payload", format!("enum Full {{ With({ty}), Empty }}\n"), format!("let v: Full = Full::With({value})\n")));
        places.push(("argument", format!("fn take(v: {ty}) returns Void {{ }}\n"), format!("let done: Void = take({value})\n")));
    }
    if ty.starts_with("Result<") {
        places.push(("matched", String::new(), format!("let v: Void = match {value} {{ Ok(x) => quiet(), Err(why) => quiet() }}\n")));
    }
    places
}

fn programs() -> Vec<Program> {
    let mut programs = Vec::new();
    for Type { ty, values } in types() {
        let generic = ty.contains("<P>");
        for (kind, value) in values {
            let mut add = |form: &str, inside_of: &str, place, needs: String, text: String| {
                programs.push(Program { row: format!("{ty} | {kind} | {form} | {inside_of}"), place, source: format!("{PRELUDE}{needs}{text}") });
            };
            let indented = |body: &str| body.lines().map(|line| format!("    {line}\n")).collect::<String>();
            let whole = "    let whole: Result<Str, Str> = Ok(\"done\")\n";
            for Form { name: form, needs, first, after, expr } in forms(&ty, &value) {
                for (place, place_needs, statement) in places(&ty, &expr) {
                    let body = format!("{first}{statement}{after}");
                    let inside = indented(&body);
                    let around: Vec<(&str, String)> = if generic {
                        let calls = "let one: Result<Str, Str> = run(noisy)\nlet other: Result<Str, Str> = run(reads)\n";
                        vec![("generic", format!("fn run<P>(q: Pool<P>) returns Result<Str, Str> {{\n{inside}{whole}}}\n{calls}"))]
                    } else {
                        vec![
                            ("top", body.clone()),
                            ("function", format!("fn run() returns Result<Str, Str> {{\n{inside}{whole}}}\nlet ran: Result<Str, Str> = run()\n")),
                            ("closure", format!("let run: Fn() -> Result<Str, Str> = fn() -> Result<Str, Str> {{\n{inside}{whole}}}\nlet ran: Result<Str, Str> = run()\n")),
                            ("test", format!("test \"t\" {{\n{inside}}}\n")),
                        ]
                    };
                    for (inside_of, text) in around {
                        // Where it is makes a difference to few of them.
                        let here = match inside_of {
                            "function" | "generic" => true,
                            "test" => matches!(form, "itself" | "name" | "call" | "closure_call" | "pattern"),
                            _ => form == "itself",
                        };
                        if here {
                            add(form, inside_of, place, format!("{needs}{place_needs}"), text);
                        }
                    }
                }
                // What a function gives back, by itself and as its `Ok`.
                if after.is_empty() {
                    for (place, returns, last) in [("return", ty.clone(), expr.clone()), ("return_ok", format!("Result<{ty}, Str>"), format!("Ok({expr})"))] {
                        let inside = indented(&format!("{first}let v: {returns} = {last}\n"));
                        let (inside_of, text) = if generic {
                            let gives = |profile: &str| returns.replace("<P>", &format!("<{profile}>"));
                            ("generic", format!("fn run<P>(q: Pool<P>) returns {returns} {{\n{inside}}}\nlet one: {} = run(noisy)\nlet other: {} = run(reads)\n", gives("Illumina"), gives("Nanopore")))
                        } else {
                            ("function", format!("fn run() returns {returns} {{\n{inside}}}\nlet ran: {returns} = run()\n"))
                        };
                        add(form, inside_of, place, needs.clone(), text);
                    }
                }
            }
            // What a function was passed.
            for (place, needs, statement) in places(&ty, "p").into_iter().filter(|_| !generic) {
                add("parameter", "function", place, needs, format!("fn run(p: {ty}) returns Result<Str, Str> {{\n{}{whole}}}\nlet ran: Result<Str, Str> = run({value})\n", indented(&statement)));
            }
        }
    }
    programs
}

/// `check` of each program, in order, a few at a time.
fn each<T: Send>(programs: &[Program], check: impl Fn(&Program) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4)).min(std::env::var("RUST_TEST_THREADS").ok().and_then(|n| n.parse().ok()).unwrap_or(4));
    let check = &check;
    std::thread::scope(|scope| {
        let parts: Vec<_> = programs.chunks(programs.len().div_ceil(threads)).map(|part| scope.spawn(move || part.iter().map(check).collect::<Vec<T>>())).collect();
        parts.into_iter().flat_map(|part| part.join().unwrap()).collect()
    })
}

fn errors(source: &str) -> Vec<String> {
    check_source(source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| format!("{}: {}", d.code, d.message)).collect()
}

/// Rows and places, one after another as in the file.
type Accepted = BTreeSet<(String, String)>;

fn read(text: &str) -> Accepted {
    let rows = text.lines().filter(|line| !line.is_empty() && !line.starts_with('#'));
    rows.flat_map(|line| {
        let (row, places) = line.split_once(": ").unwrap_or_else(|| panic!("{line}"));
        places.split(' ').map(|place| (row.to_string(), place.to_string()))
    })
    .collect()
}

fn write(accepted: &Accepted) -> String {
    let mut rows: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    accepted.iter().for_each(|(row, place)| rows.entry(row).or_default().push(place));
    rows.iter().map(|(row, places)| format!("{row}: {}\n", places.join(" "))).collect()
}

#[test]
fn every_form_of_a_value_that_was_accepted_still_is() {
    let programs = programs();
    let written: Accepted = programs.iter().map(|p| (p.row.clone(), p.place.to_string())).collect();
    assert_eq!(written.len(), programs.len(), "two programs share a name");
    let recorded = read(&std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance/1.0/values.txt")).unwrap());
    let dir = std::env::var_os("NSL_FORMS_DIR");
    let mut accepted = Accepted::new();
    let mut refused = Vec::new();
    let found = each(&programs, |program| errors(&program.source));
    for (i, (Program { row, place, source }, errors)) in programs.iter().zip(found).enumerate() {
        let name = (row.clone(), place.to_string());
        if recorded.contains(&name) && !errors.is_empty() {
            refused.push(format!("{row}: {place}: {}", errors[0]));
        }
        if errors.is_empty() {
            accepted.insert(name);
        }
        if let Some(dir) = &dir {
            std::fs::write(Path::new(dir).join(format!("{i:05}.nsl")), format!("// {row}: {place}\n{source}")).unwrap();
        }
    }
    if let Some(dir) = &dir {
        std::fs::write(Path::new(dir).join("accepted.txt"), write(&accepted)).unwrap();
    }
    eprintln!("{} programs, {} accepted, {} recorded", programs.len(), accepted.len(), recorded.len());
    let gone: Vec<_> = recorded.difference(&written).collect();
    assert!(gone.is_empty(), "recorded, and written no more: {gone:?}");
    assert!(refused.is_empty(), "{} programs that were accepted are refused:\n{}", refused.len(), refused.join("\n"));
}

/// What is accepted runs without the interpreter meeting a value it did not
/// expect.
#[test]
fn every_accepted_form_runs() {
    let dir = std::env::temp_dir().join(format!("nucle_forms_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let spare = NucleOS::new(4);
    let mut ran = 0;
    for Program { row, place, source } in programs().into_iter().step_by(7) {
        let Ok(mut plan) = compile(&source) else { continue };
        let mut os = NucleOS::new(1);
        os.primers = spare.primers.clone();
        let _ = execute_program(&mut os, &mut plan, &dir);
        let trace = take_run_trace();
        assert!(trace.faults.is_empty(), "{row}: {place}: {:?}\n{source}", trace.faults);
        ran += 1;
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(ran > 100, "only {ran} programs ran");
}

/// Any value under the type of any other, in every place it can go: refused, or
/// what runs meets no value it did not expect. The checker of effects goes by
/// what a type says, so a name that holds something else is a way past it.
#[test]
fn a_value_under_the_type_of_another_is_refused_or_does_no_harm() {
    let dir = std::env::temp_dir().join(format!("nucle_mistaken_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    // What comes out is put to use, beside functions with the names it gets.
    let uses = |ty: &str| match ty {
        "Str" | "File" => "let u: Void = says(x)".to_string(),
        "Job" => "let u: Void = match x { Named(quiet) => says(quiet), Kept(r) => quiet(), Idle => quiet() }".to_string(),
        "Task" => "let u: Void = match x { Free(wipes) => wipes(), Held(wipes) => wipes(), Wipe(wipes) => wipes(), None => quiet() }".to_string(),
        "Side" => "let u: Void = match x { Left => quiet(), Right => quiet() }".to_string(),
        ty if ty.starts_with("Fn() -> Void") => "let u: Void = x()".to_string(),
        ty if ty.starts_with("Result<Fn() -> Void") => "let u: Void = match x { Ok(wipes) => wipes(), Err(why) => says(why) }".to_string(),
        ty if ty.starts_with("Result<") => "let u: Void = match x { Ok(f) => quiet(), Err(why) => says(why) }".to_string(),
        _ => String::new(),
    };
    let own = "fn wipes() returns Void { delete \"a.txt\" from hot confirm physical_key }\nfn says(s: Str) returns Void { }\nstore \"a.txt\" into hot\n";
    let types: Vec<Type> = types().into_iter().filter(|t| !t.ty.contains("<P>")).collect();
    let mut programs = Vec::new();
    for Type { ty, .. } in &types {
        let uses = uses(ty);
        for (kind, value) in types.iter().filter(|other| other.ty != *ty).flat_map(|other| &other.values) {
            let mut add = |place, needs: String, body: String| programs.push(Program { row: format!("{ty} given {kind}: {value}"), place, source: format!("{PRELUDE}{own}{needs}{body}") });
            add("let", String::new(), format!("let x: {ty} = {value}\n{uses}\n"));
            add("name", String::new(), format!("fn run() returns Void {{\n    let a: {ty} = {value}\n    let x: {ty} = a\n    {uses}\n}}\nlet ran: Void = run()\n"));
            add("return", String::new(), format!("fn gives() returns {ty} {{\n    let k: {ty} = {value}\n}}\nlet x: {ty} = gives()\n{uses}\n"));
            add("closure_return", String::new(), format!("let gives: Fn() -> {ty} = fn() -> {ty} {{\n    let k: {ty} = {value}\n}}\nlet x: {ty} = gives()\n{uses}\n"));
            add("argument", format!("fn take(x: {ty}) returns Void {{\n    {uses}\n}}\n"), format!("let done: Void = take({value})\n"));
            add("payload", format!("enum Full {{ With({ty}), Empty }}\nfn take(x: {ty}) returns Void {{\n    {uses}\n}}\n"), format!("let v: Full = Full::With({value})\nlet u: Void = match v {{ With(x) => take(x), Empty => quiet() }}\n"));
            add("ok", format!("fn take(x: {ty}) returns Void {{\n    {uses}\n}}\n"), format!("let v: Result<{ty}, Str> = Ok({value})\nlet u: Void = match v {{ Ok(x) => take(x), Err(why) => quiet() }}\n"));
            add("arm", String::new(), format!("let side: Side = Side::Left\nlet x: {ty} = match side {{ Left => {value}, Right => {value} }}\n{uses}\n"));
        }
    }
    let spare = NucleOS::new(1);
    let found = each(&programs, |Program { row, place, source }| {
        let mut plan = compile(source).ok()?;
        let mut os = NucleOS::new(1);
        os.primers = spare.primers.clone();
        let _ = execute_program(&mut os, &mut plan, &dir);
        let trace = take_run_trace();
        // Some mismatches are warnings, as 1.0 took them, and leave nothing to
        // go wrong: a value for a `Void` parameter, which is lost, and a name
        // for what `retrieve` gives or for a pool of another profile, which
        // then stands for nothing, so that no program can use it.
        let warned = plan.type_report.diagnostics.iter().any(|d| match d.code.as_str() {
            "E-ARG-TYPE-MISMATCH" => place == &"argument" && row.starts_with("Void "),
            "E-BINDING-TYPE-MISMATCH" => place == &"let" && trace.faults.len() == 1,
            _ => false,
        });
        let summary = nucle_lang::effects::effect_summary(&plan.program);
        let deletes = |effect| effect == nucle_lang::Effect::Destructive;
        let unreported = trace.effects.iter().any(|seen| deletes(seen.effect) && !deletes(summary.declarations[seen.declaration].effect));
        Some((unreported || !warned && !trace.faults.is_empty()).then(|| format!("{row}, {place}: {:?}", trace.faults)))
    });
    let _ = std::fs::remove_dir_all(&dir);
    let accepted = found.iter().flatten().count();
    let harm: Vec<&String> = found.iter().flatten().flatten().collect();
    eprintln!("{} programs, {accepted} accepted, {} met a value they did not expect", programs.len(), harm.len());
    assert!(harm.is_empty(), "{}", harm.iter().map(|line| line.as_str()).collect::<Vec<_>>().join("\n"));
}
