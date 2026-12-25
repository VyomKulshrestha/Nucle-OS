//! VFS backend for NucleScript: the interpreter `nucle run` runs programs
//! with.
//!
//! [`execute_program`] walks the checked, desugared `Program` one
//! declaration at a time, and a function's or closure's body is walked by
//! the same `exec_declaration`, so a statement means the same thing
//! wherever it is written and nothing can run out of the order it is
//! written in. There is no second list of operations to keep in step with
//! the program: `middle::MirProgram` serves `nucle plan`, `nucle explain`
//! and the hardware requests, and only its two rules that decide what a
//! store writes are used here (`middle::redundancy_written` and
//! `middle::lower_pipeline`).
//!
//! `value::Value`/`value::EvalOutcome` are what make `Result<T, E>`/`?`
//! real: an expression evaluates to a value, or to an `Err` on its way out
//! of the function it is in.

use crate::ast::*;
use crate::effects::{effect_satisfies_annotation, effect_summary, EffectSet};
use crate::middle::{lower_pipeline, redundancy_written, MirOp};
use crate::names::{self, BuiltIn, Callee, Held, Names, MAX_CALL_DEPTH};
use crate::query::{self, StoredFile};
use crate::recovery;
use crate::simulated::{self, Channel};
use crate::stored_name::{could_be_any, meant_in_pool, pool_path, stored_name};
use crate::tables::{Sight, Tables};
use crate::typeck::TypeReport;
use crate::value::{same_kind, Closure, EvalOutcome, Failure, Value};
use nucle_vfs::file::DnaFile;
use nucle_vfs::syscall::{CodecKind, NucleOS, PoolStatus};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct CompiledPlan {
    pub program: Program,
    pub type_report: TypeReport,
}

#[derive(Debug, Clone)]
pub struct ExecutionReport {
    pub type_report: TypeReport,
    pub steps: Vec<String>,
    pub pool_status: PoolStatus,
    /// The files, by `<pool>/<name>`, that the program only simulated. The pool
    /// does not hold them.
    pub simulated: Vec<String>,
    /// Whether the program stored into the pool or deleted from it, or tried.
    pub changed: bool,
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
        writeln!(f, "\n{}", self.pool_status)?;
        if !self.simulated.is_empty() {
            writeln!(f, "Only simulated, and not in the pool: {}", self.simulated.join(", "))?;
        }
        Ok(())
    }
}

/// What the last `execute_program` on this thread did, for comparing with
/// what the checker promised before it ran (see `docs/soundness.md`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunTrace {
    /// Every store and delete that reached the VFS, in order.
    pub effects: Vec<ObservedEffect>,
    /// Every store and delete the program came to, those that did not get as
    /// far as the VFS too, and whether it worked: `store hot/a.txt`. A plan
    /// names the same ones (`sim_backend`).
    pub attempts: Vec<(String, bool)>,
    /// What the run met that the checker should have ruled out, and stopped
    /// at: an operation beyond its confirmation, its report or a ceiling, a `?`
    /// on something that is not a `Result`, a `match` with no arm for its
    /// value, a value of the wrong shape bound to an annotated name, passed as
    /// an argument or returned. One at most, since the run ends there.
    pub faults: Vec<String>,
    /// Why and at which line the run stopped at a `match` on a value of
    /// another enum with the name of the one in sight, if it did. The checker
    /// must have warned of it (`E-ENUM-NAME-CLASH`).
    pub wrong_enum: Option<(usize, String)>,
    /// Every `synthesise` and `sequence` the run came to, in order. It does
    /// nothing for one, so what a lab is asked for has to be read from here.
    pub asked: Vec<Asked>,
    /// The files a pipeline's `verify roundtrip` read back, by `<pool>/<name>`,
    /// each with how many of `effects` came before that.
    pub checked: Vec<(usize, String)>,
    /// Every loop over the files of a pool the run came to: the line it is on,
    /// its variable and its pool.
    pub loops: Vec<(usize, String, String)>,
    /// The statement that failed, if the run did: the one furthest in, in the
    /// function or closure it is in.
    pub failed_at: Option<Span>,
}

/// A `synthesise` or a `sequence` that ran.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    /// Index of the top-level declaration that was running, as for an
    /// [`ObservedEffect`].
    pub declaration: usize,
    /// The line of the statement it is in.
    pub line: usize,
    /// `Synthesis` or `Sequencing`.
    pub effect: Effect,
    /// The pool, by the name it is declared under.
    pub pool: String,
    pub profile: Profile,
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
    /// The line of the statement that is running, the one furthest in.
    static CURRENT_LINE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The ceilings of every closure call in progress, outermost first.
    static CEILINGS: std::cell::RefCell<Vec<FnEffectAnnotation>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What `nucle explain` reports for each of the program's declarations.
    static REPORTED: std::cell::RefCell<Vec<EffectSet>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Every `<pool>/<name>` this run has stored a file under or deleted:
    /// see `Source::find_in`.
    static NAMES_USED: std::cell::RefCell<HashSet<String>> = std::cell::RefCell::new(HashSet::new());
}

/// The trace of the last `execute_program` on this thread, taken whether
/// that run finished or stopped on an error; the next run starts empty.
pub fn take_run_trace() -> RunTrace {
    RUN_TRACE.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

/// The one gate every operation goes through before it does anything. The
/// checker promised that each carries its own confirmation, is one that
/// `nucle explain` reports for the declaration that is running, and stays
/// within the ceiling of every slot the closures that are running came through.
/// The run holds itself to that by what it has in hand: the operation, the
/// report, and the ceilings that travel with a closure's value. If the checker
/// was wrong about the program, for a reason nobody thought of, it stops here.
fn allowed(effect: Effect, confirmed: bool, what: &str) -> Result<(), Failure> {
    let at = CURRENT_DECLARATION.with(|d| d.get());
    let reported = REPORTED.with(|r| r.borrow().get(at).copied().unwrap_or_default());
    let exceeded = CEILINGS.with(|c| c.borrow().iter().copied().find(|&c| !effect_satisfies_annotation(effect, c)));
    let why = if !confirmed {
        "it does not carry the confirmation it needs".to_string()
    } else if !reported.allows(effect) {
        format!("`nucle explain` does not report a {effect} effect for the statement that led to it")
    } else if let Some(ceiling) = exceeded {
        format!("a closure that is running was held to `confirm {}`", ceiling.keyword())
    } else {
        return Ok(());
    };
    Err(fault(format!("the run stopped before {what}: {why}. Nothing of that was done")))
}

/// Lets a store or a delete through the gate, or stops the run, and keeps for
/// the trace that it reached the VFS.
fn observe(effect: Effect, confirmed: bool, target: String) -> Result<(), Failure> {
    let what = match effect {
        Effect::Destructive => format!("a delete of '{target}'"),
        Effect::Pure => format!("a simulated store of '{target}'"),
        _ => format!("a store of '{target}'"),
    };
    allowed(effect, confirmed, &what)?;
    let declaration = CURRENT_DECLARATION.with(|d| d.get());
    RUN_TRACE.with(|t| t.borrow_mut().effects.push(ObservedEffect { declaration, effect, confirmed, target }));
    Ok(())
}

/// `value` as bound into a slot of type `ty`: a closure entering a
/// `Fn(...) -> T confirm ...` slot takes on that ceiling, in an `Ok` too, and
/// nothing at all in a `Pool<...>` slot is a pool that exists only while
/// checking. A `Void` carries nothing, but the name of a file or a pool that was
/// passed for one goes on naming it, as in 1.0, and what else it was is kept too
/// (`Value::Idle`).
fn bound_into(value: Value, ty: &TypeExpr) -> Value {
    match (value, ty) {
        (Value::Closure(mut closure), TypeExpr::Fn(_, _, Some(ceiling))) => {
            closure.ceilings.push(*ceiling);
            Value::Closure(closure)
        }
        (Value::Unit, TypeExpr::Pool(ty)) => Value::SimulatedPool(ty.state.clone()),
        (Value::Idle { pool: Some(state), .. }, TypeExpr::Pool(_)) => Value::SimulatedPool(state),
        (value @ (Value::Str(_) | Value::DnaFile { .. } | Value::PoolRef(_) | Value::Idle { .. }), TypeExpr::Void) => value,
        (Value::Unit | Value::Nothing | Value::Deleted { .. }, TypeExpr::Void) => Value::Unit,
        (value, TypeExpr::Void) => Value::Idle { was: value.kind(), pool: if let Value::SimulatedPool(state) = value { Some(state) } else { None } },
        (Value::Result(Ok(inner)), TypeExpr::Result(ok, _)) => Value::Result(Ok(Box::new(bound_into(*inner, ok)))),
        (value, _) => value,
    }
}

/// The enum that `name` means in the scope `env`.
fn enum_in_sight(name: &str, env: &Names<Value>, sight: Sight<'_>) -> Option<Rc<EnumDecl>> {
    match env.get(&names::of_enum(name)) {
        Some(Value::Enum(decl)) => Some(decl.clone()),
        _ => sight.enumeration(name).cloned(),
    }
}

/// The type of what `variant` of `of` carries: `None` if there is no such
/// variant, `Some(None)` if it carries nothing.
fn payload_type<'a>(of: &'a EnumDecl, variant: &str) -> Option<Option<&'a TypeExpr>> {
    of.variants.iter().find(|v| v.name == variant).map(|v| v.payload.as_ref())
}

