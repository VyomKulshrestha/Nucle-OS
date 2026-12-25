//! Runs programs the checker accepts and compares what they did with what
//! the checker promised (see docs/soundness.md):
//!
//! 1. every delete that ran carried `confirm physical_key`;
//! 2. no top-level declaration did more than `nucle explain`'s effect for
//!    it (`effects::effect_summary`) says it can;
//! 3. the interpreter never met a value the type checker should have ruled
//!    out, and no closure passed through a `Fn(...) -> T confirm ...` slot
//!    ran an operation beyond that ceiling (both are `RunTrace::faults`).
//!
//! The programs are the shipped examples plus several hundred generated
//! from a fixed seed: functions, closures held in `let`s and passed to
//! higher-order functions with and without effect ceilings, closures
//! returned from functions and passed on under other names, generic
//! functions over a pool's profile, recursion, `Result` functions with `?`
//! and `match`, enums (one of which carries a closure, and several of one
//! name in different bodies), a function imported
//! from a package, `test` blocks, loops over literal lists and over the
//! files a pool holds, branches, pipelines and `retain`
//! requirements, with an occasional missing confirmation or wrong ceiling
//! the checker has to reject. Operations are written wherever their result
//! has a use, not only as statements, and closures, parameters, patterns and
//! loop variables take the names of functions and of one another. Closures'
//! bodies hold `if`s and loops, and bind names in them; what `nucle explain`
//! says of the program as written is held to the run too, and `test` blocks
//! run as `nucle test` runs them.

mod shapes;

use nucle_codec::stable_rng::StableRng;
use nucle_lang::effects::{effect_summary, explained, written_in};
use nucle_lang::hardware::requests_of_program_on;
use nucle_lang::{
    compile, compile_for_simulation_on, execute_program, execute_test, pool_path, take_run_trace, CompileError, Declaration, Effect, Lexer, Parser, RunTrace,
    SimulationStep, When,
};
use nucle_vfs::syscall::NucleOS;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

fn rank(effect: Effect) -> u8 {
    match effect {
        Effect::Pure => 0,
        Effect::Sequencing => 1,
        Effect::Synthesis => 2,
        Effect::Destructive => 3,
    }
}

/// What one accepted program did, and every way it broke a promise.
struct Outcome {
    trace: RunTrace,
    violations: Vec<String>,
    /// Top-level declarations whose static effect was above what ran.
    over_approximated: usize,
    declarations_that_ran: usize,
    /// Whether everything worked, so that the plan had to be exactly what ran.
    planned_exactly: bool,
}

/// What the pools hold before some of the runs: files that a loop finds, two of
/// them in folders, whose last part a program can delete them by.
const KEPT: [&str; 4] = ["p0/f3.txt", "p0/old/f0.txt", "p1/old/f1.txt", "p1/f2.txt"];

/// A pool with the files `kept`.
fn pool_with(kept: &[&str], spare: &NucleOS) -> NucleOS {
    let mut os = NucleOS::new(1);
    os.primers = spare.primers.clone();
    for name in kept {
        os.dna_write(name, name.as_bytes(), 1).unwrap();
    }
    os
}

/// Holds the batch for a lab against the run, if that came to its end: it asks
/// for the files that the run made and left there, and for the end of all that
/// it deleted, by the names they have in their pools. `before` are the IDs of
/// what was there.
fn compare_with_export(source: &str, base_dir: &Path, kept: &[&str], before: &BTreeSet<String>, spare: &NucleOS, os: &NucleOS, trace: &RunTrace) -> Option<String> {
    let batch = match requests_of_program_on(&mut compile(source).unwrap(), base_dir, Some(pool_with(kept, spare))) {
        Ok(batch) => batch.requests,
        Err(why) => return Some(format!("the program ran, and has no batch: {why}")),
    };
    let asked = |effect: Effect| -> BTreeSet<String> { batch.iter().filter(|r| r.effect == effect && r.target.contains('/')).map(|r| r.target.clone()).collect() };
    let made: BTreeSet<String> = os.catalog.list().iter().filter(|file| !before.contains(&file.file_id)).map(|file| file.filename.clone()).collect();
    let deleted: BTreeSet<String> = trace.effects.iter().filter(|seen| seen.effect == Effect::Destructive).map(|seen| seen.target.clone()).collect();
    let (to_make, to_destroy) = (asked(Effect::Synthesis), asked(Effect::Destructive));
    (to_make != made || to_destroy != deleted).then(|| format!("the run made {made:?} and deleted {deleted:?}, and the batch asks for {to_make:?} and the end of {to_destroy:?}"))
}

/// `None` when the checker rejects `source`. `kept` is what the pools hold before.
/// With `export`, the batch for a lab is held against the run too.
fn run_monitored(source: &str, base_dir: &Path, spare: &NucleOS, kept: &[&str], export: bool) -> Option<Outcome> {
    let mut plan = match compile(source) {
        Ok(plan) => plan,
        Err(CompileError::Type(_)) | Err(CompileError::Parse(_)) | Err(CompileError::Lex(_)) => return None,
        Err(other) => panic!("unexpected compile failure: {other}"),
    };
    let promised = effect_summary(&plan.program);
    // As the program is written, with its `if`s and loops unresolved.
    let written = Parser::new(Lexer::new(source).tokenize().unwrap()).parse_program().unwrap();
    let (as_written, explained) = (effect_summary(&written), explained(&written));
    let mut os = pool_with(kept, spare);
    let before: BTreeSet<String> = os.catalog.list().iter().map(|file| file.file_id.clone()).collect();
    // A run may stop early (a delete of a file an earlier delete already
    // removed); what it did up to there must still keep every promise.
    let finished = execute_program(&mut os, &mut plan, base_dir).is_ok();
    let mut trace = take_run_trace();
    let (planned_exactly, unplanned) = compare_with_plan(source, &trace, finished, kept);
    let not_asked = if finished && export { compare_with_export(source, base_dir, kept, &before, spare, &os, &trace) } else { None };
    for at in 0..plan.program.declarations.len() {
        if matches!(plan.program.declarations[at], Declaration::Test(_)) {
            let mut os = NucleOS::new(1);
            os.primers = spare.primers.clone();
            let _ = execute_test(&mut os, &plan.program, at, base_dir);
            let of_test = take_run_trace();
            // The rest ran above.
            trace.effects.extend(of_test.effects.into_iter().filter(|seen| seen.declaration == at));
            trace.faults.extend(of_test.faults);
            trace.wrong_enum = trace.wrong_enum.or(of_test.wrong_enum);
        }
    }

    let mut violations = Vec::new();
    violations.extend(unplanned);
    violations.extend(not_asked);
    for warning in plan.type_report.diagnostics.iter().filter(|d| d.level == nucle_lang::DiagnosticLevel::Warning) {
        if !shapes::warnings::WARNED.iter().any(|warned| warned.code == warning.code) {
            violations.push(format!("{} is a warning here, and has no program in shapes/warnings.rs: {}", warning.code, warning.message));
        }
    }
    let mut worst = vec![None::<Effect>; promised.declarations.len()];
    for seen in &trace.effects {
        if seen.effect == Effect::Destructive && !seen.confirmed {
            violations.push(format!("delete of {} ran without confirm physical_key", seen.target));
        }
        let at = written_in(&written, &plan.program.declarations[seen.declaration]).expect("every declaration of a checked program was written");
        for (what, reported) in [("nucle explain", &explained.declarations[at]), ("the report of the program as written", &as_written.declarations[at])] {
            if rank(seen.effect) > rank(reported.effect) {
                violations.push(format!("a {} operation on {} ran in {} '{}', which is {} per {what}", seen.effect, seen.target, reported.kind, reported.name, reported.effect));
            }
        }
        let declared = &promised.declarations[seen.declaration];
        if rank(seen.effect) > rank(declared.effect) {
            violations.push(format!(
                "declaration {} ({} '{}') is {} per the report of the checked program but ran a {} operation on {}",
                seen.declaration, declared.kind, declared.name, declared.effect, seen.effect, seen.target
            ));
        }
        let slot = &mut worst[seen.declaration];
        if slot.is_none_or(|w| rank(seen.effect) > rank(w)) {
            *slot = Some(seen.effect);
        }
    }
    violations.extend(trace.faults.iter().map(|f| format!("type fault: {f}")));
    // The one place a value may be of another shape than its type says, if
    // the checker warned of it there.
    if let Some((line, why)) = &trace.wrong_enum {
        let warned = plan.type_report.diagnostics.iter().any(|d| d.code == "E-ENUM-NAME-CLASH" && (d.span.line..=d.span.end_line).contains(line));
        if !warned {
            violations.push(format!("stopped at line {line} without a warning: {why}"));
        }
    }
    let declarations_that_ran = worst.iter().filter(|w| w.is_some()).count();
    let over_approximated = worst
        .iter()
        .zip(&promised.declarations)
        .filter(|(w, d)| w.is_some_and(|w| rank(d.effect) > rank(w)))
        .count();
    Some(Outcome { trace, violations, over_approximated, declarations_that_ran, planned_exactly })
}

