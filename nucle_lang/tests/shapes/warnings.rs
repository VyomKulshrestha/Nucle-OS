//! What the checker lets go with a warning.
//!
//! Most warnings stand for something NucleScript 1.0 took without a word. A
//! program that has one still runs, and to the end it had in 1.0: where 1.0
//! dropped a value or a name, nothing is made of it. Every code that can be a
//! warning has a program here, with what a run of it stored and deleted in
//! v0.1.98.

/// What stands before each program.
pub const PRELUDE: &str = "pool p0: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n\
pool tw: DnaPool { codec: Ternary, redundancy: 4x, profile: Twist }\n\
enum Side { Left, Right }\nenum Job { Named(Str), Kept(Side), Pooled(Pool<Illumina>), Idle }\n\
let noisy: Pool<Nanopore> = simulate p0 under Nanopore\nlet good: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\nlet text: Str = \"f1.txt\"\n\
fn quiet() returns Void { }\nfn says(s: Str) returns Void { }\n\
store \"f0.txt\" into p0\n";

pub struct Warned {
    pub code: &'static str,
    pub program: &'static str,
    /// After the store of the prelude.
    pub did: &'static [&'static str],
}

const F1: &[&str] = &["store p0/f1.txt"];
const NOTE: &[&str] = &["store p0/note"];

const fn warned(code: &'static str, program: &'static str, did: &'static [&'static str]) -> Warned {
    Warned { code, program, did }
}

