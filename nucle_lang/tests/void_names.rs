//! What a name of type `Void` stands for in a `store`, a `delete` and wherever
//! else a file or a pool is named.
//!
//! A `Void` carries nothing, and NucleScript 1.0 took any value for one all the
//! same: the run went on with the value, so that a file or a pool passed for a
//! `Void` was the one that `store x into y` meant. It still is. There is a
//! program here for every place a `Void` can stand, everything that can be put
//! there and every use of it. `conformance/1.0/void.txt` has what a run of each
//! did in the v0.1.98 release, for those that it ran to the end: a run has to do
//! the same, and the checker has to say so beforehand.
//!
//! `NSL_FORMS_DIR` writes the programs to a folder, to run them with another
//! release.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, compile_for_simulation, execute_program, take_run_trace, SimulationStep};
use nucle_vfs::syscall::NucleOS;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// `cold` is a pool, a file on the disk and a file in `hot`, and in every
/// program a `Void` too. `note` is no pool, for a `let`, which cannot take the
/// name of one at the top level, and `noisy` one that is simulated.
const PRELUDE: &str = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Twist }
strand tag: Strand = \"TGATACATAGCATACGCAGCGTGCTCATACACATCAGCGACGATGTGTGCTCTATGCTGAGAGACATACGACATAGCGTCACACTCATACAGTGCGTCGCACTATCGTATGCTCAGATGCGTATGACGCTATGATGTGCGAGCAGTGCGTATGATACGCA\"
enum Side { Left, Right }
enum Carry { Has(Void), Not }
let noisy: Pool<Nanopore> = simulate hot under Nanopore
fn quiet() returns Void { }
fn same_pool(p: Pool<Illumina>) returns Pool<Illumina> {
    let q: Pool<Illumina> = p
}
fn kept() returns Result<DnaFile, Str> {
    let r: Result<DnaFile, Str> = store \"a.txt\" into hot
}
store \"a.txt\" into hot
store \"b.txt\" into hot
store \"cold\" into hot
store \"note\" into hot
store \"b.txt\" into cold
";

/// The files the prelude leaves in `hot`, in order.
const IN_HOT: [&str; 4] = ["a.txt", "b.txt", "cold", "note"];

/// What is put where a `Void` stands.
const VALUES: [(&str, &str); 18] = [
    ("file", "\"b.txt\""),
    ("pool", "hot"),
    ("own", "cold"),
    ("simulated", "noisy"),
    ("simulating", "simulate hot under Illumina"),
    ("voted", "consensus_vote(noisy, coverage: 10x)"),
    ("called", "same_pool(hot)"),
    ("strand", "tag"),
    ("enum", "Side::Left"),
    ("result", "kept()"),
    ("ok", "Ok(\"b.txt\")"),
    ("closure", "fn() -> Void { delete \"a.txt\" from hot confirm physical_key }"),
    ("nothing", "quiet()"),
    ("retrieved", "retrieve from hot"),
    ("undeclared", "typo"),
    ("number", "3"),
    ("condition", "3 > 2"),
    ("variant", "Carry::Has(quiet())"),
];