/// Holds a program's plan against what its run did. Everything the run did is
/// in the plan, in order, and never in a step whose condition was not met. If
/// all of it worked, the steps whose conditions were met are exactly what ran.
/// Gives back whether that last comparison was made, and what is wrong.
fn compare_with_plan(source: &str, trace: &RunTrace, finished: bool, kept: &[&str]) -> (bool, Option<String>) {
    let kept: Vec<String> = kept.iter().map(ToString::to_string).collect();
    let plan = compile_for_simulation_on(source, None, Some(&kept)).expect("it compiled before");
    // By number in the plan, which is what a condition goes by.
    let steps: Vec<(usize, String, Vec<&When>)> = plan
        .steps
        .iter()
        .enumerate()
        .filter_map(|(number, step)| match step.operation() {
            SimulationStep::Store { file, pool, .. } => Some((number, format!("store {}", pool_path(pool, file)), step.conditions())),
            SimulationStep::Delete { file, pool, .. } => Some((number, format!("delete {}", pool_path(pool, file)), step.conditions())),
            _ => None,
        })
        .collect();
    let shown = || plan.steps.iter().map(|step| format!("\n      {step}")).collect::<String>();
    let ran: Vec<String> = trace.effects.iter().map(|seen| format!("{} {}", if seen.effect == Effect::Destructive { "delete" } else { "store" }, seen.target)).collect();
    // A loop over files that only the run knows is one step for all of them.
    // A call that may repeat itself for ever is shown twice at most, and a note
    // says what kinds of operation that leaves out.
    let for_each = |op: &str| steps.iter().any(|(_, step, _)| step.split_once("(each file in").is_some_and(|(before, _)| op.starts_with(before)));
    let loops = steps.iter().any(|(_, step, _)| step.contains("(each file in"));
    let left_out: Vec<&str> = plan.optimiser_notes.iter().filter_map(|note| note.split_once("what it leaves out ")).map(|(_, may)| may).collect();
    let abridged = loops || !left_out.is_empty();
    // Even then an operation is in some line, a delete above all: a note is no
    // place to learn of one.
    let accounted_for = |op: &str| {
        let kind = op.split(' ').next().unwrap();
        (loops || left_out.iter().any(|may| may.contains(kind))) && (steps.iter().any(|(_, step, _)| step == op) || for_each(op))
    };

    let mut worked: HashMap<usize, bool> = HashMap::new();
    let mut all_worked = true;
    let mut next = 0;
    for (op, this_worked) in &trace.attempts {
        let met = |when: &&When| match when {
            When::Operation { step, succeeds, .. } => worked.get(step).is_none_or(|worked| worked == succeeds),
            // Something else in the call can have failed.
            When::Call { succeeds, .. } => *succeeds || !all_worked,
            When::Variant { .. } => true,
        };
        match steps[next..].iter().position(|(_, step, conditions)| step == op && conditions.iter().all(met)) {
            Some(at) => {
                worked.insert(steps[next + at].0, *this_worked);
                next += at + 1;
            }
            // What did not get as far as the pool can be told otherwise there.
            None if !this_worked && !ran.contains(op) => {}
            None if accounted_for(op) => {}
            None => return (false, Some(format!("`{op}` ran and is not in the plan, not there in order, or under a condition that was not met:\n    ran {:?}\n    plan:{}", trace.attempts, shown()))),
        }
        all_worked &= this_worked;
    }
    let unknown = steps.iter().any(|(_, _, conditions)| conditions.iter().any(|when| matches!(when, When::Variant { .. })));
    if !finished || !all_worked || abridged || unknown {
        return (false, None);
    }
    let holds = |when: &&When| matches!(when, When::Operation { succeeds: true, .. } | When::Call { succeeds: true, .. });
    let expected: Vec<&String> = steps.iter().filter(|(_, _, conditions)| conditions.iter().all(holds)).map(|(_, step, _)| step).collect();
    let did: Vec<&String> = trace.attempts.iter().map(|(op, _)| op).collect();
    let differs = (expected != did).then(|| format!("everything worked, and the plan is another than what ran:\n    ran {did:?}\n    plan:{}", shown()));
    (true, differs)
}

#[test]
fn shipped_examples_keep_their_effect_and_type_promises_when_run() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("docs/examples");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&examples)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "nsl"))
        .collect();
    files.sort();

    let spare = NucleOS::new(100);
    let (mut ran, mut operations) = (0, 0);
    let mut violations = Vec::new();
    for path in &files {
        let source = std::fs::read_to_string(path).unwrap();
        let Some(outcome) = run_monitored(&source, &examples, &spare, &[], true) else { continue };
        ran += 1;
        operations += outcome.trace.effects.len();
        violations.extend(outcome.violations.into_iter().map(|v| format!("{}: {v}", path.file_name().unwrap().to_string_lossy())));
    }
    eprintln!("{ran} of {} examples compiled and ran {operations} stores and deletes", files.len());
    assert!(ran >= 20, "only {ran} examples compiled and ran");
    assert!(operations >= 40, "the examples ran only {operations} stores and deletes");
    assert!(violations.is_empty(), "{} broken promises:\n{}", violations.len(), violations.join("\n"));
}

/// Builds random NucleScript programs from a seed.
struct Gen {
    rng: StableRng,
    next_name: usize,
    void_fns: Vec<String>,
    file_fns: Vec<String>,
    result_fns: Vec<String>,
    /// Higher-order functions and the ceiling on their `Fn()` parameter.
    hofs: Vec<(String, Ceiling)>,
    /// Functions returning a closure the caller cannot see into.
    makers: Vec<String>,
    /// Functions taking a pool: generic over its profile, or `Pool<Illumina>`.
    generic_fns: Vec<String>,
    /// Functions of any pool whose closures' types name its profile.
    keeps: Vec<String>,
    /// Functions that call themselves until the call-depth limit stops them.
    recursive_fns: Vec<String>,
    /// Names `let`-bound in the block being written, which it cannot bind
    /// again (`E-BINDING-DUPLICATE`).
    bound: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Ceiling {
    None,
    Hardware,
    PhysicalKey,
}

impl Ceiling {
    fn suffix(self) -> &'static str {
        match self {
            Ceiling::None => "",
            Ceiling::Hardware => " confirm hardware",
            Ceiling::PhysicalKey => " confirm physical_key",
        }
    }
}

/// What a generated body does, so a closure's type can name a ceiling
/// that fits it.
#[derive(Default)]
struct BodyEffects {
    deletes: bool,
    stores: bool,
}

impl Gen {
    fn new(seed: u64) -> Self {
        Gen {
            rng: StableRng::seed_from_u64(seed),
            next_name: 0,
            void_fns: vec![],
            file_fns: vec![],
            result_fns: vec![],
            hofs: vec![],
            makers: vec![],
            generic_fns: vec![],
            keeps: vec![],
            recursive_fns: vec![],
            bound: vec![],
        }
    }

    fn name(&mut self, prefix: &str) -> String {
        self.next_name += 1;
        format!("{prefix}{}", self.next_name)
    }

    fn chance(&mut self, p: f64) -> bool {
        self.rng.gen_f64() < p
    }

    /// A name for something that hides whatever else has it: a parameter, a
    /// pattern or a loop's file. Half the time it is a function's, or one
    /// that other bindings have too.
    fn hiding_name(&mut self, usual: &str) -> String {
        let mut names = vec!["step".to_string(), "action".to_string()];
        names.extend(self.void_fns.iter().cloned());
        names.extend(self.bound.iter().cloned());
        if self.chance(0.5) {
            self.pick(&names).to_string()
        } else {
            usual.to_string()
        }
    }

    /// A name for a `let` holding a closure that takes nothing. Now and then
    /// it is that of a function taking nothing, so that later calls to the
    /// function in the same block mean the closure.
    fn closure_name(&mut self, prefix: &str) -> String {
        let free: Vec<String> = self.void_fns.iter().filter(|f| !self.bound.contains(f)).cloned().collect();
        let name = if !free.is_empty() && self.chance(0.4) { self.pick(&free).to_string() } else { self.name(prefix) };
        self.bound.push(name.clone());
        name
    }

    /// Writes `write`'s block, in which nothing is `let`-bound yet but what
    /// `inherits` says a closure's body sees of the block around it.
    fn block(&mut self, inherits: bool, write: impl FnOnce(&mut Self) -> String) -> String {
        let outer = self.bound.clone();
        if !inherits {
            self.bound.clear();
        }
        let block = write(self);
        self.bound = outer;
        block
    }

    /// A `store` or a `delete`, its result put to use in one of the places
    /// an expression can hold it: a call's argument, an enum's or an `Ok`'s
    /// payload, what a `match` looks at or gives, or a closure's argument.
    fn op_in_place(&mut self, indent: &str, delete: bool) -> String {
        let (file, pool) = (self.file(), self.pool());
        let (op, held, sink) = if delete {
            let confirm = self.delete_confirm();
            (format!("delete {file} from {pool}{confirm}"), "Void", "drop_result")
        } else {
            (format!("store {file} into {pool}"), "DnaFile", "file_result")
        };
        let v = self.name("used");
        match self.rng.gen_range(0..7) {
            0 | 1 => format!("{indent}let {v}: Void = {sink}({op})\n"),
            2 => format!("{indent}let {v}: Void = {sink}(match Ok({op}) {{\n{indent}    Ok(inner) => inner,\n{indent}    Err(why) => {op},\n{indent}}})\n"),
            3 if delete => format!("{indent}let {v}: Held = Held::Removed({op})\n"),
            3 => format!("{indent}let {v}: Held = Held::Stored({op})\n"),
            4 => {
                let (f, g) = (self.quiet_call(), self.quiet_call());
                let (ok, why) = (self.hiding_name("done"), self.hiding_name("why"));
                format!("{indent}let {v}: Void = match ({op}) {{\n{indent}    Ok({ok}) => {f},\n{indent}    Err({why}) => {g},\n{indent}}}\n")
            }
            5 => {
                let c = self.name("takes");
                format!("{indent}let {c}: Fn(Result<{held}, Str>) -> Void = fn(r: Result<{held}, Str>) -> Void {{ }}\n{indent}let {v}: Void = {c}({op})\n")
            }
            _ => format!("{indent}let {v}: Void = {sink}(pass_{sink}({op}))\n"),
        }
    }

    /// A call returning nothing, for a `match` arm: often of a function
    /// whose name the pattern may have taken.
    fn quiet_call(&mut self) -> String {
        if self.void_fns.is_empty() || self.chance(0.3) {
            return "quiet()".to_string();
        }
        format!("{}()", self.pick(&self.void_fns.clone()))
    }

