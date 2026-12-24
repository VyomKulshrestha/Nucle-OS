//! Names nothing declares, and values that go nowhere. NucleScript 1.0
//! accepted these programs without a word, so each complaint is a warning.

use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, execute_program, take_run_trace, SimulationStep};
use nucle_vfs::syscall::NucleOS;

const POOL: &str = "pool a: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";

/// What is said of a program, stores aside; it has to be accepted.
fn warnings(source: &str) -> Vec<String> {
    let found = check_source(&format!("{POOL}{source}"));
    assert!(found.diagnostics.iter().all(|d| d.level == DiagnosticLevel::Warning), "{:?}\n{source}", found.diagnostics);
    found.diagnostics.into_iter().filter(|d| !d.code.starts_with("E-STORE")).map(|d| format!("{}: {}", d.code, d.message)).collect()
}

#[test]
fn a_type_nothing_declares_is_warned_of_wherever_it_is_written() {
    for (source, names) in [
        ("fn put(name: Flie) returns Void { }\n", &[("Flie", Some("File"))][..]),
        ("fn put(one: Strnig, two: Result<Void, Srt>) returns Void { }\n", &[("Strnig", None), ("Srt", Some("Str"))]),
        ("fn put(k: Fn(Flie) -> Viod) returns Void { }\n", &[("Flie", Some("File")), ("Viod", Some("Void"))]),
        ("enum Job { Put(Flie), None }\n", &[("Flie", Some("File"))]),
        ("let c: Fn() -> Void = fn() -> Void {\n    let d: Fn(Jbo) -> Void = fn(j: Jbo) -> Void { }\n}\nenum Job { None }\n", &[("Jbo", Some("Job")), ("Jbo", Some("Job"))]),
        // An enum of a body is not declared for the function's own signature.
        ("fn use(j: Job) returns Void {\n    enum Job { None }\n}\n", &[("Job", None)]),
    ] {
        let found = warnings(source);
        assert_eq!(found.len(), names.len(), "{found:?}\n{source}");
        for (name, suggested) in names {
            let hint = suggested.map_or(String::new(), |s| format!("(did you mean '{s}'?)"));
            assert!(found.iter().any(|w| w.starts_with(&format!("E-ENUM-UNKNOWN: '{name}' is no type")) && w.contains(&hint)), "{found:?}\n{source}");
        }
    }
    // One declared anywhere at top level is, and one in the body for the body.
    for source in [
        "fn use(j: Job) returns Void { }\nenum Job { None }\n",
        "fn use(j: Job) returns Void { }\nif 1 < 2 {\n    enum Job { None }\n}\n",
        "enum Job { Again(Job), None }\n",
        "fn use() returns Void {\n    enum Job { None }\n    let j: Job = Job::None\n}\n",
        "test \"t\" {\n    enum Job { None }\n    fn use(j: Job) returns Void { }\n    let x: Void = use(Job::None)\n}\n",
        "fn use<P>(p: Pool<P>) returns Void {\n    let q: Pool<P> = p\n}\nlet x: Void = use(a)\n",
    ] {
        assert_eq!(warnings(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn a_payload_nothing_declares_is_warned_of() {
    let job = "enum Job { Named(Str), Pooled(Pool<Illumina>), Kept(DnaFile) }\nlet name: Str = \"x\"\n";
    let found = warnings(&format!("{job}let j: Job = Job::Named(nmae)\n"));
    assert_eq!(found, ["E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH: 'Job::Named' expects a payload of type Str, but 'nmae' is not declared (did you mean 'name'?); nothing is made of it"]);
    let found = warnings(&format!("{job}let j: Job = Job::Kept(retrieve from a)\n"));
    assert!(matches!(&found[..], [one] if one.contains("Job::Kept") && one.contains("this has no value")), "{found:?}");
    // A declared pool is one, by its name, and can be taken out and used.
    let source = format!("{job}fn act(j: Job) returns Void {{\n    let x: Void = match j {{\n        Pooled(p) => put(p),\n        _ => quiet(),\n    }}\n}}\nfn quiet() returns Void {{ }}\nfn put(p: Pool<Illumina>) returns Void {{\n    store \"Cargo.toml\" into p\n}}\nlet x: Void = act(Job::Pooled(a))\n");
    assert_eq!(warnings(&source), Vec::<String>::new());
    let mut plan = compile(&format!("{POOL}{source}")).unwrap();
    execute_program(&mut NucleOS::new(2), &mut plan, std::path::Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let trace = take_run_trace();
    assert_eq!((trace.effects.len(), trace.faults), (1, vec![]));
    let wrong = check_source(&format!("{POOL}enum Job {{ Pooled(Pool<Nanopore>) }}\nlet j: Job = Job::Pooled(a)\n"));
    assert!(matches!(&wrong.diagnostics[..], [one] if one.code == "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH" && one.message.contains("got Pool<Illumina")), "{wrong:?}");
}

#[test]
fn what_retrieve_is_bound_to_is_nothing() {
    assert_eq!(warnings("let hit: Void = retrieve from a\n"), Vec::<String>::new());
    let found = warnings("let hit: Strand = retrieve from a\n");
    assert_eq!(found, ["E-BINDING-TYPE-MISMATCH: binding 'hit' is annotated as Strand but `retrieve` gives no value; annotate it as Void"]);
}

/// A parameter that takes nothing can be given a value, which is lost on it.
#[test]
fn a_value_for_a_void_parameter_is_warned_of() {
    let eat = "fn eat(x: Void) returns Void { }\nfn nothing() returns Void { }\n";
    for (arg, ty) in [("\"text\"", "Str"), ("store \"Cargo.toml\" into a", "Result<DnaFile, Str>"), ("a_file()", "File")] {
        let found = warnings(&format!("{eat}fn a_file() returns File {{\n    let f: File = \"x\"\n}}\nlet x: Void = eat({arg})\n"));
        assert_eq!(found, [format!("E-ARG-TYPE-MISMATCH: argument for parameter 'x' expects Void, which carries nothing, but got {ty}; give the parameter that type")]);
    }
    for arg in ["nothing()", "eat(nothing())", "retrieve from a"] {
        assert_eq!(warnings(&format!("{eat}let x: Void = eat({arg})\n")), Vec::<String>::new(), "{arg}");
    }
    // The built-ins declare theirs loosely.
    assert_eq!(warnings("let n: Pool<Illumina> = simulate a under Illumina\nlet r: Pool<Recovered> = consensus_vote(n, coverage: 10x)\nlet f: File = \"a.txt\"\nlet g: DnaFile = protect f for r\n"), Vec::<String>::new());
}

/// 1.0 took a `match` whose arms are a `retrieve` for a `Void` parameter. It
/// gives nothing, as a `let` of type `Void` says of it.
#[test]
fn a_retrieve_can_be_the_arm_of_a_match() {
    let pool = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nenum Side { Left, Right }\nfn take(v: Void) returns Void { }\nlet side: Side = Side::Left\n";
    let look = "match side { Left => retrieve from hot, Right => retrieve from hot where { name contains \"a\" } }";
    for statement in [format!("let done: Void = take({look})\n"), format!("let found: Void = {look}\n")] {
        let report = nucle_lang::check_source(&format!("{pool}{statement}"));
        assert!(report.ok && report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    }
}

/// What the warning says of a name without quotes is what a run does with it.
#[test]
fn the_warning_for_a_files_name_says_what_a_run_takes_it_for() {
    let pool = "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\nenum Job { Named(Str) }\nfn quiet() returns Void { }\n";
    let dir = std::env::temp_dir().join(format!("nucle_file_names_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    ["a.txt", "x"].iter().for_each(|file| std::fs::write(dir.join(file), file).unwrap());
    let nothing = "'x' holds nothing, so this means the file called \"x\"";
    let passed = "'x' is a Void, and this means a different file from call to call: \"a.txt\" and the file called \"x\" where none is passed; give it the type File";
    for (source, says, did) in [
        ("fn f(x: Void) returns Void { store x into hot }\nlet a: Void = f(\"a.txt\")\nlet b: Void = f(quiet())\n", passed, vec!["store hot/a.txt", "store hot/x"]),
        ("store \"a.txt\" into hot\nstore \"x\" into hot\nfn f(x: Void) returns Void { delete x from hot confirm physical_key }\nlet a: Void = f(\"a.txt\")\nlet b: Void = f(quiet())\n", passed, vec!["store hot/a.txt", "store hot/x", "delete hot/a.txt", "delete hot/x"]),
        ("store \"a.txt\" into hot\nlet f: Fn(Void) -> Void = fn(x: Void) -> Void { delete x from hot confirm physical_key }\nlet a: Void = f(\"a.txt\")\n", "'x' is a Void, and this means the file that is passed for it, \"a.txt\"", vec!["store hot/a.txt", "delete hot/a.txt"]),
        ("let x: Str = retrieve from hot\nstore x into hot\n", nothing, vec!["store hot/x"]),
        ("let x: Void = retrieve from hot\nstore x into hot\n", "'x' is a Void that no file is passed for, so this means the file called \"x\"", vec!["store hot/x"]),
        ("store \"x\" into hot\nlet x: File = Job::Named(nowhere)\ndelete x from hot confirm physical_key\n", nothing, vec!["store hot/x", "delete hot/x"]),
    ] {
        let source = format!("{pool}{source}");
        let mut plan = nucle_lang::compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        let said: Vec<&str> = plan.type_report.diagnostics.iter().filter(|d| d.code == "E-FILE-NAME-UNDECLARED").map(|d| d.message.as_str()).collect();
        assert!(matches!(&said[..], [one] if one.contains(says)), "{said:?}\n{source}");
        execute_program(&mut NucleOS::new(4), &mut plan, &dir).unwrap_or_else(|e| panic!("{e}\n{source}"));
        let ran: Vec<String> = take_run_trace().attempts.into_iter().map(|(what, _)| what).collect();
        assert_eq!(ran, did, "{source}");
        let steps = nucle_lang::compile_for_simulation(&source).unwrap().steps;
        let planned: Vec<String> = steps
            .iter()
            .filter_map(|step| match step.operation() {
                SimulationStep::Store { file, pool, .. } => Some(format!("store {pool}/{file}")),
                SimulationStep::Delete { file, pool, .. } => Some(format!("delete {pool}/{file}")),
                _ => None,
            })
            .collect();
        assert_eq!(planned, did, "{source}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
