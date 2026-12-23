//! VFS backend for NucleScript.
//!
//! Two execution paths live here, and it's important to keep straight
//! which is which:
//!   - The pre-existing "replay a flat op list" path (`VfsCall`,
//!     `execute_vfs_call`) drives every `Declaration::Operation`/
//!     `Declaration::Pipeline` in a program exactly as it always has --
//!     unchanged code, just reached through `execute_program`'s
//!     per-declaration dispatch now instead of a standalone loop.
//!   - The new interpreter (`eval_expr`/`exec_function_body`/
//!     `call_user_function`, `value::Value`/`value::EvalOutcome`) is what
//!     makes `Result<T, E>`/`?` real: it runs directly off the
//!     already-desugared `Program`, never through `middle::MirOp` at
//!     all -- MIR still has zero notion of control flow or function
//!     bodies, and stays that way. A user-defined function's body is
//!     executed here for the first time in this compiler's history;
//!     before this, a function call was purely a compile-time signature
//!     lookup (see `typeck::TypeChecker::infer_expr`'s `FunctionCall`
//!     arm), never something that actually ran.

use crate::ast::*;
use crate::effects::{effect_satisfies_annotation, function_table, FunctionTable};
use crate::middle::{lower_program, MirOp};
use crate::typeck::TypeReport;
use crate::value::{EvalOutcome, Value};
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::syscall::{CodecKind, NucleOS, PoolStatus};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct CompiledPlan {
    pub program: Program,
    pub calls: Vec<VfsCall>,
    pub type_report: TypeReport,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VfsCall {
    Store {
        file: String,
        pool: String,
        codec: Codec,
        redundancy: usize,
        simulate: bool,
        coverage: usize,
        profile: Profile,
        verify_roundtrip: bool,
        retain_years: Option<f64>,
        storage: Option<StorageSpec>,
    },
    Retrieve {
        pool: String,
        query: String,
    },
    Delete {
        file: String,
        pool: String,
    },
}

#[derive(Debug, Clone)]
pub struct ExecutionReport {
    pub type_report: TypeReport,
    pub steps: Vec<String>,
    pub pool_status: PoolStatus,
}

impl std::fmt::Display for ExecutionReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.type_report.has_warnings() {
            writeln!(f, "NucleScript diagnostics:")?;
            writeln!(f, "{}", self.type_report)?;
        }
        for step in &self.steps {
            writeln!(f, "{}", step)?;
        }
        writeln!(f, "\n{}", self.pool_status)
    }
}

/// What the last `execute_program` on this thread did, for comparing with
/// what the checker promised before it ran (see `docs/soundness.md`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunTrace {
    /// Every store and delete that reached the VFS, in order.
    pub effects: Vec<ObservedEffect>,
    /// Every point where the interpreter met a value the type checker
    /// should have ruled out: a `?` on something that is not a `Result`, a
    /// `match` with no arm for its value, a value of the wrong shape bound
    /// to an annotated name, passed as an argument or returned.
    pub faults: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedEffect {
    /// Index of the top-level declaration that was running, in the
    /// executed (desugared) program.
    pub declaration: usize,
    /// `Synthesis` for a store, `Pure` for a simulated one, `Destructive`
    /// for a delete.
    pub effect: Effect,
    /// Whether the operation's own source carried its confirmation:
    /// `confirm physical_key` on a delete; always true for a store, which
    /// needs none.
    pub confirmed: bool,
    /// `<pool>/<file>` the operation touched.
    pub target: String,
}

thread_local! {
    static RUN_TRACE: std::cell::RefCell<RunTrace> = std::cell::RefCell::new(RunTrace::default());
    static CURRENT_DECLARATION: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The ceilings of every closure call in progress, outermost first.
    static CEILINGS: std::cell::RefCell<Vec<FnEffectAnnotation>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Each enum variant's declared payload type, keyed by
    /// `Enum::Variant`, so a closure stored in an enum takes on the
    /// ceiling the payload type names.
    static ENUM_PAYLOADS: std::cell::RefCell<HashMap<String, TypeExpr>> = std::cell::RefCell::new(HashMap::new());
}