    fn pick<'a>(&mut self, items: &'a [String]) -> &'a str {
        &items[self.rng.gen_range(0..items.len())]
    }

    /// Half the time, a higher-order function to pass a closure to.
    fn some_hof(&mut self) -> Option<String> {
        if self.hofs.is_empty() || !self.chance(0.5) {
            return None;
        }
        let i = self.rng.gen_range(0..self.hofs.len());
        Some(self.hofs[i].0.clone())
    }

    fn file(&mut self) -> String {
        format!("\"f{}.txt\"", self.rng.gen_range(0..4))
    }

    fn pool(&mut self) -> String {
        format!("p{}", self.rng.gen_range(0..2))
    }

    /// Usually `confirm physical_key`; now and then nothing, which the
    /// checker must reject.
    fn delete_confirm(&mut self) -> &'static str {
        if self.chance(0.04) {
            ""
        } else {
            " confirm physical_key"
        }
    }

    /// One operation a closure body can hold, kept to what `ceiling`
    /// allows except for the occasional deliberate mismatch.
    fn simple_op(&mut self, ceiling: Ceiling, effects: &mut BodyEffects) -> String {
        // A call reaches whatever that function does, closures it binds
        // included; whether that fits `ceiling` is for the checker to work
        // out.
        if !self.void_fns.is_empty() && self.chance(0.2) {
            let f = self.pick(&self.void_fns.clone()).to_string();
            let v = self.name("done");
            return format!("let {v}: Void = {f}()");
        }
        let fits = !self.chance(0.05);
        let want_delete = match (ceiling, fits) {
            (Ceiling::Hardware, true) => false,
            (Ceiling::PhysicalKey, true) => self.chance(0.7),
            (Ceiling::Hardware, false) => true,
            (Ceiling::PhysicalKey, false) => false,
            (Ceiling::None, _) => self.chance(0.5),
        };
        let (file, pool) = (self.file(), self.pool());
        if want_delete {
            effects.deletes = true;
            if self.chance(0.25) {
                return self.op_in_place("", true).trim_end().to_string();
            }
            let confirm = self.delete_confirm();
            return format!("delete {file} from {pool}{confirm}");
        }
        match (ceiling, fits) {
            (Ceiling::PhysicalKey, true) => {
                if self.chance(0.5) {
                    format!("simulate store {file} into {pool}")
                } else {
                    format!("retrieve from {pool}")
                }
            }
            _ => {
                effects.stores = true;
                if self.chance(0.25) {
                    return self.op_in_place("", false).trim_end().to_string();
                }
                format!("store {file} into {pool}")
            }
        }
    }

    /// The ceiling a closure's own type declares for a body with
    /// `effects`: none, the one that fits, or (rarely) the wrong one.
    fn closure_ceiling(&mut self, effects: &BodyEffects) -> Ceiling {
        if self.chance(0.5) {
            return Ceiling::None;
        }
        let fitting = if effects.deletes && effects.stores {
            // No single ceiling covers both; the checker must refuse
            // whichever is written.
            if self.chance(0.5) {
                Ceiling::Hardware
            } else {
                Ceiling::PhysicalKey
            }
        } else if effects.deletes {
            Ceiling::PhysicalKey
        } else {
            Ceiling::Hardware
        };
        if self.chance(0.05) {
            if fitting == Ceiling::Hardware {
                Ceiling::PhysicalKey
            } else {
                Ceiling::Hardware
            }
        } else {
            fitting
        }
    }

    fn closure_literal(&mut self, ceiling: Ceiling, indent: &str, effects: &mut BodyEffects) -> String {
        let count = 1 + self.rng.gen_range(0..2);
        let body = self.block(true, |gen| {
            let mut body = String::new();
            if gen.chance(0.3) {
                body.push_str(&gen.bound_in_a_block(ceiling, &format!("{indent}    "), effects));
            }
            for _ in 0..count {
                let op = gen.simple_op(ceiling, effects);
                body.push_str(&format!("{indent}    {op}\n"));
            }
            body
        });
        format!("fn() -> Void {{\n{body}{indent}}}")
    }

    /// An `if` or a loop over a list that the checker resolves, around
    /// `body`, which is written with one more indent.
    fn in_a_block(&mut self, indent: &str, body: &str) -> String {
        let idle = match self.rng.gen_range(0..3) {
            0 => format!("{indent}    delete \"f0.txt\" from p0 confirm physical_key\n"),
            _ => format!("{indent}    retrieve from p0\n"),
        };
        match self.rng.gen_range(0..4) {
            0 => format!("{indent}if 2 > 1 {{\n{body}{indent}}}\n"),
            1 => format!("{indent}if 2 > 1 {{\n{body}{indent}}} else {{\n{idle}{indent}}}\n"),
            2 => format!("{indent}if 1 > 2 {{\n{idle}{indent}}} else {{\n{body}{indent}}}\n"),
            _ => format!("{indent}for item in [\"f0.txt\"] {{\n{body}{indent}}}\n"),
        }
    }

    /// A closure bound in such a block and called after it, often by a name
    /// a function has: if the block's `let` were passed over, the function
    /// would run. Now and then the block is one that does not run it, and
    /// the function is what is called.
    fn bound_in_a_block(&mut self, ceiling: Ceiling, indent: &str, effects: &mut BodyEffects) -> String {
        let free: Vec<String> = self.void_fns.iter().filter(|f| !self.bound.contains(f)).cloned().collect();
        if free.is_empty() {
            return String::new();
        }
        let step = self.pick(&free).to_string();
        let op = self.simple_op(ceiling, effects);
        let done = self.name("done");
        let bound = format!("{indent}    let {step}: Fn() -> Void = fn() -> Void {{\n{indent}        {op}\n{indent}    }}\n");
        let block = if self.chance(0.2) {
            format!("{indent}if 2 > 1 {{\n{indent}    retrieve from p0\n{indent}}} else {{\n{bound}{indent}}}\n")
        } else {
            self.bound.push(step.clone());
            self.in_a_block(indent, &bound)
        };
        format!("{block}{indent}let {done}: Void = {step}()\n")
    }

    /// A call to a closure called `wipe`, which does nothing. Were the `let`
    /// that binds it passed over, in a block of a closure's body or because
    /// the call it binds is to a name a function has too, this would be a
    /// call to the function `wipe`, which deletes.
    fn hides_a_delete(&mut self, indent: &str) -> Option<String> {
        if self.bound.iter().any(|name| name == "wipe" || name == "pick_file") {
            return None;
        }
        let deeper = format!("{indent}    ");
        let (closure, made, done, v) = (self.name("hides"), self.name("made"), self.name("done"), self.name("done"));
        let hof = if self.hofs.is_empty() || self.chance(0.3) { None } else { Some(self.hofs[self.rng.gen_range(0..self.hofs.len())].clone()) };
        let (before, body) = if self.chance(0.6) {
            let block = self.in_a_block(&deeper, &format!("{deeper}    let wipe: Fn() -> Void = fn() -> Void {{ }}\n"));
            (String::new(), format!("{block}{deeper}let {done}: Void = wipe()\n"))
        } else {
            let ceiling = match hof {
                Some((_, Ceiling::PhysicalKey)) => Ceiling::PhysicalKey,
                _ => Ceiling::Hardware,
            };
            let ty = format!("Fn() -> Void{}", ceiling.suffix());
            self.bound.extend(["wipe".to_string(), "pick_file".to_string()]);
            let before = format!(
                "{indent}let pick_file: Fn() -> {ty} = fn() -> {ty} {{\n{deeper}let {made}: {ty} = fn() -> Void {{ }}\n{indent}}}\n{indent}let wipe: {ty} = pick_file()\n"
            );
            (before, format!("{deeper}let {done}: Void = wipe()\n"))
        };
        Some(match hof {
            Some((hof, _)) => format!("{before}{indent}let {v}: Void = {hof}(fn() -> Void {{\n{body}{indent}}})\n"),
            None => format!("{before}{indent}let {closure}: Fn() -> Void = fn() -> Void {{\n{body}{indent}}}\n{indent}let {v}: Void = {closure}()\n"),
        })
    }

    /// Loops over lists inside one another, two or three deep, each variable
    /// often called what an item of a loop around it is. An item means what
    /// it means where its list is, however many scopes it is read from: at
    /// the bottom here, in a closure that may be under a ceiling.
    fn nested_loops(&mut self, indent: &str) -> String {
        let (gone, idle) = (self.name("gone"), self.name("idle"));
        let mut out = format!(
            "{indent}let {gone}: Fn() -> Void = fn() -> Void {{\n{indent}    delete \"f0.txt\" from p0 confirm physical_key\n{indent}}}\n{indent}let {idle}: Fn() -> Void = fn() -> Void {{ }}\n"
        );
        let mut closures = vec![gone.clone(), idle.clone()];
        let mut items: Vec<String> = Vec::new();
        let (mut deeper, mut ends) = (indent.to_string(), Vec::new());
        if self.chance(0.3) {
            let (c, v) = (self.name("runs"), self.name("done"));
            out.push_str(&format!("{deeper}let {c}: Fn() -> Void = fn() -> Void {{\n"));
            ends.push(format!("{deeper}}}\n{deeper}let {v}: Void = {c}()\n"));
            deeper.push_str("    ");
        }
        for _ in 0..2 + self.rng.gen_range(0..2) {
            let (mut item, mut each) = (self.pick(&closures.clone()).to_string(), self.name("each"));
            if !items.is_empty() && self.chance(0.4) {
                // The variable takes the name of an item a loop around this
                // one goes over, and stands for the other closure.
                each = self.pick(&items.clone()).to_string();
                item = if each == gone { idle.clone() } else { gone.clone() };
            } else if self.chance(0.4) {
                each = self.pick(&closures.clone()).to_string();
            } else if self.chance(0.1) {
                each = "wipe".to_string();
            }
            items.push(item.clone());
            out.push_str(&format!("{deeper}for {each} in [{item}] {{\n"));
            ends.push(format!("{deeper}}}\n"));
            deeper.push_str("    ");
            closures.push(each);
            match self.rng.gen_range(0..8) {
                0 => {
                    out.push_str(&format!("{deeper}if 2 > 1 {{\n"));
                    ends.push(format!("{deeper}}}\n"));
                    deeper.push_str("    ");
                }
                1 => {
                    let (c, v, k) = (self.name("hides"), self.name("done"), self.pick(&closures.clone()).to_string());
                    let passed = self.pick(&closures.clone()).to_string();
                    out.push_str(&format!("{deeper}let {c}: Fn(Fn() -> Void) -> Void = fn({k}: Fn() -> Void) -> Void {{\n"));
                    ends.push(format!("{deeper}}}\n{deeper}let {v}: Void = {c}({passed})\n"));
                    deeper.push_str("    ");
                }
                _ => {}
            }
        }
        // Often the outermost variable, whose item most loops come between.
        let step = if self.chance(0.5) { closures[2].clone() } else { self.pick(&closures.clone()).to_string() };
        let (v, w) = (self.name("done"), self.name("inner"));
        let literal = format!("fn() -> Void {{\n{deeper}    let {w}: Void = {step}()\n{deeper}}}");
        let held: Vec<String> = self.hofs.iter().filter(|(_, k)| matches!(k, Ceiling::Hardware)).map(|(hof, _)| hof.clone()).collect();
        match if held.is_empty() || self.chance(0.3) { self.some_hof() } else { Some(self.pick(&held).to_string()) } {
            Some(hof) => out.push_str(&format!("{deeper}let {v}: Void = {hof}({literal})\n")),
            None => {
                let (c, ceiling) = (self.name("last"), if self.chance(0.5) { Ceiling::Hardware } else { Ceiling::None }.suffix());
                out.push_str(&format!("{deeper}let {c}: Fn() -> Void{ceiling} = {literal}\n{deeper}let {v}: Void = {c}()\n"));
            }
        }
        out.extend(ends.into_iter().rev());
        out
    }

    /// One statement in a function body (`in_result_fn` allows `?`) or at
    /// top level; `result_vars` are `Result<DnaFile, Str>` bindings in
    /// scope.
    fn statement(&mut self, indent: &str, in_result_fn: bool, result_vars: &mut Vec<String>) -> String {
        loop {
            let (file, pool) = (self.file(), self.pool());
            match self.rng.gen_range(0..42) {
                0 | 1 => return format!("{indent}store {file} into {pool}\n"),
                2 => return format!("{indent}simulate store {file} into {pool}\n"),
                3 | 4 => {
                    let confirm = self.delete_confirm();
                    return format!("{indent}delete {file} from {pool}{confirm}\n");
                }
                5 => return format!("{indent}retrieve from {pool}\n"),
                6 => {
                    let v = self.name("stored");
                    result_vars.push(v.clone());
                    return format!("{indent}let {v}: Result<DnaFile, Str> = store {file} into {pool}\n");
                }
                7 => {
                    let v = self.name("removed");
                    let confirm = self.delete_confirm();
                    return format!("{indent}let {v}: Result<Void, Str> = delete {file} from {pool}{confirm}\n");
                }
                8 if !self.void_fns.is_empty() => {
                    let f = self.pick(&self.void_fns.clone()).to_string();
                    let v = self.name("done");
                    return format!("{indent}let {v}: Void = {f}()\n");
                }
                9 if !self.file_fns.is_empty() => {
                    let f = self.pick(&self.file_fns.clone()).to_string();
                    let v = self.name("done");
                    return format!("{indent}let {v}: Void = {f}({file})\n");
                }
                10 => {
                    let mut effects = BodyEffects::default();
                    let literal = self.closure_literal(Ceiling::None, indent, &mut effects);
                    let ceiling = self.closure_ceiling(&effects);
                    let (c, v) = (self.closure_name("step"), self.name("done"));
                    return format!("{indent}let {c}: Fn() -> Void{} = {literal}\n{indent}let {v}: Void = {c}()\n", ceiling.suffix());
                }
                11 if !self.hofs.is_empty() => {
                    let (hof, ceiling) = self.hofs[self.rng.gen_range(0..self.hofs.len())].clone();
                    let mut effects = BodyEffects::default();
                    let literal = self.closure_literal(ceiling, indent, &mut effects);
                    let v = self.name("done");
                    if self.chance(0.5) {
                        return format!("{indent}let {v}: Void = {hof}({literal})\n");
                    }
                    let c = self.closure_name("action");
                    return format!("{indent}let {c}: Fn() -> Void{} = {literal}\n{indent}let {v}: Void = {hof}({c})\n", ceiling.suffix());
                }
                12 if !self.result_fns.is_empty() => {
                    let f = self.pick(&self.result_fns.clone()).to_string();
                    if in_result_fn && self.chance(0.5) {
                        let v = self.name("file");
                        return format!("{indent}let {v}: DnaFile = {f}()?\n");
                    }
                    let v = self.name("outcome");
                    result_vars.push(v.clone());
                    return format!("{indent}let {v}: Result<DnaFile, Str> = {f}()\n");
                }
                14 if !self.makers.is_empty() => {
                    // A closure out of a function: called, or handed to a
                    // higher-order function, whose ceiling it cannot meet.
                    let maker = self.pick(&self.makers.clone()).to_string();
                    let (g, v) = (self.closure_name("made"), self.name("done"));
                    let call = match self.some_hof() {
                        Some(hof) => format!("{hof}({g})"),
                        None => format!("{g}()"),
                    };
                    return format!("{indent}let {g}: Fn() -> Void = {maker}()\n{indent}let {v}: Void = {call}\n");
                }
                15 => {
                    // A closure under a second name.
                    let mut effects = BodyEffects::default();
                    let literal = self.closure_literal(Ceiling::None, indent, &mut effects);
                    let (c, h, v) = (self.closure_name("step"), self.closure_name("alias"), self.name("done"));
                    let call = match self.some_hof() {
                        Some(hof) => format!("{hof}({h})"),
                        None => format!("{h}()"),
                    };
                    return format!("{indent}let {c}: Fn() -> Void = {literal}\n{indent}let {h}: Fn() -> Void = {c}\n{indent}let {v}: Void = {call}\n");
                }
                16 if !self.generic_fns.is_empty() => {
                    let f = self.pick(&self.generic_fns.clone()).to_string();
                    let v = self.name("done");
                    return format!("{indent}let {v}: Void = {f}({pool})\n");
                }
                17 if !self.recursive_fns.is_empty() && self.chance(0.3) => {
                    let f = self.pick(&self.recursive_fns.clone()).to_string();
                    let v = self.name("done");
                    return format!("{indent}let {v}: Void = {f}()\n");
                }
                18 if !self.void_fns.is_empty() => {
                    // A plain enum, matched to pick which function runs.
                    let f = self.pick(&self.void_fns.clone()).to_string();
                    let g = self.pick(&self.void_fns.clone()).to_string();
                    let (j, v) = (self.name("job"), self.name("done"));
                    let variant = if self.chance(0.5) { "Job::Keep".to_string() } else { format!("Job::Wipe({file})") };
                    // Named like the function its arm calls, the pattern is
                    // no closure, so the call still means the function.
                    let why = if self.chance(0.3) { g.clone() } else { self.hiding_name("why") };
                    return format!(
                        "{indent}let {j}: Job = {variant}\n{indent}let {v}: Void = match {j} {{\n{indent}    Keep => {f}(),\n{indent}    Wipe({why}) => {g}(),\n{indent}}}\n"
                    );
                }
                19 => {
                    // A closure carried by an enum and taken out by a match:
                    // the checker cannot see into it, so handing it to a
                    // higher-order function with a ceiling must be refused.
                    let mut effects = BodyEffects::default();
                    let literal = self.closure_literal(Ceiling::None, indent, &mut effects);
                    let (t, v) = (self.name("task"), self.name("done"));
                    let step = self.hiding_name("step");
                    let call = match self.some_hof() {
                        Some(hof) => format!("{hof}({step})"),
                        None => format!("{step}()"),
                    };
                    return format!(
                        "{indent}let {t}: Task = Task::Run({literal})\n{indent}let {v}: Void = match {t} {{\n{indent}    Run({step}) => {call},\n{indent}}}\n"
                    );
                }
                20 => {
                    // A function imported from a package stores into the
                    // pool the package declares.
                    let v = self.name("kept");
                    return format!("{indent}let {v}: DnaFile = archive_with_guarantee({file}, medical_archive, illumina_recovery)\n");
                }
                21 => {
                    // A loop over the files a pool holds when the program
                    // runs: it deletes each one, or copies each into a pool.
                    let (from, to) = (self.pool(), self.pool());
                    let f = self.hiding_name("f");
                    let mut body = if self.chance(0.5) {
                        let confirm = self.delete_confirm();
                        format!("delete {f} from {from}{confirm}")
                    } else {
                        format!("store {f} into {to}")
                    };
                    if self.chance(0.4) {
                        // A closure the pass binds, after a call to a
                        // function that may have the same name.
                        let call = self.quiet_call();
                        body = self.block(true, |gen| {
                            let literal = gen.closure_literal(Ceiling::None, &format!("{indent}    "), &mut BodyEffects::default());
                            let (v, c) = (gen.name("done"), gen.closure_name("step"));
                            format!("{body}\n{indent}    let {v}: Void = {call}\n{indent}    let {c}: Fn() -> Void = {literal}")
                        });
                    }
                    return format!("{indent}for {f} in files of {from} {{\n{indent}    {body}\n{indent}}}\n");
                }
                22..=24 => {
                    let delete = self.chance(0.5);
                    return self.op_in_place(indent, delete);
                }
                25 if in_result_fn => {
                    // `?` on an operation, whose failure ends the function.
                    let v = self.name("got");
                    if self.chance(0.5) {
                        return format!("{indent}let {v}: DnaFile = (store {file} into {pool})?\n");
                    }
                    let confirm = self.delete_confirm();
                    return format!("{indent}let {v}: Void = (delete {file} from {pool}{confirm})?\n");
                }
                26 => {
                    // A closure whose parameter hides whatever has its name,
                    // called with a closure or handed to a function that
                    // calls it with one that deletes.
                    let k = self.hiding_name("k");
                    let (c, v, w) = (self.name("runs"), self.name("done"), self.name("inner"));
                    let literal = format!("fn({k}: Fn() -> Void) -> Void {{\n{indent}    let {w}: Void = {k}()\n{indent}}}");
                    let call = match self.rng.gen_range(0..3) {
                        0 => format!("hands_a_delete({c})"),
                        1 => format!("hands_a_delete_held({c})"),
                        _ => format!("{c}({})", self.closure_literal(Ceiling::None, indent, &mut BodyEffects::default())),
                    };
                    return format!("{indent}let {c}: Fn(Fn() -> Void) -> Void = {literal}\n{indent}let {v}: Void = {call}\n");
                }
                34 | 35 => return self.nested_loops(indent),
                36 | 37 => return self.bound_from(indent, in_result_fn),
                38..=40 => return self.closure_through_values(indent, in_result_fn),
                41 if !self.keeps.is_empty() => {
                    let f = self.pick(&self.keeps.clone()).to_string();
                    let ((pool, profile), v) = (if self.chance(0.5) { ("p0", "Illumina") } else { ("p1", "Twist") }, self.name("kept"));
                    return format!("{indent}let {v}: Pool<{profile}> = {f}({pool})\n");
                }
                33 => {
                    if let Some(statement) = self.hides_a_delete(indent) {
                        return statement;
                    }
                }
                28 => {
                    let block = self.bound_in_a_block(Ceiling::None, indent, &mut BodyEffects::default());
                    if !block.is_empty() {
                        return block;
                    }
                }
                29 | 30 => {
                    // A closure returned by one whose name may be that of a
                    // function returning something else, bound by the name of
                    // another, with or without a ceiling that fits it.
                    let mut effects = BodyEffects::default();
                    let literal = self.closure_literal(Ceiling::None, &format!("{indent}    "), &mut effects);
                    let ceiling = self.closure_ceiling(&effects).suffix();
                    let maker = if !self.bound.contains(&"pick_file".to_string()) && self.chance(0.5) { "pick_file".to_string() } else { self.name("maker") };
                    self.bound.push(maker.clone());
                    let (made, step, v) = (self.name("made"), self.closure_name("step"), self.name("done"));
                    let call = match self.some_hof() {
                        Some(hof) => format!("{hof}({step})"),
                        None => format!("{step}()"),
                    };
                    return format!(
                        "{indent}let {maker}: Fn() -> Fn() -> Void{ceiling} = fn() -> Fn() -> Void{ceiling} {{\n{indent}    let {made}: Fn() -> Void{ceiling} = {literal}\n{indent}}}\n\
                         {indent}let {step}: Fn() -> Void{ceiling} = {maker}()\n{indent}let {v}: Void = {call}\n"
                    );
                }
                31 if !self.hofs.is_empty() => {
                    // A closure in a call that is itself an argument.
                    let (hof, ceiling) = self.hofs[self.rng.gen_range(0..self.hofs.len())].clone();
                    let literal = self.closure_literal(ceiling, indent, &mut BodyEffects::default());
                    let v = self.name("done");
                    return format!("{indent}let {v}: Void = note(note({hof}({literal})))\n");
                }
                32 if !self.void_fns.is_empty() => {
                    // A loop over closures, whose variable takes any name.
                    let each = self.hiding_name("each");
                    let (one, v) = (self.name("one"), self.name("done"));
                    let literal = self.closure_literal(Ceiling::None, indent, &mut BodyEffects::default());
                    return format!("{indent}let {one}: Fn() -> Void = {literal}\n{indent}for {each} in [{one}] {{\n{indent}    let {v}: Void = {each}()\n{indent}}}\n");
                }
                27 if !self.result_fns.is_empty() => {
                    // A call that returns a `Result`, as an argument.
                    let f = self.pick(&self.result_fns.clone()).to_string();
                    let v = self.name("used");
                    return format!("{indent}let {v}: Void = file_result({f}())\n");
                }
                13 if in_result_fn && !result_vars.is_empty() => {
                    let r = self.pick(&result_vars.clone()).to_string();
                    let v = self.name("saved");
                    return format!(
                        "{indent}let {v}: DnaFile = match {r} {{\n{indent}    Ok(file) => file,\n{indent}    Err(reason) => (store {file} into {pool})?\n{indent}}}\n"
                    );
                }
                _ => continue,
            }
        }
    }

    fn function(&mut self) -> String {
        self.block(false, Self::function_text)
    }

    fn function_text(&mut self) -> String {
        let mut result_vars = Vec::new();
        match self.rng.gen_range(0..10) {
            9 => self.keep_text(),
            8 if !self.hofs.is_empty() => {
                // A parameter without a ceiling, forwarded to another
                // higher-order function, by name or inside a closure.
                let (name, v) = (self.name("relay"), self.name("done"));
                let action = self.hiding_name("action");
                let (target, _) = self.hofs[self.rng.gen_range(0..self.hofs.len())].clone();
                let call = if self.chance(0.5) {
                    format!("{target}({action})")
                } else {
                    let inner = self.name("inner");
                    format!("{target}(fn() -> Void {{
        let {inner}: Void = {action}()
    }})")
                };
                self.hofs.push((name.clone(), Ceiling::None));
                format!("fn {name}({action}: Fn() -> Void) returns Void {{
    let {v}: Void = {call}
}}
")
            }
            7 => {
                // A concrete profile: called with the Twist pool, the
                // checker must refuse; with the Illumina pool, the run
                // checks the pool it got.
                let (name, file) = (self.name("into"), self.file());
                self.generic_fns.push(name.clone());
                format!("fn {name}(target: Pool<Illumina>) returns Void {{
    store {file} into target
}}
")
            }
            4 => {
                let name = self.name("make");
                let mut effects = BodyEffects::default();
                let literal = self.closure_literal(Ceiling::None, "    ", &mut effects);
                self.makers.push(name.clone());
                format!("fn {name}() returns Fn() -> Void {{\n    let made: Fn() -> Void = {literal}\n}}\n")
            }
            5 => {
                let name = self.name("put");
                let file = self.file();
                let mut body = format!("    store {file} into target\n");
                if self.chance(0.4) {
                    let confirm = self.delete_confirm();
                    body.push_str(&format!("    delete {file} from target{confirm}\n"));
                }
                self.generic_fns.push(name.clone());
                format!("fn {name}<P>(target: Pool<P>) returns Void {{\n{body}}}\n")
            }
            6 => {
                let (name, file, pool) = (self.name("spin"), self.file(), self.pool());
                let v = self.name("again");
                self.recursive_fns.push(name.clone());
                format!("fn {name}() returns Void {{\n    store {file} into {pool}\n    let {v}: Void = {name}()\n}}\n")
            }
            0 => {
                let name = self.name("task");
                let mut body = String::new();
                for _ in 0..1 + self.rng.gen_range(0..4) {
                    body.push_str(&self.statement("    ", false, &mut result_vars));
                }
                let pool = self.pool();
                self.void_fns.push(name.clone());
                format!("fn {name}() returns Void {{\n{body}    retrieve from {pool}\n}}\n")
            }
            1 => {
                let name = self.name("archive");
                let pool = self.pool();
                let mut body = format!("    store target into {pool}\n");
                if self.chance(0.4) {
                    let confirm = self.delete_confirm();
                    body.push_str(&format!("    delete target from {pool}{confirm}\n"));
                }
                self.file_fns.push(name.clone());
                format!("fn {name}(target: File) returns Void {{\n{body}}}\n")
            }
            2 => {
                let name = self.name("attempt");
                let mut body = String::new();
                for _ in 0..self.rng.gen_range(0..4) {
                    body.push_str(&self.statement("    ", true, &mut result_vars));
                }
                let (file, pool) = (self.file(), self.pool());
                let last = self.name("last");
                self.result_fns.push(name.clone());
                format!("fn {name}() returns Result<DnaFile, Str> {{\n{body}    let {last}: Result<DnaFile, Str> = store {file} into {pool}\n}}\n")
            }
            _ => {
                let name = self.name("with_action");
                let ceiling = match self.rng.gen_range(0..3) {
                    0 => Ceiling::None,
                    1 => Ceiling::Hardware,
                    _ => Ceiling::PhysicalKey,
                };
                let v = self.name("done");
                let action = self.hiding_name("action");
                self.hofs.push((name.clone(), ceiling));
                format!("fn {name}({action}: Fn() -> Void{}) returns Void {{\n    let {v}: Void = {action}()\n}}\n", ceiling.suffix())
            }
        }
    }

    /// A closure that comes from a call, or goes into a `Result` or an enum,
    /// and is called where it comes out. Each type on the way may name a
    /// ceiling: one that fits the closure, now and then one that does not, or
    /// another than the type before it has.
    fn closure_through_values(&mut self, indent: &str, in_result_fn: bool) -> String {
        let mut effects = BodyEffects::default();
        let inner = format!("{indent}    ");
        let literal = self.closure_literal(Ceiling::None, &inner, &mut effects);
        let ceiling = self.closure_ceiling(&effects);
        let through = ceiling.suffix();
        // Mostly what it has already, so that enough of them are taken.
        let slot = if self.chance(0.8) { ceiling } else { self.closure_ceiling(&effects) };
        let into = slot.suffix();
        let (make, made, v) = (self.name("gives"), self.name("made"), self.name("done"));
        // A closure that gives it back, by itself or as an `Ok`.
        let gives = format!("{indent}let {make}: Fn() -> Fn() -> Void{through} = fn() -> Fn() -> Void{through} {{\n{inner}let {made}: Fn() -> Void{through} = {literal}\n{indent}}}\n");
        let may_give = format!(
            "{indent}let {make}: Fn() -> Result<Fn() -> Void{through}, Str> = fn() -> Result<Fn() -> Void{through}, Str> {{\n{inner}let {made}: Result<Fn() -> Void{through}, Str> = Ok({literal})\n{indent}}}\n"
        );
        let hof = self.some_hof().unwrap_or_else(|| match slot {
            Ceiling::None => "calls_it".to_string(),
            Ceiling::Hardware => "calls_it_held".to_string(),
            Ceiling::PhysicalKey => "calls_it_keyed".to_string(),
        });
        let opens = match slot {
            Ceiling::None => "opens",
            Ceiling::Hardware => "opens_held",
            Ceiling::PhysicalKey => "opens_keyed",
        };
        let variant = match slot {
            Ceiling::None => "Free",
            Ceiling::Hardware => "Held",
            Ceiling::PhysicalKey => "Keyed",
        };
        match self.rng.gen_range(0..8) {
            // As an argument, straight from the call.
            0 => format!("{gives}{indent}let {v}: Void = {hof}({make}())\n"),
            1 if in_result_fn => format!("{may_give}{indent}let {v}: Void = {hof}({make}()?)\n"),
            // Out by `?`, and called by the name it got.
            2 | 3 if in_result_fn => {
                let step = self.closure_name("step");
                let call = if self.chance(0.3) { format!("{hof}({step})") } else { format!("{step}()") };
                format!("{may_give}{indent}let {step}: Fn() -> Void{through} = {make}()?\n{indent}let {v}: Void = {call}\n")
            }
            // Into an `Ok`: written there, from a call, or in an arm.
            4 => format!("{indent}let {v}: Void = {opens}(Ok({literal}))\n"),
            5 => {
                let (r, side) = (self.name("may"), self.name("job"));
                let otherwise = if self.chance(0.5) { "Err(\"none\")".to_string() } else { format!("Ok({make}())") };
                format!(
                    "{gives}{indent}let {side}: Job = {}\n{indent}let {r}: Result<Fn() -> Void{into}, Str> = match {side} {{\n{inner}Keep => Ok({make}()),\n{inner}Wipe(why) => {otherwise},\n{indent}}}\n{indent}let {v}: Void = {opens}({r})\n",
                    if self.chance(0.7) { "Job::Keep" } else { "Job::Wipe(\"x\")" }
                )
            }
            // A `Result` without a closure in it.
            6 => {
                let r = self.name("none");
                format!("{indent}let {r}: Result<Fn() -> Void{into}, Str> = Err(\"none\")\n{indent}let {v}: Void = {opens}({r})\n")
            }
            // Into an enum whose payload has a ceiling.
            _ => {
                let t = self.name("carried");
                let step = self.hiding_name("step");
                format!(
                    "{gives}{indent}let {t}: Carried = Carried::{variant}({make}())\n{indent}let {v}: Void = match {t} {{\n{inner}Free({step}) => {step}(),\n{inner}Held({step}) => {step}(),\n{inner}Keyed({step}) => {step}(),\n{indent}}}\n"
                )
            }
        }
    }

    /// A function of any pool that gives its own back out of a closure, with
    /// another that works on it, under a ceiling or none. Their types name the
    /// function's `P`.
    fn keep_text(&mut self) -> String {
        let (name, file) = (self.name("keep"), self.file());
        let mut effects = BodyEffects::default();
        let mut body = String::new();
        if self.chance(0.7) {
            body.push_str(&format!("        store {file} into s\n"));
            effects.stores = true;
        }
        if self.chance(0.4) {
            let confirm = self.delete_confirm();
            body.push_str(&format!("        delete {file} from s{confirm}\n"));
            effects.deletes = true;
        }
        let ceiling = self.closure_ceiling(&effects).suffix();
        self.keeps.push(name.clone());
        format!(
            "fn {name}<P>(q: Pool<P>) returns Pool<P> {{\n\
             \x20   let act: Fn(Pool<P>) -> Void{ceiling} = fn(s: Pool<P>) -> Void {{\n{body}    }}\n\
             \x20   let did: Void = act(q)\n\
             \x20   let back: Fn() -> Pool<P> = fn() -> Pool<P> {{ let r: Pool<P> = q }}\n\
             \x20   let out: Pool<P> = back()\n}}\n"
        )
    }

    /// A `let` whose value comes out of a `match`, a `?` or another name, and
    /// then what its type allows done with it: an enum matched again, a
    /// `Result` unwrapped again, a closure called, a pool stored into, which
    /// may be one that holds no files.
    fn bound_from(&mut self, indent: &str, in_result_fn: bool) -> String {
        let (file, v) = (self.file(), self.name("done"));
        match self.rng.gen_range(0..5) {
            0 => {
                let (first, second) = (self.name("job"), self.name("job"));
                let (f, g) = (self.quiet_call(), self.quiet_call());
                format!(
                    "{indent}let {first}: Job = Job::Wipe({file})\n\
                     {indent}let {second}: Job = match {first} {{\n{indent}    Keep => {first},\n{indent}    Wipe(why) => Job::Keep,\n{indent}}}\n\
                     {indent}let {v}: Void = match {second} {{\n{indent}    Keep => {f},\n{indent}    Wipe(why) => {g},\n{indent}}}\n"
                )
            }
            1 => {
                // Another name for a pool the program declares.
                let (again, (pool, profile)) = (self.name("again"), if self.chance(0.5) { ("p0", "Illumina") } else { ("p1", "Twist") });
                let confirm = self.delete_confirm();
                let op = if self.chance(0.5) { format!("delete {file} from {again}{confirm}") } else { format!("store {file} into {again}") };
                format!("{indent}let {again}: Pool<{profile}> = {pool}\n{indent}{op}\n")
            }
            // A pool of the program, or one that holds no files, which only a
            // run finds where the store and the delete are in an arm.
            2 => {
                let (inner, kept, gone) = (self.name("inner"), self.name("kept"), self.name("gone"));
                let (declared, pool) = match self.rng.gen_range(0..4) {
                    0 | 1 => (String::new(), "p0"),
                    2 => (String::new(), "noisy"),
                    _ => (format!("{indent}pool {inner}: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Illumina }}\n"), inner.as_str()),
                };
                format!(
                    "{declared}{indent}let {kept}: Result<DnaFile, Str> = puts(store {file} into p0, {pool})\n\
                     {indent}let {gone}: Result<Void, Str> = wipes({kept}, {pool})\n"
                )
            }
            3 if in_result_fn => {
                let (once, twice) = (self.name("once"), self.name("twice"));
                format!("{indent}let {once}: Result<DnaFile, Str> = deeper()?\n{indent}let {twice}: DnaFile = {once}?\n")
            }
            _ => {
                let mut effects = BodyEffects::default();
                let literal = self.closure_literal(Ceiling::None, indent, &mut effects);
                let (t, s) = (self.name("task"), self.closure_name("step"));
                let call = match self.some_hof() {
                    Some(hof) => format!("{hof}({s})"),
                    None => format!("{s}()"),
                };
                format!("{indent}let {t}: Task = Task::Run({literal})\n{indent}let {s}: Fn() -> Void = match {t} {{\n{indent}    Run(inner) => inner,\n{indent}}}\n{indent}let {v}: Void = {call}\n")
            }
        }
    }

    /// A program of a few nested loops and nothing else, where nothing else
    /// can get it refused or stop its run: at the top level, in a function
    /// or in a `test`.
    fn loops_program(&mut self) -> String {
        let mut out = String::from(
            "pool p0: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }\nstore \"f0.txt\" into p0\n\
             fn wipe() returns Void {\n    delete \"f0.txt\" from p0 confirm physical_key\n}\n\
             fn held(action: Fn() -> Void confirm hardware) returns Void {\n    let done: Void = action()\n}\n\
             fn free(action: Fn() -> Void) returns Void {\n    let done: Void = action()\n}\n",
        );
        self.hofs = vec![("held".to_string(), Ceiling::Hardware), ("free".to_string(), Ceiling::None)];
        for _ in 0..1 + self.rng.gen_range(0..2) {
            let name = self.name("work");
            let v = self.name("done");
            match self.rng.gen_range(0..3) {
                0 => out.push_str(&self.nested_loops("")),
                1 => out.push_str(&format!("fn {name}() returns Void {{\n{}}}\nlet {v}: Void = {name}()\n", self.nested_loops("    "))),
                _ => out.push_str(&format!("test \"{name}\" {{\n{}}}\n", self.nested_loops("    "))),
            }
        }
        out
    }

    /// A short program in which something is easily taken for something else:
    /// a declaration inside a loop over files is used after it, a value goes
    /// under the type of another, or a function of the program has a built-in
    /// one's name. Whatever comes out is called, or matched on, under a ceiling
    /// and beside a function `g` that deletes.
    fn mistaken_program(&mut self) -> String {
        const DELETES: &str = "delete \"f0.txt\" from p0 confirm physical_key";
        let mut out = format!(
            "pool p0: DnaPool {{ codec: Ternary, redundancy: 2x, profile: Illumina }}\npool p1: DnaPool {{ codec: Ternary, redundancy: 2x, profile: Twist }}\n\
             store \"f0.txt\" into p0\nstore \"f1.txt\" into p1\n\
             let noisy: Pool<Nanopore> = simulate p0 under Nanopore\nlet good: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\n\
             fn quiet() returns Void {{ }}\nfn says(s: Str) returns Void {{ }}\nfn g() returns Void {{ {DELETES} }}\n\
             fn kept() returns Result<DnaFile, Str> {{ let r: Result<DnaFile, Str> = store \"f1.txt\" into p1 }}\n\
             fn held(k: Fn() -> Void confirm hardware) returns Void {{ let t: Void = k() }}\nfn keyed(k: Fn() -> Void confirm physical_key) returns Void {{ let t: Void = k() }}\nfn free(k: Fn() -> Void) returns Void {{ let t: Void = k() }}\n\
             let nop: Fn() -> Void = fn() -> Void {{ }}\nlet wipes: Fn() -> Void = fn() -> Void {{ {DELETES} }}\n"
        );
        let runs = |gen: &mut Self, call: &str| {
            let v = gen.name("done");
            let under = ["held", "held", "keyed", "free"][gen.rng.gen_range(0..4)];
            if gen.chance(0.8) { format!("let {v}: Void = {under}(fn() -> Void {{ let u: Void = {call} }})\n") } else { format!("let {v}: Void = {call}\n") }
        };
        match self.rng.gen_range(0..3) {
            // An enum, a function or a name out of a loop over files, with
            // another of the name around it now and then.
            0 => {
                let payload = |gen: &mut Self| ["Str", "Fn() -> Void", "Fn() -> Void confirm hardware", "Fn() -> Void confirm physical_key"][gen.rng.gen_range(0..4)];
                let mine = payload(self);
                let value = match mine {
                    "Str" => "\"x\"",
                    "Fn() -> Void confirm hardware" => "nop",
                    _ => ["nop", "wipes", "fn() -> Void { let u: Void = g() }"][self.rng.gen_range(0..3)],
                };
                let of = if self.chance(0.4) { "p1" } else { "p0" };
                let declares = format!("for x in files of {of} {{ enum L {{ Run({mine}), Skip }} }}\n");
                let arm = if mine == "Str" { ["says(g)", "quiet()", "g()"][self.rng.gen_range(0..3)] } else { "g()" };
                let uses = format!("let j: L = L::{}\n{}", if self.chance(0.85) { format!("Run({value})") } else { "Skip".into() }, runs(self, &format!("match j {{ Run(g) => {arm}, Skip => quiet() }}")));
                let mut other = || format!("enum L {{ Run({}), Skip }}\n", payload(self));
                let (before, after) = (other(), other());
                match self.rng.gen_range(0..4) {
                    0 => out.push_str(&format!("{declares}{uses}")),
                    1 => out.push_str(&format!("fn f() returns Void {{\n{declares}{uses}}}\n{after}let ran: Void = f()\n")),
                    2 => out.push_str(&format!("{before}fn f() returns Void {{\n{declares}{uses}}}\nlet ran: Void = f()\n")),
                    _ => out.push_str(&format!("test \"t\" {{\nfor x in files of p0 {{ fn helper() returns Void {{ {} }} }}\n{}}}\n", if self.chance(0.5) { DELETES } else { "" }, runs(self, "helper()"))),
                }
            }
            // Any value under any type, in any place.
            1 => {
                out.push_str("enum E { A(Str), B }\nenum T { Run(Fn() -> Void confirm hardware), Skip }\n");
                let types = [
                    ("Str", vec!["\"x\""]),
                    ("E", vec!["E::B", "E::A(\"x\")"]),
                    ("T", vec!["T::Skip", "T::Run(nop)"]),
                    ("Fn() -> Void confirm hardware", vec!["fn() -> Void { }"]),
                    ("Fn() -> Void", vec!["nop", "wipes"]),
                    ("Result<DnaFile, Str>", vec!["kept()"]),
                    ("Result<Fn() -> Void confirm hardware, Str>", vec!["Ok(nop)", "Err(\"why\")"]),
                    ("Pool<Illumina>", vec!["p0"]),
                    ("Pool<Recovered>", vec!["good"]),
                    ("Recovery", vec!["good"]),
                    ("Void", vec!["quiet()", "retrieve from p0"]),
                ];
                let ty = types[self.rng.gen_range(0..types.len())].0;
                let values = &types[self.rng.gen_range(0..types.len())].1;
                let value = values[self.rng.gen_range(0..values.len())];
                let (first, value) = match self.rng.gen_range(0..4) {
                    0 => (format!("fn gives() returns {ty} {{ let k: {ty} = {value} }}\n"), "gives()"),
                    1 => (format!("let gives: Fn() -> {ty} = fn() -> {ty} {{ let k: {ty} = {value} }}\n"), "gives()"),
                    _ => (String::new(), value),
                };
                out.push_str(&format!("{first}let x: {ty} = {value}\n"));
                // Where the value is not what its type says, `g` is the
                // function.
                let call = match ty {
                    "Str" => "says(x)".to_string(),
                    "E" => ["free(match x { A(s) => nop, B => nop })", "match x { A(g) => g(), B => quiet() }"][self.rng.gen_range(0..2)].to_string(),
                    "T" => "match x { Run(g) => g(), Skip => quiet() }".to_string(),
                    ty if ty.starts_with("Fn()") => ["x()", "free(x)"][self.rng.gen_range(0..2)].to_string(),
                    "Result<DnaFile, Str>" => "match x { Ok(f) => quiet(), Err(why) => says(why) }".to_string(),
                    ty if ty.starts_with("Result<") => "match x { Ok(g) => g(), Err(why) => says(why) }".to_string(),
                    _ => "quiet()".to_string(),
                };
                let call = if self.chance(0.3) { format!("calls(match x {{ {} }})", if ty == "T" { "Run(g) => g, Skip => nop" } else { "A(s) => nop, B => nop" }) } else { call };
                if call.starts_with("calls") {
                    out.push_str("fn calls(g: Fn() -> Void confirm hardware) returns Void { let u: Void = g() }\n");
                }
                out.push_str(&runs(self, &call));
            }
            // A built-in function's name.
            _ => {
                let gives = ["Fn() -> Void confirm sequencing", "Fn() -> Void", "Fn() -> Void confirm hardware", "DnaFile", "Str"][self.rng.gen_range(0..5)];
                let body = match gives {
                    "DnaFile" => "let k: DnaFile = kept_file()".to_string(),
                    "Str" => "let k: Str = \"x\"".to_string(),
                    _ => format!("let k: {gives} = fn() -> Void {{ }}"),
                };
                let extra = if self.chance(0.3) { DELETES } else { "" };
                out.push_str("fn kept_file() returns DnaFile { let d: File = \"f1.txt\"\n let k: DnaFile = protect d for good }\n");
                let own = match self.rng.gen_range(0..3) {
                    0 => format!("fn protect(d: File, r: Recovery) returns {gives} {{\n{extra}\n{body}\n}}\n"),
                    1 => format!("fn consensus_vote(p: Pool<Nanopore>, c: Str) returns {gives} {{\n{extra}\n{body}\n}}\n"),
                    _ => format!("let protect: Fn(File, Recovery) -> {gives} = fn(d: File, r: Recovery) -> {gives} {{\n{extra}\n{body}\n}}\n"),
                };
                out.push_str(&own);
                let ty = if self.chance(0.5) { gives } else { "DnaFile" };
                let value = if own.starts_with("fn consensus") { "consensus_vote(noisy, coverage: 10x)" } else { "protect d for good" };
                out.push_str(&format!("let d: File = \"f0.txt\"\nlet g: {ty} = {value}\n{}", runs(self, "g()")));
                if self.chance(0.3) {
                    out.push_str("let hidden: Fn() -> Void = wipes\nfor k in [hidden] {\n    let u: Void = held(fn() -> Void { let w: Void = k() })\n}\n".replace("hidden", "protect").as_str());
                }
            }
        }
        out
    }

    /// A program with several enums called `L`, each in the body of a
    /// function that makes, passes on or takes apart a value, their payloads
    /// under different ceilings. The type `L` in a signature is tied to none
    /// of them, so a value of one goes where another is declared.
    fn enums_program(&mut self) -> String {
        let mut out = String::from(
            "pool p0: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }\npool p1: DnaPool { codec: Ternary, redundancy: 2x, profile: Twist }\n\
             store \"f0.txt\" into p0\nstore \"f1.txt\" into p1\n\
             enum Held {\n    Removed(Result<Void, Str>),\n    Stored(Result<DnaFile, Str>),\n}\n\
             fn quiet() returns Void { }\n\
             fn note(r: Void) returns Void { }\n\
             fn says(s: Str) returns Void { }\n\
             fn drop_result(r: Result<Void, Str>) returns Void { }\n\
             fn file_result(r: Result<DnaFile, Str>) returns Void { }\n\
             fn pass_drop_result(r: Result<Void, Str>) returns Result<Void, Str> {\n    let same: Result<Void, Str> = r\n}\n\
             fn pass_file_result(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {\n    let same: Result<DnaFile, Str> = r\n}\n\
             fn held(action: Fn() -> Void confirm hardware) returns Void {\n    let done: Void = action()\n}\n\
             fn keyed(action: Fn() -> Void confirm physical_key) returns Void {\n    let done: Void = action()\n}\n\
             fn free(action: Fn() -> Void) returns Void {\n    let done: Void = action()\n}\n",
        );
        let payload = |gen: &mut Self| match gen.rng.gen_range(0..3) {
            0 => Ceiling::None,
            1 => Ceiling::Hardware,
            _ => Ceiling::PhysicalKey,
        };
        // `None` is an `L` that carries a string.
        let declared = |payload: Option<Ceiling>, more: &str| match payload {
            Some(ceiling) => format!("enum L {{ Run(Fn() -> Void{}), Skip{more} }}\n", ceiling.suffix()),
            None => format!("enum L {{ Run(Str), Skip{more} }}\n"),
        };
        let of_some_kind = |gen: &mut Self| if gen.chance(0.1) { None } else { Some(payload(gen)) };
        let taken = |gen: &mut Self, value: &str, payload: Option<Ceiling>| {
            let (step, v) = (gen.hiding_name("step"), gen.name("done"));
            if payload.is_none() {
                return format!("let {v}: Void = match {value} {{\n        Run({step}) => says({step}),\n        Skip => quiet(),\n    }}\n");
            }
            let call = match gen.rng.gen_range(0..12) {
                0..=5 => format!("{step}()"),
                6..=9 => format!("free({step})"),
                10 => format!("held({step})"),
                _ => format!("keyed({step})"),
            };
            format!("let {v}: Void = match {value} {{\n        Run({step}) => {call},\n        Skip => quiet(),\n    }}\n")
        };
        let mut makers = Vec::new();
        for _ in 0..1 + self.rng.gen_range(0..3) {
            let (name, ceiling) = (self.name("makes"), payload(self));
            let closure = self.closure_literal(ceiling, "    ", &mut BodyEffects::default());
            let (more, value) = match self.rng.gen_range(0..12) {
                0 => (", More", "L::More".to_string()),
                1 => (", More", format!("L::Run({closure})")),
                _ => ("", format!("L::Run({closure})")),
            };
            out.push_str(&format!("fn {name}() returns L {{\n    {}    let made: L = {value}\n}}\n", declared(Some(ceiling), more)));
            makers.push(name);
        }
        // The program's own `L`, which the functions without one mean.
        let own = self.chance(0.5).then(|| of_some_kind(self));
        if let Some(own) = own {
            out.push_str(&declared(own, ""));
        }
        let mut passes = Vec::new();
        for _ in 0..self.rng.gen_range(0..3) {
            let name = self.name("passes");
            let local = if own.is_some() { String::new() } else { format!("    {}", declared(Some(payload(self)), "")) };
            out.push_str(&format!("fn {name}(j: L) returns L {{\n{local}    let same: L = j\n}}\n"));
            passes.push(name);
        }
        let mut users = Vec::new();
        for _ in 0..1 + self.rng.gen_range(0..2) {
            let sight = own.unwrap_or_else(|| of_some_kind(self));
            let (name, body) = (self.name("uses"), taken(self, "j", sight));
            let local = if own.is_some() { String::new() } else { format!("    {}", declared(sight, "")) };
            if self.chance(0.7) {
                out.push_str(&format!("fn {name}(j: L) returns Void {{\n{local}    {body}}}\n"));
            } else {
                out.push_str(&format!("let {name}: Fn(L) -> Void = fn(j: L) -> Void {{\n{local}    {body}}}\n"));
            }
            users.push(name);
        }
        for _ in 0..1 + self.rng.gen_range(0..3) {
            let mut value = format!("{}()", self.pick(&makers.clone()));
            if !passes.is_empty() && self.chance(0.5) {
                value = format!("{}({value})", self.pick(&passes.clone()));
            }
            if let (Some(own), true) = (own, self.chance(0.4)) {
                let j = self.name("job");
                let body = taken(self, &j, own);
                out.push_str(&format!("let {j}: L = {value}\n{body}"));
            } else {
                let (user, v) = (self.pick(&users.clone()).to_string(), self.name("done"));
                out.push_str(&format!("let {v}: Void = {user}({value})\n"));
            }
        }
        out
    }

    fn program(&mut self) -> String {
        let mut out = String::from(
            "import { archive_with_guarantee, medical_archive, illumina_recovery } from \"nuclescript/presets\"\n\
             enum Job {\n    Keep,\n    Wipe(Str),\n}\n\
             enum Task {\n    Run(Fn() -> Void),\n}\n\
             enum Carried {\n    Free(Fn() -> Void),\n    Held(Fn() -> Void confirm hardware),\n    Keyed(Fn() -> Void confirm physical_key),\n}\n\
             pool p0: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }\npool p1: DnaPool { codec: Ternary, redundancy: 2x, profile: Twist }\n\
             pool p2: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist, storage: encapsulated at 4C }\n\
             let noisy: Pool<Illumina, 0.35%> = simulate p0 under Illumina\n\
             enum Held {\n    Removed(Result<Void, Str>),\n    Stored(Result<DnaFile, Str>),\n}\n\
             fn quiet() returns Void { }\n\
             fn wipe() returns Void {\n    delete \"f0.txt\" from p0 confirm physical_key\n}\n\
             fn deeper() returns Result<Result<DnaFile, Str>, Str> {\n    let kept: Result<DnaFile, Str> = store \"f1.txt\" into p0\n    let both: Result<Result<DnaFile, Str>, Str> = Ok(kept)\n}\n\
             fn note(r: Void) returns Void { }\n\
             fn puts(r: Result<DnaFile, Str>, t: Pool<Illumina>) returns Result<DnaFile, Str> {\n    let kept: Result<DnaFile, Str> = match r {\n        Ok(f) => store f into t,\n        Err(why) => store \"f3.txt\" into t,\n    }\n}\n\
             fn wipes(r: Result<DnaFile, Str>, t: Pool<Illumina>) returns Result<Void, Str> {\n    let gone: Result<Void, Str> = match r {\n        Ok(f) => delete f from t confirm physical_key,\n        Err(why) => delete \"f3.txt\" from t confirm physical_key,\n    }\n}\n\
             fn pick_file() returns File {\n    let g: File = \"f0.txt\"\n}\n\
             fn drop_result(r: Result<Void, Str>) returns Void { }\n\
             fn file_result(r: Result<DnaFile, Str>) returns Void { }\n\
             fn pass_drop_result(r: Result<Void, Str>) returns Result<Void, Str> {\n    let same: Result<Void, Str> = r\n}\n\
             fn pass_file_result(r: Result<DnaFile, Str>) returns Result<DnaFile, Str> {\n    let same: Result<DnaFile, Str> = r\n}\n\
             fn hands_a_delete(g: Fn(Fn() -> Void) -> Void) returns Void {\n    let wipe: Fn() -> Void = fn() -> Void {\n        delete \"f0.txt\" from p0 confirm physical_key\n    }\n    let done: Void = g(wipe)\n}\n\
             fn hands_a_delete_held(g: Fn(Fn() -> Void) -> Void confirm hardware) returns Void {\n    let wipe: Fn() -> Void = fn() -> Void {\n        delete \"f0.txt\" from p0 confirm physical_key\n    }\n    let done: Void = g(wipe)\n}\n",
        );
        for (name, ceiling) in [("", Ceiling::None), ("_held", Ceiling::Hardware), ("_keyed", Ceiling::PhysicalKey)] {
            let ceiling = ceiling.suffix();
            out.push_str(&format!(
                "fn calls_it{name}(action: Fn() -> Void{ceiling}) returns Void {{\n    let done: Void = action()\n}}\n\
                 fn opens{name}(r: Result<Fn() -> Void{ceiling}, Str>) returns Void {{\n    let done: Void = match r {{\n        Ok(step) => step(),\n        Err(why) => quiet(),\n    }}\n}}\n"
            ));
        }
        for pool in ["p0", "p1"] {
            for file in 0..4 {
                out.push_str(&format!("store \"f{file}.txt\" into {pool}\n"));
            }
        }
        for _ in 0..2 + self.rng.gen_range(0..4) {
            out.push_str(&self.function());
        }
        let mut result_vars = Vec::new();
        for _ in 0..3 + self.rng.gen_range(0..6) {
            match self.rng.gen_range(0..12) {
                11 if !self.void_fns.is_empty() => {
                    // A function in a block, where nothing can call it, with
                    // the name of one of the program's.
                    let f = self.pick(&self.void_fns.clone()).to_string();
                    let op = self.simple_op(Ceiling::None, &mut BodyEffects::default());
                    let block = self.in_a_block("", &format!("    fn {f}() returns Void {{\n        {op}\n    }}\n"));
                    out.push_str(&block);
                }
                10 => {
                    // A test that calls things. A closure bound further down
                    // may take the name of a function it calls.
                    let name = self.name("calls");
                    let body = self.block(true, |gen| {
                        (0..1 + gen.rng.gen_range(0..2)).map(|_| gen.statement("    ", false, &mut Vec::new())).collect()
                    });
                    out.push_str(&format!("test \"{name}\" {{\n{body}}}\n"));
                }
                9 => {
                    // A test block: checked like any other code, never run.
                    // Now and then the bound is wrong, which the checker must reject.
                    let name = self.name("noise");
                    let bound = if self.chance(0.1) { "0.01" } else { "0.5" };
                    out.push_str(&format!("test \"{name}\" {{\n    assert noisy < {bound}, \"noise bound\"\n}}\n"));
                }
                8 => {
                    let (file, years) = (self.file(), [100, 10_000, 1_000_000_000][self.rng.gen_range(0..3)]);
                    out.push_str(&format!("store {file} into p2 {{ retain: {years}y }}\n"));
                }
                0 => {
                    let (a, b, pool) = (self.file(), self.file(), self.pool());
                    out.push_str(&format!("for target in [{a}, {b}] {{\n    store target into {pool}\n}}\n"));
                }
                1 => {
                    let condition = if self.chance(0.5) { "3 > 2" } else { "1 > 2" };
                    let then = self.statement("    ", false, &mut result_vars);
                    let otherwise = self.statement("    ", false, &mut result_vars);
                    out.push_str(&format!("if {condition} {{\n{then}}} else {{\n{otherwise}}}\n"));
                }
                2 => {
                    let (name, file, pool) = (self.name("backup"), self.file(), self.pool());
                    out.push_str(&format!(
                        "pipeline {name} {{\n    encode {file} using Ternary,\n    protect with redundancy 2x,\n    store into {pool}\n}}\n"
                    ));
                }
                _ => out.push_str(&self.statement("", false, &mut result_vars)),
            }
        }
        out
    }
}