/// Where: a `Void` called `cold`, that `USE` is in sight of. `f` is called with
/// the value.
const PLACES: [(&str, &str); 20] = [
    ("parameter", "fn f(cold: Void) returns Void {\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("closure_parameter", "let f: Fn(Void) -> Void = fn(cold: Void) -> Void {\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("second_name", "fn f(x: Void) returns Void {\nlet cold: Void = x\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("let", "fn f() returns Void {\nlet cold: Void = VALUE\nUSE\n}\nlet done: Void = f()\n"),
    ("let_at_top", "let cold: Void = VALUE\nUSE\n"),
    ("passed_on", "fn g(cold: Void) returns Void {\nUSE\n}\nfn f(x: Void) returns Void { let d: Void = g(x) }\nlet done: Void = f(VALUE)\n"),
    ("to_a_closure", "fn f(x: Void, k: Fn(Void) -> Void) returns Void { let d: Void = k(x) }\nlet done: Void = f(VALUE, fn(cold: Void) -> Void {\nUSE\n})\n"),
    ("captured", "fn f(cold: Void) returns Void {\nlet k: Fn() -> Void = fn() -> Void {\nUSE\n}\nlet d: Void = k()\n}\nlet done: Void = f(VALUE)\n"),
    ("payload", "fn g(cold: Void) returns Void {\nUSE\n}\nfn f(x: Void) returns Void {\nlet c: Carry = Carry::Has(x)\nlet d: Void = match c { Has(v) => g(v), Not => quiet() }\n}\nlet done: Void = f(VALUE)\n"),
    ("payload_made", "fn g(cold: Void) returns Void {\nUSE\n}\nlet c: Carry = Carry::Has(VALUE)\nlet done: Void = match c { Has(v) => g(v), Not => quiet() }\n"),
    ("ok", "fn g(cold: Void) returns Void {\nUSE\n}\nfn f(x: Void) returns Void {\nlet r: Result<Void, Str> = Ok(x)\nlet d: Void = match r { Ok(v) => g(v), Err(why) => quiet() }\n}\nlet done: Void = f(VALUE)\n"),
    ("ok_made", "fn g(cold: Void) returns Void {\nUSE\n}\nlet r: Result<Void, Str> = Ok(VALUE)\nlet done: Void = match r { Ok(v) => g(v), Err(why) => quiet() }\n"),
    ("tried", "fn f(x: Void) returns Result<Void, Str> {\nlet r: Result<Void, Str> = Ok(x)\nlet cold: Void = r?\nUSE\nlet end: Result<Void, Str> = Ok(quiet())\n}\nlet done: Result<Void, Str> = f(VALUE)\n"),
    ("renamed", "fn g(cold: Void) returns Void {\nUSE\n}\nfn f(x: Void) returns Void {\nlet y: Void = x\nlet d: Void = g(y)\n}\nlet done: Void = f(VALUE)\n"),
    ("bound", "fn g(cold: Void) returns Void {\nUSE\n}\nfn f() returns Void {\nlet y: Void = VALUE\nlet d: Void = g(y)\n}\nlet done: Void = f()\n"),
    ("bound_at_top", "fn g(cold: Void) returns Void {\nUSE\n}\nlet y: Void = VALUE\nlet done: Void = g(y)\n"),
    ("returned", "fn same(x: Void) returns Void { let y: Void = x }\nfn f(x: Void) returns Void {\nlet cold: Void = same(x)\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("returned_ok", "fn same(x: Void) returns Result<Void, Str> { let y: Result<Void, Str> = Ok(x) }\nfn f(x: Void) returns Void {\nlet cold: Void = match same(x) { Ok(v) => v, Err(why) => quiet() }\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("arm", "fn f(x: Void) returns Void {\nlet cold: Void = match Side::Left { Left => x, Right => x }\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("arm_binding", "fn f(x: Void) returns Void {\nlet c: Carry = Carry::Has(x)\nARM\n}\nlet done: Void = f(VALUE)\n"),
];

/// How a program uses `cold`, and as what: a file, a pool or both.
const USES: [(&str, &str, &str); 21] = [
    ("nothing", "", ""),
    ("store_file", "f", "store cold into hot"),
    ("store_pool", "p", "store \"c.txt\" into cold"),
    ("store_both", "fp", "store cold into cold"),
    ("simulate_file", "f", "simulate store cold into hot { coverage: 10x }"),
    ("simulate_pool", "p", "simulate store \"c.txt\" into cold { coverage: 10x }"),
    ("delete_file", "f", "delete cold from hot confirm physical_key"),
    ("delete_pool", "p", "delete \"b.txt\" from cold confirm physical_key"),
    ("delete_both", "fp", "delete cold from cold confirm physical_key"),
    ("files_deleted", "p", "for g in files of cold { delete g from cold confirm physical_key }"),
    ("files_copied", "p", "for g in files of hot { store g into cold }"),
    ("pipeline", "p", "pipeline once { encode \"c.txt\" using Ternary, store into cold, verify roundtrip }"),
    ("retrieve", "p", "retrieve from cold"),
    ("let_store_file", "f", "let r: Result<DnaFile, Str> = store cold into hot"),
    ("let_store_pool", "p", "let r: Result<DnaFile, Str> = store \"c.txt\" into cold"),
    ("let_delete_file", "f", "let r: Result<Void, Str> = delete cold from hot confirm physical_key"),
    ("let_delete_pool", "p", "let r: Result<Void, Str> = delete \"b.txt\" from cold confirm physical_key"),
    ("let_retrieve", "p", "let r: Void = retrieve from cold"),
    ("synthesise", "p", "let r: Pool<Twist> = synthesise cold via Twist confirm hardware"),
    ("sequence", "p", "let r: Pool<Illumina> = sequence cold via Illumina confirm hardware"),
    ("simulate", "p", "let r: Pool<Illumina> = simulate cold under Illumina"),
];

struct Program {
    /// Value, use and place, as in the record.
    value: &'static str,
    usage: &'static str,
    place: String,
    /// The `Void`: `cold`, `note` or `noisy`.
    name: &'static str,
    /// What it is used as.
    role: &'static str,
    source: String,
    /// The line it is used in.
    line: usize,
}

impl Program {
    fn row(&self) -> String {
        format!("{} | {} | {}", self.value, self.usage, self.place)
    }

    /// Whether what was put there gets to the name. A function that returns
    /// `Void` gives nothing back, whatever its last `let` holds.
    fn arrives(&self) -> bool {
        !self.place.starts_with("returned") || self.place.starts_with("returned_ok")
    }

    /// What the name means as a file: the one that was passed, or its own.
    fn file(&self) -> &'static str {
        if self.value == "file" && self.arrives() { "b.txt" } else { self.name }
    }

    /// And as a pool.
    fn pool(&self) -> &'static str {
        match self.value {
            "pool" | "called" if self.arrives() => "hot",
            "own" if self.arrives() => "cold",
            _ => self.name,
        }
    }

    /// What a run does, which hangs on nothing else about the place. `None` if
    /// it fails, for a file that is not there or a pool that holds none.
    fn does(&self) -> Option<Vec<String>> {
        let (file, pool) = (self.file(), self.pool());
        let in_pool: &[&str] = match pool {
            "hot" => &IN_HOT,
            "cold" => &["b.txt"],
            _ => &[],
        };
        let mut does = made_for(self.value);
        if self.role == "p" && !matches!(pool, "hot" | "cold") && !matches!(self.usage, "nothing" | "files_deleted" | "retrieve" | "let_retrieve" | "synthesise" | "sequence" | "simulate") {
            // It is an `Err` where that is a value.
            return self.usage.starts_with("let_").then_some(does);
        }
        does.extend(match self.usage.trim_start_matches("let_") {
            // No store and no delete: `asks` has what these ask for.
            "nothing" | "synthesise" | "sequence" | "simulate" => vec![],
            "store_file" | "simulate_file" => vec![format!("store hot/{file}")],
            "store_pool" | "simulate_pool" | "pipeline" => vec![format!("store {pool}/c.txt")],
            "store_both" => vec![format!("store {pool}/{file}")],
            "delete_file" => vec![format!("delete hot/{file}")],
            "delete_pool" => vec![format!("delete {pool}/b.txt")],
            "delete_both" => vec![format!("delete {pool}/{}", in_pool.contains(&file).then_some(file)?)],
            "files_deleted" => in_pool.iter().map(|file| format!("delete {pool}/{file}")).collect(),
            "files_copied" => IN_HOT.iter().map(|file| format!("store {pool}/{file}")).collect(),
            "retrieve" => vec![format!("retrieve {pool}")],
            other => unreachable!("{other}"),
        });
        Some(does)
    }

    /// What the plan has, which shows an operation whether or not it will work.
    fn plans(&self) -> Option<Vec<String>> {
        let mut plans = self.does()?;
        match (self.pool(), self.usage) {
            ("hot" | "cold", _) => {}
            (pool, "let_store_pool") => plans.push(format!("store {pool}/c.txt")),
            (pool, "let_delete_pool") => plans.push(format!("delete {pool}/b.txt")),
            _ => {}
        }
        Some(plans)
    }

    /// The pool that an order or a sequencing is of.
    fn asks(&self) -> Vec<&'static str> {
        if matches!(self.usage, "synthesise" | "sequence") { vec![self.pool()] } else { Vec::new() }
    }

    /// Why 1.0 did something else, where a later version was right to change it.
    fn changed_since(&self) -> Option<&'static str> {
        let place = self.place.trim_end_matches("_noisy").trim_end_matches("_note");
        match () {
            _ if self.value == "closure" => Some("a closure for a `Void` is refused: it could be called under another type"),
            _ if self.usage == "pipeline" => Some("a pipeline in a function runs"),
            _ if place == "ok_made" || place == "payload_made" || matches!(place, "bound_at_top" | "let_at_top") && matches!(self.value, "called" | "retrieved") || place == "let_at_top" && self.usage == "let_retrieve" => {
                Some("a `let` at the top level is evaluated whatever its type")
            }
            _ if place == "let_at_top" && matches!(self.usage, "store_pool" | "simulate_pool") => Some("a store into a simulated pool fails, and was passed over at the top level"),
            _ => None,
        }
    }
}

/// What is stored or retrieved to make a value.
fn made_for(value: &str) -> Vec<String> {
    match value {
        "result" => vec!["store hot/a.txt".into()],
        "retrieved" => vec!["retrieve hot".into()],
        _ => Vec::new(),
    }
}

fn programs() -> Vec<Program> {
    let mut programs = Vec::new();
    for (place, template) in PLACES {
        for name in ["cold", "note", "noisy"] {
            // Only a `let` needs another name than a pool's.
            if name == "note" && !template.contains("let cold") {
                continue;
            }
            for (value, given) in VALUES {
                for (usage, role, text) in USES {
                    if name == "note" && role == "fp" || name == "noisy" && role != "p" {
                        continue;
                    }
                    // An arm is an expression, so a use in one is one that is a
                    // value.
                    let filled = if template.contains("ARM") {
                        let Some((ty, value)) = text.strip_prefix("let r: ").and_then(|binding| binding.split_once(" = ")) else { continue };
                        let other = match ty {
                            "Void" => "quiet()",
                            "Pool<Twist>" => "simulate hot under Twist",
                            "Pool<Illumina>" => "simulate hot under Illumina",
                            _ => "Err(\"no\")",
                        };
                        template.replace("ARM", &format!("let r: {ty} = match c {{ Has(cold) => {value}, Not => {other} }}"))
                    } else {
                        template.replace("USE", text)
                    };
                    let used = filled.lines().position(|line| line.contains("Has(cold)") || !text.is_empty() && line.contains(text));
                    let filled = filled.replace("cold", name).replace("VALUE", given);
                    let line = PRELUDE.lines().count() + 1 + used.unwrap_or(0);
                    let place = if name == "cold" { place.to_string() } else { format!("{place}_{name}") };
                    programs.push(Program { value, usage, place, name, role, source: format!("{PRELUDE}{filled}"), line });
                }
            }
        }
    }
    programs
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_void_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in ["a.txt", "b.txt", "c.txt", "cold", "note"] {
        std::fs::write(dir.join(file), format!("the contents of {file}")).unwrap();
    }
    dir
}

/// What the steps of a run say it did, after the prelude's stores.
fn did(steps: &[String]) -> Vec<String> {
    let word = |step: &str, before: &str, after: char| step.split_once(before).and_then(|(_, rest)| rest.split_once(after)).map(|(word, _)| word.to_string());
    let of = |step: &String| {
        word(step, "Stored '", '\'')
            .map(|file| format!("store {file}"))
            .or_else(|| word(step, "removed '", '\'').or_else(|| word(step, "removed the simulated '", '\'')).map(|file| format!("delete {file}")))
            .or_else(|| word(step, "retrieve from ", ' ').map(|pool| format!("retrieve {pool}")))
    };
    steps.iter().filter_map(of).skip(IN_HOT.len() + 1).collect()
}

/// Writes the programs to `NSL_FORMS_DIR`, each under its row in the record, to
/// run them with another release.
fn write_out<'a>(table: &str, programs: impl Iterator<Item = (String, &'a String)>) {
    let Some(dir) = std::env::var_os("NSL_FORMS_DIR") else { return };
    for (i, (row, source)) in programs.enumerate() {
        std::fs::write(Path::new(&dir).join(format!("{table}{i:05}.nsl")), format!("// {row}\n{source}")).unwrap();
    }
}

