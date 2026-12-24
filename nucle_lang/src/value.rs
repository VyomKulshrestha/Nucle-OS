//! The smallest runtime value representation NucleScript needs: just
//! enough to make `Result<T, E>` real. This is NOT a general value
//! system for the language -- there is still no `Value` for
//! `Pool<...>`/`Strand`/`Sequence`/`Number` bindings, which remain
//! purely compile-time-inferred (`typeck::ProbPoolType`) exactly as
//! before. Only the specific shapes that can flow through a `Result`
//! need a runtime representation, and only `codegen.rs` (the real
//! execution path) and `sim_backend.rs` (its narrating counterpart)
//! consume this -- every other pipeline stage is unaffected.

use crate::ast::{Declaration, EnumDecl, FnEffectAnnotation, FnParam, PoolDecl, PoolState, TypeExpr};
use crate::names::{self, Names};
use std::rc::Rc;

/// What a [`Value::Closure`] holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Closure {
    /// The name of the `let` the literal was written in, by which its body
    /// can call itself; `None` for one written anywhere else.
    pub own_name: Option<String>,
    pub params: Vec<FnParam>,
    pub return_type: TypeExpr,
    pub body: Vec<Declaration>,
    pub captured_env: Names<Value>,
    /// The effect ceilings (`Fn(...) -> T confirm hardware`) of every slot
    /// this value was bound into on its way here. The checker promised the
    /// body stays within each; the interpreter holds it to them while it
    /// runs (see `codegen::observe`).
    pub ceilings: Vec<FnEffectAnnotation>,
    /// Whether it is written in the `test` that is running, and sees what that
    /// declares (`tables::Sight`).
    pub in_test: bool,
}

/// A value NucleScript code can bind and pass around at runtime. Never
/// constructed for `Pool`/`Strand`/`Sequence`/plain-number bindings --
/// those stay compile-time-only.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// The `Ok(T)` payload of a successful `store` expression --
    /// `nucle_vfs::syscall::WriteResult`'s filename/pool, not the full
    /// struct (nothing downstream needs more than this today).
    /// `simulated` if a `simulate store` gave it.
    DnaFile { filename: String, pool: String, simulated: bool },
    /// The `Ok(T)` payload of a successful `delete` expression.
    Deleted { filename: String, strands_removed: usize },
    /// `Void`'s one runtime inhabitant, and what stands for everything that
    /// exists only while checking.
    Unit,
    /// An enum value that was to carry something without a value: a name that
    /// is not declared, a condition, a pool under another type. 1.0 dropped such
    /// a value and went on. It can be bound to a name or go for a `Void`; any
    /// other use of it ends the run.
    Nothing,
    /// A declared pool passed as an argument to a `Pool<...>` parameter;
    /// `store`/`delete`/`retrieve` against the parameter's name resolve to
    /// this pool.
    PoolRef(Rc<PoolDecl>),
    /// A simulated, synthesized, sequenced or recovered pool bound to a
    /// `Pool<...>` name: it exists only while checking, and the name must
    /// not be mistaken for a declared pool's. It has a profile, or is
    /// recovered, and goes by the error rate of that.
    SimulatedPool(PoolState),
    /// What a `Void` was given where that names neither a file nor a pool of the
    /// program's. It is nothing there, as in 1.0, but not forgotten: a simulated
    /// pool cannot go on from there as one of another profile, nor anything else
    /// as a pool.
    Idle { was: String, pool: Option<PoolState> },
    /// A plain `Str` value -- today, only ever an `Err`'s message bound
    /// by a `match` arm's `Err(<name>)` pattern (see `codegen::eval_expr`'s
    /// `Expr::Match` arm). Contrast `EvalOutcome::Err`, which is the same
    /// message flowing as in-flight control-flow, not stored data; this
    /// is what it becomes once a `match` has "landed" it into an ordinary
    /// binding.
    Str(String),
    /// An unforced `Result<T, Str>` sitting in a binding or being passed
    /// around -- the only place Ok/Err-ness lives as *data*. Contrast
    /// `EvalOutcome`, which is about in-flight evaluation control flow,
    /// not storage: a `let` binding with no `?` applied stores a
    /// `Value::Result` inertly; only `Expr::Try` interprets one as
    /// control flow (see `codegen::eval_expr`'s `Expr::Try` arm).
    Result(Result<Box<Value>, String>),
    /// A closure literal's runtime value -- `params`/`return_type`/`body`
    /// are the literal's own AST verbatim; `captured_env` is a snapshot
    /// of the environment at the exact point the literal was evaluated
    /// (see `codegen::eval_expr`'s `Expr::Closure` arm). This snapshot
    /// *is* capture -- see `Expr::Closure`'s doc comment in ast.rs for
    /// why capture-by-snapshot is simply correct for this language
    /// (single-assignment `let` bindings mean there is no "later
    /// mutation" a by-value/by-reference distinction could ever observe).
    /// Boxed, since the interpreter keeps several values on the stack at
    /// every level of a nested call.
    Closure(Box<Closure>),
    /// A user-declared `enum`'s runtime instance. Deliberately
    /// NOT how `Result` itself is represented (see `Value::Result` above)
    /// -- keeping them separate means the large amount of existing
    /// runtime code that already matches `Value::Result(Ok(_)/Err(_))`
    /// directly needs zero changes; only the general `Expr::Match`
    /// evaluator (`codegen::eval_expr`) needs to look at both shapes
    /// uniformly, extracting `(variant name, payload)` from either.
    EnumInstance {
        /// The enum it was made with. Another body can declare a different
        /// one of the same name (see `codegen::enter_arm`).
        of: Rc<EnumDecl>,
        variant: String,
        payload: Option<Box<Value>>,
    },
    /// What an enum's name means in the body that declares it. No name of a
    /// program is bound to one: it is kept in the scope under a name of its
    /// own (`names::of_enum`), so a constructor finds the declaration in
    /// sight when another body has one of the same name.
    Enum(Rc<EnumDecl>),
}