/// Stops the run where it met something the checker should have refused, and
/// keeps it for the trace. No program can catch it.
fn fault(what: String) -> Failure {
    let message = format!("{what}. `nucle check` should have refused this program: that it did not is a fault of the checker, so please report it with the program");
    RUN_TRACE.with(|t| t.borrow_mut().faults.push(what));
    Failure::Stop(message)
}

/// `value` in the place `what` names, which takes a `ty`, or a stop if it is not
/// one. A declared pool must also have the profile a concrete `Pool<Profile>`
/// names.
fn placed(value: Value, ty: &TypeExpr, what: impl FnOnce() -> String) -> Result<Value, Failure> {
    if !fits(&value, ty) {
        return Err(fault(format!("the run stopped at {}: it is {}, where the program says {}. Nothing was done with it", what(), value.kind(), crate::docgen::render_type(ty))));
    }
    Ok(bound_into(value, ty))
}

fn fits(value: &Value, ty: &TypeExpr) -> bool {
    !has_wrong_profile(value, ty) && value.conforms_to(ty)
}

fn has_wrong_profile(value: &Value, ty: &TypeExpr) -> bool {
    match (value, ty) {
        (Value::PoolRef(pool), TypeExpr::Pool(PoolType { state: PoolState::Profile(profile), .. })) => pool.profile != *profile,
        _ => false,
    }
}

pub fn compile_program(program: Program, type_report: TypeReport) -> CompiledPlan {
    CompiledPlan { program, type_report }
}

pub fn execute_program(
    os: &mut NucleOS,
    plan: &mut CompiledPlan,
    base_dir: &Path,
) -> Result<ExecutionReport, String> {
    let steps = run(os, &plan.program, None, base_dir)?;
    let of_run = simulated::take();
    let changed = of_run.changed;
    simulated::set(of_run);
    Ok(ExecutionReport { type_report: plan.type_report.clone(), steps, pool_status: os.dna_stat(), simulated: simulated::names(), changed })
}

/// Runs the `test` block at index `at` of `program`'s declarations, which
/// must come from the checker like the ones `execute_program` runs. The
/// program's own statements run first, those written after the test too.
/// The names in the test mean what they mean where it is written: a `let`
/// further down the file does not take one over, as it does not for the
/// checker.
pub fn execute_test(os: &mut NucleOS, program: &Program, at: usize, base_dir: &Path) -> Result<Vec<String>, String> {
    run(os, program, Some(at), base_dir)
}

/// The stack of the thread a program runs on. [`MAX_CALL_DEPTH`] bounds the
/// calls in progress, but each may be made from inside an expression as deep
/// as the parser takes (`parser::MAX_NESTING`), so there has to be room for
/// the two together, which the caller's thread need not have. It is address
/// space: only what a run reaches is ever used.
const RUN_STACK: usize = if cfg!(target_pointer_width = "64") { 256 << 20 } else { 64 << 20 };

fn run(os: &mut NucleOS, program: &Program, test: Option<usize>, base_dir: &Path) -> Result<Vec<String>, String> {
    let (result, trace, of_run) = std::thread::scope(|scope| {
        let run = move || (run_on_this_thread(os, program, test, base_dir), take_run_trace(), simulated::take());
        match std::thread::Builder::new().name("nucle run".to_string()).stack_size(RUN_STACK).spawn_scoped(scope, run) {
            Ok(running) => running.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            Err(why) => (Err(format!("could not start a thread to run the program on: {why}")), RunTrace::default(), Default::default()),
        }
    });
    RUN_TRACE.with(|t| *t.borrow_mut() = trace);
    simulated::set(of_run);
    result
}