/// A folder with the files the generated programs name.
fn files_of_the_programs(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nsl-soundness-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for file in 0..4u8 {
        let bytes: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(37).wrapping_add(file * 11)).collect();
        std::fs::write(dir.join(format!("f{file}.txt")), bytes).unwrap();
    }
    let strands = ["ACGTTGCAAGCTTACGGATCCTAGACTGACCTGATTGCAGTCAAGCTGAT", "TTGACCATGCAAGTCCGATAGCATCGGATTACAGCATTCGAACCTGTTGC"];
    std::fs::write(dir.join("strands.txt"), strands.join("\n")).unwrap();
    std::fs::write(dir.join("note"), "a note").unwrap();
    std::fs::write(dir.join("reads.txt"), strands.iter().flat_map(|strand| [*strand; 3]).collect::<Vec<_>>().join("\n")).unwrap();
    dir
}

/// A program with a warning runs to the end it had in 1.0, with nothing made of
/// what 1.0 dropped, and every code that can be a warning has one.
#[test]
fn a_program_with_a_warning_runs_as_it_did_in_1_0() {
    use shapes::warnings::{codes_of_warnings, PRELUDE, WARNED};
    let dir = files_of_the_programs("warnings");
    // NSL_WARNINGS_DIR writes the programs to a folder, to run them with another
    // release.
    let write_to = std::env::var_os("NSL_WARNINGS_DIR").map(PathBuf::from);
    for (i, warned) in WARNED.iter().enumerate() {
        let source = format!("{PRELUDE}{}", warned.program);
        if let Some(folder) = &write_to {
            std::fs::write(folder.join(format!("{i:02}_{}.nsl", warned.code)), &source).unwrap();
        }
        let mut plan = compile(&source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert!(plan.type_report.diagnostics.iter().any(|d| d.code == warned.code && d.level == nucle_lang::DiagnosticLevel::Warning), "no {}:\n{:?}\n{source}", warned.code, plan.type_report.diagnostics);
        let ran = execute_program(&mut NucleOS::new(4), &mut plan, &dir).map(|_| ());
        let trace = take_run_trace();
        assert_eq!((ran, trace.faults), (Ok(()), vec![]), "{source}");
        let did: Vec<&str> = trace.attempts.iter().filter(|(_, worked)| *worked).map(|(op, _)| op.as_str()).collect();
        assert_eq!(did, [&["store p0/f0.txt"], warned.did].concat(), "{source}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    let have: std::collections::BTreeSet<String> = WARNED.iter().map(|warned| warned.code.to_string()).collect();
    assert_eq!(have, codes_of_warnings(), "every code that can be a warning needs a program in shapes/warnings.rs");
}

/// Every kind of declaration and expression stands in every place it can in
/// some program that the checker takes, and each such program keeps the
/// promises.
#[test]
fn every_shape_stands_in_every_place() {
    let dir = files_of_the_programs("shapes");
    let spare = NucleOS::new(400);
    let parsed = |source: &str| Parser::new(Lexer::new(source).tokenize().unwrap()).parse_program();
    let exported = shapes::in_packages();
    // NSL_SHAPES_ROUND puts other things around each shape, for a longer search
    // by hand.
    let round: u64 = std::env::var("NSL_SHAPES_ROUND").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    let (mut written, mut accepted) = (0, 0);
    let (mut missing, mut stale, mut violations) = (Vec::new(), Vec::new(), Vec::new());
    let mut broken = std::collections::BTreeMap::new();
    for (k, &kind) in shapes::KINDS.iter().enumerate() {
        for (p, &place) in shapes::PLACES.iter().enumerate() {
            let reason = shapes::cannot_be(kind, place, &exported);
            let mut hits = 0;
            let mut refused = std::collections::BTreeMap::new();
            let (least, most) = shapes::programs_for(kind, place);
            for n in 0..if reason.is_some() { 6 } else { most } {
                if hits >= 2 && n >= least {
                    break;
                }
                let source = shapes::program(kind, place, n, round * 10_000_000 + ((k * 100 + p) * 1000 + n) as u64);
                written += 1;
                let has_it = parsed(&source).is_ok_and(|program| shapes::cells(&program).contains(&(kind, place)));
                // A loop over files has something to go over: every other time in
                // a pool that is kept, and not only what the program stores.
                let kept = if (n + k + p) % 2 == 0 && (source.contains("files of") || source.contains("delete ")) { &KEPT[..] } else { &[] };
                let Some(outcome) = run_monitored(&source, &dir, &spare, kept, !kept.is_empty()) else {
                    for error in nucle_lang::check_source(&source).diagnostics.into_iter().filter(|d| d.level == nucle_lang::DiagnosticLevel::Error) {
                        *refused.entry(format!("{}: {}", error.code, error.message)).or_insert(0) += 1;
                    }
                    continue;
                };
                accepted += 1;
                hits += usize::from(has_it);
                if !outcome.violations.is_empty() {
                    *broken.entry((kind, place)).or_insert(0) += 1;
                    violations.push(format!("{kind:?} in {place:?}:\n  {}\n--- program ---\n{source}", outcome.violations.join("\n  ")));
                }
            }
            match reason {
                None if hits == 0 => {
                    let mut why: Vec<_> = refused.into_iter().collect();
                    why.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
                    missing.push(format!("{kind:?} in {place:?}, refused for {:?}", why.into_iter().take(2).collect::<Vec<_>>()));
                }
                Some(reason) if hits > 0 => stale.push(format!("{kind:?} in {place:?} is accepted, and not to be, because {reason}")),
                _ => {}
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("{} cells, {accepted} of {written} programs accepted", shapes::KINDS.len() * shapes::PLACES.len());
    assert!(missing.is_empty(), "{} cells have no program:\n{}", missing.len(), missing.join("\n"));
    assert!(violations.is_empty(), "{} programs broke a promise, by the cell they were written for {broken:?}. The first:\n{}", violations.len(), violations.iter().take(5).cloned().collect::<Vec<_>>().join("\n\n"));
    assert!(stale.is_empty(), "{}", stale.join("\n"));
}

#[test]
fn generated_programs_keep_their_effect_and_type_promises_when_run() {
    let dir = files_of_the_programs("programs");

    // Primers take longer to make than most programs do to run.
    let spare = NucleOS::new(400);
    // NSL_SOUNDNESS_PROGRAMS runs a longer sweep by hand; CI runs 300.
    let programs: u64 = std::env::var("NSL_SOUNDNESS_PROGRAMS").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let (mut accepted, mut deletes, mut stores, mut over, mut ran, mut exact) = (0, 0, 0, 0, 0, 0);
    let mut violations = Vec::new();
    // One in seven is one of the shapes, with whatever chance puts around it.
    let (seeds, programs) = (programs, programs + programs / 6);
    for seed in 0..programs {
        let source = match seed % 6 {
            _ if seed >= seeds => shapes::any_program(seed),
            5 => Gen::new(seed).mistaken_program(),
            4 => Gen::new(seed).loops_program(),
            3 => Gen::new(seed).enums_program(),
            _ => Gen::new(seed).program(),
        };
        let kept = if seed / 6 % 2 == 0 { &KEPT[..] } else { &[] };
        let Some(outcome) = run_monitored(&source, &dir, &spare, kept, true) else { continue };
        accepted += 1;
        deletes += outcome.trace.effects.iter().filter(|e| e.effect == Effect::Destructive).count();
        stores += outcome.trace.effects.iter().filter(|e| e.effect == Effect::Synthesis).count();
        over += outcome.over_approximated;
        ran += outcome.declarations_that_ran;
        exact += u64::from(outcome.planned_exactly);
        if !outcome.violations.is_empty() {
            violations.push(format!("seed {seed}:\n  {}\n--- program ---\n{source}", outcome.violations.join("\n  ")));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "{accepted} of {programs} programs accepted; {stores} stores and {deletes} deletes ran; \
         {over} of {ran} top-level declarations that ran were given a stronger effect than they used; \
         {exact} plans were exactly what ran, everything having worked"
    );
    assert!(violations.is_empty(), "{} programs broke a promise:\n{}", violations.len(), violations.iter().take(5).cloned().collect::<Vec<_>>().join("\n\n"));
    assert!(exact >= accepted / 4, "only {exact} of {accepted} plans could be held to be exactly what ran");
    assert!(accepted >= programs / 3, "only {accepted} of {programs} generated programs were accepted");
    assert!(deletes as u64 >= seeds / 3 && stores as u64 >= seeds * 3, "too few operations ran: {deletes} deletes, {stores} stores");
}