impl Value {
    /// Whether this value is one the type checker allows for `ty`. The
    /// interpreter checks every argument, annotated binding and return
    /// value against it while a program runs (see `docs/soundness.md`),
    /// so a value of the wrong shape shows up as a fault instead of
    /// flowing on. `Strand`, `Sequence` and `Recovery` have no runtime
    /// shape and accept anything that is not a `Result`, closure or enum
    /// instance.
    pub fn conforms_to(&self, ty: &TypeExpr) -> bool {
        match (ty, self) {
            (TypeExpr::Result(ok, _), Value::Result(Ok(inner))) => inner.conforms_to(ok),
            (TypeExpr::Result(_, err), Value::Result(Err(_))) => **err == TypeExpr::Str,
            (TypeExpr::Fn(params, _, _), Value::Closure(closure)) => params.len() == closure.params.len(),
            (TypeExpr::Enum(name), Value::EnumInstance { of, .. }) => *name == of.name,
            (TypeExpr::Result(..) | TypeExpr::Fn(..) | TypeExpr::Enum(_), _) => false,
            // 1.0 took anything for a `Void`. A closure is something to call,
            // and refused; the rest can do nothing there, and what it names, if
            // it is a file or a pool, still counts (`voids`).
            (TypeExpr::Void, value) => !matches!(value, Value::Closure(_)),
            (_, Value::Result(_) | Value::Closure(_) | Value::EnumInstance { .. } | Value::Enum(_)) => false,
            (TypeExpr::Str, value) => matches!(value, Value::Str(_)),
            // A file is named by a string until it is stored; `protect`
            // hands its argument back unchanged, so a `DnaFile` can still
            // be one.
            (TypeExpr::File, value) => matches!(value, Value::Str(_) | Value::DnaFile { .. }),
            (TypeExpr::DnaFile, value) => matches!(value, Value::Str(_) | Value::DnaFile { .. }),
            // A declared pool passed by name, or a simulated pool, which
            // exists only at compile time.
            (TypeExpr::Pool(ty), Value::SimulatedPool(state) | Value::Idle { pool: Some(state), .. }) => can_be(state, &ty.state),
            (TypeExpr::Pool(_), value) => matches!(value, Value::PoolRef(_) | Value::Unit),
            (TypeExpr::Strand | TypeExpr::Sequence | TypeExpr::Recovery, _) => true,
        }
    }