fn run_on_this_thread(os: &mut NucleOS, program: &Program, test: Option<usize>, base_dir: &Path) -> Result<Vec<String>, String> {
    let test = test.and_then(|at| match program.declarations.get(at) {
        Some(Declaration::Test(test)) => Some((at, test)),
        _ => None,
    });
    let (tables, of_test) = (Tables::of(program), test.map(|(_, test)| Tables::of_test(&test.body)));
    let sight = Sight { program: &tables, test: of_test.as_ref(), in_test: false };
    let mut steps = Vec::new();
    RUN_TRACE.with(|t| *t.borrow_mut() = RunTrace::default());
    CEILINGS.with(|c| c.borrow_mut().clear());
    REPORTED.with(|r| *r.borrow_mut() = effect_summary(program).declarations.into_iter().map(|decl| decl.effects).collect());
    NAMES_USED.with(|n| n.borrow_mut().clear());
    CALLS.with(|c| c.set(0));
    simulated::take();
    let mut env: Names<Value> = Names::new();
    let mut in_test = Names::new();
    // Top-level `?` is impossible: typeck rejects it outside a
    // `Result`-returning function (`E-TRY-OUTSIDE-RESULT-FN`). A failed
    // statement, here or in a function that does not return a `Result`,
    // stops the run.
    for (index, declaration) in program.declarations.iter().enumerate() {
        CURRENT_DECLARATION.with(|d| d.set(index));
        if test.is_some_and(|(at, _)| at == index) {
            in_test = env.clone();
        }
        exec_declaration(declaration, &mut env, sight, os, base_dir, &mut steps).map_err(Failure::message)?;
    }
    if let Some((at, test)) = test {
        CURRENT_DECLARATION.with(|d| d.set(at));
        let sight = Sight { in_test: true, ..sight };
        for declaration in &test.body {
            exec_declaration(declaration, &mut in_test, sight, os, base_dir, &mut steps).map_err(Failure::message)?;
        }
    }
    Ok(steps)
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
    env: &Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    match expr {
        Expr::Try(inner) => match eval_expr(inner, env, sight, os, base_dir, steps) {
            EvalOutcome::Value(Value::Result(Ok(v))) => EvalOutcome::Value(*v),
            EvalOutcome::Value(Value::Result(Err(msg))) => EvalOutcome::Err(msg),
            EvalOutcome::Value(value) => fault(format!("the run stopped at a `?` on {}, which is not a Result", value.kind())).into(),
            failed => failed,
        },
        Expr::StoreExpr(op) => as_result(exec_store(op, env, sight, os, base_dir, steps)),
        Expr::DeleteExpr(op) => as_result(exec_delete(op, env, os, steps)),
        Expr::Ok(inner) => match eval_expr(inner, env, sight, os, base_dir, steps) {
            EvalOutcome::Value(v) => EvalOutcome::Value(Value::Result(Ok(Box::new(v)))),
            failed => failed,
        },
        Expr::Err(inner) => match eval_expr(inner, env, sight, os, base_dir, steps) {
            EvalOutcome::Value(Value::Str(message)) => EvalOutcome::Value(Value::Result(Err(message))),
            EvalOutcome::Value(value) => fault(format!("the run stopped at an Err(...) of {}, which is not a Str", value.kind())).into(),
            failed => failed,
        },
        // Evaluates the scrutinee, then dispatches by variant name to
        // whichever arm matches (or the wildcard, if present) via
        // `run_match_arm` -- uniformly for `Value::Result(Ok/Err)` and a
        // user `Value::EnumInstance`. Unlike `Try`, this never
        // turns an `Err` into a short-circuit, since every arm is an
        // ordinary (not propagating) code path. `env` itself is never
        // mutated, so a pattern binding can't leak into the surrounding
        // function's own bindings once the arm returns.
        Expr::Match { scrutinee, arms } => eval_match(scrutinee, arms, env, sight, os, base_dir, steps),
        // Constructs a user enum instance -- mirrors `Expr::Ok`'s own
        // construction exactly: the payload (if any) is evaluated for
        // real, since it may itself be fallible (e.g. `MyEnum::Fallback(
        // some_function_call())`), propagating any `Err` short-circuit
        // through `?` if so.
        Expr::EnumConstruct { enum_name, variant, payload } => {
            let Some(of) = enum_in_sight(enum_name, env, sight) else {
                return fault(format!("the run stopped at {enum_name}::{variant}, where no enum '{enum_name}' is in sight")).into();
            };
            let payload = match payload.as_deref().map(|inner| eval_expr(inner, env, sight, os, base_dir, steps)) {
                // A closure takes on the ceiling this enum names for it.
                Some(EvalOutcome::Value(value)) => {
                    let Some(Some(ty)) = payload_type(&of, variant) else {
                        return fault(format!("the run stopped at {enum_name}::{variant}, which carries nothing and was given {}", value.kind())).into();
                    };
                    // Nothing is made of what has no value, as in 1.0. A pool is
                    // one only as itself.
                    let has_none = matches!(value, Value::Unit | Value::Nothing | Value::PoolRef(_)) || matches!((&value, ty), (Value::SimulatedPool(_), ty) if !matches!(ty, TypeExpr::Pool(_)));
                    if has_none && !fits(&value, ty) {
                        return EvalOutcome::Value(Value::Nothing);
                    }
                    match placed(value, ty, || format!("what {enum_name}::{variant} carries")) {
                        Ok(value) => Some(Box::new(value)),
                        Err(stop) => return stop.into(),
                    }
                }
                Some(failed) => return failed,
                None => None,
            };
            EvalOutcome::Value(Value::EnumInstance { of, variant: variant.clone(), payload })
        }
        // Never Result-shaped (see the type's own doc comment in
        // ast.rs), so there is no value to produce, but the search still
        // runs and is logged exactly like the statement form.
        Expr::RetrieveExpr(op) => {
            exec_retrieve(op, env, os, steps);
            EvalOutcome::Value(Value::Unit)
        }
        Expr::Variable(name) => EvalOutcome::Value(match (env.get(name), sight.pool(name)) {
            (Some(value), _) => value.clone(),
            // A declared pool passed as an argument to a `Pool<...>`
            // parameter.
            (None, Some(pool)) => Value::PoolRef(pool.clone()),
            // A simulated pool of the program's, which its functions see too.
            // Anything else the type checker accepted is a compile-time value
            // with no runtime shape (a strand, or a name nothing declares).
            (None, None) => sight.simulated(name).map_or(Value::Unit, |state| Value::SimulatedPool(state.clone())),
        }),
        // Capture *is* this `env.clone()` -- see `Value::Closure`'s doc
        // comment in value.rs. Nothing to filter: a captured `Pool`/
        // `Strand`/`Sequence` binding (if present in `env` at all --
        // inside a function body every `Let` reaches `eval_expr`
        // unconditionally, landing here as an inert `Value::Unit`
        // placeholder, same as it already is for any other expression;
        // see `eval_expr`'s trailing wildcard arm) is just as harmless to
        // capture as it already is to pass around anywhere else.
        Expr::Closure { params, return_type, body, .. } => EvalOutcome::Value(Value::Closure(Box::new(Closure {
            own_name: None,
            params: params.clone(),
            return_type: return_type.clone(),
            body: body.clone(),
            captured_env: env.clone(),
            ceilings: Vec::new(),
            in_test: sight.in_test,
        }))),
        // `explicit_type_args` is purely a typeck-time hint (which
        // concrete profile a `PoolState::Var` unifies to) -- by the time
        // a program executes, every argument's real `Value` already
        // determines everything the interpreter needs, so it's ignored
        // here entirely, same as `type_params` on a `FunctionDecl` always
        // has been.
        Expr::FunctionCall { name, args, .. } => eval_call(name, args, env, sight, os, base_dir, steps),
        // A real `Value::Str`, not just an inert placeholder -- this is
        // what makes a `File`/`Str`-typed parameter's argument (a plain
        // string literal at the call site) become a real, bound value
        // inside the callee's `env` (`call_user_function`'s param-
        // binding loop is already fully generic), which `Source::resolve`
        // then picks up for a `store`/`delete` referencing it by name.
        Expr::StringLiteral(s) => EvalOutcome::Value(Value::Str(s.clone())),
        // These exist only while checking: the checker has worked out all
        // there is to know about them, and a placeholder stands for each
        // here. Of the two that would cost something on hardware no more is
        // done than to ask whether they may.
        Expr::SynthesizePool { source, profile, confirmed } => of_hardware(Effect::Synthesis, resolve_pool(source, env).unwrap_or(source), *profile, *confirmed),
        Expr::SequencePool { source, profile, confirmed } => of_hardware(Effect::Sequencing, resolve_pool(source, env).unwrap_or(source), *profile, *confirmed),
        Expr::SimulatePool { profile, .. } => EvalOutcome::Value(Value::SimulatedPool(PoolState::Profile(*profile))),
        Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Chain { .. } | Expr::Not(_) => EvalOutcome::Value(Value::Unit),
    }
}

fn of_hardware(effect: Effect, pool: &str, profile: Profile, confirmed: bool) -> EvalOutcome {
    let what = if effect == Effect::Synthesis { "a synthesis" } else { "a sequencing" };
    if let Err(stop) = allowed(effect, confirmed, &format!("{what} of '{pool}'")) {
        return stop.into();
    }
    let asked = Asked { declaration: CURRENT_DECLARATION.with(|d| d.get()), line: CURRENT_LINE.with(|l| l.get()), effect, pool: pool.to_string(), profile };
    RUN_TRACE.with(|t| t.borrow_mut().asked.push(asked));
    EvalOutcome::Value(Value::SimulatedPool(PoolState::Profile(profile)))
}

/// What a `store` or `delete` came to as a value: its failure is an `Err` the
/// program can go on with, and a stop is not.
fn as_result(done: Result<Value, Failure>) -> EvalOutcome {
    match done {
        Ok(value) => EvalOutcome::Value(Value::Result(Ok(Box::new(value)))),
        Err(Failure::Err(message)) => EvalOutcome::Value(Value::Result(Err(message))),
        Err(stop) => stop.into(),
    }
}