/// `conformance/1.0/void.txt`: a value, a use, what a run did, and the places
/// where it did that.
fn recorded() -> Vec<(String, Vec<String>)> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance/1.0/void.txt")).unwrap();
    let rows = text.lines().filter(|line| !line.is_empty() && !line.starts_with('#'));
    rows.flat_map(|line| {
        let (row, places) = line.split_once(": ").unwrap_or_else(|| panic!("{line}"));
        let (of, does) = row.rsplit_once(" | ").unwrap();
        let does: Vec<String> = if does == "nothing" { Vec::new() } else { does.split(", ").map(str::to_string).collect() };
        places.split(' ').map(|place| (format!("{of} | {place}"), does.clone())).collect::<Vec<_>>()
    })
    .collect()
}

/// A loop over files was followed with the pools empty, as they are when a run
/// keeps nothing. On one that is kept the guard stopped what the checker had let
/// through.
#[test]
fn what_a_void_is_given_in_a_loop_over_files_is_known() {
    let pools = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\npool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Twist }\n";
    let takes = "fn needs(p: Pool<Illumina>) returns Void { retrieve from p }\nfn passes(hot: Void) returns Void { let d: Void = needs(hot) }\nfn stores(x: Void) returns Void { store x into hot }\n";
    for (body, refused) in [
        ("for f in files of cold { let a: Void = passes(cold) }", true),
        ("for f in files of cold { let a: Void = passes(hot) }", false),
        ("for f in files of cold { for g in files of cold { let a: Void = passes(cold) } }", true),
        ("fn all(p: Pool<Twist>) returns Void { for f in files of p { let a: Void = passes(p) } }\nlet a: Void = all(cold)", true),
        ("store \"a.txt\" into cold\nfor f in files of cold { let a: Void = passes(cold) }", true),
        ("for f in files of cold { let a: Void = stores(f) }", false),
    ] {
        let source = format!("{pools}{takes}{body}\n");
        let found = check_source(&source);
        assert_eq!(found.ok, !refused, "{source}\n{:?}", found.diagnostics);
        if refused {
            assert!(found.diagnostics.iter().any(|d| d.code == "E-ARG-TYPE-MISMATCH" && d.message.contains("it is the pool 'cold', a Pool<Twist>")), "{:?}", found.diagnostics);
            continue;
        }
        let mut os = NucleOS::new(4);
        os.dna_write("cold/kept.txt", b"kept", 1).unwrap();
        execute_program(&mut os, &mut compile(&source).unwrap(), Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert_eq!(take_run_trace().faults, Vec::<String>::new());
    }
}

