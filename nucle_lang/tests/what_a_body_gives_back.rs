//! A body gives back what its last `let` holds, whatever comes after it: to the
//! checker of types, to the report of effects, to the plan and to the run.

use nucle_lang::{check_source, compile, compile_for_simulation, execute_program, take_run_trace, DiagnosticLevel, Effect};
use nucle_vfs::syscall::NucleOS;

const POOL: &str = "pool a: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }\n";
const STRAND: &str = "TGATACATAGCATACGCAGCGTGCTCATACACATCAGCGACGATGTGTGCTCTATGCTGAGAGACATACGACATAGCGTCACACTCATACAGTGCGTCGCACTATCGTATGCTCAGATGCGTATGACGCTATGATGTGCGAGCAGTGCGTATGATACGCA";
const SEQ: &str = "ATCGATCGGCTAGCTA";

/// The errors of `source`, or what a run of it did not expect.
fn errors_or_faults(source: &str) -> Vec<String> {
    let mut plan = match compile(source) {
        Ok(plan) => plan,
        Err(_) => return check_source(source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| d.code).collect(),
    };
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("nucle_gives_{}_{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
    let ran = execute_program(&mut NucleOS::new(1), &mut plan, &dir);
    std::fs::remove_dir_all(&dir).unwrap();
    take_run_trace().faults.into_iter().chain(ran.err()).collect()
}

#[test]
fn the_last_let_is_what_a_body_gives_back() {
    let lets = [
        ("", ""),
        ("Strand", "let k: Strand = st"),
        ("Str", "let k: Str = \"a\""),
        ("Fn() -> Void", "let k: Fn() -> Void = fn() -> Void { }"),
        ("Result<DnaFile, Str>", "let k: Result<DnaFile, Str> = store \"a.txt\" into a"),
        ("Void", "let k: Void = retrieve from a"),
        ("Pool<Illumina>", "let k: Pool<Illumina> = a"),
    ];
    let after = [
        ("", String::new()),
        ("Sequence", format!("seq y: Sequence = \"{SEQ}\"")),
        ("Sequence", format!("let y: Sequence = seq \"{SEQ}\"")),
        ("Strand", format!("strand y: Strand = \"{STRAND}\"")),
        ("store", "store \"a.txt\" into a".to_string()),
        ("fn", "fn inner() returns Void { }".to_string()),
    ];
    for returns in ["Strand", "Sequence", "Str", "Fn() -> Void", "Result<DnaFile, Str>", "Void", "Pool<Illumina>"] {
        // A `let` takes a sequence only as a literal.
        let uses = if returns == "Sequence" { "fn take(s: Sequence) returns Void { }\nlet z: Void = take(f())".to_string() } else { format!("let z: {returns} = f()") };
        for (last, binding) in lets {
            for (declares, then) in &after {
                let body = format!("{{\n    {binding}\n    {then}\n}}\n");
                let expected = match returns {
                    "Void" => true,
                    "Result<DnaFile, Str>" | "Pool<Illumina>" => last == returns && matches!(*declares, "" | "fn"),
                    _ if last.is_empty() => *declares == returns,
                    _ => last == returns,
                };
                for gives in [format!("fn f() returns {returns} {body}"), format!("let f: Fn() -> {returns} = fn() -> {returns} {body}")] {
                    let source = format!("{POOL}strand st: Strand = \"{STRAND}\"\nstore \"a.txt\" into a\n{gives}{uses}\n");
                    let wrong = errors_or_faults(&source);
                    assert_eq!(wrong.is_empty(), expected, "{wrong:?}\n{source}");
                }
            }
        }
    }
}

/// The checker of types took the `seq` for what `f` gives back, and the run the
/// closure, which went on under the name of a sequence and deleted the file past
/// a ceiling, in no report.
#[test]
fn a_sequence_after_a_closure_does_not_hide_it() {
    let closure = "let c: Fn() -> Void = fn() -> Void { delete \"a.txt\" from a confirm physical_key }";
    for (ty, declares) in [("Sequence", format!("seq t: Sequence = \"{SEQ}\"")), ("Strand", format!("strand t: Strand = \"{STRAND}\"")), ("Sequence", format!("let t: Sequence = seq \"{SEQ}\""))] {
        for body in [format!("{closure}\n    {declares}"), format!("{declares}\n    {closure}"), format!("if 3 > 2 {{ {closure} }}\n    {declares}")] {
            let source = format!("{POOL}store \"a.txt\" into a\nfn s() returns Void {{ }}\nfn f() returns {ty} {{\n    {body}\n}}\nfn take(s: {ty}) returns Void {{ let x: Void = s() }}\nlet hold: Fn() -> Void confirm hardware = fn() -> Void {{ let y: Void = take(f()) }}\nlet z: Void = hold()\n");
            assert_eq!(errors_or_faults(&source), ["E-RETURN-TYPE-MISMATCH"], "{source}");
        }
        // As the closure it is, everyone knows of it.
        let source = format!("{POOL}store \"a.txt\" into a\nfn f() returns Fn() -> Void {{\n    {closure}\n    {declares}\n}}\nlet c: Fn() -> Void = f()\nlet z: Void = c()\n");
        assert_eq!(errors_or_faults(&source), Vec::<String>::new(), "{source}");
        let summary = nucle_lang::effects::effect_summary(&compile(&source).unwrap().program);
        assert_eq!(summary.declarations.last().unwrap().effect, Effect::Destructive);
        assert_eq!(compile_for_simulation(&source).unwrap().steps.iter().filter(|step| step.to_string().starts_with("delete ")).count(), 1);
    }
}
