//! Hardware bridge boundary for effectful NucleScript plans.

use crate::ast::{Effect, PoolState, Program};
#[cfg(feature = "runtime")]
use crate::ast::{Declaration, Expr, Operation};
use crate::middle::{lower_program, MirOp};
use serde::{Deserialize, Serialize};
use crate::stored_name::{could_be_any, meant_in_pool, stored_name};
use std::collections::{BTreeSet, HashMap, HashSet};

/// One oligo to synthesize.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Oligo {
    pub name: String,
    pub sequence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestType {
    Synthesis {
        file_name: String,
        profile: String,
        /// The strands to make, primers included. A request read off a
        /// program names a file and has none; whoever submits it works them
        /// out from the file.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        strands: Vec<Oligo>,
    },
    Sequencing {
        file_name: String,
        profile: String,
    },
    Destructive {
        file_name: String,
    },
    /// A read-only quality-control check, derived from a `pipeline { ...,
    /// verify roundtrip }` stage -- not cost-bearing or destructive, so it
    /// never needs `--confirm` (see `collect_hardware_requests`).
    Qc {
        file_name: String,
        checks: Vec<String>,
    },
    /// A read-only recovery signal, derived from a `consensus_vote(...)`
    /// call -- every call produces a `PoolState::Recovered` binding, which
    /// is exactly the "recovery happened" event worth surfacing to a
    /// hardware bridge, without inventing new NucleScript syntax for it.
    /// `binding_name` is the `let`-binding's own name; there's no runtime
    /// archive ID available at this compile-time-only collection pass.
    Recovery {
        binding_name: String,
        consensus_method: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareRequest {
    pub effect: Effect,
    pub target: String,
    pub profile: Option<String>,
    pub confirmation: String,
    pub detail: RequestType,
}

// The execution-side trait for submitting these requests to a provider
// lives in `nucle_hardware::Provider`, not here — this module only ever
// defines and collects request *types*. An earlier `HardwareBridge` trait
// duplicated that concern with zero implementations; it was removed rather
// than kept alongside `Provider` as a second, unrelated execution trait.

/// The requests of the operations written at the top level of `program`,
/// those of them a lab has to carry out ([`to_carry_out`]). A file is named as
/// its pool names it, `<pool>/<file>`.
/// [`requests_of_program`] finds what is not written at the top level.
pub fn collect_hardware_requests(program: &Program) -> Vec<HardwareRequest> {
    let ops = lower_program(program).ops;
    let steps = steps_of(&ops, &[]).0;
    requests_for(ops, &steps)
}

/// The requests of `ops`, of which `steps` are the stores and the deletes.
fn requests_for(ops: Vec<MirOp>, steps: &[Option<Step>]) -> Vec<HardwareRequest> {
    let needed = to_carry_out(steps);
    let requests = ops
        .into_iter()
        .zip(steps)
        .zip(needed)
        .filter(|(_, needed)| *needed)
        .flat_map(|((op, step), _)| -> Vec<HardwareRequest> {
            match op {
                MirOp::ProbabilisticBind {
                    name,
                    state,
                    effect,
                    ..
                } => {
                    let mut requests = Vec::new();
                    if effect == Effect::Synthesis || effect == Effect::Sequencing {
                        let detail = if effect == Effect::Synthesis {
                            RequestType::Synthesis {
                                file_name: name.clone(),
                                profile: state.to_string(),
                                strands: Vec::new(),
                            }
                        } else {
                            RequestType::Sequencing {
                                file_name: name.clone(),
                                profile: state.to_string(),
                            }
                        };
                        requests.push(HardwareRequest {
                            effect,
                            target: name.clone(),
                            profile: Some(state.to_string()),
                            confirmation: "hardware".into(),
                            detail,
                        });
                    }
                    // Every `consensus_vote(...)` call produces a
                    // `PoolState::Recovered` binding -- a read-only
                    // recovery signal, not a cost-bearing or destructive
                    // one, so it's `Effect::Pure` and needs no `--confirm`.
                    if state == PoolState::Recovered {
                        requests.push(HardwareRequest {
                            effect: Effect::Pure,
                            target: name.clone(),
                            profile: None,
                            confirmation: String::new(),
                            detail: RequestType::Recovery {
                                binding_name: name,
                                consensus_method: "majority-vote".into(),
                            },
                        });
                    }
                    requests
                }
                MirOp::Store {
                    file,
                    pool,
                    profile,
                    effect: Effect::Synthesis,
                    ..
                } => vec![synthesis_of(crate::pool_path(&pool, &file), profile.to_string())],
                // A `pipeline { ..., verify roundtrip }` stage is a
                // read-only QC check on top of the synthesis request before
                // it -- again `Effect::Pure`, no `--confirm` needed.
                MirOp::VerifyRoundtrip { file, pool } => vec![check_of(crate::pool_path(&pool, &file))],
                MirOp::Delete { effect: Effect::Destructive, .. } => step.iter().map(|step| destruction_of(step.file.clone())).collect(),
                _ => Vec::new(),
            }
        })
        .collect();
    one_check_each(requests)
}

/// A pipeline that runs twice has its file made once, and looked at once:
/// leaves out each check of a file that nothing has asked for since the last.
fn one_check_each(mut requests: Vec<HardwareRequest>) -> Vec<HardwareRequest> {
    let mut unchecked: HashSet<String> = HashSet::new();
    requests.retain(|request| match &request.detail {
        RequestType::Synthesis { file_name, .. } => {
            unchecked.insert(file_name.clone());
            true
        }
        RequestType::Qc { file_name, .. } => unchecked.remove(file_name),
        RequestType::Sequencing { .. } | RequestType::Destructive { .. } | RequestType::Recovery { .. } => true,
    });
    requests
}

/// `file` is the file's name in its pool, `<pool>/<file>`, here and in
/// [`destruction_of`]. A request says it in its target and in its detail.
fn synthesis_of(file: String, profile: String) -> HardwareRequest {
    HardwareRequest {
        effect: Effect::Synthesis,
        target: file.clone(),
        profile: Some(profile.clone()),
        confirmation: "hardware".into(),
        detail: RequestType::Synthesis { file_name: file, profile, strands: Vec::new() },
    }
}

fn check_of(file_name: String) -> HardwareRequest {
    HardwareRequest {
        effect: Effect::Pure,
        target: file_name.clone(),
        profile: None,
        confirmation: String::new(),
        detail: RequestType::Qc { file_name, checks: vec!["roundtrip".to_string()] },
    }
}

fn destruction_of(file: String) -> HardwareRequest {
    HardwareRequest {
        effect: Effect::Destructive,
        target: file.clone(),
        profile: None,
        confirmation: "physical_key".into(),
        detail: RequestType::Destructive { file_name: file },
    }
}

/// A store or a delete, as far as what is left of a file depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    deletes: bool,
    /// `<pool>/<file>`, as the pool names it.
    file: String,
}

/// The stores and deletes among `ops`, done in order on a pool that holds `held`
/// (`<pool>/<file>`): a delete is of the file it means there, as it is in a run
/// (`meant_in_pool`). With them, why a run stops at one of them, if it does.
fn steps_of(ops: &[MirOp], held: &[String]) -> (Vec<Option<Step>>, Option<Stop>) {
    let (mut real, mut simulated): (BTreeSet<String>, BTreeSet<String>) = (held.iter().cloned().collect(), BTreeSet::new());
    let mut used: HashSet<String> = HashSet::new();
    let mut stop = None;
    let mut steps = Vec::with_capacity(ops.len());
    for op in ops {
        steps.push(match op {
            MirOp::Store { file, pool, simulate, .. } => {
                let file = crate::pool_path(pool, file);
                used.insert(file.clone());
                if *simulate {
                    simulated.insert(file);
                    None
                } else {
                    simulated.remove(&file);
                    real.insert(file.clone());
                    Some(Step { deletes: false, file })
                }
            }
            MirOp::Delete { file, pool, .. } => {
                let start = format!("{pool}/");
                let name = stored_name(file);
                let is_there = |name: &str| [&real, &simulated].iter().any(|files| files.contains(&format!("{start}{name}"))) || used.contains(&format!("{start}{name}"));
                let in_pool = || real.union(&simulated).filter_map(|file| Some(file.strip_prefix(&start)?.to_string())).collect();
                let meant = meant_in_pool(&name, is_there, in_pool).unwrap_or_else(|files| {
                    stop.get_or_insert(Stop::OneOfMany(format!("delete from {pool}: {}", could_be_any(&name, pool, &files))));
                    name
                });
                let file = format!("{start}{meant}");
                used.insert(file.clone());
                if !simulated.remove(&file) && !real.remove(&file) {
                    stop.get_or_insert(Stop::NotThere(format!("delete from {pool}: file '{file}' not found")));
                }
                Some(Step { deletes: true, file })
            }
            _ => None,
        });
    }
    (steps, stop)
}

/// Why a run stops at a delete.
#[cfg_attr(not(feature = "runtime"), allow(dead_code))]
enum Stop {
    /// Whatever else there is in the pool.
    OneOfMany(String),
    /// Unless the pool has such a file from before.
    NotThere(String),
}

/// Which of a program's stores and deletes a lab has to carry out, in the
/// order they are written, to end with the files the program ends with,
/// whatever it held before.
///
/// Of the deletes of one file the last is enough, and it stays though the
/// program stored the file itself, since the lab may hold one from before.
/// Of its stores only one after that delete is of use, and the first: a file
/// is then made no later than the program made it, so a copy is never
/// destroyed before the copy meant to replace it exists.
fn to_carry_out(steps: &[Option<Step>]) -> Vec<bool> {
    let mut last_delete: HashMap<&str, usize> = HashMap::new();
    for (i, step) in steps.iter().enumerate() {
        if let Some(Step { deletes: true, file }) = step {
            last_delete.insert(file, i);
        }
    }
    let mut made: HashSet<&str> = HashSet::new();
    let mut needed = Vec::with_capacity(steps.len());
    for (i, step) in steps.iter().enumerate() {
        needed.push(match step {
            None => true,
            Some(Step { deletes: true, file }) => last_delete.get(file.as_str()) == Some(&i),
            Some(Step { deletes: false, file }) => last_delete.get(file.as_str()).is_none_or(|&deleted| deleted < i) && made.insert(file),
        });
    }
    needed
}

/// The files that are stored and deleted again, so that nobody has to make
/// them, by name.
#[cfg(feature = "runtime")]
fn made_for_nothing(steps: &[Option<Step>]) -> Vec<String> {
    let mut last: std::collections::BTreeMap<&str, (bool, bool)> = std::collections::BTreeMap::new();
    for Step { deletes, file } in steps.iter().flatten() {
        let (stored, deleted) = last.entry(file).or_default();
        *stored |= !deletes;
        *deleted = *deletes;
    }
    let gone = last.into_iter().filter(|(_, (stored, deleted))| *stored && *deleted);
    gone.map(|(file, _)| format!("the program stores '{file}' and deletes it again, so the batch asks for it to be destroyed and not to be made")).collect()
}

/// What a program asks of a lab.
#[cfg(feature = "runtime")]
#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub requests: Vec<HardwareRequest>,
    /// What the program does or tries that `requests` does not hold.
    pub notes: Vec<String>,
}

