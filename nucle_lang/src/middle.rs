//! Bio-aware mid-level IR and optimizer for NucleScript.

use crate::ast::*;
use crate::effects::{operation_effect, ProgramEffects, Scope};
use crate::names::first_name;
use crate::probabilistic::{consensus_error_rate_percent, profile_error_rate_percent};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct MirProgram {
    pub ops: Vec<MirOp>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MirOp {
    PoolSchema {
        name: String,
        codec: Codec,
        redundancy: usize,
        profile: Profile,
    },
    ProbabilisticBind {
        name: String,
        state: PoolState,
        error_rate_percent: f64,
        effect: Effect,
    },
    Store {
        file: String,
        pool: String,
        codec: Codec,
        redundancy: usize,
        coverage: usize,
        profile: Profile,
        simulate: bool,
        /// `retain: Ny`, checked after the write against `storage`.
        retain_years: Option<f64>,
        storage: Option<StorageSpec>,
        effect: Effect,
    },
    /// A pipeline's `verify roundtrip`: `file`, which the same pipeline
    /// stored into `pool`, is read back and compared.
    VerifyRoundtrip {
        file: String,
        pool: String,
    },
    Retrieve {
        pool: String,
        query: String,
        effect: Effect,
    },
    Delete {
        file: String,
        pool: String,
        effect: Effect,
    },
}

pub fn lower_program(program: &Program) -> MirProgram {
    let effects = ProgramEffects::of(program);
    let mut scope = Scope::default();
    let pools: HashMap<_, _> = program
        .declarations
        .iter()
        .filter_map(|decl| match decl {
            Declaration::Pool(pool) => Some((pool.name.clone(), pool.clone())),
            _ => None,
        })
        .collect();

    let mut bindings: HashMap<String, (PoolState, f64)> = HashMap::new();
    let mut files: HashMap<&str, &str> = HashMap::new();
    let mut ops = Vec::new();
    let notes = Vec::new();

    for declaration in &program.declarations {
        match declaration {
            Declaration::Pool(pool) => {
                ops.push(MirOp::PoolSchema {
                    name: pool.name.clone(),
                    codec: pool.codec,
                    redundancy: pool.redundancy,
                    profile: pool.profile,
                });
            }
            Declaration::Let(binding) => {
                let effect = effects.declaration(declaration, &mut scope).effect;
                let held = match &binding.expr {
                    Expr::StringLiteral(path) => Some(path.as_str()),
                    Expr::Variable(other) => files.get(other.as_str()).copied(),
                    _ => None,
                };
                match held {
                    Some(path) => files.insert(&binding.name, path),
                    None => files.remove(binding.name.as_str()),
                };
                let Some((state, error_rate_percent)) = infer_binding(&binding.expr, &bindings) else {
                    continue;
                };
                bindings.insert(binding.name.clone(), (state.clone(), error_rate_percent));
                // A second name for a pool is no pool of its own.
                if first_name(&binding.name) != binding.name {
                    continue;
                }
                ops.push(MirOp::ProbabilisticBind {
                    name: binding.name.clone(),
                    state,
                    error_rate_percent,
                    effect,
                });
            }
            Declaration::Operation(Operation::Store(store)) => {
                if let Some(pool) = pools.get(first_name(&store.pool)) {
                    let redundancy = store.options.redundancy.unwrap_or(pool.redundancy);
                    ops.push(MirOp::Store {
                        file: named_file(&store.file, &files),
                        pool: pool.name.clone(),
                        codec: pool.codec,
                        redundancy,
                        coverage: store.options.coverage.unwrap_or(redundancy),
                        profile: pool.profile,
                        simulate: store.simulate,
                        retain_years: store.options.retain_years,
                        storage: pool.storage,
                        effect: operation_effect(&Operation::Store(store.clone())),
                    });
                }
            }
            Declaration::Operation(Operation::Retrieve(retrieve)) => {
                ops.push(MirOp::Retrieve {
                    pool: first_name(&retrieve.pool).to_string(),
                    query: query_to_mir_search(&retrieve.query),
                    effect: operation_effect(&Operation::Retrieve(retrieve.clone())),
                });
            }
            Declaration::Operation(Operation::Delete(delete)) => {
                ops.push(MirOp::Delete {
                    file: named_file(&delete.file, &files),
                    pool: first_name(&delete.pool).to_string(),
                    effect: operation_effect(&Operation::Delete(delete.clone())),
                });
            }
            // `assert` is evaluated during type-checking (see
            // `typeck::TypeChecker::check_assert`), not lowered to a VFS
            // call -- it has no runtime effect for `nucle run` to execute.
            Declaration::Operation(Operation::Assert(_)) => {}
            // Runs at `nucle run` (`codegen::exec_decode_reads`) and asks
            // nothing of the VFS.
            Declaration::Operation(Operation::Decode(_)) => {}
            Declaration::Pipeline(pipeline) => ops.extend(lower_pipeline(pipeline, |name| pools.get(first_name(name)).cloned())),
            // `if`/`for` never reach here in the real `compile`/`compile_for_simulation`
            // pipeline -- `typeck::check_and_desugar` resolves them into their taken
            // branch/unrolled body first. This arm only matters for callers (tests,
            // `nucle-cli explain`) that lower a raw, pre-desugared `Program` directly.
            //
            // `Declaration::Test` is deliberately a no-op here too, the
            // same way `Declaration::Function`'s body isn't lowered at
            // top level either -- a test's body only runs when `nucle
            // test` specifically executes it (`test_runner::run_tests`
            // builds and lowers a dedicated virtual program per test), not
            // as a side effect of lowering the whole file for `nucle run`.
            // `enum` declarations have no VFS-lowerable content of their
            // own -- same reasoning as `Strand`/`Sequence`
            // below.
            Declaration::Import(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Function(_)
            | Declaration::If(_)
            | Declaration::For(_)
            | Declaration::Test(_)
            | Declaration::Enum(_) => {}
        }
    }

    optimise(MirProgram { ops, notes })
}

/// What is said of the parity of a Fountain file.
pub(crate) const FOUNTAIN_PARITY: &str = ", which a Fountain file cannot use once a droplet is lost";

pub fn optimise(mut program: MirProgram) -> MirProgram {
    for op in &mut program.ops {
        match op {
            MirOp::Store {
                file,
                redundancy,
                coverage,
                profile,
                codec,
                ..
            } => {
                let written = redundancy_written(*profile, *coverage, *redundancy);
                if written > *redundancy {
                    program.notes.push(format!(
                        "optimiser raised redundancy for '{}' from {}x to {}x under {}{}",
                        file, *redundancy, written, profile, if *codec == Codec::Fountain { FOUNTAIN_PARITY } else { "" }
                    ));
                    *redundancy = written;
                }
            }
            MirOp::ProbabilisticBind {
                name,
                state: PoolState::Recovered,
                error_rate_percent,
                ..
            } if *error_rate_percent > 0.01 => {
                program.notes.push(format!(
                    "optimiser notes recovered pool '{}' still carries {:.4}% residual error",
                    name, *error_rate_percent
                ));
            }
            _ => {}
        }
    }
    program
}

fn infer_binding(
    expr: &Expr,
    bindings: &HashMap<String, (PoolState, f64)>,
) -> Option<(PoolState, f64)> {
    match expr {
        Expr::SimulatePool { profile, .. }
        | Expr::SynthesizePool { profile, .. }
        | Expr::SequencePool { profile, .. } => {
            Some((PoolState::Profile(*profile), profile_error_rate_percent(*profile)))
        }
        // `consensus_vote(source, coverage)` desugars to this shape at
        // parse time (see `parser::parse_primary_expr` and
        // `stdlib::builtin_functions`) -- its result genuinely depends on
        // the source binding's inferred error rate and the requested
        // coverage, so it needs this one intrinsic-recognition-by-name
        // branch the same way `typeck::TypeChecker::infer_consensus_vote`
        // does, even though arity/effects for it flow through the same
        // shared `FunctionTable` machinery as any other call.
        Expr::FunctionCall { name, args, .. } if name == "consensus_vote" => {
            let source = match args.first() {
                Some(Expr::Variable(name)) => name,
                _ => return None,
            };
            let coverage = match args.get(1) {
                Some(Expr::Number(value)) => *value as usize,
                _ => return None,
            };
            let (_, error_rate_percent) = bindings.get(source)?;
            Some((PoolState::Recovered, consensus_error_rate_percent(*error_rate_percent, coverage)))
        }
        Expr::Variable(name) => bindings.get(name).cloned(),
        // None of these produce a pool-shaped (PoolState, error_rate)
        // value -- a Result<T,E>-typed binding (from Try/StoreExpr/
        // RetrieveExpr/DeleteExpr) has nothing for MIR's probabilistic-
        // binding tracking to record, so it's silently skipped here
        // exactly like FunctionCall/StringLiteral/etc. already are. This
        // is correct, not a gap: the actual Result/`?` execution runs
        // directly off the desugared Program in codegen.rs/sim_backend.rs,
        // never through this MIR pass at all -- see their module docs.
        Expr::FunctionCall { .. }
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::BinaryOp { .. }
        | Expr::Chain { .. }
        | Expr::Not(_)
        | Expr::Try(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_)
        | Expr::Match { .. }
        | Expr::Closure { .. }
        | Expr::Ok(_)
        | Expr::Err(_)
        | Expr::EnumConstruct { .. } => None,
    }
}

/// What a pipeline does, in the order its steps are written: a store for
/// every `store into` step, and a check for each of them at the `verify
/// roundtrip` that follows. `pool` finds the pool a step names.
///
/// `encode` sets the file and codec, and `protect` the redundancy, for the
/// stores after them, until the next. A step written after the only store it
/// can be meant for (`store into hot, protect with redundancy 4x`) still
/// applies to it, as it did in 1.0: a store with no `encode` or `protect`
/// before it uses the first one after it, and a `verify roundtrip` before
/// any store checks the first.
pub(crate) fn lower_pipeline(pipeline: &PipelineDecl, pool: impl Fn(&str) -> Option<PoolDecl>) -> Vec<MirOp> {
    let steps = &pipeline.steps;
    let encoded = |step: &PipelineStep| if let PipelineStep::Encode { path, codec } = step { Some((path.clone(), *codec)) } else { None };
    let protected = |step: &PipelineStep| if let PipelineStep::Protect { redundancy } = step { Some(*redundancy) } else { None };

    let mut ops = Vec::new();
    let mut unchecked: Vec<MirOp> = Vec::new();
    let mut check_first_store = false;
    for (i, step) in steps.iter().enumerate() {
        match step {
            PipelineStep::Store { pool: name } => {
                // Neither is missing in a program that passed the checker.
                let (Some((file, codec)), Some(pool)) = (in_force(steps, i, encoded), pool(name)) else { continue };
                let redundancy = in_force(steps, i, protected).unwrap_or(pool.redundancy);
                ops.push(MirOp::Store {
                    file: file.clone(),
                    pool: pool.name.clone(),
                    codec,
                    redundancy,
                    coverage: redundancy,
                    profile: pool.profile,
                    simulate: false,
                    retain_years: None,
                    storage: pool.storage,
                    effect: Effect::Synthesis,
                });
                unchecked.push(MirOp::VerifyRoundtrip { file, pool: pool.name });
                if check_first_store {
                    ops.append(&mut unchecked);
                    check_first_store = false;
                }
            }
            PipelineStep::VerifyRoundtrip if ops.is_empty() => check_first_store = true,
            PipelineStep::VerifyRoundtrip => ops.append(&mut unchecked),
            PipelineStep::Encode { .. } | PipelineStep::Protect { .. } => {}
        }
    }
    ops
}

/// The setting a pipeline's step `at` works under: the last one before it,
/// or the first one after it when there is none.
fn in_force<T>(steps: &[PipelineStep], at: usize, setting: impl Fn(&PipelineStep) -> Option<T>) -> Option<T> {
    steps[..at].iter().rev().find_map(&setting).or_else(|| steps[at..].iter().find_map(&setting))
}

/// The path a top-level `store` or `delete` works on, where the program
/// spells it out: a quoted path, or a variable bound to one. A variable
/// whose file is known only once the program runs keeps its name.
fn named_file(file: &FileArg, files: &HashMap<&str, &str>) -> String {
    match file {
        FileArg::Quoted(path) => path.clone(),
        FileArg::Name(name) => files.get(name.as_str()).map_or_else(|| name.clone(), |path| path.to_string()),
    }
}

/// The parity every store writes: what it asks for, or the least that a store
/// into such a pool gets. This is the one rule, for a statement, a `let`, a
/// function's body and a pipeline alike.
pub(crate) fn redundancy_written(profile: Profile, coverage: usize, asked: usize) -> usize {
    asked.max(least_redundancy(profile, coverage))
}

/// The least parity a store gets, whatever it asks for. It is not enough for
/// every channel: `recovery::expected` says how often a file comes back with
/// it, and `nucle parity` plans what brings it back.
fn least_redundancy(profile: Profile, coverage: usize) -> usize {
    match profile {
        Profile::Twist => 2,
        Profile::Idt => 3,
        Profile::Illumina if coverage >= 10 => 3,
        Profile::Illumina => 4,
        Profile::Nanopore if coverage >= 10 => 6,
        Profile::Nanopore => 8,
    }
}

pub(crate) fn query_to_mir_search(query: &[QueryPredicate]) -> String {
    if query.is_empty() {
        return String::new();
    }
    query
        .iter()
        .map(|predicate| match (&predicate.op, &predicate.value) {
            (QueryOp::Contains, QueryValue::String(value)) => format!("{}:{}", predicate.field, value),
            (QueryOp::Eq, value) => format!("{}:{}", predicate.field, query_value_to_string(value)),
            (QueryOp::Gt, value) => format!("{}>{}", predicate.field, query_value_to_string(value)),
            (QueryOp::Lt, value) => format!("{}<{}", predicate.field, query_value_to_string(value)),
            (QueryOp::Contains, value) => format!("{}:{}", predicate.field, query_value_to_string(value)),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn query_value_to_string(value: &QueryValue) -> String {
    match value {
        QueryValue::String(value) | QueryValue::Date(value) | QueryValue::Ident(value) => value.clone(),
        QueryValue::Number(value) => value.to_string(),
        QueryValue::SizeBytes(value) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optimiser_raises_nanopore_redundancy() {
        let program = MirProgram {
            ops: vec![MirOp::Store {
                file: "data.bin".into(),
                pool: "archive".into(),
                codec: Codec::Ternary,
                redundancy: 1,
                coverage: 1,
                profile: Profile::Nanopore,
                simulate: true,
                retain_years: None,
                storage: None,
                effect: Effect::Pure,
            }],
            notes: Vec::new(),
        };
        let optimised = optimise(program);
        assert!(matches!(
            optimised.ops[0],
            MirOp::Store { redundancy: 8, .. }
        ));
        assert_eq!(optimised.notes.len(), 1);
    }

    #[test]
    fn lowers_pipeline_to_store_call() {
        let pool = PoolDecl { name: "archive".into(), codec: Codec::Ternary, redundancy: 3, profile: Profile::Illumina, storage: None, given_twice: Vec::new(), span: Span::default(), doc: None };
        let pipeline = PipelineDecl {
            name: "backup".into(),
            steps: vec![
                PipelineStep::Encode { path: "records.tar".into(), codec: Codec::Ternary },
                PipelineStep::Protect { redundancy: 4 },
                PipelineStep::Store { pool: "archive".into() },
                PipelineStep::VerifyRoundtrip,
            ],
            span: Span::default(),
            doc: None,
        };
        let program = Program {
            declarations: vec![Declaration::Pool(pool), Declaration::Pipeline(pipeline)],
        };
        let ops = lower_program(&program).ops;
        assert!(matches!(&ops[1..], [MirOp::Store { redundancy: 4, .. }, MirOp::VerifyRoundtrip { .. }]), "{ops:?}");
    }

    fn lower(src: &str) -> Vec<MirOp> {
        let tokens = crate::lexer::Lexer::new(src).tokenize().unwrap();
        lower_program(&crate::parser::Parser::new(tokens).parse_program().unwrap()).ops
    }

    /// Each store and check, in the order the steps are written, with the
    /// file, codec and redundancy in force where it stands.
    #[test]
    fn a_pipeline_lowers_step_by_step() {
        let ops = lower(
            "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n\
             pool cold: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n\
             pipeline both { encode \"a.txt\" using Ternary, protect with redundancy 5x, store into hot, store into cold, verify roundtrip,\n\
             encode \"b.txt\" using YinYang, store into hot, verify roundtrip, verify roundtrip }\n",
        );
        let shown: Vec<String> = ops
            .iter()
            .filter_map(|op| match op {
                MirOp::Store { file, pool, codec, redundancy, .. } => Some(format!("store {file} {pool} {codec} {redundancy}")),
                MirOp::VerifyRoundtrip { file, pool } => Some(format!("verify {file} {pool}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            ["store a.txt hot Ternary 5", "store a.txt cold Ternary 5", "verify a.txt hot", "verify a.txt cold", "store b.txt hot YinYang 5", "verify b.txt hot"]
        );
    }

    #[test]
    fn a_top_level_file_variable_lowers_to_the_file_it_names() {
        let ops = lower(
            "pool hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n\
             let name: File = \"a.txt\"\nlet again: File = name\nstore again into hot\nstore \"name\" into hot\ndelete name from hot confirm physical_key\n",
        );
        let files: Vec<&str> = ops.iter().filter_map(|op| match op { MirOp::Store { file, .. } | MirOp::Delete { file, .. } => Some(file.as_str()), _ => None }).collect();
        assert_eq!(files, ["a.txt", "name", "a.txt"]);
    }
}