pub const WARNED: &[Warned] = &[
    // Pools and stores.
    warned("E-POOL-LOW-REDUNDANCY", "pool thin: DnaPool { codec: Ternary, redundancy: 1x, profile: Illumina }\nstore \"f1.txt\" into thin\n", &["store thin/f1.txt"]),
    warned("E-STORAGE-TEMPERATURE", "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina, storage: silica at 150C }\nstore \"f1.txt\" into hot\n", &["store hot/f1.txt"]),
    warned("E-OPTION-REPEATED", "store \"f1.txt\" into p0 { redundancy: 3x, redundancy: 5x }\n", F1),
    warned("E-POOL-NESTED", "fn f() returns Void {\n    pool mine: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n    let n: Pool<Illumina> = simulate mine under Illumina\n    store \"f1.txt\" into p0\n}\nlet x: Void = f()\n", F1),
    warned("E-STORE-SYNTHESIS-WITHOUT-SIMULATE", "store \"f1.txt\" into p0\n", F1),
    warned("E-STORE-CRITICAL-LOW-REDUNDANCY", "store \"f1.txt\" into p0 { tag: \"critical\", redundancy: 1x }\n", F1),
    warned("E-STORE-IMPLICIT-COVERAGE", "simulate store \"f1.txt\" into p0\n", F1),
    warned("E-STORE-COVERAGE-HIGH", "simulate store \"f1.txt\" into p0 { coverage: 400x }\n", F1),
    warned("E-STORE-UNSATISFIABLE-RECOVERY", "store \"f1.txt\" into p0 { expect recovery > 100% }\n", F1),
    warned("E-STORE-UNLIKELY-RECOVERY", "simulate store \"f1.txt\" into p0 { coverage: 3x }\n", F1),
    warned("E-PROTECT-UNMET", "fn archive(data: File) returns Void {\n    let plan: DnaFile = protect data for good\n    store plan into p0 { coverage: 2x }\n}\nlet x: Void = archive(\"f1.txt\")\n", F1),
    warned("E-RETRIEVE-UNINDEXED-FIELD", "retrieve from p0 where { colour = \"red\" }\nstore \"f1.txt\" into p0\n", F1),
    warned("E-RETRIEVE-CONDITION", "retrieve from p0 where { size > \"big\" }\nstore \"f1.txt\" into p0\n", F1),
    warned("E-PIPELINE-LOW-REDUNDANCY", "pipeline once {\n    encode \"f1.txt\" using Ternary,\n    protect with redundancy 1x,\n    store into p0\n}\n", F1),
    warned("E-PIPELINE-STORE-WITHOUT-PROTECT", "pipeline bare {\n    encode \"f1.txt\" using Ternary,\n    store into p0\n}\n", F1),
    // Names of files.
    warned("E-FILE-NAME-UNDECLARED", "store note into p0\n", NOTE),
    warned("E-FILE-NAME-UNDECLARED", "let note: Str = retrieve from p0\nstore note into p0\n", NOTE),
    warned("E-FILE-NAME-UNDECLARED", "let note: Str = Job::Named(nowhere)\nstore note into p0\ndelete note from p0 confirm physical_key\n", &["store p0/note", "delete p0/note"]),
    warned("E-FILE-NAME-UNDECLARED", "fn f(note: Void) returns Void { store note into p0 }\nlet x: Void = f(\"f1.txt\")\nlet y: Void = f(quiet())\n", &["store p0/f1.txt", "store p0/note"]),
    warned("E-POOL-NAME-VOID", "fn f(tw: Void) returns Void { store \"f1.txt\" into tw }\nlet x: Void = f(p0)\nlet y: Void = f(quiet())\n", &["store p0/f1.txt", "store tw/f1.txt"]),
    warned("E-POOL-UNDECLARED", "fn f(v: Void) returns Void { store \"f1.txt\" into p0 }\nlet x: Void = f(synthesise typo via Twist confirm hardware)\n", F1),
    // Values that are dropped, and what they were bound to.
    warned("E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", "let j: Job = Job::Named(nowhere)\nlet p: Job = Job::Pooled(p0)\nstore \"f1.txt\" into p0\n", F1),
    warned("E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", "let j: Job = Job::Pooled(nowhere)\nlet k: Job = Job::Pooled(tw)\nlet l: Job = Job::Named(p0)\nstore \"f1.txt\" into p0\n", F1),
    warned("E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", "let j: Job = Job::Named(3 > 2)\nlet k: Job = Job::Named(retrieve from p0)\nlet l: Str = Job::Kept(7)\nstore \"f1.txt\" into p0\n", F1),
    warned("E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", "enum Full { With(Job), Empty }\nfn f(v: Void) returns Void {\n    let j: Full = Full::With(Job::Named(nowhere))\n    store \"f1.txt\" into p0\n}\nlet x: Void = f(Job::Named(nowhere))\n", F1),
    warned("E-BINDING-TYPE-MISMATCH", "let found: Str = retrieve from p0\nlet other: Pool<Illumina> = tw\nstore \"f1.txt\" into p0\n", F1),
    warned("E-BINDING-DUPLICATE", "let n: Pool<Illumina> = p0\nlet n: Result<DnaFile, Str> = store \"f1.txt\" into p0\n", F1),
    warned("E-ARG-TYPE-MISMATCH", "fn f(v: Void) returns Void { store \"f1.txt\" into p0 }\nlet a: Void = f(\"f0.txt\")\nlet b: Void = f(Side::Left)\nlet c: Void = f(p0)\n", &["store p0/f1.txt", "store p0/f1.txt", "store p0/f1.txt"]),
    warned("E-ARG-TYPE-MISMATCH", "fn act<P>(p: Pool<P>) returns Void {\n    let k: Fn(Pool<P>) -> Void = fn(q: Pool<P>) -> Void { store \"f1.txt\" into q }\n    let t: Void = k(tw)\n}\nlet t: Void = act(p0)\n", &["store tw/f1.txt"]),
    warned("E-ENUM-UNKNOWN", "fn never(name: Flie) returns Void { }\nstore \"f1.txt\" into p0\n", F1),
    warned("E-ENUM-NAME-CLASH", "fn made() returns L {\n    enum L { Run(Str), Skip }\n    let v: L = L::Run(\"x\")\n}\nfn taken(v: L) returns Void {\n    enum L { Run(Fn() -> Void), Skip }\n    let u: Void = match v { Run => quiet(), Skip => quiet() }\n    store \"f1.txt\" into p0\n}\nlet x: Void = taken(made())\n", F1),
    // Functions and branches that never run.
    warned("E-FUNCTION-BUILT-IN", "fn protect(d: File, r: Recovery) returns DnaFile {\n    let k: DnaFile = protect d for r\n}\nfn archive(data: File) returns Void {\n    let plan: DnaFile = protect data for good\n    store plan into p0\n}\nlet x: Void = archive(\"f1.txt\")\n", F1),
    warned("E-FUNCTION-NESTED", "fn f() returns Void {\n    fn inner() returns Void { store \"f2.txt\" into p0 }\n    store \"f1.txt\" into p0\n}\nlet x: Void = f()\n", F1),
    warned("E-IF-UNTAKEN-BRANCH", "if 1 > 2 { store \"f2.txt\" into nowhere } else { store \"f1.txt\" into p0 }\n", F1),
    // Error rates 1.0 took for others.
    warned("E-RATE-UNKNOWN", "fn f(back: Pool<Recovered>) returns Void {\n    if back > 1.0 { store \"f2.txt\" into p0 } else { store \"f1.txt\" into p0 }\n}\nlet x: Void = f(good)\n", F1),
    warned("E-ASSERTION-FAILED", "fn vote() returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 1x)\n}\nlet r: Pool<Recovered> = vote()\nassert r < 1.0\nstore \"f1.txt\" into p0\n", F1),
    warned("E-BINDING-ERROR-RATE-MISMATCH", "fn vote() returns Pool<Recovered> {\n    let r: Pool<Recovered> = consensus_vote(noisy, coverage: 1x)\n}\nlet r: Pool<Recovered, 0%> = vote()\nstore \"f1.txt\" into p0\n", F1),
    warned("E-ARG-RATE-MISMATCH", "fn needs(p: Pool<Nanopore, 0.35%>) returns Void { store \"f1.txt\" into p0 }\nlet x: Void = needs(noisy)\n", F1),
    warned("E-RETURN-RATE-MISMATCH", "fn liar(n: Pool<Nanopore, 5%>) returns Pool<Recovered, 0.0001%> {\n    let r: Pool<Recovered> = consensus_vote(n, coverage: 1x)\n}\nlet back: Pool<Recovered> = liar(noisy)\nstore \"f1.txt\" into p0\n", F1),
    warned("E-SIMULATE-CLEANER", "let c: Pool<Twist> = simulate noisy under Twist\nstore \"f1.txt\" into p0\n", F1),
    warned("E-CONSENSUS-REPEATED", "let again: Pool<Recovered> = consensus_vote(good, coverage: 10x)\nstore \"f1.txt\" into p0\n", F1),
    warned("E-CONSENSUS-NOOP-COVERAGE", "let once: Pool<Recovered> = consensus_vote(noisy, coverage: 1x)\nstore \"f1.txt\" into p0\n", F1),
];

/// Every code that can be a warning: those the checker's sources give one, and
/// those errors.md says can be one.
pub fn codes_of_warnings() -> std::collections::BTreeSet<String> {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut codes = std::collections::BTreeSet::new();
    for file in std::fs::read_dir(folder.join("src")).unwrap() {
        let source = std::fs::read_to_string(file.unwrap().path()).unwrap();
        for call in [".warning(", ".warn("] {
            for (at, _) in source.match_indices(call) {
                // The code is an argument of the call, and one is left to a
                // variable only where it is an error as well.
                let given = source[at..].split([';', '{']).next().unwrap();
                codes.extend(given.split('"').filter(|part| part.starts_with("E-")).map(str::to_string));
            }
        }
    }
    for line in std::fs::read_to_string(folder.join("../docs/errors.md")).unwrap().lines().filter(|line| line.starts_with("| `E-")) {
        let mut columns = line.split('|').map(str::trim).skip(1);
        let (code, level) = (columns.next().unwrap(), columns.next().unwrap());
        if level.contains("warning") {
            codes.insert(code.trim_matches('`').to_string());
        }
    }
    codes
}