/// Every request `plan`'s program makes. The operations written at its top
/// level are read off it, as [`collect_hardware_requests`] does. One that a
/// `let`, a function, a closure or a loop does shows only when the program
/// runs, so a program that has any is run, against pools in memory, with the
/// files it names looked for under `base_dir`; the stores and deletes are
/// then the ones that happened.
#[cfg(feature = "runtime")]
pub fn requests_of_program(plan: &mut crate::codegen::CompiledPlan, base_dir: &std::path::Path) -> Result<Batch, String> {
    requests_of_program_on(plan, base_dir, None)
}

/// The same for a program that is to run on `kept`, a pool that was read. What
/// the run changes in it is not saved, and is lost with it. Without one, a loop
/// over the files of a pool goes over those the program stores itself, and a
/// note says so.
#[cfg(feature = "runtime")]
pub fn requests_of_program_on(plan: &mut crate::codegen::CompiledPlan, base_dir: &std::path::Path, kept: Option<nucle_vfs::syscall::NucleOS>) -> Result<Batch, String> {
    use crate::effects::{effect_summary, EffectSet};
    let summary = effect_summary(&plan.program).declarations;
    let hidden: Vec<(String, EffectSet)> = plan
        .program
        .declarations
        .iter()
        .zip(summary)
        .filter(|(declaration, _)| match declaration {
            Declaration::Let(binding) => !matches!(binding.expr, Expr::SynthesizePool { .. } | Expr::SequencePool { .. }),
            Declaration::For(_) => true,
            _ => false,
        })
        .map(|(_, does)| (does.name, does.effects))
        .collect();
    let has = |effects: EffectSet, effect: Effect| effects.union(EffectSet::of(effect)) == effects;
    // `let f: File = "a.txt"` and `store f into p`: what a name holds, only a run
    // shows.
    let bound: HashSet<&str> = plan.program.declarations.iter().filter_map(|d| if let Declaration::Let(binding) = d { Some(binding.name.as_str()) } else { None }).collect();
    let by_name = plan.program.declarations.iter().any(|declaration| match declaration {
        Declaration::Operation(Operation::Store(op)) => is_bound(&bound, &op.file, &op.pool),
        Declaration::Operation(Operation::Delete(op)) => is_bound(&bound, &op.file, &op.pool),
        _ => false,
    });

    let held: Vec<String> = kept.iter().flat_map(|os| os.catalog.list()).map(|file| file.filename.clone()).collect();
    let ops = lower_program(&plan.program).ops;
    let (written, stop) = steps_of(&ops, &held);
    let mut batch = Batch { requests: requests_for(ops, &written), notes: Vec::new() };
    for (name, _) in hidden.iter().filter(|(_, effects)| has(*effects, Effect::Sequencing)) {
        batch.notes.push(format!("'{name}' has the effect Sequencing through a function or closure, which is not in the batch; write the `sequence` at the top level to export it"));
    }
    batch.notes.extend(of_tests(&plan.program).into_iter().map(|test| format!("{test} is not in the batch")));
    if !by_name && !hidden.iter().any(|(_, effects)| has(*effects, Effect::Synthesis) || has(*effects, Effect::Destructive)) {
        match stop {
            Some(Stop::OneOfMany(why)) => return Err(format!("a run of the program stops: {why}")),
            Some(Stop::NotThere(why)) if kept.is_some() => return Err(format!("a run of the program on that pool stops: {why}")),
            // The lab can hold what the program did not store.
            Some(Stop::NotThere(_)) | None => {}
        }
        batch.notes.extend(made_for_nothing(&written));
        return Ok(batch);
    }
    let why = "the program stores or deletes in a `let`, a function or a loop, or by a name that a `let` gave";

    without_reads(&mut plan.program);
    let read = kept.is_some();
    let mut os = kept.unwrap_or_else(|| nucle_vfs::syscall::NucleOS::new(100));
    let before: HashSet<String> = os.catalog.list().iter().map(|file| file.file_id.clone()).collect();
    let report = crate::codegen::execute_program(&mut os, plan, base_dir)
        .map_err(|e| format!("{why}; what becomes of that only a run of the program shows, and the run failed: {e}"))?;
    batch.notes.extend(report.steps.iter().filter(|step| step.starts_with('✗')).map(|step| format!("failed in the run: {}", step.trim_start_matches('✗').trim())));

    let written = |declaration: &Declaration| matches!(declaration, Declaration::Operation(_) | Declaration::Pipeline(_));
    let bindings = Program { declarations: plan.program.declarations.iter().filter(|d| !written(d)).cloned().collect() };
    let trace = crate::codegen::take_run_trace();
    if !read {
        batch.notes.extend(loops_not_read(&trace));
    }
    let mut requests = collect_hardware_requests(&bindings);
    let done = trace.effects;
    let steps: Vec<Option<Step>> = done
        .iter()
        .map(|done| match done.effect {
            Effect::Synthesis | Effect::Destructive => Some(Step { deletes: done.effect == Effect::Destructive, file: done.target.clone() }),
            Effect::Sequencing | Effect::Pure => None,
        })
        .collect();
    batch.notes.extend(made_for_nothing(&steps));
    let mut checked = trace.checked.into_iter().peekable();
    for (at, (step, needed)) in steps.iter().zip(to_carry_out(&steps)).enumerate() {
        while let Some((_, file)) = checked.next_if(|(before, _)| *before <= at) {
            requests.push(check_of(file));
        }
        let Some(Step { deletes, file }) = step.as_ref().filter(|_| needed) else { continue };
        if *deletes {
            requests.push(destruction_of(file.clone()));
            continue;
        }
        // One that failed left nothing.
        if os.catalog.get_by_name(file).is_none_or(|file| before.contains(&file.file_id)) {
            continue;
        }
        let pool_name = file.split_once('/').map(|(pool, _)| pool);
        let profile = plan.program.declarations.iter().find_map(|d| match d {
            Declaration::Pool(pool) if Some(pool.name.as_str()) == pool_name => Some(pool.profile.to_string()),
            _ => None,
        });
        let profile = profile.ok_or_else(|| format!("'{file}' was stored into a pool the program does not declare"))?;
        requests.push(synthesis_of(file.clone(), profile));
    }
    requests.extend(checked.map(|(_, file)| check_of(file)));
    let requests = one_check_each(requests);
    // A `synthesise` asks for what its pool holds, so the requests for the
    // pool's files cover it. Of any other, only the value of a `let` at the top
    // level has a request of its own.
    for asked in trace.asked.iter().filter(|asked| asked.effect == Effect::Synthesis) {
        let of_its_own = matches!(&plan.program.declarations[asked.declaration], Declaration::Let(binding) if matches!(binding.expr, Expr::SynthesizePool { .. }));
        let covered = requests.iter().any(|r| {
            matches!(r.detail, RequestType::Synthesis { .. }) && r.profile == Some(asked.profile.to_string()) && r.target.split_once('/').is_some_and(|(pool, _)| pool == asked.pool)
        });
        let note = format!("the `synthesise` of '{}' on line {} is not in the batch; write it at the top level, as the value of a `let`, to export it", asked.pool, asked.line);
        if !of_its_own && !covered && !batch.notes.contains(&note) {
            batch.notes.push(note);
        }
    }
    batch.requests = requests;
    Ok(batch)
}

