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
/// name of one.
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
const PLACES: [(&str, &str); 19] = [
    ("parameter", "fn f(cold: Void) returns Void {\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("closure_parameter", "let f: Fn(Void) -> Void = fn(cold: Void) -> Void {\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("second_name", "fn f(x: Void) returns Void {\nlet cold: Void = x\nUSE\n}\nlet done: Void = f(VALUE)\n"),
    ("let", "fn f() returns Void {\nlet cold: Void = VALUE\nUSE\n}\nlet done: Void = f()\n"),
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
    /// The `Void`: `cold` or `note`.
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
        !matches!(self.place.as_str(), "returned" | "returned_note")
    }

    /// What the name means as a file: the one that was passed, or its own.
    fn file(&self) -> &'static str {
        if self.value == "file" && self.arrives() { "b.txt" } else { self.name }
    }

    /// And as a pool.
    fn pool(&self) -> &'static str {
        if matches!(self.value, "pool" | "called") && self.arrives() { "hot" } else { self.name }
    }

    /// What a run does, which hangs on nothing else about the place. `None` if
    /// it fails, for a file that is not there.
    fn does(&self) -> Option<Vec<String>> {
        let (file, pool) = (self.file(), self.pool());
        let in_pool: &[&str] = if pool == "hot" { &IN_HOT } else { &["b.txt"] };
        let mut does: Vec<String> = match self.value {
            "result" => vec!["store hot/a.txt".into()],
            "retrieved" => vec!["retrieve hot".into()],
            _ => Vec::new(),
        };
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

    /// The pool that an order or a sequencing is of.
    fn asks(&self) -> Vec<&'static str> {
        if matches!(self.usage, "synthesise" | "sequence") { vec![self.pool()] } else { Vec::new() }
    }

    /// Why 1.0 did something else, where a later version was right to change it.
    fn changed_since(&self) -> Option<&'static str> {
        match () {
            _ if self.value == "closure" => Some("a closure for a `Void` is refused: it could be called under another type"),
            _ if self.usage == "pipeline" => Some("a pipeline in a function runs"),
            _ if self.place == "ok_made" || self.place == "payload_made" || self.place == "bound_at_top" && matches!(self.value, "called" | "retrieved") => {
                Some("a `let` at the top level is evaluated whatever its type")
            }
            _ => None,
        }
    }
}

fn programs() -> Vec<Program> {
    let mut programs = Vec::new();
    for (place, template) in PLACES {
        for name in ["cold", "note"] {
            // Only a `let` needs another name than a pool's.
            if name == "note" && !template.contains("let cold") {
                continue;
            }
            for (value, given) in VALUES {
                for (usage, role, text) in USES {
                    if name == "note" && role.contains('p') {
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
                    let place = if name == "note" { format!("{place}_note") } else { place.to_string() };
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

#[test]
fn a_void_names_what_it_was_given_as_in_1_0() {
    let programs = programs();
    if let Some(dir) = std::env::var_os("NSL_FORMS_DIR") {
        for (i, program) in programs.iter().enumerate() {
            std::fs::write(Path::new(&dir).join(format!("{i:05}.nsl")), format!("// {}\n{}", program.row(), program.source)).unwrap();
        }
    }
    let recorded = recorded();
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
        let Some(does) = does else { continue };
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
        if planned != does {
            wrong.push(format!("{row}: the plan has {planned:?}, and a run does {does:?}"));
        }
        // The checker names the file and the pool.
        let warned = |code: &str| -> Vec<&str> { plan.type_report.diagnostics.iter().filter(|d| d.code == code && d.span.line == program.line).map(|d| d.message.as_str()).collect() };
        let (file, pool) = (program.file(), program.pool());
        let name = program.name;
        let of_the_file = if program.value == "file" && program.arrives() { format!("'{name}' is a Void, and this means the file that is passed for it, \"{file}\"") } else { format!("'{name}' is a Void that no file is passed for, so this means the file called \"{name}\"") };
        let of_the_pool = if matches!(program.value, "pool" | "own" | "called") && program.arrives() { format!("this means the pool that is passed for it, '{pool}'") } else { "is a Void here that no pool is passed for, so this means the pool 'cold' that the program declares".to_string() };
        for (role, code, says) in [('f', "E-FILE-NAME-UNDECLARED", of_the_file), ('p', "E-POOL-NAME-VOID", of_the_pool)] {
            let found = warned(code);
            // A loop over a pool's files has a second statement in it.
            let statements = if program.role.contains(role) { 1 + usize::from(program.usage == "files_deleted") } else { 0 };
            let right = found.len() == statements && found.iter().all(|one| one.contains(&says));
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
