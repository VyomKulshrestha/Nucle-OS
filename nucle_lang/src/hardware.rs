//! Hardware bridge boundary for effectful NucleScript plans.

use crate::ast::{Effect, PoolState, Program};
#[cfg(feature = "runtime")]
use crate::ast::{Declaration, Expr, Operation};
use crate::middle::{lower_program, MirOp};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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
/// those of them a lab has to carry out ([`to_carry_out`]). A store's and a
/// delete's target is the file's name in its pool, `<pool>/<file>`.
/// [`requests_of_program`] finds what is not written at the top level.
pub fn collect_hardware_requests(program: &Program) -> Vec<HardwareRequest> {
    let ops = lower_program(program).ops;
    let steps: Vec<Option<Step>> = ops.iter().map(Step::of).collect();
    let needed = to_carry_out(&steps);
    ops.into_iter()
        .zip(steps)
        .zip(needed)
        .filter(|(_, needed)| *needed)
        .flat_map(|((op, step), _)| -> Vec<HardwareRequest> {
            let mut requests = match op {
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
                    profile,
                    effect: Effect::Synthesis,
                    ..
                } => vec![HardwareRequest {
                    effect: Effect::Synthesis,
                    target: file.clone(),
                    profile: Some(profile.to_string()),
                    confirmation: "hardware".into(),
                    detail: RequestType::Synthesis {
                        file_name: file,
                        profile: profile.to_string(),
                        strands: Vec::new(),
                    },
                }],
                // A `pipeline { ..., verify roundtrip }` stage is a
                // read-only QC check on top of the synthesis request before
                // it -- again `Effect::Pure`, no `--confirm` needed.
                MirOp::VerifyRoundtrip { file, .. } => vec![HardwareRequest {
                    effect: Effect::Pure,
                    target: file.clone(),
                    profile: None,
                    confirmation: String::new(),
                    detail: RequestType::Qc {
                        file_name: file,
                        checks: vec!["roundtrip".to_string()],
                    },
                }],
                MirOp::Delete {
                    file,
                    effect: Effect::Destructive,
                    ..
                } => vec![HardwareRequest {
                    effect: Effect::Destructive,
                    target: file.clone(),
                    profile: None,
                    confirmation: "physical_key".into(),
                    detail: RequestType::Destructive {
                        file_name: file,
                    },
                }],
                _ => Vec::new(),
            };
            if let Some(step) = step {
                requests.iter_mut().for_each(|request| request.target.clone_from(&step.file));
            }
            requests
        })
        .collect()
}

/// A store or a delete, as far as what is left of a file depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    deletes: bool,
    /// `<pool>/<file>`, as the pool names it.
    file: String,
}

impl Step {
    fn of(op: &MirOp) -> Option<Step> {
        match op {
            MirOp::Store { file, pool, simulate: false, .. } => Some(Step { deletes: false, file: stored_as(pool, file) }),
            MirOp::Delete { file, pool, .. } => Some(Step { deletes: true, file: stored_as(pool, file) }),
            _ => None,
        }
    }
}

/// The name `file` is stored under in `pool`, as the interpreter gives it.
fn stored_as(pool: &str, file: &str) -> String {
    let name = std::path::Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
    format!("{pool}/{name}")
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

    let mut batch = Batch { requests: collect_hardware_requests(&plan.program), notes: Vec::new() };
    for (name, _) in hidden.iter().filter(|(_, effects)| has(*effects, Effect::Sequencing)) {
        batch.notes.push(format!("'{name}' has the effect Sequencing through a function or closure, which is not in the batch; write the `sequence` at the top level to export it"));
    }
    // One file or two, by how a pool names what comes from another folder.
    let unclear = file_of_two_paths(&lower_program(&plan.program).ops);
    let acts = hidden.iter().any(|(_, effects)| has(*effects, Effect::Synthesis) || has(*effects, Effect::Destructive));
    let why = match (&unclear, acts) {
        (_, true) => "the program stores or deletes in a `let`, a function or a loop".to_string(),
        (Some(name), false) => format!("the program names '{name}' in more than one folder"),
        (None, false) => return Ok(batch),
    };

    without_reads(&mut plan.program);
    let mut os = nucle_vfs::syscall::NucleOS::new(100);
    let report = crate::codegen::execute_program(&mut os, plan, base_dir)
        .map_err(|e| format!("{why}; what becomes of that only a run of the program shows, and the run failed: {e}"))?;
    batch.notes.extend(report.steps.iter().filter(|step| step.starts_with('✗')).map(|step| format!("failed in the run: {}", step.trim_start_matches('✗').trim())));

    let written = |declaration: &Declaration| matches!(declaration, Declaration::Operation(_) | Declaration::Pipeline(_));
    let bindings = Program { declarations: plan.program.declarations.iter().filter(|d| !written(d)).cloned().collect() };
    let checks = batch.requests.iter().filter(|r| matches!(r.detail, RequestType::Qc { .. })).cloned();
    let mut requests: Vec<HardwareRequest> = collect_hardware_requests(&bindings).into_iter().chain(checks).collect();
    let done = crate::codegen::take_run_trace().effects;
    let steps: Vec<Option<Step>> = done
        .iter()
        .map(|done| match done.effect {
            Effect::Synthesis | Effect::Destructive => Some(Step { deletes: done.effect == Effect::Destructive, file: done.target.clone() }),
            Effect::Sequencing | Effect::Pure => None,
        })
        .collect();
    for (step, needed) in steps.iter().zip(to_carry_out(&steps)) {
        let Some(Step { deletes, file }) = step.as_ref().filter(|_| needed) else { continue };
        let (pool_name, file_name) = file.split_once('/').unwrap_or(("", file));
        let file_name = file_name.to_string();
        if *deletes {
            requests.push(HardwareRequest { effect: Effect::Destructive, target: file.clone(), profile: None, confirmation: "physical_key".into(), detail: RequestType::Destructive { file_name } });
            continue;
        }
        // One that failed left nothing.
        if !os.catalog.contains_name(file) {
            continue;
        }
        let profile = plan.program.declarations.iter().find_map(|d| match d {
            Declaration::Pool(pool) if pool.name == pool_name => Some(pool.profile.to_string()),
            _ => None,
        });
        let profile = profile.ok_or_else(|| format!("'{file}' was stored into a pool the program does not declare"))?;
        requests.push(HardwareRequest {
            effect: Effect::Synthesis,
            target: file.clone(),
            profile: Some(profile.clone()),
            confirmation: "hardware".into(),
            detail: RequestType::Synthesis { file_name, profile, strands: Vec::new() },
        });
    }
    batch.requests = requests;
    Ok(batch)
}

/// A file name some pool's stores and deletes give in two different paths.
#[cfg(feature = "runtime")]
fn file_of_two_paths(ops: &[MirOp]) -> Option<String> {
    let mut paths: HashMap<String, &str> = HashMap::new();
    ops.iter().find_map(|op| match op {
        MirOp::Store { file, pool, .. } | MirOp::Delete { file, pool, .. } => {
            let name = std::path::Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
            let first = *paths.entry(format!("{pool}/{name}")).or_insert(file);
            (first != file).then(|| name.to_string())
        }
        _ => None,
    })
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
                assert_eq!(file_name, "data.bin");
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