    /// What it is, for a message.
    pub fn kind(&self) -> String {
        match self {
            Value::DnaFile { .. } => "a file".to_string(),
            Value::Deleted { .. } | Value::Unit | Value::Nothing => "nothing".to_string(),
            Value::Str(_) => "a text".to_string(),
            Value::PoolRef(pool) => format!("the pool '{}'", pool.name),
            Value::SimulatedPool(state) => format!("a simulated Pool<{state}>"),
            Value::Idle { was, .. } => was.clone(),
            Value::Result(Ok(inner)) => format!("a Result that holds {}", inner.kind()),
            Value::Result(Err(_)) => "a Result that failed".to_string(),
            Value::EnumInstance { of, variant, .. } => format!("{}::{variant}", of.name),
            Value::Enum(of) => format!("the enum '{}'", of.name),
            Value::Closure(_) => "a closure".to_string(),
        }
    }
}

/// Whether a pool in the state `is` is one in the state `wanted`, as far as that
/// is known: a type parameter can be any.
pub(crate) fn can_be(is: &PoolState, wanted: &PoolState) -> bool {
    is == wanted || matches!(is, PoolState::Var(_)) || matches!(wanted, PoolState::Var(_))
}

/// Whether two types are of one kind: the same but for the ceilings on their
/// closures, the error rates of their pools, and which of several enums a name
/// means.
pub(crate) fn same_kind(one: &TypeExpr, other: &TypeExpr) -> bool {
    match (one, other) {
        (TypeExpr::Fn(p, r, _), TypeExpr::Fn(q, s, _)) => p.len() == q.len() && p.iter().zip(q).all(|(p, q)| same_kind(p, q)) && same_kind(r, s),
        (TypeExpr::Result(ok, err), TypeExpr::Result(other_ok, other_err)) => same_kind(ok, other_ok) && same_kind(err, other_err),
        (TypeExpr::Enum(one), TypeExpr::Enum(other)) => names::first_name(one) == names::first_name(other),
        (TypeExpr::Pool(one), TypeExpr::Pool(other)) => one.state == other.state,
        (one, other) => one == other,
    }
}

/// What evaluating one `Expr` produces: an ordinary value, or a signal to
/// short-circuit the *enclosing function* with this `Err` message. Kept
/// separate from `Value` itself so only the statement-executing loop
/// (`exec_function_body`) needs to check for propagation -- exactly once
/// per statement, matching `?`'s actual control-flow semantics rather
/// than treating it as an ordinary data transform every consumer would
/// need to unwrap.
#[derive(Debug, Clone, PartialEq)]
pub enum EvalOutcome {
    Value(Value),
    /// Propagating an `Err` out of the current function -- the message
    /// that becomes that function's `Result<_, Str>`'s `Err(...)`.
    Err(String),
    /// The run ends here, and nothing in the program can catch it.
    Stop(String),
}

/// Why a declaration did not finish: [`EvalOutcome`] without the value.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Err(String),
    Stop(String),
}

impl Failure {
    pub fn message(self) -> String {
        match self {
            Failure::Err(message) | Failure::Stop(message) => message,
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Err(message)
    }
}

impl From<Failure> for EvalOutcome {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Err(message) => EvalOutcome::Err(message),
            Failure::Stop(message) => EvalOutcome::Stop(message),
        }
    }
}

impl EvalOutcome {
    /// Convenience for callers that don't care about the short-circuit
    /// distinction and just want "what value did this produce" (e.g. a
    /// top-level binding, which can't short-circuit anything since `?`
    /// is only valid inside a `Result`-returning function).
    pub fn into_value(self) -> Result<Value, Failure> {
        match self {
            EvalOutcome::Value(v) => Ok(v),
            EvalOutcome::Err(msg) => Err(Failure::Err(msg)),
            EvalOutcome::Stop(msg) => Err(Failure::Stop(msg)),
        }
    }
}