#[test]
fn a_void_names_what_it_was_given_as_in_1_0() {
    let programs = programs();
    write_out("used", programs.iter().map(|program| (program.row(), &program.source)));
    let recorded: Vec<(String, Vec<String>)> = recorded().into_iter().filter(|(row, _)| !row.contains(" | as_")).collect();
    let ran_in_1_0: BTreeSet<&str> = recorded.iter().map(|(row, _)| row.as_str()).collect();
    let known: BTreeSet<String> = programs.iter().map(Program::row).collect();
    assert_eq!((known.len(), ran_in_1_0.len()), (programs.len(), recorded.len()));
    assert!(ran_in_1_0.iter().all(|row| known.contains(*row)));
    // What each means does not hang on the place, and was so in 1.0.
    for program in &programs {
        let Some((_, did)) = recorded.iter().find(|(row, _)| *row == program.row()) else { continue };
        assert!(program.changed_since().is_some() || program.does().as_ref() == Some(did), "{}: 1.0 did {did:?}, and it should be {:?}", program.row(), program.does());
    }

    let dir = scratch("table");
    let spare = NucleOS::new(4);
    let (mut accepted, mut wrong) = (0, Vec::new());
    for program in &programs {
        let row = program.row();
        let mut plan = match compile(&program.source) {
            Ok(plan) => plan,
            Err(_) => {
                if ran_in_1_0.contains(row.as_str()) && program.value != "closure" {
                    let errors: Vec<String> = check_source(&program.source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.message).collect();
                    wrong.push(format!("{row}: refused, and 1.0 ran it: {errors:?}"));
                }
                continue;
            }
        };
        accepted += 1;
        let mut os = NucleOS::new(2);
        os.primers = spare.primers.clone();
        let ran = execute_program(&mut os, &mut plan, &dir);
        let trace = take_run_trace();
        let (faults, asked) = (trace.faults, trace.asked.iter().map(|asked| asked.pool.as_str()).collect::<Vec<_>>());
        let does = program.does();
        let did = ran.as_ref().ok().map(|report| did(&report.steps));
        if did != does || !faults.is_empty() {
            wrong.push(format!("{row}: does {did:?} {faults:?}, and should {does:?}: {:?}", ran.err()));
            continue;
        }
        if asked != program.asks() {
            wrong.push(format!("{row}: asks for {asked:?}, and should for {:?}", program.asks()));
        }
        let Some(plans) = program.plans() else { continue };
        let steps = compile_for_simulation(&program.source).unwrap().steps;
        let planned: Vec<String> = steps
            .iter()
            .filter_map(|step| match step.operation() {
                SimulationStep::Store { file, pool, .. } => Some(format!("store {pool}/{file}")),
                SimulationStep::Delete { file, pool, .. } => Some(format!("delete {pool}/{}", file.rsplit('/').next().unwrap())),
                SimulationStep::Retrieve { pool, .. } => Some(format!("retrieve {pool}")),
                _ => None,
            })
            .skip(IN_HOT.len() + 1)
            .collect();
        let planned: Vec<String> = planned.into_iter().map(|step| step.replace("/hot/", "/")).collect();
        if planned != plans {
            wrong.push(format!("{row}: the plan has {planned:?}, and not {plans:?}"));
        }
        // The checker names the file and the pool.
        let warned = |code: &str| -> Vec<&str> { plan.type_report.diagnostics.iter().filter(|d| d.code == code && d.span.line == program.line).map(|d| d.message.as_str()).collect() };
        let (file, pool) = (program.file(), program.pool());
        let name = program.name;
        let of_the_file = if program.value == "file" && program.arrives() { format!("'{name}' is a Void, and this means the file that is passed for it, \"{file}\"") } else { format!("'{name}' is a Void that no file is passed for, so this means the file called \"{name}\"") };
        let of_the_pool = match name {
            _ if matches!(program.value, "pool" | "own" | "called") && program.arrives() => format!("this means the pool that is passed for it, '{pool}'"),
            "noisy" | "note" => format!("is a Void here that no pool is passed for, so this means the simulated pool '{name}', which holds no files"),
            _ => "is a Void here that no pool is passed for, so this means the pool 'cold' that the program declares".to_string(),
        };
        for (role, code, says) in [('f', "E-FILE-NAME-UNDECLARED", of_the_file), ('p', "E-POOL-NAME-VOID", of_the_pool)] {
            let found = warned(code);
            // A loop over a pool's files has a second statement in it.
            let statements = if program.role.contains(role) { 1 + usize::from(program.usage == "files_deleted") } else { 0 };
            // Which is not reached if the pool has none.
            let reached = if matches!(pool, "hot" | "cold") { statements } else { statements.min(1) };
            let right = found.len() == statements && found.iter().take(reached).all(|one| one.contains(&says));
            if !right {
                wrong.push(format!("{row}: {code} says {found:?}, and not {says}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("{} programs, {accepted} accepted, {} ran in 1.0", programs.len(), recorded.len());
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
}

/// Every `test` is followed for what it passes, and all of them together are
/// given no more work than a limit.
#[test]
fn many_tests_with_many_calls_are_checked_in_time() {
    let calls: String = (1..=20).map(|i| format!("fn f{i}(x: Void) returns Void {{ let a: Void = f{}(x) let b: Void = f{}(x) }}\n", i - 1, i - 1)).collect();
    let tests: String = (0..200).map(|i| format!("test \"t{i}\" {{ let a: Void = f20(\"b.txt\") }}\n")).collect();
    let source = format!("{PRELUDE}fn f0(note: Void) returns Void {{ store note into hot }}\n{calls}{tests}");
    let began = std::time::Instant::now();
    let found = check_source(&source).diagnostics;
    let took = began.elapsed();
    let warned: Vec<&str> = found.iter().filter(|d| d.code == "E-FILE-NAME-UNDECLARED").map(|d| d.message.as_str()).collect();
    assert!(matches!(&warned[..], [one] if one.contains("\"b.txt\", and perhaps others")), "{warned:?}");
    assert!(took.as_secs() < 20, "took {took:?}");
}

/// Where the calls pass different things, the warning names all of them.
#[test]
fn a_void_that_stands_for_several_things_is_named_with_all_of_them() {
    let warned = |source: &str| -> Vec<(usize, String)> {
        let found = check_source(&format!("{PRELUDE}{source}")).diagnostics;
        assert!(found.iter().all(|d| d.level == DiagnosticLevel::Warning), "{found:?}\n{source}");
        let at = PRELUDE.lines().count();
        found.into_iter().filter(|d| d.code == "E-FILE-NAME-UNDECLARED" || d.code == "E-POOL-NAME-VOID").map(|d| (d.span.line - at, d.message)).collect()
    };
    let deletes = "fn f(note: Void) returns Void { delete note from hot confirm physical_key }\n";
    let stores = "fn f(cold: Void) returns Void { store \"c.txt\" into cold }\n";
    let passes = "fn g(p: Pool<Illumina>) returns Void { }\nfn f(hot: Void) returns Void { let d: Void = g(hot) }\n";
    for (source, expected) in [
        (format!("{deletes}let a: Void = f(\"b.txt\")\nlet b: Void = f(\"a.txt\")\nlet c: Void = f(\"b.txt\")\n"), vec![(1, "a different file from call to call: \"b.txt\" and \"a.txt\"; give it the type File")]),
        (format!("{deletes}let a: Void = f(\"b.txt\")\nlet b: Void = f(quiet())\n"), vec![(1, "a different file from call to call: \"b.txt\" and the file called \"note\" where none is passed;")]),
        (format!("{stores}let a: Void = f(hot)\nlet b: Void = f(cold)\nlet c: Void = f(quiet())\n"), vec![(1, "a different pool from call to call: 'hot', 'cold' and the pool 'cold' that the program declares where none is passed;")]),
        // A file a pool holds, and one that only the run knows.
        (format!("{deletes}for g in files of hot {{ let d: Void = f(g) }}\n"), vec![(1, "a different file from call to call: 'a.txt', 'b.txt', 'cold' and 'note';")]),
        // Nobody calls it.
        (deletes.to_string(), vec![(1, "'note' is a Void, so this means the file that is passed for it, and the file called \"note\" if none is;")]),
        (stores.to_string(), vec![(1, "'cold' is a Void here, so this means the pool that is passed for it, and the pool 'cold' that the program declares if none is;")]),
        // A `test` does.
        (format!("{deletes}test \"t\" {{ let a: Void = f(\"b.txt\") }}\n"), vec![(1, "this means the file that is passed for it, \"b.txt\"")]),
        ("test \"t\" {\nfn g(cold: Void) returns Void { store \"c.txt\" into cold }\nlet a: Void = g(hot)\n}\n".to_string(), vec![(2, "this means the pool that is passed for it, 'hot'")]),
        // Both of one statement.
        ("fn f(note: Void, cold: Void) returns Void { store note into cold }\nlet a: Void = f(\"b.txt\", hot)\n".to_string(), vec![(1, "the file that is passed for it, \"b.txt\""), (1, "the pool that is passed for it, 'hot'")]),
        // Twelve files, of which ten are named.
        (format!("{deletes}{}", (1..=12).map(|i| format!("let a{i}: Void = f(\"{i}.txt\")\n")).collect::<String>()), vec![(1, "\"9.txt\", \"10.txt\" and 2 more; give")]),
        // More calls than the plan follows, all with the same file.
        (
            format!("fn f0(note: Void) returns Void {{ delete note from hot confirm physical_key }}\n{}let a: Void = f16(\"b.txt\")\n", (1..=16).map(|i| format!("fn f{i}(x: Void) returns Void {{ let a: Void = f{}(x) let b: Void = f{}(x) }}\n", i - 1, i - 1)).collect::<String>()),
            vec![(1, "'note' is a Void, and this means the file that is passed for it: \"b.txt\", and perhaps others, which only a run can tell;")],
        ),
        // An order can be of either pool, and one of them is in no function's
        // list of pools.
        (
            "fn f(hot: Void) returns Void { let s: Pool<Twist> = synthesise hot via Twist confirm hardware }\nlet a: Void = f(cold)\nlet b: Void = f(quiet())\n".to_string(),
            vec![(1, "a different pool from call to call: 'cold' and the pool 'hot' that the program declares where none is passed;")],
        ),
        (
            "fn f(hot: Void) returns Void { let r: Result<DnaFile, Str> = store \"c.txt\" into cold\nlet d: Void = match r { Ok(x) => g(cold), Err(e) => g(hot) } }\nfn g(hot: Void) returns Void { let s: Pool<Illumina> = sequence hot via Illumina confirm hardware }\nlet a: Void = f(hot)\n".to_string(),
            vec![(3, "a different pool from call to call: 'cold' and 'hot';")],
        ),
        // Passed on as a pool, from a function that nobody calls, and with what
        // is wanted each time.
        (passes.to_string(), vec![(2, "'hot' is a Void here, and this passes on what is passed for it, and a run stops where that is no Pool<Illumina>; give it the type Pool<Illumina>")]),
        (
            format!("{passes}let a: Void = f(hot)\nlet b: Void = f(simulate hot under Illumina)\nlet c: Void = f(quiet())\n"),
            vec![(2, "this passes on what is passed for it, from call to call the pool 'hot', a Pool<Illumina>, a simulated Pool<Illumina> and a pool that holds nothing where none is passed; give")],
        ),
        // Any other name says nothing.
        ("fn f(note: File, p: Pool<Illumina>) returns Void { store note into p }\nlet a: Void = f(\"b.txt\", hot)\n".to_string(), vec![]),
    ] {
        let found = warned(&source);
        assert_eq!(found.iter().map(|(line, _)| *line).collect::<Vec<_>>(), expected.iter().map(|(line, _)| *line).collect::<Vec<_>>(), "{found:?}\n{source}");
        assert!(found.iter().zip(&expected).all(|((_, message), (_, part))| message.contains(part)), "{found:?}\n{source}");
    }
}

/// A pool that is not declared went unmentioned where a `Void` is passed, as an
/// argument whose type nobody asks for: `f(synthesise typo ...)`.
#[test]
fn an_order_of_no_pool_is_warned_of_as_an_argument_for_a_void() {
    for (expr, says) in [
        ("synthesise typo via Twist confirm hardware", "synthesise source pool 'typo' is not declared"),
        ("sequence typo via Illumina confirm hardware", "sequence source pool 'typo' is not declared"),
        ("simulate typo under Illumina", "simulate source pool 'typo' is not declared"),
    ] {
        let source = format!("{PRELUDE}fn f(x: Void) returns Void {{ }}\nlet a: Void = f({expr})\n");
        let found = check_source(&source).diagnostics;
        assert!(found.iter().all(|d| d.level == DiagnosticLevel::Warning), "{found:?}");
        assert!(found.iter().any(|d| d.code == "E-POOL-UNDECLARED" && d.message.contains(says)), "{found:?}");
    }
}

/// `'hot' is an Illumina pool` says nothing of a `Void` called `hot`.
#[test]
fn the_error_rate_of_a_pool_is_not_that_of_a_void_with_its_name() {
    let found = check_source(&format!("{PRELUDE}fn f(hot: Void) returns Void {{ let s: Pool<Twist> = simulate hot under Twist }}\nlet a: Void = f(cold)\n")).diagnostics;
    assert!(!found.iter().any(|d| d.code == "E-SIMULATE-CLEANER"), "{found:?}");
}

/// What a `Void` is passed on as: the type of what takes it, what is done with it
/// there, and which of the names below 1.0 took for a pool of that type.
const TYPES: [(&str, &str, &str, &[&str]); 9] = [
    ("illumina", "Pool<Illumina>", "store \"c.txt\" into p", &["hot"]),
    ("twist", "Pool<Twist>", "store \"c.txt\" into p", &["cold"]),
    ("nanopore", "Pool<Nanopore>", "let v: Pool<Recovered> = consensus_vote(p, coverage: 10x)", &["noisy"]),
    ("recovered", "Pool<Recovered>", "", &[]),
    ("any", "Pool<P>", "store \"c.txt\" into p", &["hot", "cold", "noisy"]),
    ("reads", "", "", &["noisy"]),
    ("file", "File", "store p into hot", &[]),
    ("str", "Str", "store p into hot", &[]),
    ("strand", "Strand", "", &[]),
];

/// The names it has: of no pool, of two that are declared, of one that is
/// simulated and of a strand.
const NAMES: [&str; 5] = ["x", "hot", "cold", "noisy", "tag"];

/// Where it goes on to. `f` is called with the value.
const WAYS: [(&str, &str); 7] = [
    ("parameter", "fn g(p: TYPE) returns Void {\nUSE\n}\nfn f(NAME: Void) returns Void {\nlet d: Void = g(NAME)\n}\n"),
    ("closure_parameter", "fn f(NAME: Void) returns Void {\nlet k: Fn(TYPE) -> Void = fn(p: TYPE) -> Void {\nUSE\n}\nlet d: Void = k(NAME)\n}\n"),
    ("payload", "enum Of { Has(TYPE), Not }\nfn g(p: TYPE) returns Void {\nUSE\n}\nfn f(NAME: Void) returns Void {\nlet o: Of = Of::Has(NAME)\nlet d: Void = match o { Has(q) => g(q), Not => quiet() }\n}\n"),
    ("let", "fn f(NAME: Void) returns Void {\nlet p: TYPE = NAME\nUSE\n}\n"),
    ("ok", "fn g(p: TYPE) returns Void {\nUSE\n}\nfn f(NAME: Void) returns Void {\nlet r: Result<TYPE, Str> = Ok(NAME)\nlet d: Void = match r { Ok(q) => g(q), Err(why) => quiet() }\n}\n"),
    ("returned", "fn g(p: TYPE) returns Void {\nUSE\n}\nfn k(NAME: Void) returns TYPE {\nlet q: TYPE = NAME\n}\nfn f(y: Void) returns Void {\nlet q: TYPE = k(y)\nlet d: Void = g(q)\n}\n"),
    ("second_name", "fn g(p: TYPE) returns Void {\nUSE\n}\nfn f(y: Void) returns Void {\nlet NAME: Void = y\nlet d: Void = g(NAME)\n}\n"),
];

/// A `Void` that is passed on as something else.
struct Passed {
    value: &'static str,
    ty: &'static str,
    name: &'static str,
    way: &'static str,
    source: String,
}

fn passed_on() -> Vec<Passed> {
    let mut programs = Vec::new();
    for (ty, written, usage, _) in TYPES {
        for (way, template) in WAYS {
            // A type parameter belongs to a function, and a vote takes a name.
            if ty == "any" && way != "parameter" || ty == "reads" && way != "let" {
                continue;
            }
            let template = match ty {
                "any" => template.replace("fn g(", "fn g<P>("),
                "reads" => "fn f(NAME: Void) returns Void {\nlet v: Pool<Recovered> = consensus_vote(NAME, coverage: 10x)\n}\n".to_string(),
                _ => template.to_string(),
            };
            for name in NAMES {
                for (value, given) in VALUES {
                    let filled = template.replace("TYPE", written).replace("USE", usage).replace("NAME", name);
                    programs.push(Passed { value, ty, name, way, source: format!("{PRELUDE}{filled}let done: Void = f({given})\n") });
                }
            }
        }
    }
    programs
}

/// What a value is, as the checker says it, and its state if it is a pool.
/// `None` for nothing, which goes for a pool that holds nothing.
fn stands_for(value: &str) -> Option<(&'static str, Option<&'static str>)> {
    match value {
        "file" => Some(("the text \"b.txt\"", None)),
        "pool" | "called" => Some(("the pool 'hot', a Pool<Illumina>", Some("Illumina"))),
        "own" => Some(("the pool 'cold', a Pool<Twist>", Some("Twist"))),
        "simulated" => Some(("a simulated Pool<Nanopore>", Some("Nanopore"))),
        "simulating" => Some(("a simulated Pool<Illumina>", Some("Illumina"))),
        "voted" => Some(("a simulated Pool<Recovered>", Some("Recovered"))),
        "strand" => Some(("a strand", None)),
        "enum" | "variant" => Some(("the value of an enum", None)),
        "result" | "ok" => Some(("a Result", None)),
        "number" => Some(("a number", None)),
        "condition" => Some(("a condition", None)),
        _ => None,
    }
}

impl Passed {
    fn row(&self) -> String {
        format!("{} | as_{} | {}_{}", self.value, self.ty, self.way, self.name)
    }

    /// Whether 1.0 looked no further than the name, and took it for a pool.
    fn is_taken_for_a_pool(&self) -> bool {
        let pools = TYPES.iter().find(|(ty, ..)| *ty == self.ty).unwrap().3;
        pools.contains(&self.name) && (self.ty == "reads" || matches!(self.way, "parameter" | "closure_parameter"))
    }

    /// The profile of the pool that has the name.
    fn profile(&self) -> &'static str {
        match self.name {
            "hot" => "Illumina",
            "cold" => "Twist",
            _ => "Nanopore",
        }
    }

    /// What is wrong with the value as a pool of that type.
    fn wrong(&self) -> Option<&'static str> {
        let (what, state) = stands_for(self.value)?;
        let has_reads = matches!(self.value, "simulated" | "simulating" | "voted");
        (state != Some(self.profile()) || self.ty == "reads" && !has_reads).then_some(what)
    }

    /// What a run does. `None` if it fails: there is no storing into a pool that
    /// is simulated, or nothing.
    fn does(&self) -> Option<Vec<String>> {
        let mut does = made_for(self.value);
        if matches!(self.ty, "illumina" | "twist" | "any") {
            let pool = match self.value {
                "pool" | "called" => "hot",
                "own" => "cold",
                _ => return None,
            };
            does.push(format!("store {pool}/c.txt"));
        }
        Some(does)
    }
}

/// 1.0 took a `Void` whose name is also that of a pool for that pool, wherever a
/// pool was wanted, and ran on with what was passed. What was passed decides now:
/// it goes on if it is of the profile that is wanted, and is refused otherwise,
/// as it is when it is written there directly. A `Void` by any other name is no
/// pool and no file, as it was in 1.0.
#[test]
fn a_void_goes_on_as_a_pool_if_that_is_what_it_was_given() {
    let programs = passed_on();
    write_out("passed", programs.iter().map(|program| (program.row(), &program.source)));
    let recorded: Vec<(String, Vec<String>)> = recorded().into_iter().filter(|(row, _)| row.contains(" | as_")).collect();
    let known: BTreeSet<String> = programs.iter().map(Passed::row).collect();
    assert_eq!(known.len(), programs.len());
    assert!(recorded.iter().all(|(row, _)| known.contains(row)));

    let dir = scratch("passed_on");
    let spare = NucleOS::new(4);
    let (mut accepted, mut wrong) = (0, Vec::new());
    for program in &programs {
        let row = program.row();
        let found = check_source(&program.source).diagnostics;
        let errors: Vec<&str> = found.iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.message.as_str()).collect();
        let in_1_0 = recorded.iter().find(|(of, _)| *of == row).map(|(_, did)| did);
        if !program.is_taken_for_a_pool() || program.value == "closure" {
            if errors.is_empty() || in_1_0.is_some() && program.value != "closure" {
                wrong.push(format!("{row}: should be refused, as in 1.0: {errors:?}"));
            }
            continue;
        }
        let name = program.name;
        let last = program.source.lines().count();
        if let Some(what) = program.wrong() {
            let says = format!("'{name}' is a Void here, and when line {last} runs it is {what}");
            if !matches!(&errors[..], [one] if one.contains(&says)) {
                wrong.push(format!("{row}: says {errors:?}, and not that {says}"));
            }
            continue;
        }
        if !errors.is_empty() {
            wrong.push(format!("{row}: refused, and is what is wanted: {errors:?}"));
            continue;
        }
        accepted += 1;
        let warned: Vec<&str> = found.iter().filter(|d| d.code == "E-POOL-NAME-VOID").map(|d| d.message.as_str()).collect();
        let says = match stands_for(program.value) {
            Some((what, _)) => format!("'{name}' is a Void here, and this passes on what is passed for it, {what};"),
            None => format!("'{name}' is a Void here that no pool is passed for, so this passes on a pool that holds nothing;"),
        };
        if !matches!(&warned[..], [one] if one.contains(&says)) {
            wrong.push(format!("{row}: warns {warned:?}, and not that {says}"));
        }
        let mut plan = compile(&program.source).unwrap();
        let mut os = NucleOS::new(2);
        os.primers = spare.primers.clone();
        let ran = execute_program(&mut os, &mut plan, &dir);
        let faults = take_run_trace().faults;
        let does = program.does();
        let did = ran.as_ref().ok().map(|report| did(&report.steps));
        if did != does || !faults.is_empty() || in_1_0.is_some_and(|in_1_0| does.as_ref() != Some(in_1_0)) {
            wrong.push(format!("{row}: does {did:?} {faults:?}, and should {does:?}; 1.0 did {in_1_0:?}: {:?}", ran.err()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("{} programs, {accepted} accepted, {} ran in 1.0", programs.len(), recorded.len());
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.iter().take(30).cloned().collect::<Vec<_>>().join("\n"));
}

/// One call that passes something else is enough, wherever it is, and an `if`
/// cannot wait for what will be passed.
#[test]
fn a_void_that_is_once_no_pool_of_the_kind_is_refused() {
    let passes = "fn g(p: Pool<Illumina>) returns Void { }\nfn f(hot: Void) returns Void { let d: Void = g(hot) }\n";
    let at = PRELUDE.lines().count();
    for (source, line, says) in [
        (format!("{passes}let a: Void = f(hot)\nlet b: Void = f(quiet())\nlet c: Void = f(cold)\n"), 2, format!("argument for parameter 'p' expects Pool<Illumina>, but 'hot' is a Void here, and when line {} runs it is the pool 'cold', a Pool<Twist>", at + 5)),
        // By way of another function, and in a `test`.
        (format!("{passes}fn h(x: Void) returns Void {{ let d: Void = f(x) }}\nlet a: Void = h(noisy)\n"), 2, format!("when line {} runs it is a simulated Pool<Nanopore>", at + 4)),
        (format!("{passes}let a: Void = f(hot)\ntest \"t\" {{\nlet b: Void = f(cold)\n}}\n"), 2, format!("when line {} runs it is the pool 'cold', a Pool<Twist>", at + 5)),
        // One side of a choice.
        (format!("{passes}fn h() returns Void {{ let r: Result<DnaFile, Str> = store \"c.txt\" into hot\nlet d: Void = match r {{ Ok(x) => f(hot), Err(e) => f(cold) }} }}\nlet a: Void = h()\n"), 2, format!("when line {} runs it is the pool 'cold', a Pool<Twist>", at + 5)),
        ("fn f(noisy: Void) returns Void { let v: Pool<Recovered> = consensus_vote(noisy, coverage: 10x) }\nlet a: Void = f(noisy)\nlet b: Void = f(hot)\n".to_string(), 1, format!("consensus_vote takes the reads of a Pool<Nanopore>, but 'noisy' is a Void here, and when line {} runs it is the pool 'hot', a Pool<Illumina>", at + 3)),
        ("fn f(noisy: Void) returns Void { if noisy < 10 { store \"c.txt\" into hot } }\nlet a: Void = f(noisy)\n".to_string(), 1, "this if condition compares an error rate, and 'noisy' is a Void".to_string()),
        ("fn f(hot: Void) returns Void { assert hot < 10 }\nlet a: Void = f(noisy)\n".to_string(), 1, "this assert condition compares an error rate, and 'hot' is a Void".to_string()),
        // By any other name, and what is not even a `Void`.
        ("fn g(p: Pool<Illumina>) returns Void { }\nfn f(x: Void) returns Void { let d: Void = g(x) }\nlet a: Void = f(hot)\n".to_string(), 2, "argument for parameter 'p' expects Pool<Illumina>, but 'x' is a Void here".to_string()),
        ("fn g(p: Pool<Illumina>) returns Void { }\nfn f(hot: File) returns Void { let d: Void = g(hot) }\nlet a: Void = f(\"b.txt\")\n".to_string(), 2, "argument for parameter 'p' expects Pool<Illumina>, but 'hot' is a File here".to_string()),
        ("fn f(cold: Void) returns Void { let k: Fn(Pool<Illumina>) -> Void = fn(p: Pool<Illumina>) -> Void { }\nlet d: Void = k(cold) }\nlet a: Void = f(hot)\n".to_string(), 2, "an argument for 'k' expects Pool<Illumina>, but 'cold' is a Void here".to_string()),
    ] {
        let found = check_source(&format!("{PRELUDE}{source}")).diagnostics;
        let errors: Vec<_> = found.iter().filter(|d| d.level == DiagnosticLevel::Error).collect();
        assert!(matches!(&errors[..], [one] if one.span.line == at + line && one.message.contains(&says)), "{errors:?}\n{source}\n{says}");
    }
}

/// `let x: Void = simulate hot under Nanopore`: to 1.0 `x` was the pool all the
/// same, wherever it was used. What it is is known here, so it still is.
#[test]
fn a_void_bound_to_a_simulated_pool_is_used_as_one() {
    let dir = scratch("bound");
    let functions = "fn nano() returns Pool<Nanopore> { let p: Pool<Nanopore> = simulate hot under Nanopore }\nfn g(p: Pool<Nanopore>) returns Void { store \"c.txt\" into hot }\nfn i(p: Pool<Illumina>) returns Void { store \"c.txt\" into hot }\n";
    for value in ["simulate hot under Nanopore", "noisy", "nano()", "sequence hot via Nanopore confirm hardware"] {
        for (used, runs) in [
            ("if x < 50.0 { store \"c.txt\" into hot }", true),
            ("assert x < 50.0\nstore \"c.txt\" into hot", true),
            ("let v: Pool<Recovered> = consensus_vote(x, coverage: 10x)\nstore \"c.txt\" into hot", true),
            ("let y: Pool<Nanopore> = simulate x under Nanopore\nstore \"c.txt\" into hot", true),
            ("let d: Void = g(x)", true),
            ("let k: Fn() -> Void = fn() -> Void { let d: Void = g(x) }\nlet d: Void = k()", true),
            // Not in 1.0 either.
            ("let d: Void = i(x)", false),
            ("let y: Pool<Nanopore> = x", false),
        ] {
            for source in [format!("{PRELUDE}{functions}let x: Void = {value}\n{used}\n"), format!("{PRELUDE}{functions}fn f() returns Void {{\nlet x: Void = {value}\n{used}\n}}\nlet done: Void = f()\n")] {
                let errors: Vec<String> = check_source(&source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.message).collect();
                assert_eq!(errors.is_empty(), runs, "{errors:?}\n{source}");
                if runs {
                    let ran = execute_program(&mut NucleOS::new(2), &mut compile(&source).unwrap(), &dir).unwrap_or_else(|why| panic!("{why}\n{source}"));
                    assert_eq!((did(&ran.steps), take_run_trace().faults), (vec!["store hot/c.txt".to_string()], Vec::new()), "{source}");
                }
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