/// The arm of a `match` its scrutinee's value picks, evaluated. Apart from
/// `eval_expr`, like `eval_call`, so that a call nested in one pays only for
/// the stack its own path needs.
#[allow(clippy::too_many_arguments)]
fn eval_match(
    scrutinee: &Expr,
    arms: &[MatchArm],
    env: &Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    match eval_expr(scrutinee, env, sight, os, base_dir, steps) {
        EvalOutcome::Value(Value::Result(Ok(v))) => run_match_arm(arms, "Ok", Some(*v), env, sight, os, base_dir, steps),
        EvalOutcome::Value(Value::Result(Err(msg))) => run_match_arm(arms, "Err", Some(Value::Str(msg)), env, sight, os, base_dir, steps),
        EvalOutcome::Value(Value::EnumInstance { of, variant, payload }) => match of_another_enum(&of, &variant, payload.as_deref(), arms, env, sight) {
            None => run_match_arm(arms, &variant, payload.map(|b| *b), env, sight, os, base_dir, steps),
            Some(why) => {
                let line = arms.first().map_or(0, |arm| arm.span.line);
                RUN_TRACE.with(|t| t.borrow_mut().wrong_enum = Some((line, why.clone())));
                EvalOutcome::Stop(why)
            }
        },
        EvalOutcome::Value(value) => fault(format!("the run stopped at a `match` on {}, which is neither a Result nor an enum", value.kind())).into(),
        failed => failed,
    }
}

/// Why these arms, held by the checker to the enum in sight, cannot take
/// `variant` of `of`, a value of another enum with the same name: none is for
/// that variant, or the one that is uses what it carries
/// (`names::uses_payload`), and that is of another kind than it was written
/// for. A run must not go on from there. What an arm uses is then always of
/// the kind the checker said.
fn of_another_enum(of: &EnumDecl, variant: &str, payload: Option<&Value>, arms: &[MatchArm], env: &Names<Value>, sight: Sight<'_>) -> Option<String> {
    let expected = enum_in_sight(&of.name, env, sight).filter(|expected| **expected != *of)?;
    let what = |ty: Option<&TypeExpr>| ty.map_or("nothing".to_string(), |ty| format!("a {}", crate::docgen::render_type(ty)));
    let why = match arms.iter().find(|arm| arm.variant.as_deref() == Some(variant)) {
        Some(arm) if !names::uses_payload(arm) => return None,
        Some(_) => {
            let (made, taken) = (payload_type(of, variant).flatten(), payload_type(&expected, variant).flatten());
            let fits = match (made, taken, payload) {
                (Some(made), Some(taken), Some(value)) => {
                    let names_a_file = |ty: &TypeExpr| matches!(ty, TypeExpr::Str | TypeExpr::File | TypeExpr::DnaFile);
                    let alike = names_a_file(made) && names_a_file(taken) || matches!((made, taken), (TypeExpr::Pool(_), TypeExpr::Pool(_)));
                    same_kind(made, taken) || (alike && value.conforms_to(taken) && !has_wrong_profile(value, taken))
                }
                (made, taken, _) => made.is_none() && taken.is_none(),
            };
            if fits {
                return None;
            }
            format!("its variant '{variant}' carries {}, where the arm for it uses {}", what(made), what(taken))
        }
        None if arms.iter().any(|arm| arm.variant.is_none()) => return None,
        None => format!("it has a variant '{variant}', which this `match` has no arm for"),
    };
    Some(format!(
        "a `match` on the enum '{0}' declared on line {1} got a value of another enum '{0}', the one declared on line {2}: {why}. Declare '{0}' once, at the top level",
        of.name, expected.span.line, of.span.line
    ))
}