/// The trace of the last `execute_program` on this thread, taken whether
/// that run finished or stopped on an error; the next run starts empty.
pub fn take_run_trace() -> RunTrace {
    RUN_TRACE.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

/// Records an operation about to reach the VFS, and a fault for each
/// closure call in progress whose ceiling it exceeds.
fn observe(effect: Effect, confirmed: bool, target: String) {
    let declaration = CURRENT_DECLARATION.with(|d| d.get());
    let exceeded: Vec<FnEffectAnnotation> = CEILINGS.with(|c| c.borrow().iter().copied().filter(|&c| !effect_satisfies_annotation(effect, c)).collect());
    for ceiling in exceeded {
        fault(format!("a {} operation on {} ran inside a closure limited to {:?}", effect, target, ceiling));
    }
    RUN_TRACE.with(|t| t.borrow_mut().effects.push(ObservedEffect { declaration, effect, confirmed, target }));
}

/// `value` as bound into a slot of type `ty`: a closure entering a
/// `Fn(...) -> T confirm ...` slot takes on that ceiling.
fn bound_into(value: Value, ty: &TypeExpr) -> Value {
    match (value, ty) {
        (Value::Closure { params, return_type, body, captured_env, mut ceilings }, TypeExpr::Fn(_, _, Some(ceiling))) => {
            ceilings.push(*ceiling);
            Value::Closure { params, return_type, body, captured_env, ceilings }
        }
        (value, _) => value,
    }
}

fn fault(message: String) {
    RUN_TRACE.with(|t| t.borrow_mut().faults.push(message));
}

/// Records a fault when `value` is not one `ty` allows; `what` names where
/// it was found. A declared pool must also have the profile a concrete
/// `Pool<Profile>` names.
fn check_conforms(value: &Value, ty: &TypeExpr, pools: &HashMap<String, PoolDecl>, what: impl FnOnce() -> String) {
    let wrong_profile = match (value, ty) {
        (Value::PoolRef(name), TypeExpr::Pool(PoolType { state: PoolState::Profile(profile), .. })) => {
            pools.get(name).is_some_and(|pool| pool.profile != *profile)
        }
        _ => false,
    };
    if wrong_profile || !value.conforms_to(ty) {
        fault(format!("{} is {:?}, which {:?} does not allow", what(), value, ty));
    }
}

pub fn compile_program(program: Program, type_report: TypeReport) -> CompiledPlan {
    let mir = lower_program(&program);
    let mut calls = Vec::new();
    for op in mir.ops {
        match op {
            MirOp::Store {
                file,
                pool,
                codec,
                redundancy,
                simulate,
                coverage,
                profile,
                verify_roundtrip,
                retain_years,
                storage,
                ..
            } => calls.push(VfsCall::Store {
                file,
                pool,
                codec,
                redundancy,
                simulate,
                coverage,
                profile,
                verify_roundtrip,
                retain_years,
                storage,
            }),
            MirOp::Retrieve { pool, query, .. } => calls.push(VfsCall::Retrieve { pool, query }),
            MirOp::Delete { file, pool, .. } => calls.push(VfsCall::Delete { file, pool }),
            MirOp::PoolSchema { .. } | MirOp::ProbabilisticBind { .. } => {}
        }
    }

    CompiledPlan { program, calls, type_report }
}

/// Runs one already-lowered `VfsCall` against `os`, exactly as the old
/// flat `for call in &plan.calls` loop did before `execute_program` was
/// restructured to walk declarations directly -- copied verbatim (same
/// `.map_err(...)?` calls, same abort-the-whole-run-on-first-failure
/// semantics, same `steps.push(...)` messages), not rewritten, so a
/// program using none of `Result<T, E>`/`?`'s new syntax produces
/// byte-identical output (see `nucle_lang/tests/result_backward_compat.rs`).
/// `delete_confirmed` is whether the `delete` this call came from carried
/// `confirm physical_key`, which the lowered call itself no longer holds.
fn execute_vfs_call(call: &VfsCall, delete_confirmed: bool, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> Result<(), String> {
    match call {
        VfsCall::Store { file, pool, codec, redundancy, simulate, coverage, profile, verify_roundtrip, retain_years, storage } => {
            let path = resolve_source_path(base_dir, file);
            let data = std::fs::read(&path)
                .map_err(|err| format!("failed to read '{}': {}", path.display(), err))?;
            let filename = pool_path(pool, file);

            if *simulate {
                os.simulate_noise = true;
                os.noise_config = SimulationConfig::realistic(profile_to_hardware(*profile), *coverage as u32, 42);
            }

            let codec_kind = codec_to_vfs_kind(*codec);
            observe(if *simulate { Effect::Pure } else { Effect::Synthesis }, true, filename.clone());
            let result = os.dna_write_with_codec(&filename, &data, *redundancy, codec_kind)?;
            steps.push(format!("✓ store into {}: {}", pool, result));
            if let (Some(years), Some(storage)) = (retain_years, storage) {
                check_retention(os, &result, storage, *years, steps)?;
            }

            if *verify_roundtrip {
                let recovered = os.dna_read(&filename)?;
                if recovered == data {
                    steps.push(format!("✓ verify roundtrip: '{}' recovered exactly", filename));
                } else {
                    return Err(format!("roundtrip verification failed for '{}'", filename));
                }
            }
        }
        VfsCall::Retrieve { pool, query } => {
            let results = search_pool(os, pool, query, 10);
            if results.is_empty() {
                steps.push(format!("- retrieve from {} where {}: no matches", pool, query));
            } else {
                steps.push(format!("✓ retrieve from {} where {}: {} match(es)", pool, query, results.len()));
                for result in results {
                    steps.push(format!("  - {}", result));
                }
            }
        }
        VfsCall::Delete { file, pool } => {
            let filename = pool_path(pool, file);
            observe(Effect::Destructive, delete_confirmed, filename.clone());
            let result = os.dna_delete(&filename)?;
            steps.push(format!(
                "delete from {}: removed '{}' ({} strands)",
                pool, result.filename, result.strands_removed
            ));
        }
    }
    Ok(())
}

pub fn execute_program(
    os: &mut NucleOS,
    plan: &mut CompiledPlan,
    base_dir: &Path,
) -> Result<ExecutionReport, String> {
    let mut steps = Vec::new();
    RUN_TRACE.with(|t| *t.borrow_mut() = RunTrace::default());
    CEILINGS.with(|c| c.borrow_mut().clear());
    ENUM_PAYLOADS.with(|e| {
        let mut payloads = e.borrow_mut();
        payloads.clear();
        for decl in &plan.program.declarations {
            if let Declaration::Enum(enum_decl) = decl {
                for variant in &enum_decl.variants {
                    if let Some(ty) = &variant.payload {
                        payloads.insert(format!("{}::{}", enum_decl.name, variant.name), ty.clone());
                    }
                }
            }
        }
    });
    let funcs = function_table(&plan.program);
    let pools: HashMap<String, PoolDecl> = plan
        .program
        .declarations
        .iter()
        .filter_map(|decl| match decl {
            Declaration::Pool(pool) => Some((pool.name.clone(), pool.clone())),
            _ => None,
        })
        .collect();
    let mut env: HashMap<String, Value> = HashMap::new();
    // `plan.calls` is a strict, order-preserving subsequence of
    // `plan.program.declarations` (built by `compile_program` via
    // `middle::lower_program`, which walks the same declarations in the
    // same order and skips everything that isn't a Store/Retrieve/Delete/
    // Pipeline) -- so walking declarations and pulling the next `VfsCall`
    // whenever one of those shapes is encountered reproduces the exact
    // same execution order as the old flat replay loop, without
    // duplicating pool-lookup/pipeline-lowering logic here.
    let mut calls = plan.calls.iter();

    for (index, declaration) in plan.program.declarations.iter().enumerate() {
        CURRENT_DECLARATION.with(|d| d.set(index));
        match declaration {
            Declaration::Operation(Operation::Store(_))
            | Declaration::Operation(Operation::Retrieve(_))
            | Declaration::Operation(Operation::Delete(_))
            | Declaration::Pipeline(_) => {
                let delete_confirmed = matches!(declaration, Declaration::Operation(Operation::Delete(op)) if op.confirmed);
                if let Some(call) = calls.next() {
                    execute_vfs_call(call, delete_confirmed, os, base_dir, &mut steps)?;
                }
            }
            Declaration::Operation(Operation::Decode(op)) => exec_decode_reads(op, base_dir, &mut steps)?,
            Declaration::For(for_decl) if for_decl.files_of.is_some() => {
                let mut calling = HashSet::new();
                run_files_loop(for_decl, &mut env, &funcs, &pools, os, base_dir, &mut steps, &mut calling).into_value()?;
            }
            Declaration::Let(binding) if is_result_producing(&binding.expr, &funcs) => {
                // Top-level `?` is impossible here: typeck rejects `?`
                // outside a `Result`-returning function
                // (`E-TRY-OUTSIDE-RESULT-FN`). But a call to a
                // *non*-`Result`-returning function CAN still surface a
                // raw `EvalOutcome::Err` at this point -- a statement-
                // form `store`/`delete` failing somewhere inside that
                // function's own body (see `exec_function_body`'s doc
                // comment), never caught by any `Result`-returning
                // boundary along the way. Matching the statement form's
                // own "abort unconditionally" contract, that aborts the
                // whole run here too, rather than being silently
                // discarded.
                let mut calling = HashSet::new();
                let outcome = eval_expr(&binding.expr, &env, &funcs, &pools, os, base_dir, &mut steps, &mut calling);
                let value = outcome.into_value()?;
                check_conforms(&value, &binding.annotation, &pools, || format!("'{}'", binding.name));
                env.insert(binding.name.clone(), bound_into(value, &binding.annotation));
            }
            _ => {}
        }
    }

    Ok(ExecutionReport { type_report: plan.type_report.clone(), steps, pool_status: os.dna_stat() })
}

/// Whether a `let` binding's expression needs the real interpreter
/// (`eval_expr`) rather than being left alone exactly as before -- true
/// only for the shapes that actually need real runtime evaluation.
/// `Pool<...>`-shaped bindings, `SimulatePool`/`SynthesizePool`/
/// `SequencePool`, and a call to a function returning one of the
/// compile-time-only types (`Pool<...>`/`Strand`/`Sequence`/`File`/
/// `Recovery` -- none of which `value::Value` has a runtime
/// representation for at all) are untouched by this function and
/// untouched by `execute_program`'s per-declaration loop -- exactly as
/// before, since none of those ever produced a `VfsCall`/needed runtime
/// action either. `Expr::EnumConstruct` needs this too, or a top-level
/// `let plan: RecoveryPlan = RecoveryPlan::Retry` would silently never
/// populate `env` -- function-body-local `let`s are unaffected either
/// way (`exec_function_body` calls `eval_expr` unconditionally for
/// every one, regardless of this function).
///
/// **A real, pre-existing gap this closes**: a call to a function
/// returning anything *other* than `Result<_, _>` (most commonly
/// `Void`) used to be treated as never needing real evaluation --
/// correct before statement-form `store`/`retrieve`/`delete` inside a
/// function body could execute for real, but wrong afterward: a
/// top-level `let result: Void = do_thing()` where `do_thing`'s body has
/// a real statement-form `store`/`delete` silently never ran it at all,
/// with no error, no diagnostic, nothing -- discovered while building
/// the effect-annotated-`Fn(...)`-types example, whose whole point is a
/// top-level call chain into a genuinely `Destructive` closure. Fixed by
/// routing *any* function call through `eval_expr` except a call to one
/// of the five compile-time-only return types above, which `eval_expr`
/// has no `Value` shape to produce for anyway.
///
/// A plain name or string literal is evaluated too, so `let h: Fn() -> Void
/// = c` or `let name: File = "a.txt"` at top level binds a real value: left
/// out, a later call through `h` found nothing to call, and `name` reached a
/// function as an empty placeholder instead of its text.
fn is_result_producing(expr: &Expr, funcs: &FunctionTable) -> bool {
    match expr {
        Expr::StoreExpr(_) | Expr::DeleteExpr(_) | Expr::Try(_) | Expr::Match { .. } | Expr::EnumConstruct { .. } => true,
        Expr::Variable(_) | Expr::StringLiteral(_) => true,
        // A closure literal's own scrutinee is always `Result`-shaped in
        // the sense that it always needs real evaluation: capture is a
        // real `env.clone()` at the exact point of the literal, which
        // only happens by actually running `eval_expr` on it.
        Expr::Closure { .. } => true,
        Expr::FunctionCall { name, .. } => !matches!(
            funcs.get(name).map(|f| &f.return_type),
            Some(TypeExpr::Pool(_)) | Some(TypeExpr::Strand) | Some(TypeExpr::Sequence) | Some(TypeExpr::File) | Some(TypeExpr::Recovery)
        ),
        _ => false,
    }
}

/// Evaluates one `Expr` to a `Value`/short-circuiting `Err` -- the core
/// of the new interpreter. `Expr::Try` is the only variant that can turn
/// a `Value::Result(Err(_))` into an `EvalOutcome::Err` (the actual
/// short-circuit); every other Result-producing arm always yields
/// `EvalOutcome::Value(Value::Result(_))`, since storing a `Result`
/// without unwrapping it via `?` is legal and inert.
#[allow(clippy::too_many_arguments)]
fn eval_expr(
    expr: &Expr,
    env: &HashMap<String, Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    match expr {
        Expr::Try(inner) => match eval_expr(inner, env, funcs, pools, os, base_dir, steps, calling) {
            EvalOutcome::Value(Value::Result(Ok(v))) => EvalOutcome::Value(*v),
            EvalOutcome::Value(Value::Result(Err(msg))) => EvalOutcome::Err(msg),
            // Unreachable for a program that passed type-checking (`?`'s
            // operand is guaranteed Result-shaped by `check_try`) --
            // passed through defensively rather than panicking.
            other => {
                if let EvalOutcome::Value(value) = &other {
                    fault(format!("`?` applied to {:?}, which is not a Result", value));
                }
                other
            }
        },
        Expr::StoreExpr(op) => eval_store_expr(op, env, pools, os, base_dir, steps),
        Expr::DeleteExpr(op) => eval_delete_expr(op, env, os, steps),
        Expr::Ok(inner) => match eval_expr(inner, env, funcs, pools, os, base_dir, steps, calling) {
            EvalOutcome::Value(v) => EvalOutcome::Value(Value::Result(Ok(Box::new(v)))),
            err @ EvalOutcome::Err(_) => err,
        },
        Expr::Err(inner) => match eval_expr(inner, env, funcs, pools, os, base_dir, steps, calling) {
            EvalOutcome::Value(Value::Str(message)) => EvalOutcome::Value(Value::Result(Err(message))),
            EvalOutcome::Value(value) => {
                // Unreachable for a program that passed type-checking.
                fault(format!("Err(...) built from {:?}, which is not a Str", value));
                EvalOutcome::Err("internal error: Err(...)'s payload was not a Str value".to_string())
            }
            err @ EvalOutcome::Err(_) => err,
        },
        // Evaluates the scrutinee, then dispatches by variant name to
        // whichever arm matches (or the wildcard, if present) via
        // `run_match_arm` -- uniformly for `Value::Result(Ok/Err)` and a
        // user `Value::EnumInstance`. Unlike `Try`, this never
        // turns an `Err` into a short-circuit, since every arm is an
        // ordinary (not propagating) code path. `env` itself is never
        // mutated, so a pattern binding can't leak into the surrounding
        // function's own bindings once the arm returns.
        Expr::Match { scrutinee, arms } => match eval_expr(scrutinee, env, funcs, pools, os, base_dir, steps, calling) {
            EvalOutcome::Value(Value::Result(Ok(v))) => run_match_arm(arms, "Ok", Some(*v), env, funcs, pools, os, base_dir, steps, calling),
            EvalOutcome::Value(Value::Result(Err(msg))) => run_match_arm(arms, "Err", Some(Value::Str(msg)), env, funcs, pools, os, base_dir, steps, calling),
            EvalOutcome::Value(Value::EnumInstance { variant, payload, .. }) => {
                run_match_arm(arms, &variant, payload.map(|b| *b), env, funcs, pools, os, base_dir, steps, calling)
            }
            // Unreachable for a program that passed type-checking
            // (`check_match` guarantees the scrutinee is Result- or
            // enum-shaped) -- passed through defensively rather than
            // panicking.
            other => {
                if let EvalOutcome::Value(value) = &other {
                    fault(format!("`match` on {:?}, which is neither a Result nor an enum", value));
                }
                other
            }
        },
        // Constructs a user enum instance -- mirrors `Expr::Ok`'s own
        // construction exactly: the payload (if any) is evaluated for
        // real, since it may itself be fallible (e.g. `MyEnum::Fallback(
        // some_function_call())`), propagating any `Err` short-circuit
        // through `?` if so.
        Expr::EnumConstruct { enum_name, variant, payload } => match payload {
            Some(inner) => match eval_expr(inner, env, funcs, pools, os, base_dir, steps, calling) {
                EvalOutcome::Value(v) => {
                    let payload_ty = ENUM_PAYLOADS.with(|e| e.borrow().get(&format!("{enum_name}::{variant}")).cloned());
                    let v = match payload_ty {
                        Some(ty) => bound_into(v, &ty),
                        None => v,
                    };
                    EvalOutcome::Value(Value::EnumInstance { enum_name: enum_name.clone(), variant: variant.clone(), payload: Some(Box::new(v)) })
                }
                err @ EvalOutcome::Err(_) => err,
            },
            None => EvalOutcome::Value(Value::EnumInstance { enum_name: enum_name.clone(), variant: variant.clone(), payload: None }),
        },
        // Never Result-shaped (see the type's own doc comment in
        // ast.rs), so there is no value to produce, but the search still
        // runs and is logged exactly like the statement form.
        Expr::RetrieveExpr(op) => {
            exec_retrieve_stmt(&RetrieveOp { pool: resolve_pool_arg(&op.pool, env).to_string(), ..op.clone() }, os, steps);
            EvalOutcome::Value(Value::Unit)
        }
        Expr::Variable(name) => match env.get(name) {
            Some(value) => EvalOutcome::Value(value.clone()),
            // A declared pool passed as an argument to a `Pool<...>`
            // parameter.
            None if pools.contains_key(name) => EvalOutcome::Value(Value::PoolRef(name.clone())),
            // Anything else the type checker accepted is a compile-time
            // value with no runtime shape (a simulated pool or a recovery
            // profile passed as a `Recovery` guarantee).
            None => EvalOutcome::Value(Value::Unit),
        },
        // Capture *is* this `env.clone()` -- see `Value::Closure`'s doc
        // comment in value.rs. Nothing to filter: a captured `Pool`/
        // `Strand`/`Sequence` binding (if present in `env` at all --
        // inside a function body every `Let` reaches `eval_expr`
        // unconditionally, landing here as an inert `Value::Unit`
        // placeholder, same as it already is for any other expression;
        // see `eval_expr`'s trailing wildcard arm) is just as harmless to
        // capture as it already is to pass around anywhere else.
        Expr::Closure { params, return_type, body, .. } => EvalOutcome::Value(Value::Closure {
            params: params.clone(),
            return_type: return_type.clone(),
            body: body.clone(),
            captured_env: env.clone(),
            ceilings: Vec::new(),
        }),
        // `explicit_type_args` is purely a typeck-time hint (which
        // concrete profile a `PoolState::Var` unifies to) -- by the time
        // a program executes, every argument's real `Value` already
        // determines everything the interpreter needs, so it's ignored
        // here entirely, same as `type_params` on a `FunctionDecl` always
        // has been.
        Expr::FunctionCall { name, args, .. } => {
            // `protect data for guarantee` is a value-preserving stdlib
            // intrinsic: at runtime its protected plan carries the same
            // file/path value as `data`. The safety guarantee is static
            // metadata, so it has no separate runtime representation.
            if name == "protect" {
                return args.first().map_or(EvalOutcome::Value(Value::Unit), |data| {
                    eval_expr(data, env, funcs, pools, os, base_dir, steps, calling)
                });
            }
            // Closures resolve first, same priority `typeck::TypeChecker`
            // already validated the program against (a closure-bound
            // name shadows a same-named global function) -- see
            // `infer_expr`'s own `FunctionCall` arm comment for why.
            if let Some(Value::Closure { params, return_type, body, captured_env, ceilings }) = env.get(name).cloned() {
                let mut arg_values = Vec::with_capacity(args.len());
                for arg in args {
                    match eval_expr(arg, env, funcs, pools, os, base_dir, steps, calling) {
                        EvalOutcome::Value(v) => arg_values.push(v),
                        err @ EvalOutcome::Err(_) => return err,
                    }
                }
                return call_closure(name, &params, &return_type, &body, &captured_env, &ceilings, arg_values, funcs, pools, os, base_dir, steps, calling);
            }
            let Some(func) = funcs.get(name).cloned() else {
                fault(format!("call to '{}', which names no function or closure in scope", name));
                return EvalOutcome::Err(format!("internal error: undeclared function '{}' reached execution", name));
            };
            let mut arg_values = Vec::with_capacity(args.len());
            for arg in args {
                match eval_expr(arg, env, funcs, pools, os, base_dir, steps, calling) {
                    EvalOutcome::Value(v) => arg_values.push(v),
                    err @ EvalOutcome::Err(_) => return err,
                }
            }
            call_user_function(&func, arg_values, funcs, pools, os, base_dir, steps, calling)
        }
        // A real `Value::Str`, not just an inert placeholder -- this is
        // what makes a `File`/`Str`-typed parameter's argument (a plain
        // string literal at the call site) become a real, bound value
        // inside the callee's `env` (`call_user_function`'s param-
        // binding loop is already fully generic), which `resolve_file_arg`
        // then picks up for a `store`/`delete` referencing it by name.
        Expr::StringLiteral(s) => EvalOutcome::Value(Value::Str(s.clone())),
        // Everything else (`SimulatePool`/`SynthesizePool`/`SequencePool`/
        // `Number`/`BinaryOp`/`Not`) is never Result-shaped, and
        // `is_result_producing` never routes a binding with one of these
        // as its top-level expression into `eval_expr` at all -- this arm
        // only matters for a nested occurrence (e.g. a function-call
        // argument), where a placeholder is enough since nothing
        // downstream inspects it as anything but an opaque value.
        _ => EvalOutcome::Value(Value::Unit),
    }
}

/// Finds the arm matching `variant` (falling back to a wildcard arm --
/// `check_match`'s exhaustiveness check guarantees one of the two
/// exists), binds `payload` into a *cloned* `env` under that arm's own
/// `binding` (if both are present), and evaluates the arm's body there.
/// Shared by `eval_expr`'s `Expr::Match` arm for both `Value::Result`
/// (`variant` is `"Ok"`/`"Err"`) and a user `Value::EnumInstance` (Step
/// 14) -- a direct, mechanical generalization of the old two-branch
/// code: for any existing 2-arm Result match, this produces bit-for-bit
/// the same outcome the old hardcoded `Ok`/`Err` branches did.
#[allow(clippy::too_many_arguments)]
fn run_match_arm(
    arms: &[MatchArm],
    variant: &str,
    payload: Option<Value>,
    env: &HashMap<String, Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    let arm = arms
        .iter()
        .find(|a| a.variant.as_deref() == Some(variant))
        .or_else(|| arms.iter().find(|a| a.variant.is_none()));
    let Some(arm) = arm else {
        // Unreachable post-typecheck (`check_match`'s exhaustiveness
        // check guarantees a matching arm or wildcard exists) -- a
        // runtime error string rather than a panic, matching this
        // codebase's existing "defensive, not a panic" convention for
        // post-typecheck invariants.
        fault(format!("`match` has no arm for variant '{}'", variant));
        return EvalOutcome::Err(format!("internal error: no match arm for variant '{}' reached execution", variant));
    };
    let mut arm_env = env.clone();
    if let (Some(binding), Some(value)) = (&arm.binding, payload) {
        arm_env.insert(binding.clone(), value);
    }
    eval_expr(&arm.body, &arm_env, funcs, pools, os, base_dir, steps, calling)
}

/// `store <file> into <pool> { ... }` in expression position. Mirrors
/// `execute_vfs_call`'s `VfsCall::Store` arm's actual VFS-calling logic
/// (same pool-lookup-derived redundancy/coverage defaults, same
/// simulate-mode wiring, same codec resolution) since both surface forms
/// ultimately need to do the identical thing to `os` -- the only
/// difference is that a real failure here becomes a `Value::Result(Err)`
/// instead of a hard `Result::Err` that aborts the whole run.
/// Resolves a `StoreOp`/`DeleteOp`'s `file` field through `env` first --
/// if it names a bound `Value::Str` (e.g. a `File`-typed function
/// parameter's real argument, or any other `Str`-typed binding), its
/// string content is the real filename; otherwise `op.file` is used
/// literally, exactly as it always has been (every existing example, none
/// of which pass a filename through a parameter). This is what makes
/// `store data into pool` -- the parser's own "file variable" syntax,
/// accepted since it was written but never actually resolved -- do
/// something real when `data` is a bound parameter, instead of silently
/// treating the identifier's own text as a literal path.
/// A `store`/`delete`/`retrieve` target that names a `Pool<...>` parameter
/// resolves to the declared pool the caller passed; any other name is a
/// pool declared directly.
fn resolve_pool_arg<'a>(pool: &'a str, env: &'a HashMap<String, Value>) -> &'a str {
    match env.get(pool) {
        Some(Value::PoolRef(real)) => real,
        _ => pool,
    }
}

/// A quoted file name is that file, whatever variables are in scope.
fn resolve_file_arg<'a>(file: &'a FileArg, env: &'a HashMap<String, Value>) -> &'a str {
    match file {
        FileArg::Quoted(path) => path,
        FileArg::Name(name) => match env.get(name) {
            Some(Value::Str(path)) => path,
            _ => name,
        },
    }
}

/// Physical copies of each sequence the retention check assumes are kept.
/// The language has no way to state it yet; ten molecules per sequence is
/// a conservative low-copy aliquot.
const RETENTION_COPIES_PER_STRAND: u32 = 10;

/// Whole-file recovery probability a `retain` requirement must hold.
const RETENTION_TARGET: f64 = 0.999;

/// `retain: Ny` against the strands this write actually produced: how long
/// until the file's chance of decoding drops below 99.9% in its pool's
/// storage conditions (`nucle_synth::decay`). Logs a step either way and
/// returns `Err` when the requirement is not met. The file stays stored;
/// the caller decides whether to delete it or store again with more
/// redundancy.
fn check_retention(
    os: &NucleOS,
    result: &nucle_vfs::syscall::WriteResult,
    storage: &StorageSpec,
    years: f64,
    steps: &mut Vec<String>,
) -> Result<(), String> {
    let parity_budget = os
        .catalog
        .get_by_name(&result.filename)
        .map(|f| if f.rs_parity_per_stripe > 0 { f.rs_parity_per_stripe } else { f.parity_strand_count })
        .unwrap_or(result.parity_strand_count);
    let query = nucle_synth::decay::ShelfLifeQuery {
        medium: storage.medium.to_medium(),
        celsius: storage.celsius,
        strand_len: (os.dna_stat().avg_strand_length.round() as usize).max(1),
        data_strands: result.data_strand_count.max(1),
        parity_strands: parity_budget,
        copies_per_strand: RETENTION_COPIES_PER_STRAND,
        target_recovery: RETENTION_TARGET,
    };
    let life = query.shelf_life_years();
    let conditions = format!("{} at {}C", storage.medium.name(), storage.celsius);
    if life >= years {
        steps.push(format!("✓ retain {}y: '{}' stays readable for {} in {}", years, result.filename, render_years(life), conditions));
        Ok(())
    } else {
        let msg = format!(
            "'{}' is readable for only {} in {}, short of the required {}y; store it with more redundancy or colder storage",
            result.filename, render_years(life), conditions, years
        );
        steps.push(format!("✗ retain {}y: {}", years, msg));
        Err(msg)
    }
}

fn render_years(y: f64) -> String {
    if !y.is_finite() {
        "over 10^15 years".to_string()
    } else if y < 10_000.0 {
        format!("~{:.0} years", y)
    } else if y < 1e6 {
        format!("~{:.0} thousand years", y / 1e3)
    } else if y < 1e9 {
        format!("~{:.1} million years", y / 1e6)
    } else {
        format!("~{:.1} billion years", y / 1e9)
    }
}

/// The VFS path a pool's file lives at: `<pool>/<file name>`. Each
/// declared pool is its own namespace, so storing `report.csv` into `hot`
/// and into `cold` keeps two independent replicas rather than making the
/// second a new version of the first, and `delete`/`retrieve` only ever
/// touch the pool they name.
fn pool_path(pool: &str, file: &str) -> String {
    let name = Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
    format!("{pool}/{name}")
}

/// Search hits whose file lives in `pool` (see [`pool_path`]), best first,
/// at most `top_k` of them, rendered for the step log.
fn search_pool(os: &NucleOS, pool: &str, query: &str, top_k: usize) -> Vec<String> {
    let prefix = format!("{pool}/");
    let everything = os.dna_list("").len().max(top_k);
    os.dna_search(query, everything)
        .into_iter()
        .filter(|r| r.meta.as_ref().is_some_and(|m| m.filename.starts_with(&prefix)))
        .take(top_k)
        .map(|r| r.to_string())
        .collect()
}

fn eval_store_expr(op: &StoreOp, env: &HashMap<String, Value>, pools: &HashMap<String, PoolDecl>, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> EvalOutcome {
    let resolved = resolve_pool_arg(&op.pool, env);
    let op = &StoreOp { pool: resolved.to_string(), ..op.clone() };
    let Some(pool) = pools.get(&op.pool) else {
        // Unreachable for a program that passed type-checking
        // (`E-STORE-POOL-UNDECLARED` would already have fired) --
        // defensive only.
        fault(format!("store into '{}', which is not a declared pool", op.pool));
        let msg = format!("pool '{}' is not declared", op.pool);
        steps.push(format!("✗ store into {}: {}", op.pool, msg));
        return EvalOutcome::Value(Value::Result(Err(msg)));
    };
    let redundancy = op.options.redundancy.unwrap_or(pool.redundancy);
    let coverage = op.options.coverage.unwrap_or(redundancy);

    let file = resolve_file_arg(&op.file, env);
    let path = resolve_source_path(base_dir, file);
    let data = match std::fs::read(&path) {
        Ok(data) => data,
        Err(err) => {
            let msg = format!("failed to read '{}': {}", path.display(), err);
            steps.push(format!("✗ store into {}: {}", op.pool, msg));
            return EvalOutcome::Value(Value::Result(Err(msg)));
        }
    };
    let filename = pool_path(&op.pool, file);

    if op.simulate {
        os.simulate_noise = true;
        os.noise_config = SimulationConfig::realistic(profile_to_hardware(pool.profile), coverage as u32, 42);
    }

    let codec_kind = codec_to_vfs_kind(pool.codec);
    observe(if op.simulate { Effect::Pure } else { Effect::Synthesis }, true, filename.clone());

    match os.dna_write_with_codec(&filename, &data, redundancy, codec_kind) {
        Ok(result) => {
            steps.push(format!("✓ store into {}: {}", op.pool, result));
            if let (Some(years), Some(storage)) = (op.options.retain_years, pool.storage) {
                if let Err(msg) = check_retention(os, &result, &storage, years, steps) {
                    return EvalOutcome::Value(Value::Result(Err(msg)));
                }
            }
            EvalOutcome::Value(Value::Result(Ok(Box::new(Value::DnaFile { filename: result.filename, pool: op.pool.clone() }))))
        }
        Err(msg) => {
            steps.push(format!("✗ store into {}: {}", op.pool, msg));
            EvalOutcome::Value(Value::Result(Err(msg)))
        }
    }
}

/// `delete <file> from <pool> confirm ...` in expression position --
/// same relationship to `execute_vfs_call`'s `VfsCall::Delete` arm as
/// `eval_store_expr` has to its `VfsCall::Store` arm.
fn eval_delete_expr(op: &DeleteOp, env: &HashMap<String, Value>, os: &mut NucleOS, steps: &mut Vec<String>) -> EvalOutcome {
    let op = &DeleteOp { pool: resolve_pool_arg(&op.pool, env).to_string(), ..op.clone() };
    let file = resolve_file_arg(&op.file, env);
    let filename = pool_path(&op.pool, file);
    observe(Effect::Destructive, op.confirmed, filename.clone());
    match os.dna_delete(&filename) {
        Ok(result) => {
            steps.push(format!("delete from {}: removed '{}' ({} strands)", op.pool, result.filename, result.strands_removed));
            EvalOutcome::Value(Value::Result(Ok(Box::new(Value::Deleted { filename: result.filename, strands_removed: result.strands_removed }))))
        }
        Err(msg) => {
            steps.push(format!("✗ delete from {}: {}", op.pool, msg));
            EvalOutcome::Value(Value::Result(Err(msg)))
        }
    }
}

/// Runs a NucleScript user function's body for real -- the first place
/// in this compiler's history a function body actually executes
/// statement-by-statement, rather than being purely a compile-time
/// signature lookup. Rust's own call stack serves as NucleScript's; no
/// bytecode VM is introduced. `calling` is a cycle guard mirroring
/// `effects::ResolvingSet`'s pattern exactly -- it must be the SAME set
/// threaded through every nested call, never a fresh one, or the guard
/// can't see a call already in progress.
/// Deepest nesting of user function and closure calls a program may
/// reach. Recursion that terminates (a function calling itself with a
/// different enum variant, a closure retrying with a fallback) stays far
/// below it; one that never terminates stops here with an error instead
/// of overflowing the interpreter's own stack.
const MAX_CALL_DEPTH: usize = 64;

thread_local! {
    static CALL_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One level of call nesting, released when dropped.
struct CallDepth;

impl CallDepth {
    fn enter() -> Option<CallDepth> {
        CALL_DEPTH.with(|d| {
            if d.get() >= MAX_CALL_DEPTH {
                None
            } else {
                d.set(d.get() + 1);
                Some(CallDepth)
            }
        })
    }
}

impl Drop for CallDepth {
    fn drop(&mut self) {
        CALL_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

#[allow(clippy::too_many_arguments)]
fn call_user_function(
    func: &FunctionDecl,
    args: Vec<Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    let Some(_depth) = CallDepth::enter() else {
        return EvalOutcome::Err(format!(
            "'{}' exceeded the maximum call depth of {}; it is probably recursing without a base case",
            func.name, MAX_CALL_DEPTH
        ));
    };
    let mut env: HashMap<String, Value> = HashMap::new();
    for (param, arg) in func.params.iter().zip(args) {
        check_conforms(&arg, &param.ty, pools, || format!("argument '{}' of '{}'", param.name, func.name));
        env.insert(param.name.clone(), bound_into(arg, &param.ty));
    }
    let outcome = exec_function_body(&func.body, &mut env, funcs, pools, os, base_dir, steps, calling);

    // A `?` inside this function's own body resolves entirely within
    // this call -- the caller sees an ordinary (wrapped) Result value at
    // the call site, never an automatic propagation of its own. Whether
    // wrapping is needed at all depends on which of the two tail shapes
    // `check_function`'s return-type validation allows actually ran:
    // still-wrapped (`let x: Result<T,E> = store f into p`, no `?`,
    // already a `Value::Result`) needs none; already-unwrapped (`let x:
    // T = <fallible>?`) needs its plain `T` value wrapped into `Ok(T)`
    // here, at the boundary, matching `typeck::TypeChecker::
    // check_function`'s doc comment for exactly this function.
    let returned = match outcome {
        EvalOutcome::Err(msg) if matches!(func.return_type, TypeExpr::Result(_, _)) => EvalOutcome::Value(Value::Result(Err(msg))),
        // Not reachable for a program that passed type-checking (`?` is
        // only valid inside a `Result`-returning function) -- passed
        // through as a genuine short-circuit rather than silently
        // swallowed, if it ever is.
        EvalOutcome::Err(msg) => EvalOutcome::Err(msg),
        // The checker lets a `Void` function's body end on any binding,
        // so its last value is not what it returns: `Void` is.
        EvalOutcome::Value(_) if func.return_type == TypeExpr::Void => EvalOutcome::Value(Value::Unit),
        EvalOutcome::Value(Value::Result(r)) => EvalOutcome::Value(Value::Result(r)),
        EvalOutcome::Value(v) if matches!(func.return_type, TypeExpr::Result(_, _)) => EvalOutcome::Value(Value::Result(Ok(Box::new(v)))),
        EvalOutcome::Value(v) => EvalOutcome::Value(v),
    };
    if let EvalOutcome::Value(value) = &returned {
        check_conforms(value, &func.return_type, pools, || format!("the value '{}' returned", func.name));
    }
    returned
}

/// Calls a closure -- a close mirror of `call_user_function`, except it
/// starts from `captured_env.clone()` (the snapshot taken when the
/// closure literal was evaluated) instead of an empty environment before
/// binding params on top (params intentionally shadow a captured name of
/// the same name). No cycle guard: a closure literal has no name to
/// reference inside its own body, so it can call an *earlier*-defined
/// closure/function but never itself, and two distinct closures can
/// never be mutually recursive either (each only ever sees what was
/// already bound *before* its own literal) -- there is no cycle this
/// could ever need to detect, unlike `call_user_function`'s
/// `calling`/`func.name` guard.
/// `name` is the identifier this closure was just looked up and called
/// through (the `Expr::FunctionCall`'s own `name` field at the call
/// site) -- re-inserted into this invocation's own `env` as a fresh
/// self-referential `Value::Closure` before the body runs, specifically
/// so a self-recursive call (`Err(reason) => retry()?` inside `retry`'s
/// own body) resolves. Without this, `retry`'s `captured_env` (the
/// snapshot `Expr::Closure` took at evaluation time, *before* its own
/// enclosing `let` finished binding -- see that arm's doc comment) never
/// contains "retry" itself, so a self-call would otherwise fail to
/// resolve via either `env` or `funcs` (an "internal error: undeclared
/// function" this interpreter should never actually produce for a
/// program that type-checked). Re-inserting under `name` on *every*
/// call (not just the first) is what makes arbitrarily deep recursion
/// work, not just one level: each nested invocation re-establishes the
/// same self-reference for its own body. Harmless when `name` is
/// unrelated to the closure's own real identity (e.g. a `Fn(...)`-typed
/// parameter's name, for a closure that never references it) -- it's
/// simply never read.
#[allow(clippy::too_many_arguments)]
fn call_closure(
    name: &str,
    params: &[FnParam],
    return_type: &TypeExpr,
    body: &[Declaration],
    captured_env: &HashMap<String, Value>,
    ceilings: &[FnEffectAnnotation],
    args: Vec<Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    let Some(_depth) = CallDepth::enter() else {
        return EvalOutcome::Err(format!(
            "closure '{}' exceeded the maximum call depth of {}; it is probably recursing without a base case",
            name, MAX_CALL_DEPTH
        ));
    };
    let mut env = captured_env.clone();
    env.insert(
        name.to_string(),
        Value::Closure {
            params: params.to_vec(),
            return_type: return_type.clone(),
            body: body.to_vec(),
            captured_env: captured_env.clone(),
            ceilings: ceilings.to_vec(),
        },
    );
    for (param, arg) in params.iter().zip(args) {
        check_conforms(&arg, &param.ty, pools, || format!("argument '{}' of closure '{}'", param.name, name));
        env.insert(param.name.clone(), bound_into(arg, &param.ty));
    }
    CEILINGS.with(|c| c.borrow_mut().extend_from_slice(ceilings));
    let outcome = exec_function_body(body, &mut env, funcs, pools, os, base_dir, steps, calling);
    CEILINGS.with(|c| {
        let mut stack = c.borrow_mut();
        let keep = stack.len() - ceilings.len();
        stack.truncate(keep);
    });
    // Same tail-wrapping logic as `call_user_function`'s own boundary --
    // see its doc comment for the full rationale.
    let returned = match outcome {
        EvalOutcome::Err(msg) if matches!(return_type, TypeExpr::Result(_, _)) => EvalOutcome::Value(Value::Result(Err(msg))),
        EvalOutcome::Err(msg) => EvalOutcome::Err(msg),
        EvalOutcome::Value(_) if *return_type == TypeExpr::Void => EvalOutcome::Value(Value::Unit),
        EvalOutcome::Value(Value::Result(r)) => EvalOutcome::Value(Value::Result(r)),
        EvalOutcome::Value(v) if matches!(return_type, TypeExpr::Result(_, _)) => EvalOutcome::Value(Value::Result(Ok(Box::new(v)))),
        EvalOutcome::Value(v) => EvalOutcome::Value(v),
    };
    if let EvalOutcome::Value(value) = &returned {
        check_conforms(value, return_type, pools, || format!("the value closure '{}' returned", name));
    }
    returned
}

/// `retrieve from <pool> where ...` in *statement* position inside a
/// function body -- mirrors `execute_vfs_call`'s `VfsCall::Retrieve` arm
/// exactly (same search + step-narration logic), reused directly since
/// `RetrieveOp`'s `query` needs the identical rendering
/// (`middle::query_to_mir_search`) either way. Never fails (`retrieve`
/// has no real failure mode today -- see `Expr::RetrieveExpr`'s doc
/// comment in ast.rs), so there's nothing to propagate.
fn exec_retrieve_stmt(op: &RetrieveOp, os: &mut NucleOS, steps: &mut Vec<String>) {
    let query = crate::middle::query_to_mir_search(&op.query);
    let results = search_pool(os, &op.pool, &query, 10);
    if results.is_empty() {
        steps.push(format!("- retrieve from {} where {}: no matches", op.pool, query));
    } else {
        steps.push(format!("✓ retrieve from {} where {}: {} match(es)", op.pool, query, results.len()));
        for result in results {
            steps.push(format!("  - {}", result));
        }
    }
}

/// Runs `body` sequentially against `env`, executing each declaration
/// for real and returning early the moment one produces
/// `EvalOutcome::Err` -- this early return *is* `?`'s short-circuit (see
/// `eval_expr`'s `Expr::Try` arm, which is what turns a
/// `Value::Result(Err(_))` into the `EvalOutcome::Err` this loop reacts
/// to). The last `Let`'s value is the function's implicit return,
/// matching `typeck::TypeChecker::check_function`'s "the body's last
/// binding is the return value" convention -- a statement-form
/// `Declaration::Operation` never contributes to it (`last` is
/// untouched), only `let`-bound expression-form operations do.
///
/// `Declaration::Operation` executing here at all is itself the fix for
/// a real, foundational gap: before this, ANY statement-form `store`/
/// `retrieve`/`delete` inside ANY function body was silently skipped --
/// never executed for real, regardless of whether the function was
/// ever called -- since this loop only ever matched `Declaration::Let`.
/// A real failure here (`store`/`delete`) is NOT caught by an enclosing
/// `?`/`match` the way expression-form `StoreExpr`/`DeleteExpr` is --
/// there's no in-line syntax for that -- but it still propagates via the
/// exact same `EvalOutcome::Err` channel `?` already uses: if it crosses
/// a `Result`-returning function's own call boundary, `call_user_function`
/// wraps it into that function's own `Err(...)` (a reasonable, coherent
/// reading of "this function's contract is success-or-documented-
/// failure"); if it never crosses one, it reaches `execute_program`'s
/// top level, which now aborts the whole run on it -- matching the
/// statement form's existing "abort unconditionally" contract instead of
/// silently discarding it.
#[allow(clippy::too_many_arguments)]
fn exec_function_body(
    body: &[Declaration],
    env: &mut HashMap<String, Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    let mut last = EvalOutcome::Value(Value::Unit);
    for decl in body {
        match decl {
            Declaration::Let(binding) => match eval_expr(&binding.expr, env, funcs, pools, os, base_dir, steps, calling) {
                EvalOutcome::Err(msg) => return EvalOutcome::Err(msg),
                EvalOutcome::Value(value) => {
                    check_conforms(&value, &binding.annotation, pools, || format!("'{}'", binding.name));
                    let value = bound_into(value, &binding.annotation);
                    env.insert(binding.name.clone(), value.clone());
                    last = EvalOutcome::Value(value);
                }
            },
            // `eval_store_expr`/`eval_delete_expr` never return a raw
            // `EvalOutcome::Err` themselves -- a real VFS failure comes
            // back as `EvalOutcome::Value(Value::Result(Err(msg)))` (an
            // ordinary, "successfully evaluated" `Result`, exactly like
            // the expression-position form). The statement form has no
            // `?`/`match` to unwrap it inline, so that's done here
            // instead: a still-wrapped `Err` is what actually propagates
            // as this loop's own short-circuit.
            Declaration::Operation(Operation::Store(op)) => {
                if let EvalOutcome::Value(Value::Result(Err(msg))) = eval_store_expr(op, env, pools, os, base_dir, steps) {
                    return EvalOutcome::Err(msg);
                }
            }
            Declaration::Operation(Operation::Delete(op)) => {
                if let EvalOutcome::Value(Value::Result(Err(msg))) = eval_delete_expr(op, env, os, steps) {
                    return EvalOutcome::Err(msg);
                }
            }
            Declaration::Operation(Operation::Retrieve(op)) => {
                exec_retrieve_stmt(&RetrieveOp { pool: resolve_pool_arg(&op.pool, env).to_string(), ..op.clone() }, os, steps)
            }
            // `assert` is evaluated during type-checking (see
            // `typeck::TypeChecker::check_assert`), not lowered to a VFS
            // call -- it has no runtime effect for this loop to execute,
            // the same reason `middle::lower_program` skips it too.
            Declaration::Operation(Operation::Assert(_)) => {}
            Declaration::Operation(Operation::Decode(op)) => {
                if let Err(msg) = exec_decode_reads(op, base_dir, steps) {
                    return EvalOutcome::Err(msg);
                }
            }
            Declaration::For(for_decl) if for_decl.files_of.is_some() => {
                if let EvalOutcome::Err(msg) = run_files_loop(for_decl, env, funcs, pools, os, base_dir, steps, calling) {
                    return EvalOutcome::Err(msg);
                }
            }
            _ => {}
        }
    }
    last
}

/// `for f in files of pool { ... }`: runs the body once for each file the
/// pool holds when the loop starts, in name order, with `f` bound to the
/// file's name. The list is read before the first pass, so a body that
/// deletes or stores files changes nothing about which ones it visits.
#[allow(clippy::too_many_arguments)]
fn run_files_loop(
    for_decl: &ForDecl,
    env: &mut HashMap<String, Value>,
    funcs: &FunctionTable,
    pools: &HashMap<String, PoolDecl>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
    calling: &mut HashSet<String>,
) -> EvalOutcome {
    let pool = resolve_pool_arg(for_decl.files_of.as_deref().unwrap_or_default(), env).to_string();
    let prefix = format!("{pool}/");
    let mut names: Vec<String> = os
        .dna_list(&prefix)
        .into_iter()
        .filter_map(|info| info.filename.strip_prefix(&prefix).map(str::to_string))
        .collect();
    names.sort();
    names.dedup();
    steps.push(format!("for {} in files of {pool}: {} file(s)", for_decl.binding, names.len()));
    let shadowed = env.get(&for_decl.binding).cloned();
    for name in names {
        env.insert(for_decl.binding.clone(), Value::Str(name));
        if let EvalOutcome::Err(msg) = exec_function_body(&for_decl.body, env, funcs, pools, os, base_dir, steps, calling) {
            return EvalOutcome::Err(msg);
        }
    }
    match shadowed {
        Some(previous) => { env.insert(for_decl.binding.clone(), previous); }
        None => { env.remove(&for_decl.binding); }
    }
    EvalOutcome::Value(Value::Unit)
}

/// `decode reads ... against ...`: loads the reads and references next to
/// the program, decodes them with the functions `nucle reads` uses
/// (`nucle_ecc::realdata::evaluate_published`/`evaluate_blind_fitted`, or
/// `evaluate_unlabelled` for reads with no labels), logs the scores, and
/// fails when `expect recovery > P%` is not met.
fn exec_decode_reads(op: &DecodeReadsOp, base_dir: &Path, steps: &mut Vec<String>) -> Result<(), String> {
    use nucle_ecc::cluster::ClusterConfig;
    use nucle_ecc::realdata::{evaluate_blind_fitted, evaluate_published, evaluate_unlabelled, parse_cnr, parse_sequences};

    let label = format!("decode reads {}", op.reads);
    let read = |file: &str| {
        let path = resolve_source_path(base_dir, file);
        std::fs::read_to_string(&path).map_err(|err| format!("{}: failed to read '{}': {}", label, path.display(), err))
    };
    let (reads_text, references_text) = (read(&op.reads)?, read(&op.references)?);
    let recovery = if reads_text.lines().any(|l| l.trim_start().starts_with('=')) {
        let mut data = parse_cnr(&references_text, &reads_text).map_err(|e| format!("{}: {}", label, e))?;
        if let Some(n) = op.limit {
            data.truncate(n);
        }
        let labelled = evaluate_published(&data);
        steps.push(format!(
            "✓ {}: {} reads of {} references, {:.2}% raw error; consensus exact for {} ({:.2}%), {:.3}% error left",
            label,
            labelled.reads,
            data.len(),
            labelled.raw_read_error_rate * 100.0,
            labelled.exact,
            labelled.exact_rate() * 100.0,
            labelled.consensus_error_rate() * 100.0
        ));
        if op.blind {
            let (config, blind) = evaluate_blind_fitted(&data);
            steps.push(format!(
                "✓ {} with the labels discarded: {} clusters at a {:.3} merge threshold, {:.2}% pure; {} of {} references recovered ({:.2}%)",
                label,
                blind.clusters,
                config.max_distance_fraction,
                blind.purity * 100.0,
                blind.recovered_exact,
                blind.references,
                blind.recovery_rate() * 100.0
            ));
            blind.recovery_rate()
        } else {
            labelled.exact_rate()
        }
    } else {
        let (reads, skipped) = parse_sequences(&reads_text, true).map_err(|e| format!("{}: {}", label, e))?;
        let (mut references, _) = parse_sequences(&references_text, false).map_err(|e| format!("{}: references: {}", label, e))?;
        if let Some(n) = op.limit {
            references.truncate(n);
        }
        let config = ClusterConfig::fitted(&reads);
        let report = evaluate_unlabelled(&reads, &references, &config);
        steps.push(format!(
            "✓ {}: {} unlabelled reads ({} with other bases left out) in {} clusters at a {:.3} merge threshold; {} of {} references recovered ({:.2}%)",
            label,
            report.reads,
            skipped,
            report.clusters,
            config.max_distance_fraction,
            report.recovered_exact,
            report.references,
            report.recovery_rate() * 100.0
        ));
        report.recovery_rate()
    };
    match op.expect_recovery_gt {
        Some(expected) if recovery * 100.0 <= expected => {
            let msg = format!("{} recovered {:.2}% of its references, not more than the {}% expected", label, recovery * 100.0, expected);
            steps.push(format!("✗ {}", msg));
            Err(msg)
        }
        _ => Ok(()),
    }
}

fn codec_to_vfs_kind(codec: Codec) -> CodecKind {
    match codec {
        Codec::Ternary => CodecKind::Ternary,
        Codec::YinYang => CodecKind::YinYang,
        Codec::Fountain => CodecKind::Fountain,
        Codec::Hedges => CodecKind::Hedges,
    }
}

fn resolve_source_path(base_dir: &Path, file: &str) -> PathBuf {
    let path = Path::new(file);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

fn profile_to_hardware(profile: Profile) -> HardwareProfile {
    match profile {
        Profile::Illumina => HardwareProfile::Illumina,
        Profile::Nanopore => HardwareProfile::OxfordNanopore,
        Profile::Twist => HardwareProfile::TwistBioscience,
        Profile::Idt => HardwareProfile::Idt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_pipeline_to_store_call() {
        let pool = PoolDecl { name: "archive".into(), codec: Codec::Ternary, redundancy: 3, profile: Profile::Illumina, storage: None, span: Span::default(), doc: None };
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
        let plan = compile_program(program, TypeReport::default());
        let call = plan.calls.first().unwrap();
        assert!(matches!(call, VfsCall::Store { redundancy: 4, verify_roundtrip: true, .. }));
    }
}
