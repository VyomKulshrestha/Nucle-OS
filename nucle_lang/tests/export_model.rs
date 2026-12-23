//! What `nucle hardware export` asks a lab to do, carried out on a model of
//! the lab and compared with what the program does.
//!
//! Random programs store and delete a few names in two pools, in statements,
//! `let`s and functions. The batch, done in order, must leave the lab with
//! exactly the files the program leaves, whatever the lab held before, and
//! must never destroy one copy of a file before the copy the program made
//! first exists.
#![cfg(feature = "runtime")]

use nucle_codec::stable_rng::StableRng;
use nucle_lang::hardware::{collect_hardware_requests, requests_of_program, HardwareRequest};
use nucle_lang::Effect;
use std::collections::BTreeSet;
use std::path::PathBuf;

const POOLS: [&str; 2] = ["hot", "cold"];
const NAMES: [&str; 3] = ["a.txt", "b.txt", "c.txt"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Form {
    Statement,
    Let,
    Function,
}

#[derive(Debug, Clone)]
struct Op {
    store: bool,
    /// `<pool>/<name>`.
    file: String,
    form: Form,
}

/// A program of `ops`, each written in its form.
fn source(ops: &[Op]) -> String {
    let mut text: String = POOLS.iter().map(|p| format!("pool {p}: DnaPool {{ codec: Ternary, redundancy: 1x, profile: Twist }}\n")).collect();
    for pool in POOLS {
        text += &format!("fn put_{pool}(name: File) returns Result<DnaFile, Str> {{ let r: Result<DnaFile, Str> = store name into {pool} }}\n");
        text += &format!("fn drop_{pool}(name: File) returns Result<Void, Str> {{ let r: Result<Void, Str> = delete name from {pool} confirm physical_key }}\n");
    }
    for (i, op) in ops.iter().enumerate() {
        let (pool, name) = op.file.split_once('/').unwrap();
        text += &match (op.store, op.form) {
            (true, Form::Statement) => format!("store \"{name}\" into {pool}\n"),
            (true, Form::Let) => format!("let r{i}: Result<DnaFile, Str> = store \"{name}\" into {pool}\n"),
            (true, Form::Function) => format!("let r{i}: Result<DnaFile, Str> = put_{pool}(\"{name}\")\n"),
            (false, Form::Statement) => format!("delete \"{name}\" from {pool} confirm physical_key\n"),
            (false, Form::Let) => format!("let r{i}: Result<Void, Str> = delete \"{name}\" from {pool} confirm physical_key\n"),
            (false, Form::Function) => format!("let r{i}: Result<Void, Str> = drop_{pool}(\"{name}\")\n"),
        };
    }
    text
}

fn random_ops(rng: &mut StableRng, forms: &[Form]) -> Vec<Op> {
    let mut held: BTreeSet<String> = BTreeSet::new();
    let mut ops = Vec::new();
    while ops.len() < 2 + rng.gen_range(0..8) {
        let file = format!("{}/{}", POOLS[rng.gen_range(0..2)], NAMES[rng.gen_range(0..3)]);
        let (store, form) = (rng.gen_range(0..5) < 3, forms[rng.gen_range(0..forms.len())]);
        // A statement that deletes what is not there stops the run.
        if !store && form == Form::Statement && !held.contains(&file) {
            continue;
        }
        if store { held.insert(file.clone()) } else { held.remove(&file) };
        ops.push(Op { store, file, form });
    }
    ops
}

fn after(ops: &[Op], mut held: BTreeSet<String>) -> BTreeSet<String> {
    for op in ops {
        if op.store { held.insert(op.file.clone()) } else { held.remove(&op.file) };
    }
    held
}

/// Every set of files a lab can hold before the program.
fn every_lab() -> impl Iterator<Item = BTreeSet<String>> {
    let all: Vec<String> = POOLS.iter().flat_map(|p| NAMES.iter().map(move |n| format!("{p}/{n}"))).collect();
    (0..1u32 << all.len()).map(move |set| all.iter().enumerate().filter(|(i, _)| set >> i & 1 == 1).map(|(_, f)| f.clone()).collect())
}

/// Carries `batch` out on every lab and checks it against `ops`.
fn check(ops: &[Op], batch: &[HardwareRequest]) {
    let text = || format!("{}\n{:?}", source(ops), batch.iter().map(|r| format!("{} {}", r.effect, r.target)).collect::<Vec<_>>());
    let mut seen = BTreeSet::new();
    for request in batch {
        assert!(seen.insert((request.effect == Effect::Synthesis, &request.target)), "asked for twice: {}", text());
    }
    for lab in every_lab() {
        let mut held = lab.clone();
        for request in batch {
            match request.effect {
                Effect::Synthesis => held.insert(request.target.clone()),
                Effect::Destructive => held.remove(&request.target),
                other => panic!("{other} in {}", text()),
            };
        }
        assert_eq!(held, after(ops, lab.clone()), "from {lab:?}: {}", text());
    }
    // Every file the program keeps from before its last delete of another on
    // is made before that one is destroyed.
    for (at, request) in batch.iter().enumerate().filter(|(_, r)| r.effect == Effect::Destructive) {
        let deleted = ops.iter().rposition(|op| !op.store && op.file == request.target).unwrap();
        let kept = after(&ops[..=deleted], BTreeSet::new()).into_iter().filter(|f| !ops[deleted..].iter().any(|op| !op.store && op.file == *f));
        for file in kept {
            let made = batch[..at].iter().any(|r| r.effect == Effect::Synthesis && r.target == file);
            assert!(made, "{} is destroyed before {file} is made: {}", request.target, text());
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_export_model_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in NAMES {
        std::fs::write(dir.join(name), name).unwrap();
    }
    dir
}

#[test]
fn a_batch_done_in_order_ends_as_the_program_does() {
    let dir = scratch("runs");
    let mut rng = StableRng::seed_from_u64(24);
    for _ in 0..250 {
        let ops = random_ops(&mut rng, &[Form::Statement, Form::Let, Form::Function]);
        let program = source(&ops);
        let mut plan = nucle_lang::compile(&program).unwrap_or_else(|e| panic!("{e}\n{program}"));
        let batch = requests_of_program(&mut plan, &dir).unwrap_or_else(|e| panic!("{e}\n{program}")).requests;
        check(&ops, &batch);

        // The model's idea of the program is the run's.
        let mut os = nucle_vfs::syscall::NucleOS::new(20);
        nucle_lang::execute_program(&mut os, &mut nucle_lang::compile(&program).unwrap(), &dir).unwrap();
        let left: BTreeSet<String> = os.catalog.list().iter().map(|f| f.filename.clone()).collect();
        assert_eq!(left, after(&ops, BTreeSet::new()), "{program}");
    }
}

/// Plain statements are read as written, with no run and no files.
#[test]
fn a_batch_read_off_statements_ends_as_the_program_does() {
    let mut rng = StableRng::seed_from_u64(25);
    for _ in 0..2_000 {
        let ops = random_ops(&mut rng, &[Form::Statement]);
        let plan = nucle_lang::compile(&source(&ops)).unwrap();
        check(&ops, &collect_hardware_requests(&plan.program));
    }
}

/// Two paths can be one stored file or two, by where a pool keeps them; only
/// a run knows.
#[test]
fn one_name_from_two_folders_takes_a_run() {
    let dir = scratch("folders");
    let program = "pool hot: DnaPool { codec: Ternary, redundancy: 1x, profile: Twist }\n\
                   store \"2025/report.txt\" into hot\nstore \"2026/report.txt\" into hot\n";
    let error = requests_of_program(&mut nucle_lang::compile(program).unwrap(), &dir).unwrap_err();
    assert!(error.contains("report.txt"), "{error}");
    for year in ["2025", "2026"] {
        std::fs::create_dir_all(dir.join(year)).unwrap();
        std::fs::write(dir.join(year).join("report.txt"), year).unwrap();
    }
    let batch = requests_of_program(&mut nucle_lang::compile(program).unwrap(), &dir).unwrap();
    let mut os = nucle_vfs::syscall::NucleOS::new(20);
    nucle_lang::execute_program(&mut os, &mut nucle_lang::compile(program).unwrap(), &dir).unwrap();
    let mut left: Vec<String> = os.catalog.list().iter().map(|f| f.filename.clone()).collect();
    let mut asked: Vec<String> = batch.requests.iter().map(|r| r.target.clone()).collect();
    left.sort();
    asked.sort();
    assert_eq!(asked, left);

    // One folder is no question, and the name read off the statement is the
    // one a run gives.
    let program = "pool hot: DnaPool { codec: Ternary, redundancy: 1x, profile: Twist }\nstore \"2025/report.txt\" into hot\n";
    let batch = requests_of_program(&mut nucle_lang::compile(program).unwrap(), std::path::Path::new("nowhere")).unwrap();
    let mut os = nucle_vfs::syscall::NucleOS::new(20);
    nucle_lang::execute_program(&mut os, &mut nucle_lang::compile(program).unwrap(), &dir).unwrap();
    assert_eq!(batch.requests[0].target, os.catalog.list()[0].filename);
}