/// `name(args...)`: a built-in, a closure in scope, or a function of the
/// program's.
#[allow(clippy::too_many_arguments)]
fn eval_call(
    name: &str,
    args: &[Expr],
    env: &Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    let held = match env.get(name) {
        Some(Value::Closure(closure)) => Held::Closure(closure),
        _ => Held::NoClosure,
    };
    let (functions, inside) = sight.function(name);
    let callee = names::callee(name, held, functions);
    match callee {
        // At runtime the plan for a protected file carries the same path as
        // the file does. The guarantee is of the checker's, and has no value.
        Callee::BuiltIn(BuiltIn::Protect) => {
            return match args.first() {
                Some(data) => eval_expr(data, env, sight, os, base_dir, steps),
                None => EvalOutcome::Value(Value::Unit),
            };
        }
        // Worked out by the checker.
        Callee::BuiltIn(BuiltIn::ConsensusVote) => return EvalOutcome::Value(Value::SimulatedPool(PoolState::Recovered)),
        Callee::Closure(_) | Callee::Function(_) | Callee::Either(..) | Callee::Nothing => {}
    }
    let mut arg_values = Vec::with_capacity(args.len());
    for arg in args {
        match eval_expr(arg, env, sight, os, base_dir, steps) {
            EvalOutcome::Value(v) => arg_values.push(v),
            failed => return failed,
        }
    }
    match callee {
        Callee::Closure(closure) | Callee::Either(closure, _) => call_closure(name, closure, arg_values, sight, os, base_dir, steps),
        Callee::Function(func) => call_user_function(func, arg_values, inside, os, base_dir, steps),
        Callee::BuiltIn(_) | Callee::Nothing => fault(format!("the run stopped at a call of '{name}', which is no function or closure here")).into(),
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
    env: &Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    let arm = arms
        .iter()
        .find(|a| a.variant.as_deref() == Some(variant))
        .or_else(|| arms.iter().find(|a| a.variant.is_none()));
    let Some(arm) = arm else {
        return fault(format!("the run stopped at a `match` that has no arm for the variant '{variant}'")).into();
    };
    eval_expr(&arm.body, &names::in_arm(env, arm, payload), sight, os, base_dir, steps)
}

/// The name of the declared pool `pool` means here: the one the caller passed,
/// for a `Pool<...>` parameter or another name for one, and otherwise the pool
/// itself. `None` for a pool that is simulated, synthesized, sequenced or
/// recovered: those exist only while checking and hold no files, even when
/// the name hides a declared pool of the same name.
fn resolve_pool<'a>(pool: &'a str, env: &'a Names<Value>) -> Option<&'a str> {
    match env.get(pool) {
        Some(Value::PoolRef(real)) => Some(&real.name),
        Some(Value::SimulatedPool(_)) => None,
        _ => Some(pool),
    }
}

/// Why nothing can be stored in or deleted from a pool `resolve_pool` found
/// nothing for.
fn holds_no_files(pool: &str) -> String {
    format!("'{pool}' is a simulated, synthesized, sequenced or recovered pool, or one declared inside a function, and holds no files; name a pool the program declares")
}

/// The declaration of the pool `pool` means here, to store into. Only the pools
/// a program or a `test` declares at its top level exist when it runs, not one
/// declared inside a function.
fn declared_pool(pool: &str, env: &Names<Value>, sight: Sight<'_>) -> Result<Rc<PoolDecl>, Failure> {
    match env.get(pool) {
        Some(Value::PoolRef(real)) => Ok(real.clone()),
        Some(Value::SimulatedPool(_)) => Err(Failure::Err(holds_no_files(pool))),
        // A `Void` with the name of a simulated pool, which was given none.
        Some(_) if sight.pool(pool).is_none() => Err(Failure::Err(holds_no_files(pool))),
        _ => sight
            .pool(pool)
            .cloned()
            .ok_or_else(|| fault(format!("the run stopped before a store into '{pool}', which is not a pool the program declares at its top level. Nothing of that was done"))),
    }
}

/// The file a `store` or `delete` works on, with its name resolved.
enum Source {
    /// A path on disk, as the program writes it, relative to its folder.
    Disk(String),
    /// A file a pool already holds, by its `<pool>/<name>`, and whether it is
    /// one a `simulate store` gave.
    Stored(String, bool),
}

impl Source {
    /// Only an unquoted name can be a variable, and only one that holds a
    /// file counts; any other name is the file called that.
    fn resolve(file: &FileArg, env: &Names<Value>) -> Source {
        if let FileArg::Name(name) = file {
            match env.get(name) {
                Some(Value::Str(path)) => return Source::Disk(path.clone()),
                Some(Value::DnaFile { filename, simulated, .. }) => return Source::Stored(filename.clone(), *simulated),
                _ => {}
            }
        }
        Source::Disk(file.to_string())
    }

    /// The file's bytes. A stored one is decoded from its strands, so a
    /// copy into another pool needs nothing left on disk.
    fn read(&self, os: &mut NucleOS, base_dir: &Path) -> Result<Vec<u8>, String> {
        match self {
            Source::Disk(file) => {
                let path = resolve_source_path(base_dir, file);
                nucle_vfs::input::read(&path).map_err(|err| format!("failed to read '{}': {}", path.display(), err))
            }
            Source::Stored(path, simulated) => {
                let read = if simulated::is_meant(path, Some(*simulated), os) { simulated::read(path, os) } else { os.dna_read(path) };
                read.map_err(|err| format!("failed to read '{path}' back: {err}"))
            }
        }
    }

    /// Where the file goes when stored into `pool`.
    fn path_in(&self, pool: &str) -> String {
        match self {
            Source::Disk(file) => pool_path(pool, file),
            Source::Stored(path, _) => format!("{pool}/{}", path.split_once('/').map_or(path.as_str(), |(_, name)| name)),
        }
    }

    /// Where the file is in `pool`, for a `delete`: under the name `store`
    /// gives it, or the longer one that it is the end of ([`meant_in_pool`]).
    fn find_in(&self, pool: &str, os: &NucleOS) -> Result<String, String> {
        let path = self.path_in(pool);
        let Source::Disk(file) = self else { return Ok(path) };
        let name = stored_name(file);
        let is_there = |_: &str| os.catalog.contains_name(&path) || simulated::holds(&path) || NAMES_USED.with(|n| n.borrow().contains(&path));
        let held = || files_in(pool, os).into_iter().filter_map(|file| Some(file.filename.split_once('/')?.1.to_string())).collect();
        match meant_in_pool(&name, is_there, held) {
            Ok(meant) => Ok(format!("{pool}/{meant}")),
            Err(files) => Err(could_be_any(&name, pool, &files)),
        }
    }
}

/// The files the program finds in `pool`, by name: those it really holds, and
/// the simulated ones without a real one of their name.
fn files_in(pool: &str, os: &NucleOS) -> Vec<DnaFile> {
    let prefix = format!("{pool}/");
    let mut files: Vec<DnaFile> = os.catalog.list_prefixed(&prefix).into_iter().cloned().collect();
    files.extend(simulated::files_in(&prefix).into_iter().filter(|file| !os.catalog.contains_name(&file.filename)));
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    files.dedup_by(|a, b| a.filename == b.filename);
    files
}

/// How a store writes, from its options and its pool.
struct StoreSettings {
    codec: Codec,
    /// The redundancy asked for; `redundancy_written` may raise it.
    redundancy: usize,
    coverage: usize,
    /// Whether the store says how often it is read: with a `coverage`, or by
    /// being simulated.
    read: bool,
    profile: Profile,
    simulate: bool,
    retain: Option<(f64, StorageSpec)>,
    tags: Vec<String>,
    /// `expect recovery`, in percent.
    expect: Option<f64>,
}

/// Keeps for the trace that a store or delete was tried, by the name its file
/// would have in `pool`.
fn tried(what: &str, source: &Source, pool: &str, worked: bool) {
    tried_at(what, &source.path_in(names::first_name(pool)), worked);
}

fn tried_at(what: &str, path: &str, worked: bool) {
    RUN_TRACE.with(|t| t.borrow_mut().attempts.push((format!("{what} {path}"), worked)));
}

/// Every store a program runs ends here: a statement's, an expression's and
/// a pipeline's. Gives back where the file went and what was in it, or why
/// it failed, which is logged either way.
fn store_file(source: &Source, pool: &str, settings: &StoreSettings, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> Result<(String, Vec<u8>), Failure> {
    let stored = store_file_here(source, pool, settings, os, base_dir, steps);
    tried("store", source, pool, stored.is_ok());
    stored
}

fn store_file_here(source: &Source, pool: &str, settings: &StoreSettings, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> Result<(String, Vec<u8>), Failure> {
    let failed = |steps: &mut Vec<String>, msg: String| {
        steps.push(format!("✗ store into {pool}: {msg}"));
        Err(Failure::Err(msg))
    };
    let data = match source.read(os, base_dir) {
        Ok(data) => data,
        Err(msg) => return failed(steps, msg),
    };
    let path = source.path_in(pool);
    let redundancy = redundancy_written(settings.profile, settings.coverage, settings.redundancy);

    observe(if settings.simulate { Effect::Pure } else { Effect::Synthesis }, true, path.clone())?;
    let codec = codec_to_vfs_kind(settings.codec);
    let written = if settings.simulate {
        let channel = Channel { profile: settings.profile, coverage: settings.coverage, redundancy, codec };
        simulated::store(&path, &data, &channel, &settings.tags, os).map(|(result, how)| (result, Some(how)))
    } else {
        simulated::really_stored(&path);
        os.dna_write_with_codec(&path, &data, redundancy, codec).and_then(|result| {
            os.dna_tag(&path, settings.tags.clone())?;
            Ok((result, None))
        })
    };
    let (result, simulated) = match written {
        Ok(written) => written,
        Err(msg) => return failed(steps, msg),
    };
    NAMES_USED.with(|n| n.borrow_mut().insert(path.clone()));
    steps.push(format!("✓ {}store into {}: {}", if settings.simulate { "simulate " } else { "" }, pool, result));
    steps.extend(simulated);
    let fountain = settings.codec == Codec::Fountain;
    if fountain && settings.read {
        let files = recovery::fountain_files(settings.profile, settings.coverage);
        let like = recovery::fountain_like(&files, data.len());
        if like.is_some_and(|like| like.percent() < settings.expect.unwrap_or(recovery::EXPECTED_PERCENT)) {
            steps.push(format!(
                "⚠ {path}: may not come back: it has {}, and of Fountain files at {}x coverage {} came back when they were counted. {}",
                recovery::size_text(data.len()),
                settings.coverage,
                recovery::fountain_counts(&files),
                recovery::FOUNTAIN_ADVICE
            ));
        }
    }
    let at_most = settings.expect.filter(|_| !fountain).map(|target| {
        let unread = recovery::unread(settings.profile, settings.coverage);
        (target, unread, recovery::chance_percent(unread, redundancy, result.data_strand_count))
    });
    let expected = settings.read.then(|| recovery::expected(settings.codec, settings.profile, settings.coverage, redundancy, result.data_strand_count)).flatten();
    if let Some((target, unread, chance)) = at_most.filter(|&(target, _, chance)| chance <= target) {
        steps.push(format!(
            "⚠ {path}: expect recovery > {target}% is not met at {}x coverage, where {:.1}% of the strands get no read: the file comes back {:.1}% of the time at most",
            settings.coverage,
            unread * 100.0,
            chance
        ));
    } else if let Some(expected) = expected.filter(|expected| expected.falls_short(settings.expect)) {
        steps.push(format!(
            "⚠ {path}: may not come back: at {}x coverage about {:.0}% of the strands are lost or read wrong, and it has {redundancy} parity strands a stripe. A file of its size does {}; {}",
            settings.coverage,
            expected.missing,
            recovery::how_often(expected.percent),
            expected.advice(None)
        ));
    }
    if let Some((years, storage)) = &settings.retain {
        if settings.simulate {
            simulated::with_files(|files| check_retention(files, &result, storage, *years, steps)).unwrap_or(Ok(()))?;
        } else {
            check_retention(os, &result, storage, *years, steps)?;
        }
    }
    Ok((path, data))
}

/// `store <file> into <pool> { ... }`, as a statement or an expression.
fn exec_store(op: &StoreOp, env: &Names<Value>, sight: Sight<'_>, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> Result<Value, Failure> {
    let source = Source::resolve(&op.file, env);
    let pool = match declared_pool(&op.pool, env, sight) {
        Ok(pool) => pool,
        Err(why) => {
            if let Failure::Err(msg) = &why {
                steps.push(format!("✗ store into {}: {}", op.pool, msg));
                tried("store", &source, &op.pool, false);
            }
            return Err(why);
        }
    };
    // The checker refuses this for a pool named outright; one a parameter
    // stands for is only known here.
    if let (Some(years), None) = (op.options.retain_years, pool.storage) {
        let msg = format!("retain: {years}y was asked for, but pool '{}' declares no storage conditions; add e.g. `storage: encapsulated at 4C`", pool.name);
        steps.push(format!("✗ store into {}: {}", pool.name, msg));
        tried("store", &source, &pool.name, false);
        return Err(Failure::Err(msg));
    }
    let redundancy = op.options.redundancy.unwrap_or(pool.redundancy);
    let settings = StoreSettings {
        codec: pool.codec,
        redundancy,
        coverage: op.options.coverage.unwrap_or(redundancy),
        read: op.simulate || op.options.coverage.is_some(),
        profile: pool.profile,
        simulate: op.simulate,
        retain: op.options.retain_years.zip(pool.storage),
        tags: op.options.tags.clone(),
        expect: op.options.expect_recovery_gt,
    };
    let (filename, _) = store_file(&source, &pool.name, &settings, os, base_dir, steps)?;
    Ok(Value::DnaFile { filename, pool: pool.name.clone(), simulated: op.simulate })
}

/// `delete <file> from <pool> confirm ...`, as a statement or an expression.
fn exec_delete(op: &DeleteOp, env: &Names<Value>, os: &mut NucleOS, steps: &mut Vec<String>) -> Result<Value, Failure> {
    let source = Source::resolve(&op.file, env);
    let pool = resolve_pool(&op.pool, env);
    // The file it is for, which can have a longer name than is written.
    let mut meant = None;
    let deleted = pool.ok_or_else(|| Failure::Err(holds_no_files(&op.pool))).and_then(|pool| {
        let path = source.find_in(pool, os)?;
        meant = Some(path.clone());
        observe(Effect::Destructive, op.confirmed, path.clone())?;
        // A file from another pool stands for the one of its name in this one.
        let by_file = if let Source::Stored(from, simulated) = &source { Some(*simulated && *from == path) } else { None };
        if simulated::is_meant(&path, by_file, os) {
            return simulated::delete(&path).map(|result| (result, os.catalog.contains_name(&path))).map_err(Failure::Err);
        }
        simulated::really_deleted(&path);
        os.dna_delete(&path).map(|result| (result, false)).map_err(|err| Failure::Err(match path.rsplit_once('/') {
            // A pool written by an earlier version has the file name alone.
            // It could be another file, so it is left for the program to ask
            // for by that name.
            Some((folder, name)) if folder != pool && os.catalog.contains_name(&format!("{pool}/{name}")) => {
                format!("{err}; there is a '{pool}/{name}', the name earlier versions kept such a file under: if that is the one, delete \"{name}\"")
            }
            _ => err,
        }))
    });
    let pool = pool.unwrap_or(&op.pool);
    match &meant {
        Some(path) => tried_at("delete", path, deleted.is_ok()),
        None => tried("delete", &source, pool, false),
    }
    match deleted {
        Ok((result, really_held)) => {
            NAMES_USED.with(|n| n.borrow_mut().insert(result.filename.clone()));
            steps.push(if really_held {
                format!("delete from {}: removed the simulated '{}', and not the file the pool really holds under that name", pool, result.filename)
            } else {
                format!("delete from {}: removed '{}' ({} strands)", pool, result.filename, result.strands_removed)
            });
            Ok(Value::Deleted { filename: result.filename, strands_removed: result.strands_removed })
        }
        Err(Failure::Err(msg)) => {
            steps.push(format!("✗ delete from {pool}: {msg}"));
            Err(Failure::Err(msg))
        }
        Err(stop) => Err(stop),
    }
}

/// A `pipeline`, step by step (see `middle::lower_pipeline`): each store,
/// and each `verify roundtrip` reading back what was stored before it. One
/// that stores nothing has nothing to verify either.
fn exec_pipeline(pipeline: &PipelineDecl, env: &Names<Value>, sight: Sight<'_>, os: &mut NucleOS, base_dir: &Path, steps: &mut Vec<String>) -> Result<(), Failure> {
    for step in &pipeline.steps {
        if let PipelineStep::Store { pool } = step {
            if let Err(why) = declared_pool(pool, env, sight) {
                if matches!(why, Failure::Err(_)) {
                    RUN_TRACE.with(|t| t.borrow_mut().attempts.push((format!("pipeline {}", pipeline.name), false)));
                }
                return Err(why);
            }
        }
    }
    let ops = lower_pipeline(pipeline, |name| declared_pool(name, env, sight).ok().map(|pool| (*pool).clone()));
    if ops.is_empty() {
        steps.push(format!("- pipeline {}: no store step, so nothing was stored or verified", pipeline.name));
    }
    let mut stored: HashMap<String, Vec<u8>> = HashMap::new();
    for op in ops {
        match op {
            MirOp::Store { file, pool, codec, redundancy, coverage, profile, simulate, retain_years, storage, .. } => {
                let settings = StoreSettings { codec, redundancy, coverage, read: simulate, profile, simulate, retain: retain_years.zip(storage), tags: Vec::new(), expect: None };
                let (path, data) = store_file(&Source::Disk(file), &pool, &settings, os, base_dir, steps)?;
                stored.insert(path, data);
            }
            MirOp::VerifyRoundtrip { file, pool } => {
                let path = pool_path(&pool, &file);
                if stored.get(&path) != Some(&os.dna_read(&path)?) {
                    return Err(Failure::Err(format!("roundtrip verification failed for '{path}'")));
                }
                steps.push(format!("✓ verify roundtrip: '{path}' recovered exactly"));
                RUN_TRACE.with(|t| {
                    let mut trace = t.borrow_mut();
                    let before = trace.effects.len();
                    trace.checked.push((before, path));
                });
            }
            MirOp::PoolSchema { .. } | MirOp::ProbabilisticBind { .. } | MirOp::Retrieve { .. } | MirOp::Delete { .. } => {
                unreachable!("a pipeline only stores and verifies")
            }
        }
    }
    Ok(())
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

thread_local! {
    static CALL_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The calls this run has made.
    static CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Calls a run makes and no more. Functions that each call the one before twice
/// come to 2^64 calls within the depth a run allows, and would never be done.
/// This many take it about half a minute at most.
const MAX_CALLS: usize = 10_000_000;

/// One level of call nesting, released when dropped.
struct CallDepth;

impl CallDepth {
    /// `callee` for the message if there is one level or one call too many.
    fn enter(callee: impl Fn() -> String) -> Result<CallDepth, Failure> {
        let depth = CALL_DEPTH.with(|d| d.get());
        if depth >= MAX_CALL_DEPTH {
            return Err(Failure::Err(format!("{} exceeded the maximum call depth of {MAX_CALL_DEPTH}; it is probably recursing without a base case", callee())));
        }
        let calls = CALLS.with(|c| c.get());
        if calls >= MAX_CALLS {
            return Err(Failure::Stop(format!("{} exceeded the maximum of {MAX_CALLS} calls in one run; it is probably called by functions that call one another several times each", callee())));
        }
        CALLS.with(|c| c.set(calls + 1));
        CALL_DEPTH.with(|d| d.set(depth + 1));
        Ok(CallDepth)
    }
}

impl Drop for CallDepth {
    fn drop(&mut self) {
        CALL_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Calls one of the program's functions: binds the arguments in a scope of its
/// own, runs the body statement by statement, and gives back what the last
/// `let` holds. Rust's call stack serves as NucleScript's.
#[allow(clippy::too_many_arguments)]
fn call_user_function(
    func: &FunctionDecl,
    args: Vec<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    let _depth = match CallDepth::enter(|| format!("'{}'", func.name)) {
        Ok(depth) => depth,
        Err(failure) => return failure.into(),
    };
    let passed = match passed_to(&func.params, args, || format!("'{}'", func.name)) {
        Ok(passed) => passed,
        Err(stop) => return stop.into(),
    };
    let mut env = names::in_function(&func.params, passed);
    let outcome = exec_function_body(&func.body, &mut env, sight, os, base_dir, steps);

    given_back(outcome, &func.return_type, || format!("'{}'", func.name))
}

/// The arguments of a call of `callee` as its parameters take them.
fn passed_to(params: &[FnParam], args: Vec<Value>, callee: impl Fn() -> String) -> Result<Vec<Value>, Failure> {
    let pass = |(param, arg): (&FnParam, Value)| placed(arg, &param.ty, || format!("argument '{}' of {}", param.name, callee()));
    params.iter().zip(args).map(pass).collect()
}

/// What a call of `callee` comes to, from what its body did.
///
/// A `?` inside the body resolves entirely within this call: the caller sees an
/// ordinary (wrapped) Result at the call site, never a propagation of its own.
/// The last `let` may hold a Result already (`let x: Result<T, E> = store f into
/// p`), which is given back as it is, or what a `?` took out of one (`let x: T =
/// <fallible>?`), which is wrapped into `Ok(T)` here, as `check_function` says.
fn given_back(outcome: EvalOutcome, return_type: &TypeExpr, callee: impl Fn() -> String) -> EvalOutcome {
    let fallible = matches!(return_type, TypeExpr::Result(_, _));
    let value = match outcome {
        EvalOutcome::Err(msg) if fallible => {
            caught();
            Value::Result(Err(msg))
        }
        // The checker lets a `Void` function's body end on any binding,
        // so its last value is not what it returns: `Void` is.
        EvalOutcome::Value(_) if *return_type == TypeExpr::Void => Value::Unit,
        EvalOutcome::Value(value @ Value::Result(_)) => value,
        EvalOutcome::Value(value) if fallible => Value::Result(Ok(Box::new(value))),
        EvalOutcome::Value(value) => value,
        failed => return failed,
    };
    match placed(value, return_type, || format!("the value {} returned", callee())) {
        Ok(value) => EvalOutcome::Value(value),
        Err(stop) => stop.into(),
    }
}

/// Calls a closure -- a close mirror of `call_user_function`, except it
/// starts from the environment the literal captured instead of an empty
/// one, before binding params on top (params intentionally shadow a
/// captured name of the same name).
///
/// A closure that calls itself does so by the name its `let` gave it, which
/// the captured environment, taken before that `let` finished, cannot hold;
/// so it is put in here, on every call, and recursion reaches any depth.
/// `name`, the one this call was made through, can be a different one: a
/// parameter the closure was passed to, or an alias. It is not put in the
/// environment, where it could hide what the body means by it.
#[allow(clippy::too_many_arguments)]
fn call_closure(
    name: &str,
    closure: &Closure,
    args: Vec<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    let _depth = match CallDepth::enter(|| format!("closure '{name}'")) {
        Ok(depth) => depth,
        Err(failure) => return failure.into(),
    };
    let Closure { own_name, params, return_type, body, captured_env, ceilings, in_test } = closure;
    let own = own_name.as_deref().map(|own_name| (own_name, Value::Closure(Box::new(closure.clone()))));
    let passed = match passed_to(params, args, || format!("closure '{name}'")) {
        Ok(passed) => passed,
        Err(stop) => return stop.into(),
    };
    let mut env = names::in_closure(captured_env, own, params, passed);
    CEILINGS.with(|c| c.borrow_mut().extend_from_slice(ceilings));
    let outcome = exec_function_body(body, &mut env, Sight { in_test: *in_test, ..sight }, os, base_dir, steps);
    CEILINGS.with(|c| {
        let mut stack = c.borrow_mut();
        let keep = stack.len() - ceilings.len();
        stack.truncate(keep);
    });
    given_back(outcome, return_type, || format!("closure '{name}'"))
}

/// `retrieve from <pool> where ...`, as a statement or an expression. Never
/// fails: finding nothing is logged like any other result (see
/// `Expr::RetrieveExpr`'s doc comment in ast.rs).
fn exec_retrieve(op: &RetrieveOp, env: &Names<Value>, os: &NucleOS, steps: &mut Vec<String>) {
    /// Files listed; the rest are counted.
    const SHOWN: usize = 10;
    let query = crate::middle::query_to_mir_search(&op.query);
    let pool = resolve_pool(&op.pool, env);
    let mut problem = op.query.iter().find_map(query::never_holds);
    let mut found: Vec<DnaFile> = Vec::new();
    match pool {
        Some(pool) if problem.is_none() => {
            let prefix = format!("{pool}/");
            found = files_in(pool, os);
            found.retain(|file| {
                let file = StoredFile { name: &file.filename[prefix.len()..], size: file.size, stored_at: file.created_at, tags: &file.tags };
                op.query.iter().all(|condition| query::holds(condition, &file).unwrap_or(false))
            });
        }
        Some(_) => {}
        None => problem = Some(holds_no_files(&op.pool)),
    }
    let pool = pool.unwrap_or(&op.pool);
    if found.is_empty() {
        let why = problem.map_or(String::new(), |why| format!(" ({why})"));
        steps.push(format!("- retrieve from {} where {}: no matches{}", pool, query, why));
        return;
    }
    let shown = if found.len() > SHOWN { format!(", of which these are the first {SHOWN} by name") } else { String::new() };
    steps.push(format!("✓ retrieve from {} where {}: {} match(es){}", pool, query, found.len(), shown));
    for file in found.iter().take(SHOWN) {
        // The number was how much a file resembled the text of the query.
        // Now a file meets the conditions or is not listed.
        steps.push(format!("  - 1.000  {}  {} bytes", file.filename, file.size));
    }
}

/// Runs one declaration, at the top level or in a body, and gives back the
/// value a `let` bound. `Failure::Err` is one on its way out of the function
/// it happened in: from a `?`, or from a statement, whose failure nothing
/// in the function can catch. `call_user_function` turns it into the
/// `Err(...)` of a function that returns a `Result`; past the top level it
/// stops the run.
///
/// Every declaration is named here, none left to a catch-all, so a new one
/// cannot be skipped without anyone deciding that it should be.
///
/// Where it fails is kept for the message, unless something it called did and
/// has said where.
#[allow(clippy::too_many_arguments)]
fn exec_declaration(
    decl: &Declaration,
    env: &mut Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> Result<Option<Value>, Failure> {
    caught();
    let around = CURRENT_LINE.with(|line| line.replace(decl.span().line));
    let outcome = exec_declaration_here(decl, env, sight, os, base_dir, steps);
    CURRENT_LINE.with(|line| line.set(around));
    if outcome.is_err() {
        RUN_TRACE.with(|t| {
            t.borrow_mut().failed_at.get_or_insert(decl.span());
        });
    }
    outcome
}

/// Whatever has failed so far did not stop the run.
fn caught() {
    RUN_TRACE.with(|t| t.borrow_mut().failed_at = None);
}

#[allow(clippy::too_many_arguments)]
fn exec_declaration_here(
    decl: &Declaration,
    env: &mut Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> Result<Option<Value>, Failure> {
    match decl {
        Declaration::Let(binding) => return exec_let(binding, env, sight, os, base_dir, steps).map(Some),
        Declaration::Operation(Operation::Store(op)) => {
            exec_store(op, env, sight, os, base_dir, steps)?;
        }
        Declaration::Operation(Operation::Delete(op)) => {
            exec_delete(op, env, os, steps)?;
        }
        Declaration::Operation(Operation::Retrieve(op)) => exec_retrieve(op, env, os, steps),
        Declaration::Operation(Operation::Decode(op)) => exec_decode_reads(op, base_dir, steps)?,
        Declaration::Pipeline(pipeline) => exec_pipeline(pipeline, env, sight, os, base_dir, steps)?,
        Declaration::For(for_decl) if for_decl.files_of.is_some() => run_files_loop(for_decl, env, sight, os, base_dir, steps)?,
        // The checker resolves both away, in every body it returns.
        Declaration::If(_) | Declaration::For(_) => {
            return Err(fault("the run stopped at an `if` or a `for` over a list that the checker left in the program".to_string()));
        }
        Declaration::Enum(decl) => {
            env.insert(names::of_enum(&decl.name), Value::Enum(Rc::new(decl.clone())));
        }
        // One that is not in the tables is declared in a body. It holds no
        // files, and hides the program's own of its name.
        Declaration::Pool(pool) => {
            if sight.pool(&pool.name).is_none_or(|declared| **declared != *pool) {
                env.insert(pool.name.clone(), Value::SimulatedPool(PoolState::Profile(pool.profile)));
            }
        }
        // An `assert` is evaluated during type-checking (see
        // `typeck::TypeChecker::check_assert`). The rest declare something,
        // and declaring it does nothing; a `test` runs under `nucle test`.
        Declaration::Operation(Operation::Assert(_))
        | Declaration::Import(_)
        | Declaration::Strand(_)
        | Declaration::Sequence(_)
        | Declaration::Function(_)
        | Declaration::Test(_) => {}
    }
    Ok(None)
}

/// `let name: T = expr`: evaluates, binds, and gives back the value.
#[allow(clippy::too_many_arguments)]
fn exec_let(
    binding: &LetDecl,
    env: &mut Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> Result<Value, Failure> {
    let value = eval_expr(&binding.expr, env, sight, os, base_dir, steps).into_value()?;
    let mut value = match &binding.expr {
        // 1.0 took a name of any type for what `retrieve` gives, which is
        // nothing, and one for a pool of another profile. It dropped the name,
        // so it stands for nothing here: for no file and no pool.
        Expr::RetrieveExpr(_) => Value::Unit,
        _ if value == Value::Nothing => Value::Nothing,
        Expr::Variable(_) if has_wrong_profile(&value, &binding.annotation) => bound_into(Value::Unit, &binding.annotation),
        _ => placed(value, &binding.annotation, || format!("'{}'", binding.name))?,
    };
    if let (Expr::Closure { .. }, Value::Closure(closure)) = (&binding.expr, &mut value) {
        closure.own_name = Some(binding.name.clone());
    }
    env.insert(binding.name.clone(), value.clone());
    Ok(value)
}

/// Runs `body` sequentially against `env`, stopping the moment a
/// declaration fails -- this early return *is* `?`'s short-circuit (see
/// `eval_expr`'s `Expr::Try` arm). The last `Let`'s value is the function's
/// implicit return, matching `typeck::TypeChecker::check_function`'s "the
/// body's last binding is the return value" convention -- a statement never
/// contributes to it.
#[allow(clippy::too_many_arguments)]
fn exec_function_body(
    body: &[Declaration],
    env: &mut Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> EvalOutcome {
    let given = names::given_back(body);
    let mut gives = Value::Unit;
    for decl in body {
        match exec_declaration(decl, env, sight, os, base_dir, steps) {
            Ok(Some(value)) if names::gives_back(&given, decl) => gives = value,
            Ok(_) => {}
            Err(failure) => return failure.into(),
        }
    }
    EvalOutcome::Value(gives)
}

/// `for f in files of pool { ... }`: runs the body once for each file the
/// pool holds when the loop starts, in name order, with `f` bound to that
/// file as the pool holds it. The list is read before the first pass, so a
/// body that deletes or stores files changes nothing about which ones it
/// visits. Each pass has its own scope: the names the body binds end with
/// it.
#[allow(clippy::too_many_arguments)]
fn run_files_loop(
    for_decl: &ForDecl,
    env: &Names<Value>,
    sight: Sight<'_>,
    os: &mut NucleOS,
    base_dir: &Path,
    steps: &mut Vec<String>,
) -> Result<(), Failure> {
    let named = for_decl.files_of.as_deref().unwrap_or_default();
    let pool = resolve_pool(named, env);
    if let Some(pool) = pool {
        RUN_TRACE.with(|t| t.borrow_mut().loops.push((for_decl.span.line, for_decl.binding.clone(), pool.to_string())));
    }
    let names: Vec<String> = pool.map_or_else(Vec::new, |pool| files_in(pool, os)).into_iter().map(|file| file.filename).collect();
    let pool = pool.unwrap_or(named).to_string();
    steps.push(format!("for {} in files of {pool}: {} file(s)", for_decl.binding, names.len()));
    for filename in names {
        let mut scope = names::in_pass(env, &for_decl.binding, Value::DnaFile { filename, pool: pool.clone(), simulated: false });
        exec_function_body(&for_decl.body, &mut scope, sight, os, base_dir, steps).into_value()?;
    }
    Ok(())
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
        nucle_vfs::input::read_to_string(&path).map_err(|err| format!("{}: failed to read '{}': {}", label, path.display(), err))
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
        // A sequencer reads either strand of a molecule and adds adapters.
        let written = nucle_index::locate::as_written(&reads, &references);
        if written.turned + written.cut > 0 {
            steps.push(format!("  {}: {} reads turned round, {} cut to what lies between their primers", label, written.turned, written.cut));
        }
        let reads = written.reads;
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
        Codec::YinYangScreened => CodecKind::YinYangScreened,
        Codec::TernaryScreened => CodecKind::TernaryScreened,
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A program could go on from a failure, and make the rest of its 2^64
    /// calls.
    #[test]
    fn a_run_makes_only_so_many_calls_and_none_after() {
        for _ in 0..MAX_CALLS {
            CallDepth::enter(|| unreachable!()).unwrap_or_else(|_| unreachable!());
        }
        let more = CallDepth::enter(|| "'f'".to_string()).err();
        assert_eq!(more, Some(Failure::Stop("'f' exceeded the maximum of 10000000 calls in one run; it is probably called by functions that call one another several times each".to_string())));
    }
}