/// Whether a statement has its file or its pool by a name that is `bound`.
#[cfg(feature = "runtime")]
fn is_bound(bound: &HashSet<&str>, file: &crate::ast::FileArg, pool: &str) -> bool {
    bound.contains(pool) || matches!(file, crate::ast::FileArg::Name(name) if bound.contains(name.as_str()))
}

/// The loops over the files of a pool that a run on empty pools came to: what
/// they would find in one that is kept is not known.
#[cfg(feature = "runtime")]
pub fn loops_not_read(trace: &crate::codegen::RunTrace) -> Vec<String> {
    let mut notes: Vec<String> = Vec::new();
    for (line, item, pool) in &trace.loops {
        let note = crate::stored_name::of_a_pool_not_read(item, pool, *line);
        if !notes.contains(&note) {
            notes.push(note);
        }
    }
    notes
}

/// What each `test` of `program` asks for that has something to: `nucle test`
/// alone runs one, so it is in no order.
#[cfg(feature = "runtime")]
pub fn of_tests(program: &Program) -> Vec<String> {
    let summary = crate::effects::effect_summary(program).declarations;
    let asks = summary.into_iter().filter(|decl| decl.kind == "test" && !decl.effects.is_empty());
    asks.map(|test| format!("what the test '{}' stores, deletes or orders, which only `nucle test` does,", test.name)).collect()
}

/// Takes every `decode reads` statement out of `program` and says how many
/// there were. It reads what a sequencer writes after the order, and touches
/// no pool, so it has no place in a run that finds out what to order.
#[cfg(feature = "runtime")]
pub fn without_reads(program: &mut Program) -> usize {
    fn take_out(declarations: &mut Vec<Declaration>) -> usize {
        let before = declarations.len();
        declarations.retain(|d| !matches!(d, Declaration::Operation(Operation::Decode(_))));
        let mut taken = before - declarations.len();
        for declaration in declarations {
            taken += match declaration {
                Declaration::Function(function) => take_out(&mut function.body),
                Declaration::For(each) => take_out(&mut each.body),
                _ => 0,
            };
        }
        taken
    }
    take_out(&mut program.declarations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;

    /// Compiles a real `.nsl` source string, panicking with a readable
    /// message on any lex/parse failure -- these tests care about MIR
    /// derivation, not hand-building `Program` AST nodes for cases the
    /// parser already covers.
    fn compile(source: &str) -> Program {
        let tokens = crate::Lexer::new(source).tokenize().expect("lex error");
        crate::Parser::new(tokens).parse_program().expect("parse error")
    }

    #[test]
    fn consensus_vote_produces_a_pure_recovery_request() {
        let program = compile(
            r#"
            pool archive: DnaPool {
                codec: Ternary,
                redundancy: 3x,
                profile: Illumina
            }

            let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
            "#,
        );
        let requests = collect_hardware_requests(&program);
        let recovery = requests
            .iter()
            .find(|r| matches!(r.detail, RequestType::Recovery { .. }))
            .expect("expected a Recovery request");
        assert_eq!(recovery.effect, Effect::Pure);
        assert_eq!(recovery.confirmation, "");
        match &recovery.detail {
            RequestType::Recovery { binding_name, consensus_method } => {
                assert_eq!(binding_name, "recovered");
                assert_eq!(consensus_method, "majority-vote");
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn pipeline_verify_roundtrip_produces_a_pure_qc_request_alongside_synthesis() {
        let program = compile(
            r#"
            pool archive: DnaPool {
                codec: Ternary,
                redundancy: 3x,
                profile: Illumina
            }

            pipeline archive_it {
                encode "data.bin" using Ternary,
                protect with redundancy 3x,
                store into archive,
                verify roundtrip
            }
            "#,
        );
        let requests = collect_hardware_requests(&program);
        assert!(
            requests.iter().any(|r| matches!(r.detail, RequestType::Synthesis { .. })),
            "expected the pipeline's own Synthesis request to still be collected"
        );
        let qc = requests
            .iter()
            .find(|r| matches!(r.detail, RequestType::Qc { .. }))
            .expect("expected a Qc request");
        assert_eq!(qc.effect, Effect::Pure);
        assert_eq!(qc.confirmation, "");
        match &qc.detail {
            RequestType::Qc { file_name, checks } => {
                assert_eq!((file_name.as_str(), qc.target.as_str()), ("archive/data.bin", "archive/data.bin"));
                assert_eq!(checks, &["roundtrip".to_string()]);
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn pipeline_without_verify_roundtrip_produces_no_qc_request() {
        let program = compile(
            r#"
            pool archive: DnaPool {
                codec: Ternary,
                redundancy: 3x,
                profile: Illumina
            }

            pipeline archive_it {
                encode "data.bin" using Ternary,
                protect with redundancy 3x,
                store into archive
            }
            "#,
        );
        let requests = collect_hardware_requests(&program);
        assert!(!requests.iter().any(|r| matches!(r.detail, RequestType::Qc { .. })));
    }

    #[test]
    fn qc_and_recovery_requests_do_not_require_confirmation() {
        // Regression guard for a deliberate design decision: Qc/Recovery
        // are read-only, so nucle_hardware::confirm's
        // is_effectful/count_effectful must never treat them as
        // cost-bearing/destructive. Exercised for real here rather than
        // only in nucle_hardware's own tests, since the Effect::Pure choice
        // is made in this module.
        let program = compile(
            r#"
            pool archive: DnaPool {
                codec: Ternary,
                redundancy: 3x,
                profile: Illumina
            }

            let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
            let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
            "#,
        );
        let requests = collect_hardware_requests(&program);
        assert!(requests.iter().all(|r| r.effect == Effect::Pure));
    }

    #[test]
    fn collects_effectful_requests() {
        let program = Program {
            declarations: vec![
                Declaration::Pool(PoolDecl {
                    name: "archive".into(),
                    codec: Codec::Ternary,
                    redundancy: 3,
                    profile: Profile::Twist,
                    storage: None,
                    given_twice: Vec::new(),
                    span: Span::default(),
                    doc: None,
                }),
                Declaration::Let(LetDecl {
                    name: "strands".into(),
                    annotation: TypeExpr::Pool(PoolType {
                        state: PoolState::Profile(Profile::Twist),
                        error_rate_percent: Some(0.03),
                    }),
                    expr: Expr::SynthesizePool {
                        source: "archive".into(),
                        profile: Profile::Twist,
                        confirmed: true,
                    },
                    span: Span::default(),
                }),
            ],
        };
        let requests = collect_hardware_requests(&program);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].effect, Effect::Synthesis);
    }
}
