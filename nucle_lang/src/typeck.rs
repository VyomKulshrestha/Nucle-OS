//! Semantic analysis and biological constraint checking for NucleScript.

use crate::ast::*;
use crate::effects::{closure_type, delete_has_required_confirmation, operation_effect};
use crate::names::{self, BuiltIn, Names};
use crate::middle::redundancy_written;
use crate::package::{package_exists, resolve_import};
use crate::probabilistic::{consensus_error_rate_percent, profile_error_rate_percent, ProbPoolType, RATE_TOLERANCE_PERCENT};
use crate::recovery::{self, MOST_READS_SIMULATED};
use crate::value::can_be;
use crate::voids::{Noted, Role, Taken, Use};
use nucle_codec::base::DnaStrand;
use nucle_codec::constraints::{ConstraintConfig, ConstraintValidator};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::path::{Component, Path};
use std::rc::Rc;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TypeReport {
    pub diagnostics: Vec<Diagnostic>,
}

impl TypeReport {
    /// Record an error at `span` with a stable `code` -- every check site
    /// has some declaration or operation in scope to take a span from, and
    /// a fixed mnemonic identifying which check fired, so this is the only
    /// entry point: there is no fallback that omits either, on purpose, so
    /// a new check can't silently ship without something `docs/errors.md`
    /// and an editor can link to.
    pub fn error(&mut self, span: Span, code: &'static str, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic { level: DiagnosticLevel::Error, code: code.to_string(), message: message.into(), span });
    }

    pub fn warning(&mut self, span: Span, code: &'static str, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic { level: DiagnosticLevel::Warning, code: code.to_string(), message: message.into(), span });
    }

    /// Leaves out each diagnostic after the first `before` that is there
    /// already: the copies of a loop's body are all in one place, and most of
    /// them have the same wrong with them.
    fn say_once(&mut self, before: usize) {
        let mut said = HashSet::new();
        let new: Vec<bool> = self.diagnostics[before..].iter().map(|d| said.insert((&d.code, &d.message, d.span.line, d.span.column, d.span.end_line, d.span.end_column))).collect();
        let mut new = std::iter::repeat_n(true, before).chain(new);
        self.diagnostics.retain(|_| new.next().unwrap_or(true));
    }

    /// Whether an error has come to the first `before` diagnostics.
    fn has_errors_since(&self, before: usize) -> bool {
        self.diagnostics[before..].iter().any(|d| d.level == DiagnosticLevel::Error)
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error)
    }

    pub fn has_warnings(&self) -> bool {
        self.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Warning)
    }
}

impl fmt::Display for TypeReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.diagnostics.is_empty() {
            return write!(f, "no diagnostics");
        }
        for diagnostic in &self.diagnostics {
            writeln!(f, "{}:{}: {} [{}]: {}", diagnostic.span.line, diagnostic.span.column, diagnostic.level, diagnostic.code, diagnostic.message)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Diagnostic {
    pub level: DiagnosticLevel,
    #[serde(default = "default_code")]
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub span: Span,
}

fn default_code() -> String {
    "E-UNKNOWN".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DiagnosticLevel {
    Error,
    Warning,
}

impl fmt::Display for DiagnosticLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => write!(f, "error"),
            Self::Warning => write!(f, "warning"),
        }
    }
}

pub fn check_program(program: &Program) -> TypeReport {
    check_program_in(program, None)
}

/// The same for a program in `folder`, where the files it stores are looked
/// for.
pub fn check_program_in(program: &Program, folder: Option<&Path>) -> TypeReport {
    check_and_desugar_in(program, folder).0
}

/// Type-checks `program` and resolves every `if`/`for` away, producing a
/// plain, control-flow-free `Program` -- `codegen`/`middle`/`sim_backend`
/// consume this output, never the original `program`, so they never need
/// to know `Declaration::If`/`Declaration::For` exist. See `IfDecl`'s and
/// `ForDecl`'s doc comments in `ast.rs` for why this is a compile-time
/// desugaring pass rather than runtime branching.
pub fn check_and_desugar(program: &Program) -> (TypeReport, Program) {
    check_and_desugar_in(program, None)
}

pub(crate) fn check_and_desugar_in(program: &Program, folder: Option<&Path>) -> (TypeReport, Program) {
    let mut checker = TypeChecker { folder: folder.map(Rc::from), ..TypeChecker::default() };
    let desugared = checker.check(program);
    (checker.report, desugared)
}

/// Same check as `check_program`, but also returns every top-level
/// declaration's name/span, keyed by kind -- for tooling (the language
/// server's hover/go-to-definition/document-symbol) that needs "where is
/// X defined" without re-deriving the same scope-tracking `TypeChecker`
/// already does during the single real check pass. Function-body-local
/// bindings/parameters aren't included -- only top-level symbols, which
/// covers the common "jump to this pool/function/strand/sequence" case
/// without a second, per-scope symbol table design.
pub fn check_program_with_symbols(program: &Program) -> (TypeReport, SymbolTable) {
    check_program_with_symbols_in(program, None)
}

pub(crate) fn check_program_with_symbols_in(program: &Program, folder: Option<&Path>) -> (TypeReport, SymbolTable) {
    let mut checker = TypeChecker { folder: folder.map(Rc::from), ..TypeChecker::default() };
    let _ = checker.check(program);
    let symbols = SymbolTable {
        pools: checker.pools.written(),
        functions: checker.functions.iter().map(|(name, func)| (name.clone(), (**func).clone())).collect(),
        strands: checker.strands.written(),
        sequences: checker.sequences.written(),
        bindings: checker.bindings.written(),
        enums: checker.enums.written(),
    };
    (checker.report, symbols)
}

/// Every top-level symbol a program declares, with enough of each
/// declaration to answer "what is this" (hover) and "where is it defined"
/// (go-to-definition/document outline) -- see `check_program_with_symbols`.
#[derive(Debug, Clone, Default)]
pub struct SymbolTable {
    pub pools: HashMap<String, PoolDecl>,
    pub functions: HashMap<String, FunctionDecl>,
    pub strands: HashMap<String, Span>,
    pub sequences: HashMap<String, Span>,
    pub bindings: HashMap<String, LetDecl>,
    pub enums: HashMap<String, EnumDecl>,
}

/// How far `TypeChecker::rate_given_back` follows a pool through functions (see
/// `names::Followed`). What it comes to further down is not known.
const MAX_RATE_DEPTH: usize = 96;

/// A function or a closure that is called: what tells it from every other, and
/// a checker with what its body sees.
struct Body {
    place: String,
    decl: Rc<FunctionDecl>,
    scope: Box<TypeChecker>,
}

#[inline(never)]
fn closure_body(name: &str, closure: &Rc<GenericClosure>) -> Body {
    let mut scope = Box::new(closure.scope.clone());
    scope.closure_bodies.insert(name, closure.clone());
    Body { place: format!("closure {}", closure.number), decl: closure.decl.clone(), scope }
}

impl Body {
    /// A checker for one time through the body, with its parameters as they
    /// are declared. On the heap, and made in a function of its own, since
    /// `rate_given_back` has it on hand while it goes into the next body.
    #[inline(never)]
    fn checker(&self, rates: &Rc<RefCell<Rates>>) -> Box<TypeChecker> {
        let mut checker = self.scope.clone();
        checker.rates = rates.clone();
        checker.instances = Instances { noting: Some(Rc::default()), ..Instances::default() };
        if let TypeExpr::Result(ok, err) = &self.decl.return_type {
            checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
        }
        self.decl.params.iter().for_each(|param| checker.bind_param(param, self.decl.span));
        checker
    }
}

/// What `TypeChecker::rate_given_back` has worked out.
struct Rates {
    /// By function and pools passed.
    followed: names::Followed<String, Option<f64>>,
    /// Bodies with their `if`s resolved, by function.
    bodies: HashMap<String, Rc<Vec<Declaration>>>,
    /// The bodies being worked out, outermost first.
    within: Vec<String>,
}

impl Default for Rates {
    fn default() -> Self {
        Rates { followed: names::Followed::up_to(MAX_RATE_DEPTH), bodies: HashMap::new(), within: Vec::new() }
    }
}

/// A side of a comparison, and what NucleScript 1.0 took it for (see
/// `ProbPoolType::rate_in_1_0`).
struct Operand {
    /// `None` for an error rate that is not known.
    value: Option<f64>,
    in_1_0: f64,
}

/// What a condition comes to.
struct Verdict {
    /// `None` if it hangs on an error rate that is not known.
    holds: Option<bool>,
    held_in_1_0: bool,
}

impl Verdict {
    fn not(self) -> Self {
        Verdict { holds: self.holds.map(|holds| !holds), held_in_1_0: !self.held_in_1_0 }
    }

    fn and(self, other: Self) -> Self {
        let holds = match (self.holds, other.holds) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
        Verdict { holds, held_in_1_0: self.held_in_1_0 && other.held_in_1_0 }
    }
}

/// The names are those of the program that runs: where the source has a
/// loop's variable, an expression has been given the item's name before it
/// is looked at (see `check_for`).
#[derive(Default, Clone)]
struct TypeChecker {
    pools: Names<PoolDecl>,
    pool_bindings: Names<ProbPoolType>,
    /// The pools whose names a parameter of another type has taken, and those a
    /// `let` calls a `Void`: 1.0 went on taking the name for the pool wherever
    /// one is wanted.
    hidden_pools: Names<HiddenPool>,
    bindings: Names<LetDecl>,
    strands: Names<Span>,
    sequences: Names<Span>,
    /// Shared by the checker of every body, which only read it.
    functions: Rc<HashMap<String, Rc<FunctionDecl>>>,
    /// True while the program-level pass is checking bodies after first
    /// collecting every top-level function signature. A `test` block's
    /// functions are still registered as its fresh body checker meets them.
    functions_predeclared: bool,
    /// The enums the program declares at its top level, those further down
    /// than what is being checked included.
    program_enums: Rc<HashSet<String>>,
    /// Where each pool the program declares is, in the same way.
    program_pools: Rc<HashMap<String, Span>>,
    /// The program's folder, if it is in one.
    folder: Option<Rc<Path>>,
    /// What the function called last gives back, with the error rate its body
    /// comes to: `infer_expr` only gives back a pool, and this is for a
    /// `Result` that has one in it.
    call_gave: Option<TypeExpr>,
    /// The annotation of the `let` whose value the `match` about to be checked
    /// is. Its arms can leave out what this says.
    expected: Option<TypeExpr>,
    /// Bindings whose inferred type is `Result<Ok, Err>` -- parallel to
    /// `pool_bindings`, but for the structurally different "this is a
    /// Result, not a pool" shape `infer_expr` has no room for (see
    /// `infer_result_expr`).
    result_bindings: Names<(TypeExpr, TypeExpr)>,
    /// Bindings whose inferred type is `Fn(params) -> Ok` -- a closure
    /// (from a `let`) or a `Fn(...)`-typed function parameter, parallel
    /// to `result_bindings`/`pool_bindings`. Only the signature is kept
    /// (a call site only ever needs to validate args/return type against
    /// it); the closure's actual body/captured values live purely at
    /// runtime in `codegen::Value::Closure`, never here. The `Vec<String>`
    /// is the closure's own declared type parameters (`fn<T>(...)`,
    /// mirroring `FunctionDecl::type_params`) -- always empty for a
    /// `Fn(...)`-typed *parameter*, since `Fn(...)`'s own type syntax has
    /// no `<T>` list of its own; any `PoolState::Var` it contains always
    /// refers to the *enclosing* function/closure's own type parameter,
    /// resolved through that outer scope's own call-site unification,
    /// not this one.
    closures: Names<(Vec<String>, Vec<TypeExpr>, TypeExpr)>,
    /// The generic closures `let`-bound in scope, so that a call to one can
    /// check its body again with the call's profiles
    /// (`check_instantiation`).
    generic_closures: Names<Rc<GenericClosure>>,
    /// The closures in scope that give back a pool and whose body is known: a
    /// literal bound by `let`, or another name for one. What a call to any
    /// other gives back is only what its type says.
    closure_bodies: Names<Rc<GenericClosure>>,
    /// The error rate of the guarantee a file was protected for.
    guarantees: Names<f64>,
    /// The `(Ok, Err)` pair of the function/closure currently being
    /// type-checked, if it declares a `Result<...>` return type -- `None`
    /// at top level (a `?` outside any function) and for a non-`Result`-
    /// returning function/closure, both of which make `?` invalid. Set
    /// once in `check_function`/`check_closure_body` before the body is
    /// checked, from that function/closure's *own* declared return type
    /// -- a closure's `?` always validates against the closure's own
    /// signature, never an outer function's, even though the closure's
    /// checker otherwise inherits the outer scope's bindings for capture.
    enclosing_result_return: Option<(TypeExpr, TypeExpr)>,
    /// User-declared `enum`s, registered incrementally as
    /// `check_declaration` walks `Declaration::Enum` entries --
    /// same "declare before use" convention `pools`/`functions` already
    /// have. `Result<T, E>` is never an entry here; see `TypeExpr::Enum`'s
    /// own doc comment for why it stays its own privileged type.
    enums: Names<EnumDecl>,
    /// User-enum-typed `let` bindings AND function/closure *parameters*
    /// -- parallel to `pool_bindings`/`result_bindings`, but
    /// specifically for the case a parameter has no `LetDecl` of its own
    /// to register in `self.bindings` (which only ever holds real `let`
    /// declarations, so a `RecoveryPlan`-typed parameter would otherwise
    /// be invisible to `infer_scrutinee_kind`'s `Expr::Variable` lookup).
    /// A `let`-bound enum variable is tracked here too (redundantly with
    /// `self.bindings`) purely so `infer_scrutinee_kind` has one map to
    /// check regardless of which kind of binding it is.
    enum_bindings: Names<String>,
    /// Which instances of generic bodies are covered already; see
    /// `check_instantiation`.
    instances: Instances,
    /// The error rates worked out so far of what calls give back, shared by
    /// the checker of every body; see `rate_given_back`.
    rates: Rc<RefCell<Rates>>,
    /// Where a name of type `Void` stands for a file or a pool, shared by all
    /// that check a part of the program that runs.
    voids: Rc<RefCell<Noted>>,
    /// In a generic body as it is declared, where the rate of a pool may not
    /// be known because its profile is not. Every call checks the body again
    /// with the profiles it has (`check_instantiation`), and complains then.
    any_profile: bool,
    /// The profiles a generic body is being checked with, while
    /// `check_instantiation` checks it concretely: a `let` annotation
    /// naming a type parameter means that profile there.
    type_substitution: HashMap<String, PoolState>,
    /// In a body or a `test`, what the program had declared when it came to
    /// it: what the body of a function declared later on can name.
    constants: Option<Constants>,
    /// What each function's body can name, for the functions checked so far.
    declared_with: Names<Constants>,
    /// Checking the body of a function or closure, where a `fn` can be
    /// written but never called.
    in_callable: bool,
    /// Checking what is inside an `if` or a loop, where the same goes for a
    /// `fn` in the program itself.
    in_block: bool,
    /// The functions declared in the body being checked, to explain why a
    /// call to one is undeclared.
    nested_functions: HashSet<String>,
    /// The variables of the loops over a list whose bodies are being
    /// written out around this point, innermost last.
    loop_vars: Vec<LoopVar>,
    /// Names that a copy of a loop's body bound before the one being
    /// checked, and that this one has not bound yet: its `let` replaces the
    /// earlier copy's.
    earlier_copy: Names<()>,
    report: TypeReport,
}

/// The program's compile-time values, which a function's body sees where
/// the function is declared. It sees nothing of where it is called.
#[derive(Default, Clone)]
struct Constants {
    pools: Names<PoolDecl>,
    pool_bindings: Names<ProbPoolType>,
    strands: Names<Span>,
    sequences: Names<Span>,
}

/// What a name stood for before a parameter took it.
#[derive(Clone)]
struct HiddenPool {
    pool: ProbPoolType,
    /// Whether it is one the program declares, and so without reads.
    declared: bool,
    /// Whether the name is still that pool's, `let x: Void = simulate ...`, and
    /// not whatever a call passes.
    known: bool,
}

/// What the arguments of a call that have been looked at say: what each type
/// parameter stands for, and the pool each parameter is given.
struct Called {
    types: HashMap<String, PoolState>,
    pools: HashMap<String, ProbPoolType>,
}

/// A closure as it was written, and a checker holding the scope it was
/// written in: its names mean there what they mean here, whatever they
/// stand for where it is called.
struct GenericClosure {
    /// Tells it from others with its name.
    number: u64,
    decl: Rc<FunctionDecl>,
    scope: TypeChecker,
}

/// One variant's name and (optional) payload type, in declaration order
/// -- the "shape" a `match`'s scrutinee is checked against,
/// whether that shape comes from the built-in Result pseudo-enum or a
/// real user `EnumDecl`. See `TypeChecker::check_match`.
struct VariantSignature {
    name: String,
    payload_ty: Option<TypeExpr>,
}

/// What every name stands for at some point; see `TypeChecker::in_scope`.
struct InScope {
    pools: Names<PoolDecl>,
    pool_bindings: Names<ProbPoolType>,
    hidden_pools: Names<HiddenPool>,
    bindings: Names<LetDecl>,
    strands: Names<Span>,
    sequences: Names<Span>,
    result_bindings: Names<(TypeExpr, TypeExpr)>,
    closures: Names<(Vec<String>, Vec<TypeExpr>, TypeExpr)>,
    generic_closures: Names<Rc<GenericClosure>>,
    closure_bodies: Names<Rc<GenericClosure>>,
    guarantees: Names<f64>,
    enum_bindings: Names<String>,
    loop_vars: Vec<LoopVar>,
}

/// The variable of a loop over a list while a copy of the body is checked.
/// The program that runs has no such variable: wherever the source names
/// it, the copy names the item (see `TypeChecker::check_for`).
#[derive(Debug, Clone)]
struct LoopVar {
    name: String,
    /// What the copy says instead, and whether that is a quoted name.
    /// Nothing in the body takes a name that is not quoted: it means what it
    /// means before the loop, however deep in the body it ends up.
    item: String,
    quoted: bool,
    /// The item holds a closure, so a call through the variable is one too.
    /// Otherwise the call means what it means without the loop.
    callable: bool,
    /// Something in the body has taken the variable's own name.
    hidden: bool,
}

/// What a check inside a generic body does with the generic calls it meets;
/// see `TypeChecker::check_instantiation`.
#[derive(Default, Clone)]
struct Instances {
    /// While a generic body is checked as declared: the calls in it that
    /// already have concrete profiles. They are noted here and not looked
    /// into, since whatever they raise was reported where the body is
    /// declared.
    noting: Option<Rc<RefCell<HashSet<String>>>>,
    /// While a body is checked with a call's profiles: the calls noted when
    /// it was checked as declared,
    as_declared: Rc<HashSet<String>>,
    /// and where the other generic calls in it wait to be checked after it.
    waiting: Option<Rc<RefCell<VecDeque<Instance>>>>,
    /// How many branches that their `if` does not take this check is inside.
    untaken: usize,
    /// Going by what 1.0 took for a closure: a name for one or a literal, of
    /// the type as it is written.
    as_1_0: bool,
    /// In a body that 1.0 would not have come to with these profiles, since a
    /// call on the way was wrong to it.
    beyond_1_0: bool,
}

/// One generic body to check with the profiles a call gives it
/// (`archive<P = Nanopore>`).
struct Instance {
    /// Tells the instance from every other, those of other functions and
    /// closures of the same name included.
    key: String,
    callee: Rc<FunctionDecl>,
    substitution: HashMap<String, PoolState>,
    /// Whether 1.0 made it too.
    in_1_0: bool,
    /// A checker holding the scope the body starts from.
    scope: TypeChecker,
    /// How a diagnostic in the body reaches the call at the root, from the
    /// body outwards.
    path: Vec<Step>,
}

/// One step of a diagnostic on its way out of a generic body.
#[derive(Clone)]
enum Step {
    /// Out of the body of `instance`, to the call at `call`.
    Call { instance: String, call: Span },
    /// Out of a branch its `if` does not take.
    Untaken,
}

/// An error in the branch an `if` does not take, as the warning it is
/// reported as. `None` for a warning, and for a failed `assert`: an
/// assertion inside a branch only claims something about the case where that
/// branch runs.
pub(crate) fn in_untaken_branch(diagnostic: Diagnostic) -> Option<Diagnostic> {
    if diagnostic.level != DiagnosticLevel::Error || diagnostic.code == "E-ASSERTION-FAILED" {
        return None;
    }
    Some(Diagnostic {
        level: DiagnosticLevel::Warning,
        code: "E-IF-UNTAKEN-BRANCH".to_string(),
        message: format!(
            "in the branch this `if` does not take: {} ({}); it is skipped now, and will be an error in NucleScript 2.0",
            diagnostic.message, diagnostic.code
        ),
        span: diagnostic.span,
    })
}

/// An error in a function that nothing can call, named `name`, as the
/// warning it is reported as. 1.0 never looked at some of these, and what is
/// wrong with one stops nothing. `None` for a failed `assert`, as above.
pub(crate) fn in_uncalled_function(diagnostic: Diagnostic, name: &str) -> Option<Diagnostic> {
    if diagnostic.level != DiagnosticLevel::Error {
        return Some(diagnostic);
    }
    if diagnostic.code == "E-ASSERTION-FAILED" {
        return None;
    }
    Some(Diagnostic {
        level: DiagnosticLevel::Warning,
        code: "E-FUNCTION-NESTED".to_string(),
        message: format!("in function '{name}', which nothing can call: {} ({})", diagnostic.message, diagnostic.code),
        span: diagnostic.span,
    })
}

/// Code that never runs, which is left in the checked program until what it
/// does has been looked at.
#[derive(Clone)]
pub(crate) enum NeverRuns {
    /// The branch an `if` that has been resolved does not take.
    Branch,
    /// A function of this name, declared where nothing can call it.
    Function(String),
}

impl NeverRuns {
    /// An error in it, as the warning it is reported as.
    pub(crate) fn warning(&self, diagnostic: Diagnostic) -> Option<Diagnostic> {
        match self {
            NeverRuns::Branch => in_untaken_branch(diagnostic),
            NeverRuns::Function(name) => in_uncalled_function(diagnostic, name),
        }
    }
}

/// The code in `decl`, if it is some left behind that never runs. It is an
/// `if` with a condition no source can have.
pub(crate) fn never_runs(decl: &Declaration) -> Option<(NeverRuns, &[Declaration])> {
    let Declaration::If(IfDecl { condition: Expr::Number(n), then_branch, .. }) = decl else { return None };
    match then_branch.as_slice() {
        [Declaration::Function(func)] if *n == f64::NEG_INFINITY => Some((NeverRuns::Function(func.name.clone()), then_branch)),
        _ if n.is_nan() => Some((NeverRuns::Branch, then_branch)),
        _ => None,
    }
}

#[inline(never)]
fn left_untaken(branch: Vec<Declaration>, span: Span) -> Box<Declaration> {
    Box::new(Declaration::If(IfDecl { condition: Expr::Number(f64::NAN), then_branch: branch, else_branch: None, span }))
}

#[inline(never)]
fn left_uncalled(function: Box<Declaration>) -> Box<Declaration> {
    let span = if let Declaration::Function(func) = &*function { func.span } else { Span::default() };
    let mut inside = Vec::new();
    add(&mut inside, function);
    Box::new(Declaration::If(IfDecl { condition: Expr::Number(f64::NEG_INFINITY), then_branch: inside, else_branch: None, span }))
}

/// Takes the next declaration out of a block, and adds one to a block, by way
/// of a box: a declaration is large, and is not to be on the stack while what is
/// in it is checked.
#[inline(never)]
fn next_of(left: &mut std::vec::IntoIter<Declaration>) -> Option<Box<Declaration>> {
    left.next().map(Box::new)
}

#[allow(clippy::boxed_local)]
#[inline(never)]
fn add(block: &mut Vec<Declaration>, last: Box<Declaration>) {
    block.push(*last);
}

/// What a loop over files declares is declared after it, however often it runs:
/// 1.0 let the rest of the program use its enums. A `test` can call the
/// functions in it, which are the ones a run looks for there.
#[inline(never)]
fn after_files_loop(mut declaration: Box<Declaration>, checked: &mut Vec<Declaration>) {
    let Declaration::For(for_decl) = &mut *declaration else { return };
    let (functions, body): (Vec<_>, Vec<_>) = std::mem::take(&mut for_decl.body).into_iter().partition(|decl| matches!(decl, Declaration::Function(_)));
    let enums: Vec<Declaration> = body.iter().filter(|decl| matches!(decl, Declaration::Enum(_))).cloned().collect();
    for_decl.body = body;
    checked.push(*declaration);
    checked.extend(enums);
    checked.extend(functions);
}

/// The `let` a checked body gives back, if nothing that runs comes after it,
/// which a function or a closure that returns a pool or a `Result` has always
/// had to end in.
fn ends_in(body: &[Declaration]) -> Option<&LetDecl> {
    let last = body.iter().rev().find(|decl| never_runs(decl).is_none())?;
    names::given_back(body).into_iter().find(|given| names::gives_back(&[given], last))
}

/// Takes the code that never runs out of a checked program. A function in a
/// body stays there: running it does nothing, and it counts in reports as it
/// did in 1.0. One in a block at the top level would become the program's.
fn drop_what_never_runs(declarations: &mut Vec<Declaration>) {
    drop_from(declarations, true);
}

fn drop_from(declarations: &mut Vec<Declaration>, top_level: bool) {
    *declarations = std::mem::take(declarations)
        .into_iter()
        .flat_map(|decl| match (never_runs(&decl).map(|(kind, _)| kind), decl) {
            (None, decl) => vec![decl],
            (Some(NeverRuns::Function(_)), Declaration::If(left)) if !top_level => left.then_branch,
            (Some(_), _) => vec![],
        })
        .collect();
    for decl in declarations {
        match decl {
            Declaration::Function(d) => drop_from(&mut d.body, false),
            Declaration::Test(d) => drop_from(&mut d.body, false),
            Declaration::For(d) => drop_from(&mut d.body, top_level),
            Declaration::Let(d) => each_closure(&mut d.expr, &mut |body| drop_from(body, false)),
            Declaration::Operation(Operation::Assert(d)) => each_closure(&mut d.condition, &mut |body| drop_from(body, false)),
            // Only in a function declared twice, which was not checked.
            Declaration::If(d) => {
                drop_from(&mut d.then_branch, top_level);
                d.else_branch.iter_mut().for_each(|branch| drop_from(branch, top_level));
            }
            Declaration::Operation(_)
            | Declaration::Pipeline(_)
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Enum(_) => {}
        }
    }
}

/// Hands `f` the body of each closure literal in `expr`, those inside other
/// closures' bodies aside.
fn each_closure(expr: &mut Expr, f: &mut dyn FnMut(&mut Vec<Declaration>)) {
    match expr {
        Expr::Closure { body, .. } => f(body),
        Expr::FunctionCall { args, .. } => args.iter_mut().for_each(|arg| each_closure(arg, f)),
        Expr::Chain { terms, .. } => terms.iter_mut().for_each(|term| each_closure(term, f)),
        Expr::BinaryOp { left, right, .. } => {
            each_closure(left, f);
            each_closure(right, f);
        }
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => each_closure(inner, f),
        Expr::EnumConstruct { payload, .. } => payload.iter_mut().for_each(|inner| each_closure(inner, f)),
        Expr::Match { scrutinee, arms } => {
            each_closure(scrutinee, f);
            arms.iter_mut().for_each(|arm| each_closure(&mut arm.body, f));
        }
        Expr::SimulatePool { .. }
        | Expr::SynthesizePool { .. }
        | Expr::SequencePool { .. }
        | Expr::Variable(_)
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_) => {}
    }
}

/// Whether `inner` starts within `outer`.
fn is_within(inner: Span, outer: Span) -> bool {
    (outer.line, outer.column) <= (inner.line, inner.column) && (inner.line, inner.column) <= (outer.end_line, outer.end_column)
}

/// `found`, with each of `more` put where its place in the source says. That a
/// `let` runs something unconfirmed comes after what is said of that.
fn in_source_order(found: Vec<Diagnostic>, more: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut all = found;
    for diagnostic in more {
        let place = |d: &Diagnostic| (d.span.line, d.span.column);
        let follows = diagnostic.code == "E-SYNTHESIS-UNCONFIRMED";
        let at = all.iter().position(|other| place(other) >= place(&diagnostic) && !(follows && is_within(other.span, diagnostic.span))).unwrap_or(all.len());
        all.insert(at, diagnostic);
    }
    all
}

thread_local! {
    static NEXT_NUMBER: Cell<u64> = const { Cell::new(0) };
}

/// A number nothing else in the check in progress has: it tells apart
/// closure literals, and the second names of loop items.
fn next_number() -> u64 {
    NEXT_NUMBER.with(|n| n.replace(n.get() + 1))
}

/// What `TypeChecker::infer_scrutinee_kind` resolves a `match`'s
/// scrutinee to.
enum ScrutineeKind {
    /// `Result<ok_ty, err_ty>`-shaped (via the existing, unchanged
    /// `infer_result_expr`). Its "declared variants" are always exactly
    /// `[Ok(ok_ty), Err(err_ty)]` -- never looked up in `self.enums`
    /// (Result is never registered there; see `check_enum`'s
    /// `E-ENUM-RESERVED-NAME` guard).
    Result { ok_ty: TypeExpr, err_ty: TypeExpr },
    /// A real user-declared enum, looked up by name.
    UserEnum { decl: EnumDecl },
}

impl ScrutineeKind {
    fn variants(self) -> Vec<VariantSignature> {
        match self {
            ScrutineeKind::Result { ok_ty, err_ty } => vec![
                VariantSignature { name: "Ok".to_string(), payload_ty: Some(ok_ty) },
                VariantSignature { name: "Err".to_string(), payload_ty: Some(err_ty) },
            ],
            ScrutineeKind::UserEnum { decl } => decl.variants.into_iter().map(|v| VariantSignature { name: v.name, payload_ty: v.payload }).collect(),
        }
    }
}

impl TypeChecker {
    /// Type-checks every declaration and returns the desugared program:
    /// each `Declaration::If`/`Declaration::For` is replaced by the
    /// declarations of its resolved branch/unrolled iterations, so the
    /// result never contains either variant.
    fn check(&mut self, program: &Program) -> Program {
        let mut program = crate::imports::expand_imports(program);
        crate::loops::shorten(&mut program.declarations, &mut self.report);
        NEXT_NUMBER.with(|n| n.set(0));
        self.program_enums = Rc::new(enum_names(&program.declarations));
        self.program_pools = Rc::new(program.declarations.iter().filter_map(|decl| if let Declaration::Pool(pool) = decl { Some((pool.name.clone(), pool.span)) } else { None }).collect());
        self.predeclare_functions(&program);
        let mut declarations = self.check_block(program.declarations);
        self.functions_predeclared = false;

        // What the operations and closures of the program do is settled on
        // what runs, now that every name in it is the one that will be
        // looked up.
        let (complaints, undecided) = crate::effects::check(&declarations);
        self.report.diagnostics = in_source_order(std::mem::take(&mut self.report.diagnostics), complaints);
        // A failed `assert` is the one error a program runs with, in
        // `nucle test`.
        let is_error = |d: &Diagnostic| d.level == DiagnosticLevel::Error && d.code != "E-ASSERTION-FAILED";
        if !self.report.diagnostics.iter().any(is_error) {
            self.report.diagnostics.extend(undecided.into_iter().filter(is_error));
        }
        drop_what_never_runs(&mut declarations);

        let checked = Program { declarations };
        crate::operands::check(&checked, &mut self.report);
        crate::voids::check(&checked, self.voids.take(), &mut self.report);
        self.report.say_once(0);
        for diagnostic in &mut self.report.diagnostics {
            diagnostic.message = names::with_first_names(&diagnostic.message);
        }
        checked
    }

    /// Checks each declaration in the scope the ones before it leave, and
    /// returns them resolved.
    ///
    /// This, and what it calls for a declaration that has a block in it, is on
    /// the stack once for every block around the innermost one. So they hand on
    /// boxes and references, and what comes before and after a block is done in
    /// functions that are not there while it is checked (see
    /// `parser::MAX_NESTING`).
    #[inline(never)]
    fn check_block(&mut self, block: Vec<Declaration>) -> Vec<Declaration> {
        let mut checked = Vec::with_capacity(block.len());
        let mut left = block.into_iter();
        while let Some(declaration) = next_of(&mut left) {
            self.check_declaration(declaration, &mut checked);
        }
        checked
    }

    /// Collect top-level signatures before checking any body, making
    /// forward calls and mutually-referenced signatures independent of
    /// source order while keeping duplicate diagnostics deterministic.
    fn predeclare_functions(&mut self, program: &Program) {
        self.functions_predeclared = true;
        for declaration in &program.declarations {
            let Declaration::Function(function) = declaration else { continue };
            if BuiltIn::named(&function.name).is_some() {
                self.report.warning(function.span, "E-FUNCTION-BUILT-IN", format!(
                    "nothing calls this function: '{}' is a built-in one, and what is written with its name always runs that; give it another name", function.name
                ));
            }
            if self.functions.contains_key(&function.name) {
                self.report.error(function.span, "E-FUNCTION-DUPLICATE", format!(
                    "function '{}' is declared more than once", function.name
                ));
            } else {
                Rc::make_mut(&mut self.functions).insert(function.name.clone(), Rc::new(function.clone()));
            }
        }
    }

    /// Checks one declaration and adds its desugared form to `checked`: every
    /// variant except `If`/`For` type-checks itself and passes through as
    /// one element, with the names of loop variables and the bodies of
    /// closures resolved in it; `If`/`For` expand into zero or
    /// more declarations from their resolved branch/unrolled body. A
    /// nested `Function`'s body is recursively desugared the same way, so
    /// control flow inside a function body is resolved too.
    fn check_declaration(&mut self, mut declaration: Box<Declaration>, checked: &mut Vec<Declaration>) {
        self.write_out_declaration(&mut declaration);
        match &mut *declaration {
            Declaration::Function(func) => {
                self.check_function(func);
                if self.cannot_be_called() {
                    declaration = left_uncalled(declaration);
                }
            }
            Declaration::If(if_decl) => return self.check_if(if_decl, checked),
            Declaration::For(for_decl) if for_decl.files_of.is_none() => return self.check_for(for_decl, checked),
            Declaration::For(for_decl) => {
                self.check_files_loop(for_decl);
                return after_files_loop(declaration, checked);
            }
            Declaration::Test(test) => self.check_test(test),
            simple => {
                self.check_simple_declaration(simple);
                // Only an `import` at the top level brings something in. One in
                // an `if` or a loop would seem to be there once that is resolved.
                if self.in_block && matches!(simple, Declaration::Import(_)) {
                    return;
                }
            }
        }
        add(checked, declaration);
    }

    /// Checks a declaration without a block of its own. Apart from
    /// `check_declaration`, which is on the stack once for each block around
    /// it, to keep that one's frame small.
    #[inline(never)]
    fn check_simple_declaration(&mut self, declaration: &mut Declaration) {
        match declaration {
            Declaration::Import(import) => self.check_import(import),
            Declaration::Pool(pool) => self.check_pool(pool),
            Declaration::Strand(strand) => self.check_strand(strand),
            Declaration::Sequence(sequence) => self.check_sequence(sequence),
            Declaration::Let(binding) => {
                // A closure literal's body can use the name being bound for
                // the closure itself. The body of any other closure in the
                // expression sees what the name meant before.
                let itself = matches!(binding.expr, Expr::Closure { .. });
                if !itself {
                    self.check_closures(&mut binding.expr, binding.span);
                }
                self.check_let(binding);
                self.loop_vars.iter_mut().for_each(|var| var.hidden |= var.name == binding.name);
                if itself {
                    self.check_closures(&mut binding.expr, binding.span);
                }
            }
            Declaration::Operation(Operation::Store(store)) => self.check_store(store),
            Declaration::Operation(Operation::Retrieve(retrieve)) => self.check_retrieve(retrieve),
            Declaration::Operation(Operation::Delete(delete)) => self.check_delete(delete),
            Declaration::Operation(Operation::Assert(assert)) => {
                self.check_closures(&mut assert.condition, assert.span);
                self.check_assert(assert);
            }
            Declaration::Operation(Operation::Decode(decode)) => {
                self.check_given_twice(&decode.given_twice);
                if decode.expect_recovery_gt.is_some_and(|p| !(0.0..100.0).contains(&p)) {
                    self.report.error(decode.span, "E-DECODE-EXPECT-INVALID", "decode reads can only expect recovery above a percentage from 0 up to, but not including, 100");
                }
            }
            Declaration::Pipeline(pipeline) => self.check_pipeline(pipeline),
            Declaration::Enum(enum_decl) => self.check_enum(enum_decl),
            // `check_declaration` has these.
            Declaration::Function(_) | Declaration::If(_) | Declaration::For(_) | Declaration::Test(_) => {}
        }
    }

    /// Writes the variables of the loops around `declaration` out as the items
    /// they stand for in this copy; see `TypeChecker::check_for`. Blocks and
    /// closures inside it are left as they are: what is in them is written out
    /// when it is checked, by when it is known which of the variables' names
    /// something in between has taken.
    fn write_out_declaration(&mut self, declaration: &mut Declaration) {
        if self.loop_vars.is_empty() {
            return;
        }
        let vars = &self.loop_vars.clone()[..];
        match declaration {
            Declaration::Let(d) => self.write_out(&mut d.expr, vars),
            Declaration::Operation(op) => match op {
                Operation::Store(op) => {
                    write_out_file(&mut op.file, vars);
                    write_out_name(&mut op.pool, vars);
                }
                Operation::Retrieve(op) => write_out_name(&mut op.pool, vars),
                Operation::Delete(op) => {
                    write_out_file(&mut op.file, vars);
                    write_out_name(&mut op.pool, vars);
                }
                Operation::Assert(op) => self.write_out(&mut op.condition, vars),
                // Its two paths are string literals, never a loop variable.
                Operation::Decode(_) => {}
            },
            // Its files are always quoted; its pools are names like any other.
            Declaration::Pipeline(d) => {
                for step in &mut d.steps {
                    if let PipelineStep::Store { pool } = step {
                        write_out_name(pool, vars);
                    }
                }
            }
            Declaration::If(d) => self.write_out(&mut d.condition, vars),
            // An unquoted item naming an outer loop's variable takes on the
            // outer item, quoted or not; a quoted one is never a variable.
            Declaration::For(d) => {
                d.files_of.iter_mut().for_each(|pool| write_out_name(pool, vars));
                d.literal_items.resize(d.items.len(), false);
                for (item, quoted) in d.items.iter_mut().zip(&mut d.literal_items) {
                    if let Some(var) = loop_var(item, vars).filter(|_| !*quoted) {
                        (*item, *quoted) = (var.item.clone(), var.quoted);
                    }
                }
            }
            Declaration::Test(_)
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Function(_)
            | Declaration::Enum(_) => {}
        }
    }

    /// The same for an expression.
    fn write_out(&mut self, expr: &mut Expr, vars: &[LoopVar]) {
        match expr {
            Expr::SimulatePool { pool, .. } => write_out_name(pool, vars),
            Expr::SynthesizePool { source, .. } | Expr::SequencePool { source, .. } => write_out_name(source, vars),
            Expr::FunctionCall { name, args, .. } => {
                // A call through a variable whose item is no closure means what
                // it means without that loop: another loop's variable, perhaps.
                let meant = vars.iter().rev().filter(|var| var.name == *name).take_while(|var| !var.hidden).find(|var| var.callable);
                if let Some(var) = meant {
                    *name = var.item.clone();
                }
                args.iter_mut().for_each(|arg| self.write_out(arg, vars));
            }
            // A string-literal item (`for f in ["a.txt"]`) becomes a string
            // value wherever the loop variable is used as an expression.
            Expr::Variable(name) => {
                if let Some(var) = loop_var(name, vars) {
                    *expr = if var.quoted { Expr::StringLiteral(var.item.clone()) } else { Expr::Variable(var.item.clone()) };
                }
            }
            Expr::Chain { terms, .. } => terms.iter_mut().for_each(|term| self.write_out(term, vars)),
            Expr::BinaryOp { left, right, .. } => {
                self.write_out(left, vars);
                self.write_out(right, vars);
            }
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => self.write_out(inner, vars),
            Expr::StoreExpr(op) => {
                write_out_file(&mut op.file, vars);
                write_out_name(&mut op.pool, vars);
            }
            Expr::RetrieveExpr(op) => write_out_name(&mut op.pool, vars),
            Expr::DeleteExpr(op) => {
                write_out_file(&mut op.file, vars);
                write_out_name(&mut op.pool, vars);
            }
            // An arm whose pattern takes a variable's name hides it there.
            Expr::Match { scrutinee, arms } => {
                self.write_out(scrutinee, vars);
                // One that carries nothing binds nothing, whatever name its
                // pattern gives.
                let hides = arms.iter().any(|arm| arm.binding.as_deref().is_some_and(|name| loop_var(name, vars).is_some()));
                let variants = if hides { self.variants_of(scrutinee, Span::default()) } else { Vec::new() };
                for arm in arms {
                    let around = self.in_scope();
                    let carried = self.bind_arm(arm, &variants);
                    let mut inside = vars.to_vec();
                    if hides && carried {
                        inside.iter_mut().for_each(|var| var.hidden |= Some(&var.name) == arm.binding.as_ref());
                    }
                    self.write_out(&mut arm.body, &inside);
                    self.back_to(around);
                }
            }
            Expr::EnumConstruct { payload, .. } => payload.iter_mut().for_each(|inner| self.write_out(inner, vars)),
            // `TypeChecker::check_closures` gets to a closure's body.
            Expr::Closure { .. } | Expr::StringLiteral(_) | Expr::Number(_) => {}
        }
    }

    /// Checks the body of each closure literal in `expr` and leaves it
    /// resolved in its place. This is the one place a closure's body is
    /// looked at, and it reaches every literal there is: elsewhere a literal
    /// is only its type, which it says itself (`closure_type`).
    fn check_closures(&mut self, expr: &mut Expr, span: Span) {
        match expr {
            Expr::Closure { type_params: _, params, return_type, body, span } => {
                *body = self.check_closure_body(params, return_type, std::mem::take(body), *span);
            }
            Expr::FunctionCall { name: _, args, explicit_type_args: _ } => args.iter_mut().for_each(|arg| self.check_closures(arg, span)),
            Expr::Chain { op: _, terms } => terms.iter_mut().for_each(|term| self.check_closures(term, span)),
            Expr::BinaryOp { op: _, left, right } => {
                self.check_closures(left, span);
                self.check_closures(right, span);
            }
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => self.check_closures(inner, span),
            Expr::EnumConstruct { enum_name: _, variant: _, payload } => {
                if let Some(inner) = payload {
                    self.check_closures(inner, span);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.check_closures(scrutinee, span);
                if !arms.iter().any(|arm| has_closure(&arm.body)) {
                    return;
                }
                let variants = self.variants_of(scrutinee, span);
                for arm in arms {
                    let around = self.in_scope();
                    self.bind_arm(arm, &variants);
                    self.check_closures(&mut arm.body, arm.span);
                    self.back_to(around);
                }
            }
            Expr::SimulatePool { .. }
            | Expr::SynthesizePool { .. }
            | Expr::SequencePool { .. }
            | Expr::Variable(_)
            | Expr::StringLiteral(_)
            | Expr::Number(_)
            | Expr::StoreExpr(_)
            | Expr::RetrieveExpr(_)
            | Expr::DeleteExpr(_) => {}
        }
    }

    /// The variants a `match` on `scrutinee` chooses between; none if it is
    /// nothing to match on, which `check_match` reports.
    fn variants_of(&mut self, scrutinee: &Expr, span: Span) -> Vec<VariantSignature> {
        let reported = self.report.diagnostics.len();
        let kind = self.infer_scrutinee_kind(scrutinee, span);
        self.report.diagnostics.truncate(reported);
        kind.map(ScrutineeKind::variants).unwrap_or_default()
    }

    /// Binds what the pattern of `arm` names, if its variant carries
    /// something, and says whether it may.
    fn bind_arm(&mut self, arm: &MatchArm, variants: &[VariantSignature]) -> bool {
        let Some(variant) = variants.iter().find(|v| Some(&v.name) == arm.variant.as_ref()) else { return true };
        if let Some((name, ty)) = arm.binding.as_deref().zip(variant.payload_ty.as_ref()) {
            self.bind_pattern(name, ty, arm.span);
        }
        variant.payload_ty.is_some()
    }

    /// What every name stands for at this point, for `back_to`.
    fn in_scope(&self) -> Box<InScope> {
        Box::new(InScope {
            pools: self.pools.clone(),
            pool_bindings: self.pool_bindings.clone(),
            hidden_pools: self.hidden_pools.clone(),
            bindings: self.bindings.clone(),
            strands: self.strands.clone(),
            sequences: self.sequences.clone(),
            result_bindings: self.result_bindings.clone(),
            closures: self.closures.clone(),
            generic_closures: self.generic_closures.clone(),
            closure_bodies: self.closure_bodies.clone(),
            guarantees: self.guarantees.clone(),
            enum_bindings: self.enum_bindings.clone(),
            loop_vars: self.loop_vars.clone(),
        })
    }

    /// Gives every name the meaning it had at an earlier point.
    ///
    /// Every table of the checker is named here, so that a new one does not
    /// compile until it says whether what a block puts there ends with it.
    #[allow(clippy::boxed_local)]
    fn back_to(&mut self, earlier: Box<InScope>) {
        let TypeChecker {
            pools,
            pool_bindings,
            hidden_pools,
            bindings,
            strands,
            sequences,
            result_bindings,
            closures,
            generic_closures,
            closure_bodies,
            guarantees,
            enum_bindings,
            loop_vars,
            // What is declared is declared after the block too: `check_for` and
            // `check_if` leave its copies where the block was, and
            // `check_files_loop` puts it after the loop.
            enums: _,
            functions: _,
            declared_with: _,
            nested_functions: _,
            // Of the whole program, or of the body around the block.
            functions_predeclared: _,
            program_enums: _,
            program_pools: _,
            folder: _,
            enclosing_result_return: _,
            instances: _,
            rates: _,
            voids: _,
            any_profile: _,
            type_substitution: _,
            constants: _,
            in_callable: _,
            in_block: _,
            earlier_copy: _,
            report: _,
            // Of the expression at hand.
            call_gave: _,
            expected: _,
        } = self;
        *pools = earlier.pools;
        *pool_bindings = earlier.pool_bindings;
        *hidden_pools = earlier.hidden_pools;
        *bindings = earlier.bindings;
        *strands = earlier.strands;
        *sequences = earlier.sequences;
        *result_bindings = earlier.result_bindings;
        *closures = earlier.closures;
        *generic_closures = earlier.generic_closures;
        *closure_bodies = earlier.closure_bodies;
        *guarantees = earlier.guarantees;
        *enum_bindings = earlier.enum_bindings;
        *loop_vars = earlier.loop_vars;
    }

    /// `assert <condition>` -- evaluated with the exact same
    /// `eval_condition` machinery an `if` condition uses (see
    /// `TestDecl`'s doc comment in `ast.rs` for why this is the right
    /// place, not a deferred runtime check). A false condition reports
    /// `E-ASSERTION-FAILED` with the custom message if one was given,
    /// else the condition can't speak for itself the way a hand-written
    /// message can -- there's no expression-to-source-text printer in
    /// this compiler, so an unmessaged failing assertion just says which
    /// one, by span, not what it compared.
    fn check_assert(&mut self, assert: &AssertOp) {
        let Some(Verdict { holds, held_in_1_0 }) = self.eval_condition(&assert.condition, assert.span, "assert") else { return };
        let message = || assert.message.clone().unwrap_or_else(|| "assertion failed".to_string());
        match holds {
            Some(true) => {}
            Some(false) if held_in_1_0 => {
                let rates = self.rates_in(&assert.condition).join(", ");
                self.report.warning(assert.span, "E-ASSERTION-FAILED", format!(
                    "{}: this is false ({rates}). It held in NucleScript 1.0, which took an error rate that a function's type leaves out for 0%",
                    message()
                ));
            }
            Some(false) => self.report.error(assert.span, "E-ASSERTION-FAILED", message()),
            None => {
                let unknown = self.unknown_in(&assert.condition);
                self.report.warning(assert.span, "E-RATE-UNKNOWN", format!("this cannot be checked: {unknown}"));
            }
        }
    }

    /// The pools a condition compares and their error rates, for a message.
    fn rates_in(&self, condition: &Expr) -> Vec<String> {
        match condition {
            Expr::Variable(name) => match self.pool_bindings.get(name).map(|pool| pool.error_rate_percent) {
                Some(Some(rate)) => vec![format!("'{name}' is at {}%", percent(rate))],
                Some(None) => vec![format!("the error rate of '{name}' is not known")],
                None => vec![],
            },
            Expr::BinaryOp { left, right, .. } => [self.rates_in(left), self.rates_in(right)].concat(),
            Expr::Chain { terms, .. } => {
                let mut rates: Vec<String> = Vec::new();
                // A few of them say enough.
                for rate in terms.iter().flat_map(|term| self.rates_in(term)) {
                    if rates.len() < 4 && !rates.contains(&rate) {
                        rates.push(rate);
                    }
                }
                rates
            }
            Expr::Not(inner) => self.rates_in(inner),
            _ => vec![],
        }
    }

    /// What of a condition is not known, and how to say it.
    fn unknown_in(&self, condition: &Expr) -> String {
        let mut unknown = self.rates_in(condition);
        unknown.retain(|rate| rate.ends_with("is not known"));
        unknown.dedup();
        format!("{}; give it in the type of the parameter or the function it comes from, as in `Pool<Recovered, 0.1%>`", unknown.join(" and "))
    }

    /// Type-checks a test body in a scope that inherits everything the
    /// program declared at top level before it: pools, functions, enums,
    /// and top-level `let`/`strand`/`seq` bindings, including probabilistic
    /// pools, so `assert noisy < 1.0` can inspect a pool the program
    /// simulated. `codegen::execute_test` runs it with the same names. Each
    /// test gets its own copy, so one test's local `let`s are never visible
    /// to another.
    #[inline(never)]
    fn check_test(&mut self, test: &mut TestDecl) {
        let mut body_checker = self.test_checker();
        test.body = body_checker.check_block(std::mem::take(&mut test.body));
        self.report.diagnostics.append(&mut body_checker.report.diagnostics);
    }

    #[inline(never)]
    fn test_checker(&self) -> Box<TypeChecker> {
        Box::new(TypeChecker {
            instances: Instances::default(),
            type_substitution: HashMap::new(),
            nested_functions: HashSet::new(),
            in_callable: false,
            ..self.closure_body_checker()
        })
    }

    /// Evaluates `condition` at compile time and keeps only the taken
    /// branch (see `IfDecl`'s doc comment). Adds that branch's desugared
    /// declarations to `out`, or nothing if `condition` couldn't be evaluated
    /// (the error is already recorded by `eval_condition`).
    ///
    /// The untaken branch is checked too, on a copy of the checker so that
    /// nothing it declares leaks into the program, and each error it would
    /// raise is reported as an `E-IF-UNTAKEN-BRANCH` warning. NucleScript
    /// 1.x promises no new errors on programs 1.0 accepted, so a mistake
    /// in a branch that does not run is a warning until 2.0.
    #[inline(never)]
    fn check_if(&mut self, if_decl: &mut IfDecl, out: &mut Vec<Declaration>) {
        let Some(taken) = self.is_taken_branch(if_decl) else { return };
        let then_branch = std::mem::take(&mut if_decl.then_branch);
        let else_branch = if_decl.else_branch.take().unwrap_or_default();
        let (branch, untaken) = if taken { (then_branch, else_branch) } else { (else_branch, then_branch) };
        let around = std::mem::replace(&mut self.in_block, true);
        if !untaken.is_empty() {
            let untaken = self.check_untaken_branch(untaken);
            add(out, left_untaken(untaken, if_decl.span));
        }
        out.append(&mut self.check_block(branch));
        self.in_block = around;
    }

    /// Whether the first branch of the `if` runs, unless that cannot be
    /// evaluated.
    #[inline(never)]
    fn is_taken_branch(&mut self, if_decl: &IfDecl) -> Option<bool> {
        let Verdict { holds, held_in_1_0 } = self.eval_condition(&if_decl.condition, if_decl.span, "if")?;
        // The branch is chosen here, once, for every call of the function it
        // is in, so a rate that only a call would know is no help.
        Some(holds.unwrap_or_else(|| {
            let (unknown, branch) = (self.unknown_in(&if_decl.condition), if held_in_1_0 { "taken" } else { "not taken" });
            self.report.warning(if_decl.span, "E-RATE-UNKNOWN", format!("this `if` is {branch}, as if the rate were 0%, because it is decided when the program is checked and {unknown}"));
            held_in_1_0
        }))
    }

    /// Checks the branch an `if` does not take, on a copy of this checker,
    /// so what it declares goes no further. Its errors are reported as
    /// `E-IF-UNTAKEN-BRANCH` warnings: 1.x adds no new errors to programs
    /// 1.0 accepted, and the branch does not run. What its operations do is
    /// looked at later, so it stays in the program until then.
    #[inline(never)]
    fn check_untaken_branch(&mut self, branch: Vec<Declaration>) -> Vec<Declaration> {
        let mut shadow = self.shadow();
        let branch = shadow.check_block(branch);
        self.report_untaken(shadow);
        branch
    }

    #[inline(never)]
    fn shadow(&self) -> Box<TypeChecker> {
        let mut shadow = Box::new(TypeChecker { report: TypeReport::default(), voids: Rc::default(), ..self.clone() });
        shadow.instances.untaken += 1;
        shadow
    }

    #[inline(never)]
    fn report_untaken(&mut self, shadow: Box<TypeChecker>) {
        self.report.diagnostics.extend(shadow.report.diagnostics.into_iter().filter_map(in_untaken_branch));
    }

    /// Writes the loop out: a copy of `body` per item, which names the item
    /// where the body names `binding`, each copy checked by itself -- see
    /// `ForDecl`'s doc comment.
    ///
    /// An item means what it means before the loop, and a copy may carry its
    /// name into any number of scopes: closures, arms, other loops. If
    /// anything in the body takes that name, a `let`, a parameter, a pattern
    /// or another loop's variable, the item is given a second name before
    /// the first copy, one that no program can take, and the copies say
    /// that. So nothing in a copy can come between an item and its meaning,
    /// and whatever looks the name up later finds what is meant.
    ///
    /// A loop body can bind a name every time round, the same as writing
    /// the unrolled copies one after another with shadowing: each
    /// iteration's `let` replaces the last one's when it is reached, and
    /// not before, since that is when it does as the copies run. The last
    /// iteration's bindings stay visible after the loop.
    #[inline(never)]
    fn check_for(&mut self, for_decl: &mut ForDecl, out: &mut Vec<Declaration>) {
        let copies = self.copies_of(for_decl, out);
        let around = std::mem::replace(&mut self.in_block, true);
        let said_before = self.report.diagnostics.len();
        let earlier = self.earlier_copy.clone();
        let mut bound: Names<()> = Names::new();
        let count = copies.len();
        for (i, copy) in copies.into_iter().enumerate() {
            self.earlier_copy = earlier.clone();
            self.earlier_copy.extend(bound.keys().map(|name| (name, ())));
            let body = if i + 1 == count { std::mem::take(&mut for_decl.body) } else { for_decl.body.clone() };
            self.loop_vars.push(copy);
            let mut checked = self.check_block(body);
            self.loop_vars.pop();
            bound.extend(checked.iter().filter_map(|decl| if let Declaration::Let(binding) = decl { Some((&binding.name, ())) } else { None }));
            out.append(&mut checked);
        }
        self.earlier_copy = earlier;
        bound.keys().for_each(|name| {
            self.earlier_copy.remove(name);
        });
        self.in_block = around;
        self.report.say_once(said_before);
    }

    /// The loop's variable in each copy of its body. The names its items are
    /// given are bound in `out`.
    #[inline(never)]
    fn copies_of(&mut self, for_decl: &ForDecl, out: &mut Vec<Declaration>) -> Vec<LoopVar> {
        let ForDecl { binding, items, literal_items, body, span, .. } = for_decl;
        let mut copies: Vec<LoopVar> = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let mut copy = LoopVar { name: binding.clone(), item: item.clone(), quoted: literal_items.get(i) == Some(&true), callable: false, hidden: false };
            if !copy.quoted {
                copy.callable = self.closures.contains_key(item);
                if let Some(seen) = (0..i).find(|&seen| items[seen] == *item && literal_items.get(seen) != Some(&true)) {
                    copy = copies[seen].clone();
                } else if takes_name(body, item) || (copy.callable && BuiltIn::named(item).is_some()) {
                    match self.second_name(item, *span) {
                        Some((name, alias)) => {
                            copy.item = name;
                            out.extend(alias.map(Declaration::Let));
                        }
                        // It names nothing, so it is the name of a file.
                        None => copy.quoted = true,
                    }
                }
            }
            copies.push(copy);
        }
        copies
    }

    /// Gives what `item`, an unquoted item of the loop at `span`, stands for
    /// a second name, and returns it with the `let` that binds it, if it is
    /// something a run knows of. `None` when `item` names nothing.
    fn second_name(&mut self, item: &str, span: Span) -> Option<(String, Option<LetDecl>)> {
        fn copy<V: Clone>(table: &mut Names<V>, from: &str, to: &str) {
            if let Some(entry) = table.get(from).cloned() {
                table.insert(to, entry);
            }
        }
        let name = names::second_name(item, next_number());
        let pool = |state: PoolState| TypeExpr::Pool(PoolType { state, error_rate_percent: None });
        let annotation = self
            .bindings
            .get(item)
            .map(|binding| binding.annotation.clone())
            .or_else(|| self.pool_bindings.get(item).map(|p| pool(p.state.clone())))
            .or_else(|| self.pools.get(item).map(|p| pool(PoolState::Profile(p.profile))));
        if annotation.is_none() && !self.strands.contains_key(item) && !self.sequences.contains_key(item) {
            return None;
        }
        copy(&mut self.bindings, item, &name);
        copy(&mut self.pools, item, &name);
        copy(&mut self.pool_bindings, item, &name);
        copy(&mut self.hidden_pools, item, &name);
        copy(&mut self.result_bindings, item, &name);
        copy(&mut self.enum_bindings, item, &name);
        copy(&mut self.closures, item, &name);
        copy(&mut self.generic_closures, item, &name);
        copy(&mut self.closure_bodies, item, &name);
        copy(&mut self.guarantees, item, &name);
        copy(&mut self.strands, item, &name);
        copy(&mut self.sequences, item, &name);
        let alias = annotation.map(|annotation| LetDecl { name: name.clone(), annotation, expr: Expr::Variable(item.to_string()), span });
        Some((name, alias))
    }

    /// `for f in files of pool { ... }`, which runs once per file the pool
    /// holds when the program reaches it: the body is checked once, with
    /// `f` a `File`, and the loop is kept for the interpreter. Its effects
    /// are its body's, whether it runs zero times or many. Names the body
    /// binds, and the loop variable, end with the loop.
    #[inline(never)]
    fn check_files_loop(&mut self, for_decl: &mut ForDecl) {
        let outside = self.enter_files_loop(for_decl);
        let around = std::mem::replace(&mut self.in_block, true);
        for_decl.body = self.check_block(std::mem::take(&mut for_decl.body));
        // Every name is what it was before the loop, those a `let` in the
        // body took included.
        self.back_to(outside);
        self.in_block = around;
    }

    /// Binds the loop's variable, and gives back what every name was.
    #[inline(never)]
    fn enter_files_loop(&mut self, for_decl: &ForDecl) -> Box<InScope> {
        let pool = for_decl.files_of.as_deref().unwrap_or_default();
        self.note_void(pool, Role::Pool, for_decl.span);
        if !self.is_pool(pool) {
            self.report.error(for_decl.span, "E-FOR-POOL-UNDECLARED", format!(
                "'for {} in files of {}': {}",
                for_decl.binding, pool, self.undeclared_pool(pool, for_decl.span)
            ));
        }
        let outside = self.in_scope();
        self.bind_param(&FnParam { name: for_decl.binding.clone(), ty: TypeExpr::File }, for_decl.span);
        outside
    }

    /// The closure a call of `name` runs, if it runs one: what
    /// `names::callee` says where a type is all there is to go by.
    fn closure_called(&self, name: &str) -> Option<&(Vec<String>, Vec<TypeExpr>, TypeExpr)> {
        self.closures.get(name).filter(|_| BuiltIn::named(name).is_none())
    }

    /// Whether a `let` cannot take `name`: a pool, a `Result` or a closure
    /// has it.
    fn is_taken(&self, name: &str) -> bool {
        self.pool_bindings.contains_key(name) || self.pools.contains_key(name) || self.result_bindings.contains_key(name) || self.closures.contains_key(name)
    }

    /// Whether `name` is another name for a pool the program declares, `let name:
    /// Pool<...> = pool`. 1.0 dropped one without a word, so that the name was
    /// free for a later `let`.
    fn is_second_name(&self, name: &str) -> bool {
        let binding = self.bindings.get(name).filter(|_| !self.pools.contains_key(name));
        matches!(binding, Some(LetDecl { expr: Expr::Variable(of), .. }) if self.pools.contains_key(of))
    }

    /// Remove `name` from every binding scope map, so it can be bound again.
    fn forget_binding(&mut self, name: &str) {
        self.bindings.remove(name);
        self.pool_bindings.remove(name);
        self.hidden_pools.remove(name);
        self.result_bindings.remove(name);
        self.enum_bindings.remove(name);
        self.closures.remove(name);
        self.generic_closures.remove(name);
        self.closure_bodies.remove(name);
        self.guarantees.remove(name);
    }

    /// Takes `name` out of every table, for an inner binding of it that is
    /// about to go into the table its type belongs to: left in the others,
    /// the outer binding would still answer for the name there.
    fn hide_name(&mut self, name: &str) {
        self.forget_binding(name);
        self.earlier_copy.remove(name);
        self.strands.remove(name);
        self.sequences.remove(name);
        self.loop_vars.iter_mut().for_each(|var| var.hidden |= var.name == name);
    }

    /// Resolves a numeric operand in an `if`/`assert` condition: either a
    /// literal number, or (the deliberate coercion this design relies on
    /// so a condition can inspect "the pool's observed error rate"
    /// without inventing general field-access syntax) a probabilistic
    /// pool binding's name, which resolves to its inferred
    /// error rate, if that is known. `context` (`"if"`/`"assert"`) only affects
    /// error message wording -- both call sites share this one evaluator,
    /// reusing the same comparison operators rather than a separate
    /// assertion DSL.
    fn eval_numeric(&mut self, expr: &Expr, span: Span, context: &str) -> Option<Operand> {
        match expr {
            Expr::Number(value) => Some(Operand { value: Some(*value), in_1_0: *value }),
            Expr::Variable(name) => {
                if let Some(pool) = self.pool_bindings.get(name).or_else(|| self.known_pool(name)) {
                    Some(Operand { value: pool.error_rate_percent, in_1_0: pool.rate_in_1_0 })
                } else {
                    let message = match self.why_no_rate(name) {
                        Some(why) => format!("this {context} condition compares an error rate, and {why}"),
                        None => format!("{context} condition references undeclared probabilistic pool binding '{name}'{}", did_you_mean(self.suggest_simulated_pool(name))),
                    };
                    self.report.error(span, "E-CONDITION-UNDECLARED", message);
                    None
                }
            }
            _ => {
                self.report.error(span, "E-CONDITION-NOT-NUMERIC", format!("expected a number or a probabilistic pool binding's error rate in this {} condition", context));
                None
            }
        }
    }

    /// Evaluates a loop-free boolean expression at type-check time -- shared by `if`'s condition and `assert`'s
    /// condition (see `AssertOp`'s doc comment for why an assertion is
    /// evaluated here rather than deferred to a later "runtime" phase).
    /// `condition` must reduce entirely to comparisons/`&&`/`||`/`!` over
    /// numbers and pool bindings, since there is no runtime to defer
    /// evaluation to.
    fn eval_condition(&mut self, expr: &Expr, span: Span, context: &str) -> Option<Verdict> {
        match expr {
            // Every term is looked at, whatever the first ones come to, so
            // that what is wrong in any of them is reported.
            Expr::Chain { op, terms } => {
                let verdicts: Vec<Option<Verdict>> = terms.iter().map(|term| self.eval_condition(term, span, context)).collect();
                let verdicts: Vec<Verdict> = verdicts.into_iter().collect::<Option<_>>()?;
                let all = |verdicts: Vec<Verdict>| verdicts.into_iter().reduce(Verdict::and);
                match op {
                    ChainOp::And => all(verdicts),
                    ChainOp::Or => all(verdicts.into_iter().map(Verdict::not).collect()).map(Verdict::not),
                }
            }
            Expr::BinaryOp { op, left, right } => {
                let left = self.eval_numeric(left, span, context);
                let right = self.eval_numeric(right, span, context);
                let (left, right) = (left?, right?);
                let compare = |left: f64, right: f64| match op {
                    BinOp::Eq => (left - right).abs() < f64::EPSILON,
                    BinOp::Ne => (left - right).abs() >= f64::EPSILON,
                    BinOp::Lt => left < right,
                    BinOp::Gt => left > right,
                    BinOp::Le => left <= right,
                    BinOp::Ge => left >= right,
                };
                Some(Verdict { holds: left.value.zip(right.value).map(|(left, right)| compare(left, right)), held_in_1_0: compare(left.in_1_0, right.in_1_0) })
            }
            Expr::Not(inner) => self.eval_condition(inner, span, context).map(Verdict::not),
            _ => {
                self.report.error(span, "E-CONDITION-NOT-BOOLEAN", format!("{} condition must be a comparison, or a boolean combination of comparisons using && / || / !", context));
                None
            }
        }
    }

    fn check_pool(&mut self, pool: &PoolDecl) {
        if self.pools.contains_key(&pool.name) {
            self.report.error(pool.span, "E-POOL-DUPLICATE", format!("pool '{}' is declared more than once", pool.name));
            return;
        }
        if pool.redundancy == 1 {
            self.report.warning(pool.span, "E-POOL-LOW-REDUNDANCY", format!(
                "pool '{}' has 1x redundancy; critical files should use at least 2x",
                pool.name
            ));
        }
        if let Some(storage) = pool.storage {
            if storage.celsius < -273.15 {
                self.report.error(pool.span, "E-STORAGE-TEMPERATURE", format!(
                    "pool '{}' is stored at {}C, below absolute zero",
                    pool.name, storage.celsius
                ));
            } else if storage.celsius > 100.0 {
                self.report.warning(pool.span, "E-STORAGE-TEMPERATURE", format!(
                    "pool '{}' is stored at {}C; above 100C its strands break within days and the decay model's extrapolation is meaningless",
                    pool.name, storage.celsius
                ));
            }
        }
        self.check_given_twice(&pool.given_twice);
        self.pools.insert(pool.name.clone(), pool.clone());
    }

    fn check_given_twice(&mut self, options: &[GivenTwice]) {
        for GivenTwice { option, values, span } in options {
            let Some((last, before)) = values.split_last() else { continue };
            self.report.warning(*span, "E-OPTION-REPEATED", format!(
                "'{option}' is given {} times, as {} and {last}; the last one counts, {last}", values.len(), before.join(", ")
            ));
        }
    }

    /// `enum Name { Variant1, Variant2(Type), ... }`. `Result`
    /// is reserved -- it's never an instance of this general mechanism,
    /// just uniformly *matchable* alongside one (see `check_match`).
    /// Whether a variant's own payload type (if it names another enum)
    /// actually resolves is checked lazily, at the point something tries
    /// to construct/match it (`check_enum_construct`/`check_match`) --
    /// exactly like `Pool<...>`-typed parameters aren't independently
    /// re-validated against "does this pool exist" at declaration time
    /// either.
    fn check_enum(&mut self, decl: &EnumDecl) {
        if decl.name == "Result" {
            self.report.error(decl.span, "E-ENUM-RESERVED-NAME", "'Result' is a built-in type and cannot be redeclared as an enum");
            return;
        }
        if self.enums.contains_key(&decl.name) {
            self.report.error(decl.span, "E-ENUM-DUPLICATE", format!("enum '{}' is declared more than once", decl.name));
            return;
        }
        if decl.variants.is_empty() {
            self.report.error(decl.span, "E-ENUM-EMPTY", format!("enum '{}' has no variants", decl.name));
            return;
        }
        let mut seen = HashSet::new();
        for variant in &decl.variants {
            if !seen.insert(&variant.name) {
                self.report.error(variant.span, "E-ENUM-VARIANT-DUPLICATE", format!(
                    "enum '{}' declares variant '{}' more than once", decl.name, variant.name
                ));
            }
        }
        self.enums.insert(decl.name.clone(), decl.clone());
        for variant in &decl.variants {
            if let Some(payload) = &variant.payload {
                self.check_type_names(payload, variant.span);
            }
        }
    }

    /// Warns of a type nothing declares, which is most often one misspelled:
    /// the parser takes any name it does not know for an enum's. In 1.0 that
    /// was found only where a value met the type, if one did.
    fn check_type_names(&mut self, ty: &TypeExpr, span: Span) {
        match ty {
            TypeExpr::Enum(name) if !self.enums.contains_key(name) && !self.program_enums.contains(name) => {
                let known = ["Pool", "Strand", "Sequence", "File", "DnaFile", "Recovery", "Void", "Result", "Str", "Fn"];
                let candidates: Vec<String> =
                    known.iter().map(|name| name.to_string()).chain(self.enums.keys().map(str::to_string)).chain(self.program_enums.iter().cloned()).collect();
                let suggestion = suggest_name(name, &candidates);
                self.report.warning(span, "E-ENUM-UNKNOWN", format!("'{name}' is no type, and no enum of that name is declared here{}", did_you_mean(suggestion)));
            }
            TypeExpr::Result(ok, err) => {
                self.check_type_names(ok, span);
                self.check_type_names(err, span);
            }
            TypeExpr::Fn(params, returns, _) => {
                params.iter().for_each(|param| self.check_type_names(param, span));
                self.check_type_names(returns, span);
            }
            _ => {}
        }
    }

    fn check_import(&mut self, import: &ImportDecl) {
        if !package_exists(&import.source) {
            self.report.error(import.span, "E-IMPORT-UNKNOWN-SOURCE", format!("import source '{}' is not available", import.source));
            return;
        }
        for item in &import.items {
            if resolve_import(&import.source, &item.name).is_none() {
                let candidates = crate::package::exported_names(&import.source);
                let suggestion = suggest_name(&item.name, &candidates);
                self.report.error(import.span, "E-IMPORT-UNKNOWN-ITEM", format!(
                    "import '{}' is not exported by '{}'{}",
                    item.name, import.source, did_you_mean(suggestion)
                ));
            }
        }
    }

    fn check_let(&mut self, binding: &LetDecl) {
        // Checked as one instance of a generic body, an annotation naming
        // a type parameter means the profile it stands for there.
        if !self.type_substitution.is_empty() {
            let annotation = substitute_annotation(&binding.annotation, &self.type_substitution);
            if annotation != binding.annotation {
                return self.check_let_resolved(&LetDecl { annotation, ..binding.clone() });
            }
        }
        self.check_let_resolved(binding);
    }

    fn check_let_resolved(&mut self, binding: &LetDecl) {
        if self.is_taken(&binding.name) && self.earlier_copy.remove(&binding.name).is_some() {
            self.hide_name(&binding.name);
            self.pools.remove(&binding.name);
        }
        if self.is_taken(&binding.name) {
            let message = format!("binding '{}' is declared more than once", binding.name);
            if !self.is_second_name(&binding.name) {
                self.report.error(binding.span, "E-BINDING-DUPLICATE", message);
                return;
            }
            self.report.warning(binding.span, "E-BINDING-DUPLICATE", format!("{message}: from here on it is this one, and no longer another name for a pool"));
            self.hide_name(&binding.name);
        }

        self.check_type_names(&binding.annotation, binding.span);
        self.check_operations(&binding.expr, binding.span);
        let before = self.report.diagnostics.len();
        self.check_binding_type(binding);
        // A run binds the name to whatever there is. Where 1.0 let a value pass
        // that is not of the type, with a warning now, the name is of no use,
        // and must not go on standing for what it did before.
        if !self.binds(binding) && !self.report.has_errors_since(before) {
            self.hide_name(&binding.name);
        }
        // The name may have stood for an enum value before.
        if !matches!(binding.annotation, TypeExpr::Enum(_)) {
            self.enum_bindings.remove(&binding.name);
        }
    }

    /// Whether the name of `binding` stands for its value here, and so for one
    /// of the type it is annotated with: every path that finds a value to fit
    /// puts it in `bindings`, and no other does.
    fn binds(&self, binding: &LetDecl) -> bool {
        self.bindings.get(&binding.name).is_some_and(|bound| bound.span == binding.span && bound.annotation == binding.annotation)
    }

    /// Checks every operation written anywhere in `expr`, which the `let` at
    /// `span` binds, the way the statement form of the same operation is
    /// checked: its pool is declared, or bound by the pattern of an arm around
    /// it, a `delete` is confirmed, a `store`'s options make sense.
    /// Working out an expression's type does not visit every operation in
    /// it (an argument's type can be known without looking inside it), so
    /// this walk is separate and matches every form of expression, with no
    /// catch-all arm: a new one does not compile until it says here where
    /// its operations are.
    fn check_operations(&mut self, expr: &Expr, span: Span) {
        match expr {
            Expr::StoreExpr(op) => self.check_store(op),
            Expr::DeleteExpr(op) => self.check_delete(op),
            Expr::RetrieveExpr(op) => self.check_retrieve(op),
            // `infer_expr` checks the pool each of these reads, and their
            // confirmations are part of the binding's (`effects::check`).
            Expr::SimulatePool { pool, .. } | Expr::SynthesizePool { source: pool, .. } | Expr::SequencePool { source: pool, .. } => self.note_void(pool, Role::Pool, span),
            Expr::Variable(_) | Expr::StringLiteral(_) | Expr::Number(_) => {}
            // A closure's body is a block of its own, which `check_closures`
            // checks declaration by declaration.
            Expr::Closure { .. } => {}
            Expr::FunctionCall { name: _, args, explicit_type_args: _ } => args.iter().for_each(|arg| self.check_operations(arg, span)),
            Expr::Chain { op: _, terms } => terms.iter().for_each(|term| self.check_operations(term, span)),
            Expr::BinaryOp { op: _, left, right } => {
                self.check_operations(left, span);
                self.check_operations(right, span);
            }
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => self.check_operations(inner, span),
            Expr::EnumConstruct { enum_name: _, variant: _, payload } => {
                if let Some(inner) = payload {
                    self.check_operations(inner, span);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.check_operations(scrutinee, span);
                // What the patterns bind is only worked out for operations.
                if arms.iter().any(|arm| has_operation(&arm.body)) {
                    self.check_operations_in_arms(scrutinee, arms, span);
                }
            }
        }
    }

    #[inline(never)]
    fn check_operations_in_arms(&mut self, scrutinee: &Expr, arms: &[MatchArm], span: Span) {
        let variants = if arms.iter().any(|arm| arm.binding.is_some()) { self.variants_of(scrutinee, span) } else { Vec::new() };
        for arm in arms {
            let around = self.in_scope();
            self.bind_arm(arm, &variants);
            self.check_operations(&arm.body, span);
            self.back_to(around);
        }
    }

    /// `let x: Void = hot`: 1.0 took a pool, a strand or a sequence for a `Void`
    /// without a word, as it took any value for a parameter that is one. `false`
    /// for anything else.
    fn bind_as_void(&mut self, binding: &LetDecl) -> bool {
        let complaints = self.report.diagnostics.len();
        let declared = |checker: &Self, expr: &Expr| match expr {
            Expr::Variable(name) => checker.pools.get(name).map(|pool| TypeExpr::Pool(PoolType { state: PoolState::Profile(pool.profile), error_rate_percent: None })),
            _ => None,
        };
        let of_checking = match &binding.expr {
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => true,
            Expr::FunctionCall { name, .. } => BuiltIn::named(name) == Some(BuiltIn::ConsensusVote),
            _ => false,
        };
        // The pool it is, if it is a simulated one.
        let mut known = None;
        let ty = if of_checking {
            known = self.infer_expr(&binding.expr, binding.span);
            known.as_ref().map(|pool| TypeExpr::Pool(PoolType { state: pool.state.clone(), error_rate_percent: None }))
        } else if let Some(ty) = self.argument_type(&binding.expr, binding.span) {
            known = match (&binding.expr, &ty) {
                (Expr::Variable(name), _) => self.pool_bindings.get(name).cloned(),
                (_, TypeExpr::Pool(pool)) => Some(ProbPoolType::of_type(pool)),
                _ => None,
            };
            Some(ty)
        } else {
            declared(self, &binding.expr)
        };
        let Some(ty) = ty.filter(|ty| matches!(ty, TypeExpr::Pool(_) | TypeExpr::Strand | TypeExpr::Sequence)) else {
            self.report.diagnostics.truncate(complaints);
            return false;
        };
        self.report.warning(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
            "binding '{}' is annotated as Void, which carries nothing, but the expression produces {}; give it that type", binding.name, crate::docgen::render_type(&ty)
        ));
        self.bind_value(binding, None, &TypeExpr::Void);
        match known {
            Some(pool) => drop(self.hidden_pools.insert(&binding.name, HiddenPool { pool, declared: false, known: true })),
            None => drop(self.hidden_pools.remove(&binding.name)),
        }
        true
    }

    /// Checks `binding`'s expression against its annotation, and adds the
    /// name to the tables its type belongs to.
    fn check_binding_type(&mut self, binding: &LetDecl) {
        if binding.annotation == TypeExpr::Void && self.bind_as_void(binding) {
            return;
        }
        // `let x: T = <fallible>?` -- the unwrap form. Checked before
        // anything else since `?`'s own validity (is the inner expression
        // really Result-shaped? is there an enclosing Result-returning
        // function? does the Err type match it?) is entirely orthogonal to
        // whatever T is.
        if let Expr::Try(inner) = &binding.expr {
            if let Some(ok_ty) = self.check_try(inner, binding.span) {
                if !same_but_rates(&binding.annotation, &ok_ty) {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but '?' unwraps to {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&ok_ty)
                    ));
                } else {
                    self.check_rate_inside(binding, &ok_ty);
                    self.bind_value(binding, None, &ok_ty);
                }
            }
            return;
        }

        // `let x: T = match <result-expr> { Ok(...) => ..., Err(...) => ... }`.
        // Checked before the un-unwrapped Result path below (and before
        // `Expr::Try`'s check above, though the two can never both match
        // the same `binding.expr` shape) since `match` needs its own
        // arm-unification logic, not either of the other two dispatches.
        if let Expr::Match { .. } = &binding.expr {
            self.expected = Some(binding.annotation.clone());
            if let Some(matched_ty) = self.check_match(&binding.expr, binding.span) {
                let matched_ty = if stands_for_recovery(&binding.annotation, &matched_ty) { TypeExpr::Recovery } else { matched_ty };
                if let Some((expected, matched)) = same_state(&binding.annotation, &matched_ty) {
                    // A pool-valued match is a probabilistic pool binding
                    // like any other, so conditions and return checks
                    // can read its (joined, worst-case) error rate.
                    let in_1_0 = self.rate_in_1_0(&binding.expr);
                    let pool = ProbPoolType { state: matched.state.clone(), error_rate_percent: matched.error_rate_percent, rate_in_1_0: in_1_0.unwrap_or(f64::NAN) };
                    if let Some(expected) = expected.error_rate_percent {
                        self.check_binding_rate(binding, expected, &pool, "E-BINDING-TYPE-MISMATCH");
                    }
                    self.bind_value(binding, Some(pool), &matched_ty);
                } else if !same_but_rates(&binding.annotation, &matched_ty) {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but 'match' produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&matched_ty)
                    ));
                } else {
                    self.check_rate_inside(binding, &matched_ty);
                    self.bind_value(binding, None, &matched_ty);
                }
            }
            return;
        }

        // `let x: Result<T, E> = Ok(<expr>)` / `Err(<string-literal>)` --
        // the enclosing binding's own annotation supplies whichever side
        // the constructor's own expression can't (see `check_ok_expr`/
        // `check_err_expr`). Checked before the un-unwrapped Result path
        // below for the same reason `Match`/`Closure` are.
        if let Expr::Ok(inner) = &binding.expr {
            if let Some((ok, err)) = self.check_ok_expr(inner, Some(&binding.annotation), binding.span) {
                let constructed = TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()));
                if !same_but_rates(&binding.annotation, &constructed) {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but Ok(...) produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&constructed)
                    ));
                } else {
                    self.check_rate_inside(binding, &constructed);
                    self.bind_value(binding, None, &constructed);
                }
            }
            return;
        }
        if let Expr::Err(inner) = &binding.expr {
            if let Some((ok, err)) = self.check_err_expr(inner, Some(&binding.annotation), binding.span) {
                let constructed = TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()));
                if constructed != binding.annotation {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but Err(...) produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&constructed)
                    ));
                } else {
                    self.result_bindings.insert(binding.name.clone(), (ok, err));
                    self.bindings.insert(&binding.name, self.as_bound(binding));
                }
            }
            return;
        }

        // `let x: EnumName = EnumName::Variant(<expr>)` / `EnumName::
        // Variant` -- a direct user-enum construction. Checked
        // before the un-unwrapped Result path below for the same reason
        // `Ok`/`Err`/`Match`/`Closure` are: without this branch, neither
        // `infer_result_expr` nor `infer_expr` recognizes `Expr::
        // EnumConstruct` at all, so the binding would silently fall
        // through `None => return` below with no diagnostic and never
        // register in `self.bindings`.
        if let Expr::EnumConstruct { enum_name, variant, payload } = &binding.expr {
            if let Some(constructed) = self.check_enum_construct(enum_name, variant, payload.as_deref(), binding.span) {
                if constructed != binding.annotation {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but this constructs {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&constructed)
                    ));
                } else {
                    self.bindings.insert(&binding.name, self.as_bound(binding));
                    self.enum_bindings.insert(binding.name.clone(), enum_name.clone());
                }
            }
            return;
        }

        // `let f: Fn(...) -> T = fn(params) -> T { body }` -- a closure
        // literal. Checked before the un-unwrapped Result path below for
        // the same reason `Match` is: it needs its own dispatch, not
        // either of the other two.
        if let Expr::Closure { type_params, params, return_type, body, span } = &binding.expr {
            // A closure literal's own type never names an effect ceiling --
            // only the *slot* it's bound into does. So the ceiling is erased
            // from the binding's declared type before this structural
            // comparison; `effects::check` holds the closure to it.
            let own = closure_type(params, return_type);
            let annotation_erased = match &binding.annotation {
                TypeExpr::Fn(p, r, _) => TypeExpr::Fn(p.clone(), r.clone(), None),
                other => other.clone(),
            };
            if own != annotation_erased {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' is annotated as {} but this closure's own type is {}",
                    binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&own)
                ));
                return;
            }
            // Its body, checked after this, can call it by its name, as a
            // named function's can.
            let taken = params.iter().map(|p| p.ty.clone()).collect();
            self.closures.insert(&binding.name, (type_params.clone(), taken, return_type.clone()));
            self.bindings.insert(&binding.name, self.as_bound(binding));
            self.generic_closures.remove(&binding.name);
            self.closure_bodies.remove(&binding.name);
            let gives_a_pool = given_pool(return_type).is_some();
            if !type_params.is_empty() || gives_a_pool {
                let mut scope = self.closure_body_checker();
                scope.loop_vars.iter_mut().for_each(|var| var.hidden |= var.name == binding.name);
                let decl = Rc::new(FunctionDecl {
                    name: binding.name.clone(),
                    type_params: type_params.clone(),
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: body.clone(),
                    span: *span,
                    doc: None,
                });
                let closure = Rc::new(GenericClosure { number: next_number(), decl, scope });
                if gives_a_pool {
                    self.closure_bodies.insert(&binding.name, closure.clone());
                }
                if !type_params.is_empty() {
                    self.generic_closures.insert(&binding.name, closure);
                }
            }
            return;
        }

        // `let x: Result<T, E> = store ... into ...` (or a variable/call
        // already known to be Result-shaped) -- the un-unwrapped form.
        // Checked before the Pool-shaped path below so a Result-producing
        // expression bound to a non-Result annotation (a `?` was likely
        // forgotten) is a clear error instead of `infer_expr` silently
        // returning `None` and this function just giving up.
        if let Some((ok, err)) = self.infer_result_expr(&binding.expr, binding.span) {
            match &binding.annotation {
                TypeExpr::Result(expected_ok, expected_err) => {
                    if !same_but_rates(expected_ok, &ok) || !same_but_rates(expected_err, &err) {
                        self.report.error(binding.span, "E-BINDING-RESULT-TYPE-MISMATCH", format!(
                            "binding '{}' is annotated as Result<{}, {}> but expression produces Result<{}, {}>",
                            binding.name,
                            crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err),
                            crate::docgen::render_type(&ok), crate::docgen::render_type(&err),
                        ));
                    } else {
                        let result = TypeExpr::Result(Box::new(ok), Box::new(err));
                        self.check_rate_inside(binding, &result);
                        self.bind_value(binding, None, &result);
                    }
                }
                _ => {
                    self.report.error(binding.span, "E-BINDING-RESULT-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but the expression produces Result<{}, {}> -- use '?' to unwrap it, or annotate the binding as Result<{}, {}>",
                        binding.name, crate::docgen::render_type(&binding.annotation),
                        crate::docgen::render_type(&ok), crate::docgen::render_type(&err),
                        crate::docgen::render_type(&ok), crate::docgen::render_type(&err),
                    ));
                }
            }
            return;
        }

        // Ordinary value expressions used to fall through the Pool-only
        // inference below, which meant `let x: DnaFile = pure_void()` or
        // even `let x: DnaFile = "text"` could compile without `x` ever
        // entering the symbol table. Validate every non-Pool/non-Result
        // shape here and stop after one authoritative diagnostic path.
        if self.check_value_binding(binding) {
            return;
        }

        let complaints = self.report.diagnostics.len();
        let inferred = self.infer_expr(&binding.expr, binding.span);
        // Nothing that gets here is a closure: a pool, a strand, what
        // `retrieve` gives. A name that says it holds one would be trusted
        // to stay within its ceiling, while a call through it ran the
        // function of that name.
        if matches!(binding.annotation, TypeExpr::Fn(..)) {
            if self.report.diagnostics.len() == complaints {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' is annotated as {} but the expression gives no closure",
                    binding.name, crate::docgen::render_type(&binding.annotation)
                ));
            }
            return;
        }
        let Some(inferred) = inferred else {
            // `retrieve` prints what it finds and gives nothing. 1.0 took a
            // name of any type for it, and dropped the name.
            if matches!(binding.expr, Expr::RetrieveExpr(_)) {
                if binding.annotation == TypeExpr::Void {
                    self.bind_value(binding, None, &TypeExpr::Void);
                } else {
                    self.report.warning(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but `retrieve` gives no value; annotate it as Void",
                        binding.name, crate::docgen::render_type(&binding.annotation)
                    ));
                }
            } else if self.report.diagnostics.len() == complaints {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' is annotated as {} but the expression gives no value of that type",
                    binding.name, crate::docgen::render_type(&binding.annotation)
                ));
            }
            return;
        };

        match &binding.annotation {
            TypeExpr::Pool(expected) => {
                if expected.state != inferred.state {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as Pool<{}> but expression produces Pool<{}>",
                        binding.name, expected.state, inferred.state
                    ));
                }
                if let Some(expected) = expected.error_rate_percent {
                    self.check_binding_rate(binding, expected, &inferred, "E-BINDING-ERROR-RATE-MISMATCH");
                }
            }
            // A pool goes under no other type, but for a guarantee. 1.0 let it,
            // and a `match` on it then ran no arm.
            annotation => {
                let pool = TypeExpr::Pool(inferred.as_type());
                if !stands_for_recovery(annotation, &pool) {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but the expression produces {}",
                        binding.name, crate::docgen::render_type(annotation), crate::docgen::render_type(&pool)
                    ));
                    return;
                }
            }
        }

        self.pool_bindings.insert(binding.name.clone(), inferred);
        self.bindings.insert(&binding.name, self.as_bound(binding));
    }

    /// Holds a binding annotated with an error rate to the one its expression
    /// has. Where that is not known, neither is it afterwards: an annotation is
    /// a claim, and nothing has looked at this one.
    fn check_binding_rate(&mut self, binding: &LetDecl, expected: f64, inferred: &ProbPoolType, code: &'static str) {
        let fits = |rate: f64| (expected - rate).abs() <= RATE_TOLERANCE_PERCENT;
        match inferred.error_rate_percent {
            Some(rate) if fits(rate) => {}
            Some(rate) => {
                let message = format!("binding '{}' is annotated with {}% error but its expression has {}%", binding.name, percent(expected), percent(rate));
                if fits(inferred.rate_in_1_0) {
                    self.report.warning(binding.span, code, format!(
                        "{message}; NucleScript 1.0 went by the type of the function it comes from, and took a rate that is not there for 0%"
                    ));
                } else {
                    self.report.error(binding.span, code, message);
                }
            }
            None => {
                self.unknown_rate(binding.span, format!(
                    "binding '{}' is annotated with {}% error, but the error rate of its expression is not known", binding.name, percent(expected)
                ));
            }
        }
    }

    /// The same for the pool in a `Result`, and one a `?` has unwrapped. All
    /// 1.0 knew of either was the type it is written with, and it refused two
    /// rates that differ there.
    fn check_rate_inside(&mut self, binding: &LetDecl, value: &TypeExpr) {
        if let (Some(PoolType { error_rate_percent: Some(expected), .. }), Some(pool)) = (given_pool(&binding.annotation), given_pool(value)) {
            let in_1_0 = self.rate_written_for(&binding.expr).unwrap_or(*expected);
            let pool = ProbPoolType { state: pool.state.clone(), error_rate_percent: pool.error_rate_percent, rate_in_1_0: in_1_0 };
            self.check_binding_rate(binding, *expected, &pool, "E-BINDING-ERROR-RATE-MISMATCH");
        }
    }

    /// The error rate NucleScript 1.0 gave a pool-valued expression, by the
    /// types alone; `None` where it gave none.
    fn rate_in_1_0(&self, expr: &Expr) -> Option<f64> {
        match expr {
            Expr::SimulatePool { profile, .. } | Expr::SynthesizePool { profile, .. } | Expr::SequencePool { profile, .. } => {
                Some(profile_error_rate_percent(*profile))
            }
            Expr::Variable(name) => self.pool_bindings.get(name).map(|pool| pool.rate_in_1_0),
            Expr::FunctionCall { name, args, .. } if name == "consensus_vote" => match &args[..] {
                [source, Expr::Number(coverage)] => Some(consensus_error_rate_percent(self.rate_in_1_0(source)?, *coverage as usize)),
                _ => None,
            },
            Expr::FunctionCall { name, .. } => {
                let returns = self.closure_called(name).map(|(_, _, returns)| returns.clone()).or_else(|| self.lookup_function(name).map(|f| f.return_type.clone()));
                match returns {
                    Some(TypeExpr::Pool(pool)) => Some(pool.error_rate_percent.unwrap_or(0.0)),
                    _ => None,
                }
            }
            Expr::Match { arms, .. } => arms.iter().try_fold(0.0, |worst: f64, arm| Some(worst.max(self.rate_in_1_0(&arm.body)?))),
            _ => None,
        }
    }

    /// The error rate the types a program writes give the pool in `expr`.
    fn rate_written_for(&self, expr: &Expr) -> Option<f64> {
        let ty = match expr {
            Expr::Try(inner) | Expr::Ok(inner) => return self.rate_written_for(inner),
            Expr::Variable(name) => self.bindings.get(name)?.annotation.clone(),
            Expr::FunctionCall { name, .. } => match self.closure_called(name) {
                Some((_, _, returns)) => returns.clone(),
                None => self.lookup_function(name)?.return_type.clone(),
            },
            _ => return None,
        };
        given_pool(&ty)?.error_rate_percent
    }

    /// `binding` as `bindings` keeps it. Its expression is only of interest
    /// for the program's own, to tools (`SymbolTable`), or if it is another
    /// name (`is_second_name`); a body's may hold more bodies, which would be
    /// copied once for each one around them.
    fn as_bound(&self, binding: &LetDecl) -> LetDecl {
        if self.in_callable && !matches!(binding.expr, Expr::Variable(_) | Expr::StringLiteral(_)) {
            LetDecl { name: binding.name.clone(), annotation: binding.annotation.clone(), expr: Expr::Variable(binding.name.clone()), span: binding.span }
        } else {
            binding.clone()
        }
    }

    /// Checks a `let` whose RHS is an ordinary value rather than a Pool,
    /// Result, closure literal, match, or enum construction. Returns true
    /// when this expression shape was fully handled (success or error).
    fn check_value_binding(&mut self, binding: &LetDecl) -> bool {
        let actual = match &binding.expr {
            Expr::StringLiteral(_) => {
                // A quoted path is contextually a File; everywhere else
                // it is a Str. No implicit conversion to DnaFile/Void/etc.
                if matches!(binding.annotation, TypeExpr::File | TypeExpr::Str) {
                    binding.annotation.clone()
                } else {
                    TypeExpr::Str
                }
            }
            Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Chain { .. } | Expr::Not(_) => {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' uses a condition-only numeric/boolean expression, which is not a storable NucleScript value",
                    binding.name
                ));
                return true;
            }
            // Another name for a pool: a simulated one, or one the program
            // declares.
            Expr::Variable(name) if matches!(binding.annotation, TypeExpr::Pool(_)) && !self.hidden_pools.contains_key(name) && (self.pool_bindings.contains_key(name) || self.pools.contains_key(name)) => {
                let declared = !self.pool_bindings.contains_key(name);
                let Some(pool) = self.infer_pool_argument(&binding.expr, binding.span) else { return true };
                self.bind_second_name(binding, pool, declared);
                return true;
            }
            Expr::Variable(name) => match self.bindings.get(name) {
                Some(existing) => existing.annotation.clone(),
                None if self.strands.contains_key(name) => TypeExpr::Strand,
                None if self.sequences.contains_key(name) => TypeExpr::Sequence,
                None => match self.pools.get(name) {
                    Some(pool) => TypeExpr::Pool(PoolType { state: PoolState::Profile(pool.profile), error_rate_percent: None }),
                    None => return false,
                },
            },
            Expr::FunctionCall { name, args, .. } => {
                if name == "consensus_vote" {
                    return false;
                }
                if let Some((type_params, params, return_type)) = self.closure_called(name).cloned() {
                    let Some(resolved) = self.check_closure_call_args(
                        name, &type_params, &params, &return_type, args, binding.span,
                    ) else {
                        return true;
                    };
                    if matches!(resolved, TypeExpr::Pool(_) | TypeExpr::Result(_, _)) {
                        return false;
                    }
                    resolved
                } else if let Some(function) = self.lookup_function(name) {
                    if matches!(function.return_type, TypeExpr::Pool(_) | TypeExpr::Result(_, _)) {
                        return false;
                    }
                    let return_type = function.return_type.clone();
                    // Reuse the existing call validator for arity,
                    // Pool/Fn arguments, generics, and suggestions.
                    self.type_given(&binding.expr, return_type, binding.span)
                } else {
                    // Produces the established E-FUNCTION-UNDECLARED path.
                    let _ = self.infer_expr(&binding.expr, binding.span);
                    return true;
                }
            }
            _ => return false,
        };

        if !same_but_rates(&binding.annotation, &actual) {
            self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                "binding '{}' is annotated as {} but the expression produces {}",
                binding.name,
                crate::docgen::render_type(&binding.annotation),
                crate::docgen::render_type(&actual)
            ));
        } else {
            self.bind_value(binding, None, &actual);
        }
        true
    }

    /// `let again: Pool<...> = pool`. NucleScript 1.0 dropped a second name
    /// for a pool the program declares without a word, so what is wrong with
    /// one is a warning there.
    fn bind_second_name(&mut self, binding: &LetDecl, mut pool: ProbPoolType, declared: bool) {
        let TypeExpr::Pool(expected) = &binding.annotation else { return };
        if expected.state != pool.state {
            let message = format!("binding '{}' is annotated as Pool<{}> but this is a Pool<{}>", binding.name, expected.state, pool.state);
            if declared {
                self.report.warning(binding.span, "E-BINDING-TYPE-MISMATCH", format!("{message}, and nothing can be done with the name"));
            } else {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", message);
            }
            return;
        }
        if let Some(expected) = expected.error_rate_percent {
            if declared {
                pool.rate_in_1_0 = expected;
            }
            self.check_binding_rate(binding, expected, &pool, "E-BINDING-ERROR-RATE-MISMATCH");
        }
        let ty = TypeExpr::Pool(pool.as_type());
        self.bind_value(binding, Some(pool), &ty);
    }

    /// Puts a `let` whose value fits its annotation into every table that
    /// answers for a name of that type, whatever its value comes from.
    /// `value` is its own type, which says more of the error rates of pools
    /// than the annotation may, and `pool` what else is known of one.
    fn bind_value(&mut self, binding: &LetDecl, pool: Option<ProbPoolType>, value: &TypeExpr) {
        match value {
            TypeExpr::Pool(ty) => {
                let known = pool.unwrap_or_else(|| ProbPoolType { state: ty.state.clone(), error_rate_percent: ty.error_rate_percent, rate_in_1_0: ty.error_rate_percent.unwrap_or(0.0) });
                self.pool_bindings.insert(binding.name.clone(), known);
            }
            TypeExpr::Result(ok, err) => {
                self.result_bindings.insert(binding.name.clone(), ((**ok).clone(), (**err).clone()));
            }
            TypeExpr::Enum(name) => {
                self.enum_bindings.insert(binding.name.clone(), name.clone());
            }
            _ => self.bind_closure_value(binding),
        }
        let guarantee = match &binding.expr {
            Expr::Variable(name) => self.guarantees.get(name).copied(),
            Expr::FunctionCall { name, args, .. } if BuiltIn::named(name) == Some(BuiltIn::Protect) => match args.get(1) {
                Some(Expr::Variable(guarantee)) => self.pool_bindings.get(guarantee).and_then(|pool| pool.error_rate_percent),
                _ => None,
            },
            _ => None,
        };
        match guarantee {
            Some(rate) => {
                self.guarantees.insert(&binding.name, rate);
            }
            None => {
                self.guarantees.remove(&binding.name);
            }
        }
        self.bindings.insert(&binding.name, self.as_bound(binding));
    }

    /// A closure value obtained from a call (`let f: Fn() -> T = make_f()`),
    /// `?`, a `match` or another binding is callable through `f()` the same
    /// way an `Fn`-typed parameter is: its signature comes from the type.
    /// What calling it does is up to `effects::check`.
    fn bind_closure_value(&mut self, binding: &LetDecl) {
        if let TypeExpr::Fn(param_types, ret, _) = &binding.annotation {
            self.closures.insert(binding.name.clone(), (Vec::new(), param_types.clone(), (**ret).clone()));
            let known = if let Expr::Variable(name) = &binding.expr { self.closure_bodies.get(name).cloned() } else { None };
            match known {
                Some(closure) => {
                    self.closure_bodies.insert(&binding.name, closure);
                }
                None => {
                    self.closure_bodies.remove(&binding.name);
                }
            }
        }
    }

    /// Infers the `(Ok, Err)` type pair of a `Result`-shaped expression --
    /// `StoreExpr`/`DeleteExpr` (always `(DnaFile, Str)`/`(Void, Str)`), a
    /// call to a `Result`-returning function, or a variable already bound
    /// to one. Returns `None` for anything that isn't `Result`-shaped,
    /// including `RetrieveExpr` (retrieve has no real failure mode today
    /// -- see its doc comment in `ast.rs`) and `Expr::Try` (unwrapping
    /// removes the `Result` wrapper entirely; `?` is handled at its use
    /// site by `check_try` instead of through this function).
    fn infer_result_expr(&mut self, expr: &Expr, span: Span) -> Option<(TypeExpr, TypeExpr)> {
        match expr {
            // The operations themselves are checked by `check_operations`,
            // which visits every one in the binding whether or not its type
            // is asked for here. `RetrieveExpr` is never Result-shaped; see
            // its doc comment in ast.rs.
            Expr::StoreExpr(_) => Some((TypeExpr::DnaFile, TypeExpr::Str)),
            Expr::DeleteExpr(_) => Some((TypeExpr::Void, TypeExpr::Str)),
            Expr::RetrieveExpr(_) => None,
            // No external context available in this generic path -- see
            // `check_ok_expr`/`check_err_expr`'s own doc comments for
            // where context-aware callers (`check_let`, `check_match`,
            // `check_function`/`check_closure_body`'s tail validation)
            // supply it instead.
            Expr::Ok(inner) => self.check_ok_expr(inner, None, span),
            Expr::Err(inner) => self.check_err_expr(inner, None, span),
            // Nested `match`/`?` composability: a `match` expression can
            // itself be `Result`-shaped (when both arms are still-
            // wrapped), so delegating to `check_match` here is what makes
            // `match (match a {...}) {...}` and `(match a {...})?` both
            // resolve -- every caller of this function (`check_try`,
            // `check_match`'s own scrutinee check, `check_match_arm`)
            // benefits automatically.
            Expr::Match { .. } => match self.check_match(expr, span) {
                Some(TypeExpr::Result(ok, err)) => Some(((*ok).clone(), (*err).clone())),
                _ => None,
            },
            Expr::Variable(name) => self.result_bindings.get(name).cloned(),
            Expr::FunctionCall { name, args, .. } => self.called_result(expr, name, args, span),
            _ => None,
        }
    }

    #[inline(never)]
    fn called_result(&mut self, expr: &Expr, name: &str, args: &[Expr], span: Span) -> Option<(TypeExpr, TypeExpr)> {
        // Closures resolve first, same priority as `infer_call`'s -- see its
        // comment for why.
        if self.closure_called(name).is_some() {
            let (type_params, param_types, return_type) = self.closure_called(name).cloned()?;
            if !matches!(return_type, TypeExpr::Result(_, _)) {
                return None;
            }
            let resolved_return = self.check_closure_call_args(name, &type_params, &param_types, &return_type, args, span);
            return match resolved_return {
                Some(TypeExpr::Result(ok, err)) => Some(((*ok).clone(), (*err).clone())),
                _ => None,
            };
        }
        let func = self.lookup_function(name)?;
        if !matches!(func.return_type, TypeExpr::Result(_, _)) {
            return None;
        }
        // `infer_expr` is the authoritative call validator even
        // when the call does not produce a Pool. Reusing it here
        // closes the old Result-only shortcut around arity,
        // generic unification, and ordinary argument checks.
        self.call_gave = None;
        let _ = self.infer_expr(expr, span);
        // Where the call is refused, what it says it returns.
        match self.call_gave.take().unwrap_or_else(|| func.return_type.clone()) {
            TypeExpr::Result(ok, err) => Some((*ok, *err)),
            _ => None,
        }
    }

    /// `expr?`'s validity: `expr` must itself be `Result`-shaped
    /// (`E-TRY-NOT-RESULT` if not), there must be an enclosing function
    /// declared to return `Result<_, E>` (`E-TRY-OUTSIDE-RESULT-FN` if
    /// not), and its `Err` type must exactly match that function's
    /// declared `Err` type -- no coercion, matching this project's
    /// existing avoidance of implicit conversions (`E-TRY-ERROR-TYPE-
    /// MISMATCH` if not). Returns the unwrapped `Ok` type on success.
    fn check_try(&mut self, inner: &Expr, span: Span) -> Option<TypeExpr> {
        let Some((ok_ty, err_ty)) = self.infer_result_expr(inner, span) else {
            self.report.error(span, "E-TRY-NOT-RESULT", "'?' can only be applied to a Result<T, E>-typed expression");
            return None;
        };
        let Some((_, enclosing_err)) = self.enclosing_result_return.clone() else {
            self.report.error(span, "E-TRY-OUTSIDE-RESULT-FN", "'?' can only be used inside a function whose return type is Result<T, E>");
            return None;
        };
        if err_ty != enclosing_err {
            self.report.error(span, "E-TRY-ERROR-TYPE-MISMATCH", format!(
                "'?' propagates an Err({}) but the enclosing function returns Result<_, {}>",
                crate::docgen::render_type(&err_ty), crate::docgen::render_type(&enclosing_err),
            ));
            return None;
        }
        Some(ok_ty)
    }

    /// What a `match`'s scrutinee resolved to -- either the built-in
    /// `Result<T, E>` "pseudo-enum" (never registered in `self.enums`) or
    /// a real user-declared `enum`. See `check_match`.
    fn infer_scrutinee_kind(&mut self, expr: &Expr, span: Span) -> Option<ScrutineeKind> {
        // A nested match whose arms' own unified type is one of the two.
        // Checked once, here: asking first whether it is a `Result` and then
        // whether it is an enum took twice as long for every level.
        if let Expr::Match { .. } = expr {
            let ty = self.check_match(expr, span)?;
            return self.kind_of(ty);
        }
        self.infer_unmatched_kind(expr, span)
    }

    #[inline(never)]
    fn kind_of(&self, ty: TypeExpr) -> Option<ScrutineeKind> {
        match ty {
            TypeExpr::Result(ok_ty, err_ty) => Some(ScrutineeKind::Result { ok_ty: *ok_ty, err_ty: *err_ty }),
            TypeExpr::Enum(name) => self.enums.get(&name).cloned().map(|decl| ScrutineeKind::UserEnum { decl }),
            _ => None,
        }
    }

    /// The same for anything but a `match`.
    #[inline(never)]
    fn infer_unmatched_kind(&mut self, expr: &Expr, span: Span) -> Option<ScrutineeKind> {
        // Reuses the EXISTING, unchanged `infer_result_expr` first --
        // Result resolution is completely unaffected by user enums; every
        // expr shape it already recognizes (StoreExpr/DeleteExpr/Ok/Err/
        // Variable/FunctionCall) keeps working exactly as before.
        if let Some((ok_ty, err_ty)) = self.infer_result_expr(expr, span) {
            return Some(ScrutineeKind::Result { ok_ty, err_ty });
        }
        // Otherwise, is it enum-shaped? Mirrors `infer_result_expr`'s own
        // Variable/FunctionCall cases, but resolving against `self.enums`
        // instead of a fixed Ok/Err pair.
        let enum_name = match expr {
            Expr::EnumConstruct { enum_name, .. } => Some(enum_name.clone()),
            // Checks `enum_bindings` (covers both a `let`-bound enum
            // variable and a function/closure *parameter*, which has no
            // `LetDecl` of its own to look up in `self.bindings`) -- see
            // `TypeChecker::enum_bindings`'s own doc comment.
            Expr::Variable(name) => self.enum_bindings.get(name).cloned(),
            Expr::FunctionCall { name, args, .. } if self.closure_called(name).is_some() => {
                let (type_params, params, return_type) = self.closure_called(name).cloned()?;
                match self.check_closure_call_args(name, &type_params, &params, &return_type, args, span) {
                    Some(TypeExpr::Enum(n)) => Some(n),
                    _ => None,
                }
            }
            Expr::FunctionCall { name, .. } => {
                let return_type = self.lookup_function(name).map(|f| f.return_type.clone());
                let _ = self.infer_expr(expr, span);
                match return_type {
                    Some(TypeExpr::Enum(n)) => Some(n),
                    _ => None,
                }
            }
            _ => None,
        }?;
        self.enums.get(&enum_name).cloned().map(|decl| ScrutineeKind::UserEnum { decl })
    }

    /// `match <scrutinee> { <arm>, ... }`'s validity --
    /// generalizes the original Result-only, fixed-two-arm check to any
    /// number of arms over either Result's own two implicit variants
    /// (`Ok`/`Err`) or a user-declared `enum`'s real variant list.
    /// `scrutinee` must resolve to one of those (`E-MATCH-UNRECOGNIZED-
    /// SCRUTINEE` if not); every declared variant needs exactly one arm
    /// (by name) or a trailing wildcard covering the rest
    /// (`E-MATCH-NON-EXHAUSTIVE`); an arm naming an unknown variant
    /// (`E-MATCH-UNKNOWN-VARIANT`), two arms naming the same variant
    /// (`E-MATCH-DUPLICATE-ARM`), or a wildcard that isn't last
    /// (`E-MATCH-ARM-AFTER-WILDCARD`) are all rejected. Returns the
    /// unified arm type on success (`E-MATCH-ARM-TYPE-MISMATCH` if arms
    /// disagree) -- exactly what a `match` expression "is", the same way
    /// `check_try` returns `?`'s unwrapped type.
    fn check_match(&mut self, m: &Expr, span: Span) -> Option<TypeExpr> {
        let Expr::Match { scrutinee, arms } = m else {
            unreachable!("check_match called on a non-Match expression");
        };

        let expected = self.expected.take();
        let declared_variants = self.scrutinized(scrutinee, span)?;
        self.check_arm_list(arms, &declared_variants, span);

        // Type-check each present arm's body, in source order.
        // `declared_variants` is static context known up front (the
        // scrutinee's own type), which is what makes the old two-arm
        // "hand Err the Ok arm's context" trick generalize cleanly to N
        // arms with no incremental accumulator needed -- see
        // `check_match_arm_general`'s own doc comment.
        let mut resolved: Vec<(Span, TypeExpr)> = Vec::new();
        let mut any_failed = false;
        for arm in arms {
            let pattern_ty = arm.variant.as_ref().and_then(|n| declared_variants.iter().find(|v| &v.name == n)).and_then(|v| v.payload_ty.clone());
            let around = self.in_scope();
            self.bind_arm(arm, &declared_variants);
            self.expected = expected.clone();
            let checked = self.check_match_arm_general(&arm.body, arm.binding.as_deref(), pattern_ty.as_ref(), &declared_variants, arm.span);
            self.back_to(around);
            match checked {
                Some(ty) => resolved.push((arm.span, ty)),
                None => any_failed = true,
            }
        }
        if any_failed || resolved.is_empty() {
            return None;
        }
        self.join_arms(&resolved)
    }

    /// The variants that a `match` on `scrutinee` chooses between.
    #[inline(never)]
    fn scrutinized(&mut self, scrutinee: &Expr, span: Span) -> Option<Vec<VariantSignature>> {
        let Some(kind) = self.infer_scrutinee_kind(scrutinee, span) else {
            self.report.error(span, "E-MATCH-UNRECOGNIZED-SCRUTINEE", "'match' can only scrutinize a Result<T, E>-typed expression or a declared enum-typed expression");
            return None;
        };
        Some(kind.variants())
    }

    /// Checks a `match`'s arms apart from their bodies.
    #[inline(never)]
    fn check_arm_list(&mut self, arms: &[MatchArm], declared_variants: &[VariantSignature], span: Span) {
        // Shape-check the arm list itself -- unknown variant
        // names, a wildcard that isn't last, duplicate arms for the same
        // variant -- independent of body types.
        let mut wildcard_seen = false;
        for arm in arms {
            if wildcard_seen {
                self.report.error(arm.span, "E-MATCH-ARM-AFTER-WILDCARD", "no arms are allowed after a wildcard '_' arm");
            }
            match &arm.variant {
                None => wildcard_seen = true,
                Some(name) if !declared_variants.iter().any(|v| &v.name == name) => {
                    self.report.error(arm.span, "E-MATCH-UNKNOWN-VARIANT", format!("'{}' is not a variant of this match's scrutinee type", name));
                }
                Some(_) => {}
            }
        }
        let mut seen_names: HashSet<&String> = HashSet::new();
        for arm in arms {
            if let Some(name) = &arm.variant {
                if !seen_names.insert(name) {
                    self.report.error(arm.span, "E-MATCH-DUPLICATE-ARM", format!("variant '{}' is matched by more than one arm", name));
                }
            }
        }

        // Exhaustiveness -- every declared variant needs a named
        // arm, unless a wildcard covers whatever's missing.
        if !wildcard_seen {
            for v in declared_variants {
                if !seen_names.contains(&v.name) {
                    self.report.error(span, "E-MATCH-NON-EXHAUSTIVE", format!("match is missing an arm for variant '{}'", v.name));
                }
            }
        }
    }

    /// Unifies all resolved arm types -- generalizes the old
    /// 2-way Ok/Err equality check to N arms.
    #[inline(never)]
    fn join_arms(&mut self, resolved: &[(Span, TypeExpr)]) -> Option<TypeExpr> {
        // Two pools in the same state join at the worse error rate, so a
        // match whose arms recover at different coverages is typed by
        // the noise it can actually guarantee.
        let (_, mut joined) = resolved[0].clone();
        for (arm_span, ty) in &resolved[1..] {
            match join_arm_types(&joined, ty) {
                Some(next) => joined = next,
                None => {
                    self.report.error(*arm_span, "E-MATCH-ARM-TYPE-MISMATCH", format!(
                        "match arms produce different types: expected {}, got {}",
                        crate::docgen::render_type(&joined), crate::docgen::render_type(ty)
                    ));
                    return None;
                }
            }
        }
        Some(joined)
    }

    /// Binds the name a match arm's pattern gives its payload, of type
    /// `ty`, for as long as the arm is checked: inside the arm the name is
    /// the payload, whatever it stood for outside. A closure payload is
    /// callable and can be passed on like any other closure; its body is
    /// out of sight, so it counts as doing anything unless its type names a
    /// ceiling, which it was held to where the enum value was built. A
    /// payload with no table of values here (a strand or a sequence) only
    /// hides what the name stood for as a value, so that the name of a pool
    /// in scope can still be written after `into`.
    /// The caller puts back what the name stood for (`back_to`).
    fn bind_pattern(&mut self, name: &str, ty: &TypeExpr, span: Span) {
        let (around, earlier_copy) = (self.in_scope(), self.earlier_copy.clone());
        self.bind_param(&FnParam { name: name.to_string(), ty: ty.clone() }, span);
        if matches!(ty, TypeExpr::Strand | TypeExpr::Sequence) {
            self.pool_bindings = around.pool_bindings;
            self.hidden_pools = around.hidden_pools;
            self.strands = around.strands;
            self.sequences = around.sequences;
        }
        self.earlier_copy = earlier_copy;
    }

    /// A match arm's body is one of: the pattern variable itself (the
    /// trivial "use the unwrapped value as-is" arm), `Ok(<pattern>)`/
    /// `Err(<pattern>)` (Result-specific re-wrap) or `EnumName::Variant(
    /// <pattern>)` (the general form, for a user enum) -- re-wrapping the
    /// arm's own bound value; see below for why this is special-cased
    /// rather than routed through `check_ok_expr`/`check_err_expr`/
    /// `check_enum_construct`'s generic path -- `?` (reuses `check_try`),
    /// a Result-shaped expression (reuses `infer_result_expr` -- an arm
    /// can produce a still-wrapped `Result`, e.g. a fallback `store`), an
    /// enum-shaped expression (mirrors the Result case for user enums),
    /// or a Pool-shaped expression (reuses `infer_expr`) -- the same
    /// dispatch `check_let` already runs for a `let`'s RHS, plus the
    /// pattern-name cases a `let` doesn't need.
    ///
    /// `declared_variants` is the scrutinee's own full variant list,
    /// known statically before any arm is checked (see `check_match`).
    /// This is what the old two-arm code's "hand the Err arm the Ok
    /// arm's context" trick actually generalizes to: re-reading that
    /// code closely, `Err(reason) => Err(reason)`'s missing `Ok` type
    /// never needed the *Ok arm's own resolved value*, only the
    /// scrutinee's *declared* Ok-side type -- which is already part of
    /// `declared_variants`, with no need to thread an incremental
    /// "resolved so far" accumulator through arm checking. A general
    /// `EnumName::Variant(pattern) => EnumName::Variant(pattern)` re-wrap
    /// needs no "other side" context at all -- just its own variant's
    /// declared payload type, already known via `pattern_ty`.
    fn check_match_arm_general(
        &mut self,
        body: &Expr,
        binding: Option<&str>,
        pattern_ty: Option<&TypeExpr>,
        declared_variants: &[VariantSignature],
        span: Span,
    ) -> Option<TypeExpr> {
        // What the `let` this `match` is the value of expects, if there is
        // one. It is for this arm's body itself and not for anything in it.
        let expected = self.expected.take();
        // It is on the stack once for each `match` in an arm of another, so
        // what else an arm can be is looked at elsewhere.
        if let Some(of_pattern) = self.arm_of_its_pattern(body, binding, pattern_ty, declared_variants, expected.as_ref(), span) {
            return of_pattern;
        }
        // 4. `?`.
        if let Expr::Try(inner) = body {
            return self.check_try(inner, span);
        }
        // 5. A nested `match` -- delegates to `check_match` and accepts
        // *whatever* type it resolves to (Result-shaped, enum-shaped,
        // Pool-shaped, or already-unwrapped/bare), not just a
        // Result-shaped one. This is more general than routing through
        // `infer_result_expr`'s own nested-`Match` case (used elsewhere
        // for genuine `Result`/`?` composability), which only accepts a
        // still-wrapped `Result`: an arm whose body is itself a `match`
        // with every inner arm already unwrapped via `?` (a bare
        // `DnaFile`, say) is just as valid an arm body as one that
        // produces a still-wrapped `Result` -- exactly the same
        // "unwrapped vs. still-wrapped" choice a single arm already has.
        if let Expr::Match { .. } = body {
            self.expected = expected;
            return self.check_match(body, span);
        }
        self.arm_value(body, expected, span)
    }

    /// The type of an arm that is what its pattern binds, or that in an `Ok`, an
    /// `Err` or a variant. `None` if it is none of these.
    #[inline(never)]
    fn arm_of_its_pattern(
        &mut self,
        body: &Expr,
        binding: Option<&str>,
        pattern_ty: Option<&TypeExpr>,
        declared_variants: &[VariantSignature],
        expected: Option<&TypeExpr>,
        span: Span,
    ) -> Option<Option<TypeExpr>> {
        // 1. The pattern's own bound name, used directly.
        if let (Some(pattern), Expr::Variable(name)) = (binding, body) {
            if name == pattern {
                if pattern_ty.is_none() {
                    self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "this arm's variant has no payload to bind, but its body uses the pattern name as a value");
                }
                return Some(pattern_ty.cloned());
            }
        }
        // 2. `Ok(<pattern>)`/`Err(<pattern>)` -- Result-specific re-wrap.
        // The pattern's own name is deliberately never registered in any
        // typeck scope map (see `Expr::Match`'s doc comment in ast.rs),
        // so `check_ok_expr`/`check_err_expr`'s generic,
        // externally-resolvable-expression path can't see it.
        if let (Some(pattern), Expr::Ok(inner)) = (binding, body) {
            if matches!(inner.as_ref(), Expr::Variable(name) if name == pattern) {
                let err_ty = declared_variants.iter().find(|v| v.name == "Err").and_then(|v| v.payload_ty.clone()).unwrap_or(TypeExpr::Str);
                let Some(ok_ty) = pattern_ty.cloned() else {
                    self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "this arm's variant has no payload to bind for Ok(...) to re-wrap");
                    return Some(None);
                };
                return Some(Some(TypeExpr::Result(Box::new(ok_ty), Box::new(err_ty))));
            }
        }
        if let (Some(pattern), Expr::Err(inner)) = (binding, body) {
            if matches!(inner.as_ref(), Expr::Variable(name) if name == pattern) {
                let wanted = if let Some(TypeExpr::Result(ok, _)) = expected { Some((**ok).clone()) } else { None };
                let Some(ok_ty) = wanted.or_else(|| declared_variants.iter().find(|v| v.name == "Ok").and_then(|v| v.payload_ty.clone())) else {
                    self.report.error(span, "E-ERR-CONSTRUCTOR-AMBIGUOUS", "cannot infer Err(...)'s Ok type here -- this match's scrutinee has no declared Ok side");
                    return Some(None);
                };
                let Some(err_ty) = pattern_ty.cloned() else {
                    self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "this arm's variant has no payload to bind for Err(...) to re-wrap");
                    return Some(None);
                };
                return Some(Some(TypeExpr::Result(Box::new(ok_ty), Box::new(err_ty))));
            }
        }
        // 3. `EnumName::Variant(<pattern>)` -- the general form of (2),
        // for user enums. Needs no "other side" at all: constructing
        // `EnumName::Variant` just needs `EnumName`'s own name and this
        // variant's own declared payload type, both already known.
        if let (Some(pattern), Expr::EnumConstruct { enum_name, variant, payload: Some(inner) }) = (binding, body) {
            if matches!(inner.as_ref(), Expr::Variable(name) if name == pattern) {
                return Some(self.check_enum_construct(enum_name, variant, Some(inner.as_ref()), span));
            }
        }
        None
    }

    /// The type of an arm that is any other expression.
    #[inline(never)]
    fn arm_value(&mut self, body: &Expr, expected: Option<TypeExpr>, span: Span) -> Option<TypeExpr> {
        // A quoted path where a `File` is expected.
        if matches!(body, Expr::StringLiteral(_)) && expected == Some(TypeExpr::File) {
            return Some(TypeExpr::File);
        }
        // A pool by its name, with what is known of its error rate.
        if let Expr::Variable(name) = body {
            if let Some(pool) = self.pool_bindings.get(name) {
                return Some(TypeExpr::Pool(pool.as_type()));
            }
        }
        // 6. Result-shaped body.
        if let (Expr::Ok(inner), Some(_)) = (body, &expected) {
            return self.check_ok_expr(inner, expected.as_ref(), span).map(|(ok, err)| TypeExpr::Result(Box::new(ok), Box::new(err)));
        }
        if let (Expr::Err(inner), Some(_)) = (body, &expected) {
            return self.check_err_expr(inner, expected.as_ref(), span).map(|(ok, err)| TypeExpr::Result(Box::new(ok), Box::new(err)));
        }
        if let Some((ok, err)) = self.infer_result_expr(body, span) {
            return Some(TypeExpr::Result(Box::new(ok), Box::new(err)));
        }
        // 7. Enum-shaped body -- new, mirrors (6) for user enums.
        if let Expr::EnumConstruct { enum_name, variant, payload } = body {
            if let Some(ty) = self.check_enum_construct(enum_name, variant, payload.as_deref(), span) {
                return Some(ty);
            }
            return None;
        }
        // 8. Ordinary values. Pattern variables were handled in
        // (1); this admits literals, outer bindings, and scalar-returning
        // calls through the same value inference used by constructors.
        if matches!(body, Expr::StringLiteral(_) | Expr::Variable(_) | Expr::FunctionCall { .. }) {
            if let Some(value_ty) = self.infer_value_type(body, span) {
                return Some(value_ty);
            }
        }
        // `retrieve` prints what it finds and gives nothing.
        if matches!(body, Expr::RetrieveExpr(_)) {
            return Some(TypeExpr::Void);
        }
        // 9. Pool-producing intrinsic expressions (simulate,
        // synthesize, sequence). Function calls and bound pool variables
        // already resolved through the general value path above.
        if let Some(pool_ty) = self.infer_expr(body, span) {
            return Some(TypeExpr::Pool(pool_ty.as_type()));
        }
        self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "match arm's body must be a scalar value, the pattern's own bound name, a re-wrapped construction of its own variant, a nested match, a Result-shaped expression, an enum-shaped expression, or a Pool-shaped expression");
        None
    }

    /// `EnumName::Variant(<expr>)`/`EnumName::Variant`'s validity (Step
    /// 14) -- looks up the enum (`E-ENUM-CONSTRUCT-UNKNOWN-ENUM` if not
    /// declared), the variant (`E-ENUM-CONSTRUCT-UNKNOWN-VARIANT` if the
    /// enum has no such variant), then checks payload-presence and (if
    /// present) payload-type agreement against the variant's declaration
    /// (`E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH` covers all three failure
    /// shapes: missing a required payload, an unexpected payload on a
    /// unit variant, or a payload of the wrong type).
    fn check_enum_construct(&mut self, enum_name: &str, variant: &str, payload: Option<&Expr>, span: Span) -> Option<TypeExpr> {
        let Some(decl) = self.enums.get(enum_name).cloned() else {
            self.report.error(span, "E-ENUM-CONSTRUCT-UNKNOWN-ENUM", format!("enum '{}' is not declared", enum_name));
            return None;
        };
        let Some(variant_decl) = decl.variants.iter().find(|v| v.name == variant) else {
            self.report.error(span, "E-ENUM-CONSTRUCT-UNKNOWN-VARIANT", format!("'{}' is not a variant of enum '{}'", variant, enum_name));
            return None;
        };
        let complaints = self.report.diagnostics.len();
        match (&variant_decl.payload, payload) {
            (None, None) => Some(TypeExpr::Enum(enum_name.to_string())),
            (None, Some(_)) => {
                self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("'{}::{}' is a unit variant and takes no payload", enum_name, variant));
                None
            }
            (Some(_), None) => {
                self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("'{}::{}' requires a payload", enum_name, variant));
                None
            }
            // A closure payload is checked like a closure argument to a
            // `Fn` parameter: its signature must match (and `effects::check`
            // holds it to a ceiling on the payload type). Whatever
            // that reports, the value is still of this enum, so a later
            // `match` on it is not reported a second time.
            (Some(TypeExpr::Fn(params, ret, _)), Some(payload_expr)) => {
                self.check_fn_typed_arg(params, ret, payload_expr, &format!("{enum_name}::{variant}"), &HashMap::new(), span);
                Some(TypeExpr::Enum(enum_name.to_string()))
            }
            (Some(expected_ty), Some(payload_expr)) => {
                let ty = self.infer_payload_type(payload_expr, Some(expected_ty), span);
                self.is_payload(&format!("{enum_name}::{variant}"), expected_ty, payload_expr, ty, complaints, span).then(|| TypeExpr::Enum(enum_name.to_string()))
            }
        }
    }

    /// Whether `ty`, that of `payload`, is what the variant `of` takes.
    #[inline(never)]
    fn is_payload(&mut self, of: &str, expected_ty: &TypeExpr, payload: &Expr, ty: Option<TypeExpr>, complaints: usize, span: Span) -> bool {
        match ty {
            Some(ref ty) if same_but_rates(expected_ty, ty) => {
                if let (TypeExpr::Pool(expected), TypeExpr::Pool(given)) = (expected_ty, ty) {
                    self.check_argument_rate(expected, given.error_rate_percent, &format!("what '{of}' carries"), span);
                }
                true
            }
            ty => {
                self.wrong_payload(&format!("'{of}'"), expected_ty, payload, ty, complaints, span);
                false
            }
        }
    }

    /// Complains of what goes into the variant `of`, which is of the type `ty`,
    /// if it has one. `complaints` is how many there were before it was looked
    /// at.
    #[cold]
    #[inline(never)]
    fn wrong_payload(&mut self, of: &str, expected: &TypeExpr, payload: &Expr, ty: Option<TypeExpr>, complaints: usize, span: Span) {
        let expects = format!("{of} expects a payload of type {}", crate::docgen::render_type(expected));
        match ty {
            // The name of a declared pool was no value to 1.0, and nothing was
            // made of one.
            Some(ty) if matches!(payload, Expr::Variable(name) if !self.hidden_pools.contains_key(name) && !self.pool_bindings.contains_key(name) && self.pools.contains_key(name)) => {
                self.report.warning(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("{expects}, got {}; nothing is made of it", crate::docgen::render_type(&ty)));
            }
            Some(ty) => self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("{expects}, got {}", crate::docgen::render_type(&ty))),
            None if matches!(payload, Expr::Closure { .. }) => self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("{expects}, got a closure")),
            // Dropped without a word in 1.0, with whatever it was to be bound
            // to.
            None if self.report.diagnostics.len() == complaints => {
                let what = match payload {
                    Expr::Variable(name) if self.pools.contains_key(name) => format!("'{name}' is a pool"),
                    Expr::Variable(name) if self.strands.get(name).is_some() => format!("'{name}' is a strand"),
                    Expr::Variable(name) if self.sequences.contains_key(name) => format!("'{name}' is a sequence"),
                    Expr::Variable(name) => self.undeclared_name(name),
                    _ => "this has no value".to_string(),
                };
                self.report.warning(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!("{expects}, but {what}; nothing is made of it"));
            }
            None => {}
        }
    }

    /// The type of what goes into an `Ok(...)` or an enum's variant. A quoted
    /// path is a `File` where one is expected, as it is for a `let` or a
    /// parameter, and a `Str` anywhere else. A recovered pool is a `Recovery`
    /// where one is expected, as it is for a parameter.
    fn infer_payload_type(&mut self, expr: &Expr, expected: Option<&TypeExpr>, span: Span) -> Option<TypeExpr> {
        // One in another, however many: past what only the others need.
        let plain = match expr {
            Expr::EnumConstruct { .. } => !matches!(expected, Some(TypeExpr::Fn(..) | TypeExpr::Recovery)),
            Expr::Ok(_) | Expr::Err(_) => !matches!(expected, Some(TypeExpr::Fn(..) | TypeExpr::Recovery | TypeExpr::Result(..))),
            _ => false,
        };
        if plain {
            return self.infer_value_type(expr, span);
        }
        self.infer_payload_as(expr, expected, span)
    }

    #[inline(never)]
    fn infer_payload_as(&mut self, expr: &Expr, expected: Option<&TypeExpr>, span: Span) -> Option<TypeExpr> {
        if matches!(expr, Expr::StringLiteral(_)) && expected == Some(&TypeExpr::File) {
            return Some(TypeExpr::File);
        }
        let result = |(ok, err)| TypeExpr::Result(Box::new(ok), Box::new(err));
        match (expr, expected) {
            // The name of a pool stands for the pool. One that is not declared
            // is for the caller to complain of, as it is under any other type.
            (Expr::Variable(name), Some(TypeExpr::Pool(_))) if self.hidden_pools.contains_key(name) || !self.pool_bindings.contains_key(name) && !self.pools.contains_key(name) => self.infer_value_type(expr, span),
            (Expr::Variable(_), Some(TypeExpr::Pool(_))) => self.infer_pool_argument(expr, span).map(|pool| TypeExpr::Pool(pool.as_type())),
            // A closure is of the type that is expected if it takes and gives
            // back the same. What it may do is `effects::check`'s to look at,
            // which holds it to a ceiling there.
            (_, Some(expected @ TypeExpr::Fn(params, returns, _))) => {
                let ty = self.closure_or_value_type(expr, span)?;
                let fits = matches!(&ty, TypeExpr::Fn(p, r, _) if p == params && r == returns);
                Some(if fits { expected.clone() } else { ty })
            }
            (Expr::Ok(inner), Some(TypeExpr::Result(..))) => self.check_ok_expr(inner, expected, span).map(result),
            (Expr::Err(inner), Some(TypeExpr::Result(..))) => self.check_err_expr(inner, expected, span).map(result),
            (Expr::Match { .. }, Some(_)) => {
                self.expected = expected.cloned();
                self.check_match(expr, span)
            }
            // It prints what it finds and gives nothing.
            (Expr::RetrieveExpr(_), Some(TypeExpr::Void)) => Some(TypeExpr::Void),
            (_, Some(expected @ TypeExpr::Recovery)) => {
                let ty = self.infer_value_type(expr, span)?;
                Some(if stands_for_recovery(expected, &ty) { TypeExpr::Recovery } else { ty })
            }
            _ => self.infer_value_type(expr, span),
        }
    }

    /// The type of what `call` gives, a call of a function declared to return
    /// `declared`: that, for this call's profiles.
    fn type_given(&mut self, call: &Expr, declared: TypeExpr, span: Span) -> TypeExpr {
        self.call_gave = None;
        let _ = self.infer_expr(call, span);
        self.call_gave.take().unwrap_or(declared)
    }

    /// The type of `expr` where a closure is expected: a literal, a name for
    /// one, or what a call, a `?` or a `match` gives.
    fn closure_or_value_type(&mut self, expr: &Expr, span: Span) -> Option<TypeExpr> {
        match expr {
            // Of a generic closure only the signature is compared: its own
            // type parameters are the same if their names are.
            Expr::Closure { params, return_type, .. } => Some(closure_type(params, return_type)),
            Expr::Variable(name) => match self.closures.get(name) {
                Some((_, params, returns)) => Some(TypeExpr::Fn(params.clone(), Box::new(returns.clone()), None)),
                None => self.infer_value_type(expr, span),
            },
            _ => self.infer_value_type(expr, span),
        }
    }

    /// Infers a value type for constructors and match arms: scalar
    /// strings, a bare bound variable, `?`, a validated function/closure
    /// call, a nested match, or a Result/enum/Pool-shaped expression.
    fn infer_value_type(&mut self, expr: &Expr, span: Span) -> Option<TypeExpr> {
        match expr {
            Expr::Match { .. } => self.check_match(expr, span),
            Expr::EnumConstruct { enum_name, variant, payload } => self.check_enum_construct(enum_name, variant, payload.as_deref(), span),
            Expr::Ok(_) | Expr::Err(_) => self.infer_wrapped(expr, span),
            _ => self.infer_plain_value(expr, span),
        }
    }

    #[inline(never)]
    fn infer_wrapped(&mut self, expr: &Expr, span: Span) -> Option<TypeExpr> {
        let made = match expr {
            Expr::Ok(inner) => self.check_ok_expr(inner, None, span),
            Expr::Err(inner) => self.check_err_expr(inner, None, span),
            _ => None,
        };
        match made {
            Some((ok, err)) => Some(TypeExpr::Result(Box::new(ok), Box::new(err))),
            None => self.infer_expr(expr, span).map(|pool| TypeExpr::Pool(pool.as_type())),
        }
    }

    #[inline(never)]
    fn infer_plain_value(&mut self, expr: &Expr, span: Span) -> Option<TypeExpr> {
        if matches!(expr, Expr::StringLiteral(_)) {
            return Some(TypeExpr::Str);
        }
        if let Expr::Try(inner) = expr {
            return self.check_try(inner, span);
        }
        // A bare variable is looked up directly against `self.bindings`
        // (every `let`'s own declared annotation, regardless of shape --
        // see its own doc comment) rather than falling through to
        // `infer_result_expr`/`infer_expr` below: those two report a
        // real diagnostic (`E-VARIABLE-UNDECLARED`) when a name isn't
        // Pool-shaped, which is correct when Pool-shaped-ness is actually
        // expected, but wrong here where a `DnaFile`/`File`/`Str`-typed
        // variable (neither Pool- nor Result-shaped) is equally valid.
        if let Expr::Variable(name) = expr {
            // With what is known of a pool's error rate, or a `Result`'s.
            if let Some(pool) = self.pool_bindings.get(name) {
                return Some(TypeExpr::Pool(pool.as_type()));
            }
            if let Some((ok, err)) = self.result_bindings.get(name) {
                return Some(TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone())));
            }
            return self.bindings.get(name).map(|b| b.annotation.clone());
        }
        if let Some((ok, err)) = self.infer_result_expr(expr, span) {
            return Some(TypeExpr::Result(Box::new(ok), Box::new(err)));
        }
        if let Expr::FunctionCall { name, args, .. } = expr {
            return self.called_value_type(expr, name, args, span);
        }
        if let Some(pool_ty) = self.infer_expr(expr, span) {
            return Some(TypeExpr::Pool(pool_ty.as_type()));
        }
        None
    }

    #[inline(never)]
    fn called_value_type(&mut self, expr: &Expr, name: &str, args: &[Expr], span: Span) -> Option<TypeExpr> {
        if let Some((type_params, params, return_type)) = self.closure_called(name).cloned() {
            return self.check_closure_call_args(name, &type_params, &params, &return_type, args, span);
        }
        let return_type = self.lookup_function(name).map(|function| function.return_type.clone());
        self.call_gave = None;
        let inferred_pool = self.infer_expr(expr, span);
        let return_type = self.call_gave.take().or(return_type);
        // `consensus_vote`'s table entry carries a placeholder return
        // type (see `stdlib::consensus_vote_decl`); its real result is
        // the recovered pool `infer_expr` just computed.
        if name == "consensus_vote" {
            if let Some(pool_ty) = inferred_pool {
                return Some(TypeExpr::Pool(pool_ty.as_type()));
            }
        }
        match (return_type, inferred_pool) {
            (Some(TypeExpr::Pool(_)), Some(pool_ty)) => Some(TypeExpr::Pool(pool_ty.as_type())),
            (Some(return_type), _) => Some(return_type),
            (None, _) => None,
        }
    }

    /// `Ok(<expr>)`'s validity: `<expr>`'s own type becomes the `Ok`
    /// side (via `infer_value_type`); the `Err` side is that of `expected`,
    /// the `Result` the caller has from context (a `let`'s annotation), or
    /// defaults to `Str` -- the only error type anywhere in the language
    /// -- when it doesn't (`infer_result_expr`'s own generic path).
    fn check_ok_expr(&mut self, inner: &Expr, expected: Option<&TypeExpr>, span: Span) -> Option<(TypeExpr, TypeExpr)> {
        let (expected_ok, expected_err) = if let Some(TypeExpr::Result(ok, err)) = expected { (Some(ok.as_ref()), Some(err.as_ref())) } else { (None, None) };
        let Some(ok_ty) = self.infer_payload_type(inner, expected_ok, span) else {
            self.report.error(span, "E-OK-CONSTRUCTOR-INVALID", "Ok(...)'s payload must be a typed NucleScript value expression");
            return None;
        };
        Some((ok_ty, expected_err.cloned().unwrap_or(TypeExpr::Str)))
    }

    /// `Err(<expr>)`'s validity: `<expr>` must resolve to `Str`. The `Ok`
    /// side has no sensible default and must come from `expected`, a `Result`
    /// (context) -- `E-ERR-CONSTRUCTOR-AMBIGUOUS` if there isn't any.
    fn check_err_expr(&mut self, inner: &Expr, expected: Option<&TypeExpr>, span: Span) -> Option<(TypeExpr, TypeExpr)> {
        let expected_ok = if let Some(TypeExpr::Result(ok, _)) = expected { Some(ok.as_ref()) } else { None };
        if self.infer_value_type(inner, span) != Some(TypeExpr::Str) {
            self.report.error(span, "E-ERR-CONSTRUCTOR-INVALID", "Err(...)'s payload must be a Str value");
            return None;
        }
        let Some(ok_ty) = expected_ok.cloned() else {
            self.report.error(span, "E-ERR-CONSTRUCTOR-AMBIGUOUS", "cannot infer Err(...)'s Ok type from context -- annotate the enclosing let binding's Result<T, E>, or use it as the tail of a Result-returning function/closure");
            return None;
        };
        Some((ok_ty, TypeExpr::Str))
    }

    /// Checks the body of `fn(params) -> return_type { body }` and returns it
    /// resolved -- see `Expr::Closure`'s doc comment in ast.rs for the
    /// capture rationale. Deliberately its own small validation block rather
    /// than sharing `check_function`'s return-type-validation verbatim -- see
    /// this project's stated preference for additive changes over
    /// invasive refactors of already-well-tested code.
    /// Type parameters (`fn<T, U>(...)`) need no special handling here: a
    /// `Pool<T>`-typed parameter's
    /// `PoolState::Var` already flows through `pool_bindings` completely
    /// generically (confirmed for named functions when generics first
    /// shipped), so the only place they actually matter is at
    /// the *call site* (`check_closure_call_args`), which needs the
    /// declared list to check every one was actually resolved -- the
    /// same reason `FunctionDecl::type_params` exists.
    #[inline(never)]
    fn check_closure_body(&mut self, params: &[FnParam], return_type: &TypeExpr, body: Vec<Declaration>, span: Span) -> Vec<Declaration> {
        let mut closure_checker = self.closure_checker(params, return_type, span);
        let body = closure_checker.check_block(body);
        self.check_what_a_closure_gives(return_type, &body, closure_checker, span);
        body
    }

    /// Checks what is written of a closure apart from its body, and gives the
    /// checker for that.
    #[inline(never)]
    fn closure_checker(&mut self, params: &[FnParam], return_type: &TypeExpr, span: Span) -> Box<TypeChecker> {
        let mut param_names = HashSet::new();
        for param in params {
            if !param_names.insert(&param.name) {
                self.report.error(span, "E-PARAM-DUPLICATE", format!("duplicate parameter name '{}' in this closure", param.name));
            }
        }

        for ty in params.iter().map(|param| &param.ty).chain([return_type]) {
            self.check_type_names(ty, span);
        }

        // Capture: the closure's own checker starts as a full snapshot of
        // everything already in scope at this literal's own position --
        // params, `let` bindings of any shape, and other already-defined
        // closures.
        let mut closure_checker = Box::new(self.closure_body_checker());
        // Set from the CLOSURE's own return type, not inherited from the
        // outer scope's `self.enclosing_result_return` -- a `?` inside
        // this closure's body validates against this closure's own
        // signature, exactly like `check_function` sets it from `func`'s
        // own return type regardless of any caller's context.
        if let TypeExpr::Result(ok, err) = return_type {
            closure_checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
        }

        for param in params {
            closure_checker.bind_param(param, span);
            closure_checker.any_profile |= matches!(&param.ty, TypeExpr::Pool(PoolType { state: PoolState::Var(_), .. }));
        }

        closure_checker
    }

    /// Holds what a closure's body, which `closure_checker` has been through,
    /// gives back to the type the closure says.
    #[inline(never)]
    fn check_what_a_closure_gives(&mut self, return_type: &TypeExpr, desugared_body: &[Declaration], mut closure_checker: Box<TypeChecker>, span: Span) {
        let tail_is_wrong = closure_checker.tail_is_wrong(desugared_body);
        self.report.diagnostics.append(&mut closure_checker.report.diagnostics);

        // Mirrors `check_function`'s return validation, including the
        // "unwrapped tail auto-wraps at the boundary" rule for Result.
        let ok = match return_type {
            TypeExpr::Result(expected_ok, expected_err) => match ends_in(desugared_body) {
                Some(last_binding)
                    if matches!(last_binding.expr, Expr::Try(_))
                        || (matches!(last_binding.expr, Expr::Match { .. }) && !matches!(last_binding.annotation, TypeExpr::Result(_, _))) =>
                {
                    same_but_rates(expected_ok, &last_binding.annotation)
                }
                Some(last_binding) => closure_checker
                    .result_bindings
                    .get(&last_binding.name)
                    .is_some_and(|(ok, err)| same_but_rates(expected_ok, ok) && same_but_rates(expected_err, err)),
                None => false,
            },
            TypeExpr::Pool(expected) => ends_in(desugared_body)
                .and_then(|last_binding| closure_checker.pool_bindings.get(&last_binding.name))
                .is_some_and(|actual| actual.state == expected.state),
            TypeExpr::Void => true,
            expected => closure_checker.given_back(desugared_body).is_some_and(|(actual, _)| actual == Some(expected)),
        };

        self.check_rate_given_back(return_type, &closure_checker, desugared_body, "this closure");
        if !ok && !tail_is_wrong {
            self.report.error(span, "E-CLOSURE-RETURN-TYPE-MISMATCH", format!(
                "this closure is declared to return {} but its body does not produce that",
                crate::docgen::render_type(return_type)
            ));
        }
    }

    /// Validates a call's arguments against a closure's own `(param_types,
    /// return_type)` signature -- arity via the same `E-FUNCTION-ARITY` a
    /// named function call already uses, each `Pool<...>`-typed
    /// parameter's argument via the same `E-ARG-TYPE-MISMATCH`, and each
    /// `Fn(...)`-typed parameter's argument via `check_fn_typed_arg`. No
    /// generics (closures are never generic) and no `consensus_vote`-
    /// style intrinsic recognition -- both are named-function-only
    /// concerns. Non-`Pool`/`Fn` parameter types aren't validated here,
    /// the same honest, pre-existing gap the named-function arg-checking
    /// loop above already has for its own non-`Pool`/`Fn` parameters.
    /// Validates a call's arguments against a closure's own signature --
    /// arity via the same `E-FUNCTION-ARITY` a named function call
    /// already uses, each `Pool<...>`-typed parameter's argument via the
    /// *same unification* `infer_expr`'s named-function `FunctionCall`
    /// arm already does (a `PoolState::Var` unifies against the
    /// argument's real concrete state, rather than a flat equality check
    /// -- needed now that a closure can itself be generic, `fn<T>(...)`),
    /// and each `Fn(...)`-typed parameter's argument via
    /// `check_fn_typed_arg`. No `consensus_vote`-style intrinsic
    /// recognition (a named-function-only concern). Returns the
    /// closure's return type with every resolved `PoolState::Var`
    /// substituted in (via the existing `substitute_pool_state` helper
    /// generics already built) -- `None` on an arity mismatch or an
    /// unresolved type parameter (`E-TYPE-PARAM-UNRESOLVED`).
    fn check_closure_call_args(&mut self, name: &str, type_params: &[String], param_types: &[TypeExpr], return_type: &TypeExpr, args: &[Expr], span: Span) -> Option<TypeExpr> {
        if param_types.len() != args.len() {
            self.report.error(span, "E-FUNCTION-ARITY", format!(
                "'{}' expects {} arguments, but {} were provided",
                name, param_types.len(), args.len()
            ));
            return None;
        }
        let mut substitution: HashMap<String, PoolState> = HashMap::new();
        // The pools among the arguments, by position.
        let mut passed: Vec<Option<ProbPoolType>> = Vec::new();
        let mut closures = Vec::new();
        for (expected, arg) in param_types.iter().zip(args.iter()) {
            match expected {
                TypeExpr::Pool(expected_pool) => {
                    let before = self.report.diagnostics.len();
                    let Some(inferred_arg) = self.infer_pool_passed(arg, expected_pool, &format!("an argument for '{name}'"), span) else {
                        if !self.report.has_errors_since(before) {
                            self.report.error(span, "E-ARG-TYPE-INVALID", format!("an argument for '{}' must be a Pool type", name));
                        }
                        continue;
                    };
                    match &expected_pool.state {
                        PoolState::Var(t) => match substitution.get(t) {
                            Some(bound) if *bound != inferred_arg.state => {
                                self.report.error(span, "E-TYPE-PARAM-CONFLICT", format!(
                                    "type parameter '{}' was already resolved to Pool<{}> by an earlier argument, but an argument for '{}' implies Pool<{}>",
                                    t, bound, name, inferred_arg.state
                                ));
                            }
                            Some(_) => {}
                            None => {
                                substitution.insert(t.clone(), inferred_arg.state.clone());
                            }
                        },
                        _ => {
                            if expected_pool.state != inferred_arg.state {
                                self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                                    "an argument for '{}' expects Pool<{}>, but got Pool<{}>",
                                    name, expected_pool.state, inferred_arg.state
                                ));
                                continue;
                            }
                        }
                    }
                    self.check_argument_rate(expected_pool, inferred_arg.error_rate_percent, &format!("an argument for '{name}'"), span);
                    passed.push(Some(inferred_arg));
                    continue;
                }
                TypeExpr::Fn(expected_params, expected_return, _) => {
                    closures.push((expected_params, expected_return, arg));
                }
                TypeExpr::Void => self.check_void_argument(arg, name, false, span),
                _ => self.check_value_argument(expected, arg, name, span),
            }
            passed.push(None);
        }
        // Now that the pools among them have said what each type parameter is.
        let mut in_1_0 = true;
        for (expected_params, expected_return, arg) in closures {
            in_1_0 &= self.check_fn_typed_arg(expected_params, expected_return, arg, name, &substitution, span);
        }
        for t in type_params {
            if !substitution.contains_key(t) {
                self.report.error(span, "E-TYPE-PARAM-UNRESOLVED", format!(
                    "type parameter '{}' of closure '{}' could not be resolved from any argument",
                    t, name
                ));
                return None;
            }
        }
        if !type_params.is_empty() {
            if let Some(closure) = self.generic_closures.get(name).cloned() {
                let mut scope = closure.scope.clone();
                scope.generic_closures.insert(name, closure.clone());
                self.check_instantiation(scope, &format!("closure {}", closure.number), &closure.decl, &substitution, in_1_0, span);
            }
        }
        let returns = substitute(return_type, &substitution);
        if given_pool(&returns).is_none() {
            return Some(returns);
        }
        let Some(closure) = self.closure_bodies.get(name).cloned() else {
            // Only its type is known, and nothing holds the closure to the
            // rate in there. A pool straight from an instrument has that of
            // its profile, whatever the type says.
            return Some(with_given_pool(returns, |pool| ProbPoolType::of_type(&PoolType { state: pool.state.clone(), error_rate_percent: None }).as_type()));
        };
        let passed = closure.decl.params.iter().zip(passed).filter_map(|(param, pool)| Some((param.name.clone(), pool?))).collect();
        Some(self.returned_type(&closure_body(name, &closure), returns, passed, span))
    }

    /// A rate that is not known where a type gives one.
    fn unknown_rate(&mut self, span: Span, message: String) {
        if !self.any_profile {
            self.report.warning(span, "E-RATE-UNKNOWN", message);
        }
    }

    /// Complains if a pool with more errors than a parameter's type says goes
    /// into it. Fewer are fine: what the body does with the rate it was
    /// promised only gets better.
    fn check_argument_rate(&mut self, expected: &PoolType, given: Option<f64>, what: &str, span: Span) {
        let Some(limit) = expected.error_rate_percent else { return };
        match given {
            Some(rate) if rate <= limit + RATE_TOLERANCE_PERCENT => {}
            Some(rate) => self.report.warning(span, "E-ARG-RATE-MISMATCH", format!(
                "{what} may have {}% error, but this pool has {}%; what is decided by the rate there is decided for a better pool than this", percent(limit), percent(rate)
            )),
            None => self.unknown_rate(span, format!("{what} may have {}% error, but the error rate of this pool is not known", percent(limit))),
        }
    }

    /// What a call gives back, `returns` being its declared type for this call.
    /// An error rate that leaves out is the one the body comes to with the
    /// pools passed to it, and one it gives is only believed if the body stays
    /// within it.
    fn returned_type(&mut self, body: &Body, returns: TypeExpr, passed: HashMap<String, ProbPoolType>, span: Span) -> TypeExpr {
        let Some(declared) = given_pool(&returns).cloned() else { return returns };
        let nominal = ProbPoolType::of_type(&PoolType { state: declared.state.clone(), error_rate_percent: None }).error_rate_percent;
        if body.decl.body.is_empty() || (declared.error_rate_percent.is_none() && nominal.is_some()) {
            return with_given_pool(returns, |pool| ProbPoolType::of_type(pool).as_type());
        }
        let given = self.rate_given_back(body, &passed);
        let error_rate_percent = match (declared.error_rate_percent, given) {
            (None, given) => given,
            (Some(limit), Some(rate)) if rate > limit + RATE_TOLERANCE_PERCENT => {
                // Where it is so for any pool, the function was complained of.
                let of_types = body.decl.params.iter().filter_map(|param| if let TypeExpr::Pool(ty) = &param.ty { Some((param.name.clone(), ProbPoolType::of_type(ty))) } else { None });
                if self.rate_given_back(body, &of_types.collect()).is_none_or(|own| own <= limit + RATE_TOLERANCE_PERCENT) {
                    self.report.warning(span, "E-RETURN-RATE-MISMATCH", format!(
                        "'{}' is declared to return at most {}% error, but gives back {}% for the pools passed to it here", body.decl.name, percent(limit), percent(rate)
                    ));
                }
                Some(rate)
            }
            (Some(limit), None) => {
                self.unknown_rate(span, format!(
                    "'{}' is declared to return at most {}% error, which cannot be checked for the pools passed to it here", body.decl.name, percent(limit)
                ));
                Some(limit)
            }
            (Some(limit), Some(_)) => Some(limit),
        };
        with_given_pool(returns, |pool| PoolType { state: pool.state.clone(), error_rate_percent })
    }

    #[inline(never)]
    fn function_body(&self, func: &Rc<FunctionDecl>) -> Body {
        let scope = Box::new(self.function_body_checker(self.declared_with.get(&func.name).cloned().unwrap_or_else(|| self.constants())));
        Body { place: format!("fn {} {}:{}", func.name, func.span.line, func.span.column), decl: func.clone(), scope }
    }

    /// The error rate of the pool a body ends on, by itself or in a `Result`,
    /// given these pools for its parameters. `None` if that is not known.
    ///
    /// The body is worked out twice: first as declared, which is how the
    /// program that runs chooses the branches of its `if`s, and then what is
    /// left of it with the pools given.
    fn rate_given_back(&mut self, called: &Body, passed: &HashMap<String, ProbPoolType>) -> Option<f64> {
        let Body { place, decl, .. } = called;
        let mut key: Vec<String> = passed.iter().map(|(name, pool)| format!("{name} {} {:?}", pool.state, pool.error_rate_percent)).collect();
        key.sort();
        let key = format!("{place} {}", key.join(", "));
        let known = self.rates.borrow_mut().followed.known(&key);
        if let Some(known) = known {
            return known;
        }
        if self.rates.borrow().within.contains(place) {
            // A call to itself on the way: it gives back what it says.
            return given_pool(&decl.return_type).and_then(|pool| pool.error_rate_percent);
        }
        let entered = self.rates.borrow_mut().followed.enter(&decl.body)?;
        self.rates.borrow_mut().within.push(place.clone());
        let known_body = self.rates.borrow().bodies.get(place).cloned();
        let body = known_body.unwrap_or_else(|| {
            let body = Rc::new(called.checker(&self.rates).check_block(decl.body.clone()));
            self.rates.borrow_mut().bodies.insert(place.clone(), body.clone());
            body
        });
        let mut with_these = called.checker(&self.rates);
        for (name, pool) in passed {
            with_these.pool_bindings.insert(name, pool.clone());
        }
        let ends = with_these.check_block((*body).clone());
        let rate = with_these.pool_at_the_end(&ends).and_then(|(pool, _)| pool.error_rate_percent);
        let mut rates = self.rates.borrow_mut();
        rates.within.pop();
        rates.followed.leave(key, rate, entered);
        rate
    }

    /// The type of what a body this checker has been through gives back, unless
    /// its `let` does not hold what it says, and where that is written. A body
    /// without a `let` gives back the last strand or sequence it declares, which
    /// exists only for the checker.
    fn given_back<'a>(&self, body: &'a [Declaration]) -> Option<(Option<&'a TypeExpr>, Span)> {
        if let Some(last) = names::given_back(body).first() {
            return Some((Some(&last.annotation).filter(|_| self.binds(last)), last.span));
        }
        body.iter().rev().find_map(|declaration| match declaration {
            Declaration::Sequence(sequence) => Some((Some(&TypeExpr::Sequence), sequence.span)),
            Declaration::Strand(strand) => Some((Some(&TypeExpr::Strand), strand.span)),
            _ => None,
        })
    }

    /// Whether the last `let` of a body this checker has been through has an
    /// error of its own.
    fn tail_is_wrong(&self, body: &[Declaration]) -> bool {
        let Some(last) = ends_in(body) else { return false };
        self.report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error && is_within(d.span, last.span))
    }

    /// The pool the last `let` of a body this checker has been through holds,
    /// by itself or in a `Result`, and where that `let` is.
    fn pool_at_the_end(&self, body: &[Declaration]) -> Option<(PoolType, Span)> {
        let last = ends_in(body)?;
        let pool = match (self.pool_bindings.get(&last.name), self.result_bindings.get(&last.name)) {
            (Some(pool), _) => pool.as_type(),
            (None, Some((TypeExpr::Pool(pool), _))) => pool.clone(),
            _ => return None,
        };
        Some((pool, last.span))
    }

    /// Complains of a body, which `checker` has been through, that gives back
    /// more errors than its type says. Where the rate is not known here, each
    /// call is held to it (`returned_type`).
    fn check_rate_given_back(&mut self, returns: &TypeExpr, checker: &TypeChecker, body: &[Declaration], what: &str) {
        let Some(PoolType { state, error_rate_percent: Some(limit) }) = given_pool(returns) else { return };
        let Some((PoolType { state: ends_on, error_rate_percent: Some(rate) }, span)) = checker.pool_at_the_end(body) else { return };
        if *state == ends_on && rate > limit + RATE_TOLERANCE_PERCENT {
            self.report.warning(span, "E-RETURN-RATE-MISMATCH", format!(
                "{what} is declared to return at most {}% error, but its body gives back {}%; calls go by its body", percent(*limit), percent(rate)
            ));
        }
    }

    /// The pool type of an argument passed to a `Pool<...>` parameter: a
    /// probabilistic pool expression as before, or the name of a declared
    /// `pool`, which stands for that pool at its profile's nominal error
    /// rate. That is what lets a function such as `fn archive(target:
    /// Pool<Illumina>, ...)` be called with a real pool, and its body's
    /// `store ... into target` reach that pool at run time.
    fn infer_pool_argument(&mut self, arg: &Expr, span: Span) -> Option<ProbPoolType> {
        if let Expr::Variable(name) = arg {
            if !self.pool_bindings.contains_key(name) {
                if let Some(pool) = self.pools.get(name) {
                    return Some(ProbPoolType::new(PoolState::Profile(pool.profile), profile_error_rate_percent(pool.profile)));
                }
            }
        }
        self.infer_expr(arg, span)
    }

    /// The pool type of `arg`, which goes to a parameter that is a pool:
    /// `place` says which. A parameter around it may have taken the name of a
    /// pool. If that is a `Void`, it is the pool it was given that goes on, and
    /// whether that is one as `expected` is for the plan to say (`voids`).
    fn infer_pool_passed(&mut self, arg: &Expr, expected: &PoolType, place: &str, span: Span) -> Option<ProbPoolType> {
        let Expr::Variable(name) = arg else { return self.infer_pool_argument(arg, span) };
        if self.pool_bindings.contains_key(name) || self.pools.contains_key(name) && !self.hidden_pools.contains_key(name) {
            return self.infer_pool_argument(arg, span);
        }
        if let Some(pool) = self.known_pool(name).filter(|pool| can_be(&pool.state, &expected.state)) {
            return Some(pool.clone());
        }
        // 1.0 took it for the pool of its name, and refused any other.
        let hidden = self.hidden_pools.get(name).filter(|hidden| self.is_void(name) && can_be(&hidden.pool.state, &expected.state)).cloned();
        let Some(HiddenPool { pool, .. }) = hidden else {
            // Nothing in sight has the name.
            let Some(ty) = self.argument_type(arg, span) else { return self.infer_pool_argument(arg, span) };
            self.report.error(span, "E-ARG-TYPE-MISMATCH", format!("{place} expects Pool<{}>, but '{}' is a {} here", expected.state, names::first_name(name), crate::docgen::render_type(&ty)));
            return None;
        };
        Some(self.void_as_pool(name, format!("{place} expects"), pool, false, span))
    }

    /// Notes that the `Void` called `name` goes on as a pool like `pool`. Its
    /// error rate is known if it is that of a profile.
    fn void_as_pool(&mut self, name: &str, by: String, pool: ProbPoolType, reads: bool, span: Span) -> ProbPoolType {
        let of = Use { span, name: names::first_name(name).to_string(), role: Role::Value };
        self.voids.borrow_mut().taken.push(Taken { of, by, state: pool.state.clone(), reads });
        let error_rate_percent = pool.error_rate_percent.filter(|_| matches!(pool.state, PoolState::Profile(_)));
        ProbPoolType { error_rate_percent, ..pool }
    }

    /// Checks an ordinary (non-Pool, non-Fn) call argument against its
    /// declared parameter type. String literals are contextually valid
    /// `File` arguments as well as `Str`; every other shape is exact.
    fn check_value_argument(&mut self, expected: &TypeExpr, arg: &Expr, param_name: &str, span: Span) {
        let before = self.report.diagnostics.len();
        let actual = match (arg, expected) {
            // With what the parameter says of it.
            (Expr::Ok(_) | Expr::Err(_) | Expr::Match { .. }, TypeExpr::Result(..)) => self.infer_payload_type(arg, Some(expected), span),
            _ => self.argument_type(arg, span),
        };
        let compatible = actual.as_ref().is_some_and(|actual| {
            same_but_rates(expected, actual)
                || (matches!(expected, TypeExpr::File) && matches!(actual, TypeExpr::Str))
                || stands_for_recovery(expected, actual)
        });
        // What has no type because something in it is wrong has been reported.
        if !compatible && (actual.is_some() || !self.report.has_errors_since(before)) {
            let given = match (&actual, arg) {
                (Some(ty), _) => format!("got {}", crate::docgen::render_type(ty)),
                (None, Expr::Variable(name)) if self.pools.contains_key(name) => format!("got the pool '{name}'"),
                (None, Expr::Variable(name)) => self.undeclared_name(name),
                (None, Expr::Number(_)) => "got a number".to_string(),
                (None, Expr::BinaryOp { .. } | Expr::Chain { .. } | Expr::Not(_)) => "got a condition".to_string(),
                (None, Expr::Closure { .. }) => "got a closure".to_string(),
                (None, Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. }) => "got a pool".to_string(),
                (None, _) => "got something that has no value".to_string(),
            };
            self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                "argument for parameter '{}' expects {}, but {}",
                param_name, crate::docgen::render_type(expected), given
            ));
        }
    }

    /// The type of an argument, checking everything in it on the way.
    fn argument_type(&mut self, arg: &Expr, span: Span) -> Option<TypeExpr> {
        match arg {
            Expr::StringLiteral(_) => Some(TypeExpr::Str),
            Expr::Variable(name) => self.type_called(name),
            Expr::FunctionCall { name, args, .. } => self.called_argument_type(arg, name, args, span),
            Expr::Try(inner) => self.check_try(inner, span),
            Expr::Match { .. } => self.check_match(arg, span),
            Expr::EnumConstruct { enum_name, variant, payload } => {
                self.check_enum_construct(enum_name, variant, payload.as_deref(), span)
            }
            Expr::StoreExpr(_) => Some(TypeExpr::Result(Box::new(TypeExpr::DnaFile), Box::new(TypeExpr::Str))),
            Expr::DeleteExpr(_) => Some(TypeExpr::Result(Box::new(TypeExpr::Void), Box::new(TypeExpr::Str))),
            Expr::Ok(_) | Expr::Err(_) => self.infer_result_expr(arg, span)
                .map(|(ok, err)| TypeExpr::Result(Box::new(ok), Box::new(err))),
            _ => None,
        }
    }

    #[inline(never)]
    fn called_argument_type(&mut self, arg: &Expr, name: &str, args: &[Expr], span: Span) -> Option<TypeExpr> {
        if let Some((type_params, params, return_type)) = self.closure_called(name).cloned() {
            self.check_closure_call_args(name, &type_params, &params, &return_type, args, span)
        } else if let Some(function) = self.lookup_function(name) {
            let return_type = function.return_type.clone();
            // Scalar-returning calls still route through the
            // shared call checker so nested calls cannot evade
            // arity, generic, Pool, or argument validation.
            Some(self.type_given(arg, return_type, span))
        } else {
            let _ = self.infer_expr(arg, span);
            None
        }
    }

    /// Checks an argument for a `Void` parameter. What such a parameter
    /// takes is not held to a type (the built-ins declare their loosely
    /// typed parameters `Void`), but the argument runs like any other, so
    /// everything in it is checked, a call's own arguments included. And it
    /// cannot be a closure itself, since a call in the callee to a function
    /// with the parameter's name would run it instead. Any other value is lost
    /// on a function of the program's, which is worth a warning.
    fn check_void_argument(&mut self, arg: &Expr, param_name: &str, built_in: bool, span: Span) {
        let ty = self.argument_type(arg, span).or_else(|| match arg {
            Expr::Variable(name) => self.pools.get(name).map(|pool| TypeExpr::Pool(PoolType { state: PoolState::Profile(pool.profile), error_rate_percent: None })),
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => {
                let before = self.report.diagnostics.len();
                let pool = self.infer_expr(arg, span);
                // 1.0 did not look at the pool this is of, and ran on.
                self.report.diagnostics[before..].iter_mut().for_each(|found| found.level = DiagnosticLevel::Warning);
                pool.map(|pool| TypeExpr::Pool(PoolType { state: pool.state, error_rate_percent: None }))
            }
            _ => None,
        });
        if matches!(arg, Expr::Closure { .. }) || matches!(ty, Some(TypeExpr::Fn(..))) {
            self.report.error(span, "E-ARG-TYPE-MISMATCH", format!("argument for parameter '{}' expects Void, but got a closure", param_name));
        }
        if let Some(ty) = ty.filter(|ty| !built_in && !matches!(ty, TypeExpr::Void | TypeExpr::Fn(..))) {
            self.report.warning(span, "E-ARG-TYPE-MISMATCH", format!(
                "argument for parameter '{}' expects Void, which carries nothing, but got {}; give the parameter that type", param_name, crate::docgen::render_type(&ty)
            ));
        }
    }

    /// Validates one `Fn(...)`-typed argument -- the name of a closure, an
    /// inline literal, whose body `check_closures` checks, or a call, a `?` or
    /// a `match` that gives one -- against the parameter's
    /// declared signature. Reuses `E-ARG-TYPE-MISMATCH` for both "wrong
    /// signature" and "not a closure at all" -- the same code an ordinary
    /// mismatched argument already reports. A ceiling on the parameter is
    /// `effects::check`'s to enforce.
    ///
    /// `types` is what the call's type parameters stand for as far as that is
    /// known. A closure of the type as it is written fits too: a generic one
    /// has type parameters of its own, which are the same if their names are.
    /// That is all 1.0 took, and only a closure's name or literal; gives back
    /// whether this is one.
    fn check_fn_typed_arg(&mut self, expected_params: &[TypeExpr], expected_return: &TypeExpr, arg: &Expr, param_name: &str, types: &HashMap<String, PoolState>, span: Span) -> bool {
        let before = self.report.diagnostics.len();
        let mut taken_in_1_0 = false;
        match self.closure_or_value_type(arg, span) {
            Some(TypeExpr::Fn(actual_params, actual_return, _)) => {
                let as_written = actual_params == expected_params && *actual_return == *expected_return;
                let for_this_call = || actual_params.iter().eq(expected_params.iter().map(|ty| substitute(ty, types)).collect::<Vec<_>>().iter()) && *actual_return == substitute(expected_return, types);
                taken_in_1_0 = as_written && matches!(arg, Expr::Variable(_) | Expr::Closure { .. });
                if !taken_in_1_0 && (self.instances.as_1_0 || !as_written && !for_this_call()) {
                    self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                        "argument for parameter '{}' expects Fn({}) -> {}, but got Fn({}) -> {}",
                        param_name,
                        expected_params.iter().map(crate::docgen::render_type).collect::<Vec<_>>().join(", "),
                        crate::docgen::render_type(expected_return),
                        actual_params.iter().map(crate::docgen::render_type).collect::<Vec<_>>().join(", "),
                        crate::docgen::render_type(&actual_return),
                    ));
                }
            }
            _ => {
                // Unless what is wrong with it has been said.
                if !self.report.has_errors_since(before) {
                    self.report.error(span, "E-ARG-TYPE-MISMATCH", format!("argument for parameter '{}' must be a closure", param_name));
                }
            }
        }
        taken_in_1_0
    }

    /// `span` is the enclosing declaration's span (a `let` binding, or a
    /// function-call argument's own enclosing binding when called
    /// recursively) -- `Expr` itself carries no span of its own yet, so
    /// this is the finest location available for errors found while
    /// inferring an expression's type.
    fn infer_expr(&mut self, expr: &Expr, span: Span) -> Option<ProbPoolType> {
        match expr {
            Expr::FunctionCall { name, args, explicit_type_args } => self.infer_call(name, args, explicit_type_args, span),
            _ => self.infer_uncalled(expr, span),
        }
    }

    /// A call. It is on the stack once for each call around the innermost, and
    /// leaves what comes before and after its arguments to others.
    #[inline(never)]
    fn infer_call(&mut self, name: &str, args: &[Expr], explicit_type_args: &[Profile], span: Span) -> Option<ProbPoolType> {
        // Closures resolve first: a name bound to a `let`-closure or a
        // `Fn(...)`-typed parameter shadows a same-named global
        // function/stdlib entry, exactly like typeck resolves it
        // consistently for `codegen::eval_expr`'s own env-before-`funcs`
        // lookup order. A name in neither table is
        // `E-FUNCTION-UNDECLARED`.
        if self.closure_called(name).is_some() {
            return self.infer_closure_call(name, args, span);
        }
        let func = self.function_called(name, args.len(), span)?;
        let mut call = Called { types: self.types_given(name, &func, explicit_type_args, span), pools: HashMap::new() };
        for (param, arg) in func.params.iter().zip(args) {
            match &param.ty {
                TypeExpr::Pool(expected) => self.check_pool_argument(name, param, expected, arg, &mut call, span),
                // Once the pools have said what each type parameter is.
                TypeExpr::Fn(..) => {}
                TypeExpr::Void => self.check_void_argument(arg, &param.name, BuiltIn::named(name).is_some(), span),
                ty => self.check_value_argument(ty, arg, &param.name, span),
            }
        }
        self.infer_called(name, &func, args, call, span)
    }

    #[inline(never)]
    fn infer_closure_call(&mut self, name: &str, args: &[Expr], span: Span) -> Option<ProbPoolType> {
        let (type_params, param_types, return_type) = self.closure_called(name).cloned()?;
        let in_1_0 = given_pool(&return_type).and_then(|pool| pool.error_rate_percent).unwrap_or(0.0);
        let resolved_return = self.check_closure_call_args(name, &type_params, &param_types, &return_type, args, span);
        match resolved_return {
            Some(TypeExpr::Pool(pool)) => Some(ProbPoolType { state: pool.state, error_rate_percent: pool.error_rate_percent, rate_in_1_0: in_1_0 }),
            _ => None,
        }
    }

    /// The function `name`, if there is one that takes as many arguments as are
    /// given.
    #[inline(never)]
    fn function_called(&mut self, name: &str, given: usize, span: Span) -> Option<Rc<FunctionDecl>> {
        let Some(func) = self.lookup_function(name) else {
            if self.nested_functions.contains(name) {
                self.report.error(span, "E-FUNCTION-UNDECLARED", format!(
                    "function '{name}' is declared inside another function, a closure, an `if` or a loop, and only functions declared at the top level can be called"
                ));
                return None;
            }
            let candidates = self.function_name_candidates();
            let suggestion = suggest_name(name, &candidates);
            self.report.error(span, "E-FUNCTION-UNDECLARED", format!("function '{}' is undeclared{}", name, did_you_mean(suggestion)));
            return None;
        };
        if func.params.len() != given {
            self.report.error(span, "E-FUNCTION-ARITY", format!(
                "function '{}' expects {} arguments, but {} were provided",
                name, func.params.len(), given
            ));
            return None;
        }
        Some(func)
    }

    /// `name::<Illumina, Nanopore>(...)` -- explicit type arguments, seeded
    /// *before* the arguments are looked at, so an explicit one counts exactly
    /// like an inferred one (a later inferred argument that disagrees still
    /// reports `E-TYPE-PARAM-CONFLICT`). Only needed when a type parameter
    /// can't be inferred from any argument; a wrong count is
    /// `E-TYPE-PARAM-ARITY`.
    #[inline(never)]
    fn types_given(&mut self, name: &str, func: &FunctionDecl, explicit_type_args: &[Profile], span: Span) -> HashMap<String, PoolState> {
        let mut substitution = HashMap::new();
        if !explicit_type_args.is_empty() {
            if explicit_type_args.len() != func.type_params.len() {
                self.report.error(span, "E-TYPE-PARAM-ARITY", format!(
                    "'{}' declares {} type parameter(s), but {} explicit type argument(s) were provided",
                    name, func.type_params.len(), explicit_type_args.len()
                ));
            } else {
                for (t, profile) in func.type_params.iter().zip(explicit_type_args.iter()) {
                    substitution.insert(t.clone(), PoolState::Profile(*profile));
                }
            }
        }
        substitution
    }

    /// Checks `arg` against a `Pool<...>` parameter. A `Pool<T>`-typed one's
    /// `PoolState::Var` is unified against the argument's real concrete state
    /// here, building `call.types`.
    #[inline(never)]
    fn check_pool_argument(&mut self, name: &str, param: &FnParam, expected_pool: &PoolType, arg: &Expr, call: &mut Called, span: Span) {
        let before = self.report.diagnostics.len();
        let Some(inferred_arg) = self.infer_pool_passed(arg, expected_pool, &format!("argument for parameter '{}'", param.name), span) else {
            // Unless what is wrong with it has been said.
            if !self.report.has_errors_since(before) {
                self.report.error(span, "E-ARG-TYPE-INVALID", format!(
                    "argument for parameter '{}' must be a Pool type",
                    param.name
                ));
            }
            return;
        };
        match &expected_pool.state {
            PoolState::Var(t) => match call.types.get(t) {
                Some(bound) if *bound != inferred_arg.state => {
                    self.report.error(span, "E-TYPE-PARAM-CONFLICT", format!(
                        "type parameter '{}' was already resolved to Pool<{}> by an earlier argument, but argument for parameter '{}' implies Pool<{}>",
                        t, bound, param.name, inferred_arg.state
                    ));
                }
                Some(_) => {}
                None => {
                    call.types.insert(t.clone(), inferred_arg.state.clone());
                }
            },
            _ => {
                if expected_pool.state != inferred_arg.state {
                    self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                        "argument for parameter '{}' expects Pool<{}>, but got Pool<{}>",
                        param.name, expected_pool.state, inferred_arg.state
                    ));
                    return;
                }
            }
        }
        self.check_argument_rate(expected_pool, inferred_arg.error_rate_percent, &format!("argument for parameter '{}' of '{}'", param.name, name), span);
        call.pools.insert(param.name.clone(), inferred_arg);
    }

    /// The pool a call to `func` gives, after its arguments but for the
    /// closures among them.
    #[inline(never)]
    fn infer_called(&mut self, name: &str, func: &Rc<FunctionDecl>, args: &[Expr], call: Called, span: Span) -> Option<ProbPoolType> {
        let Called { types: substitution, pools: passed } = call;
        // Now that the pools among them have said what each type
        // parameter is.
        let mut taken_in_1_0 = true;
        for (param, arg) in func.params.iter().zip(args) {
            let TypeExpr::Fn(expected_params, expected_return, _) = &param.ty else { continue };
            taken_in_1_0 &= self.check_fn_typed_arg(expected_params, expected_return, arg, &param.name, &substitution, span);
        }

        // `consensus_vote`'s result genuinely depends on its
        // *argument values* (the source binding's inferred error
        // rate and the requested coverage), not just a fixed
        // declared signature -- arity and effect classification
        // for it already went through the exact same
        // `FunctionTable`-based machinery above as any user
        // function (see `stdlib::builtin_functions`), but this
        // one intrinsic-recognition-by-name branch is still
        // needed for its actual return type, the same way a real
        // compiler special-cases a handful of true intrinsics
        // rather than pretending every one of them fits an
        // ordinary statically-typed function signature.
        if name == "consensus_vote" {
            return self.infer_consensus_vote(args, span);
        }

        // A type parameter that no argument ever bound can't
        // produce a concrete return type -- there's no explicit
        // type-argument syntax to fall back on, so this is a
        // real error, not a case to silently leave unresolved.
        for t in &func.type_params {
            if !substitution.contains_key(t) {
                self.report.error(span, "E-TYPE-PARAM-UNRESOLVED", format!(
                    "type parameter '{}' of function '{}' could not be resolved from any argument",
                    t, name
                ));
                return None;
            }
        }
        if !func.type_params.is_empty() {
            let scope = self.function_body_checker(self.declared_with.get(name).cloned().unwrap_or_else(|| self.constants()));
            self.check_instantiation(scope, "function", func, &substitution, taken_in_1_0, span);
        }

        let returns = substitute(&func.return_type, &substitution);
        let in_1_0 = given_pool(&returns).and_then(|pool| pool.error_rate_percent).unwrap_or(0.0);
        let returns = self.returned_type(&self.function_body(func), returns, passed, span);
        self.call_gave = Some(returns.clone());
        match returns {
            TypeExpr::Pool(pool) => Some(ProbPoolType { state: pool.state, error_rate_percent: pool.error_rate_percent, rate_in_1_0: in_1_0 }),
            _ => None,
        }
    }

    /// Any other expression.
    #[inline(never)]
    fn infer_uncalled(&mut self, expr: &Expr, span: Span) -> Option<ProbPoolType> {
        match expr {
            Expr::SimulatePool { pool, profile } => {
                if !self.is_pool(pool) {
                    self.report.error(span, "E-POOL-UNDECLARED", format!("simulate source pool {}", self.undeclared_pool(pool, span)));
                    return None;
                }
                self.check_simulated_rate(pool, *profile, span);
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            Expr::SynthesizePool { source, profile, .. } => {
                if !self.is_pool(source) {
                    self.report.error(span, "E-POOL-UNDECLARED", format!("synthesise source pool {}", self.undeclared_pool(source, span)));
                    return None;
                }
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            Expr::SequencePool { source, profile, .. } => {
                if !self.is_pool(source) {
                    self.report.error(span, "E-POOL-UNDECLARED", format!("sequence source pool {}", self.undeclared_pool(source, span)));
                    return None;
                }
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            // `infer_expr` has these.
            Expr::FunctionCall { .. } => None,
            Expr::Variable(name) => {
                if let Some(pool) = self.pool_bindings.get(name).cloned() {
                    Some(pool)
                } else if self.strands.contains_key(name) || self.sequences.contains_key(name) || self.pools.contains_key(name) {
                    None
                } else {
                    let message = if self.program_pools.contains_key(name) {
                        format!("pool {}", self.undeclared_pool(name, span))
                    } else {
                        format!("variable '{}' is undeclared{}", name, did_you_mean(self.suggest_pool_name(name)))
                    };
                    self.report.error(span, "E-VARIABLE-UNDECLARED", message);
                    None
                }
            }
            // These never produce a `Pool<...>` value -- they only ever
            // appear as the plain string/boolean/numeric operands of an
            // `if` condition (see `eval_condition`/`eval_numeric`), which
            // is evaluated separately and doesn't route through here.
            Expr::StringLiteral(_) | Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Chain { .. } | Expr::Not(_) => None,
            // Result<T,E>-shaped, not Pool<...>-shaped -- see
            // `infer_result_expr` for their actual (Ok, Err) inference.
            // `Match` can (rarely) itself be Pool-shaped -- see
            // `check_match_arm`'s own `infer_expr` fallback -- but that's
            // resolved through `check_match`, never by recursing into
            // this function, so it's `None` here too, same as `Try`.
            // `Closure` is `Fn(...)`-shaped, never `Pool<...>`-shaped --
            // resolved through `closure_type`/`self.closures`,
            // never by recursing into this function.
            // `Ok`/`Err` are `Result`-shaped, never `Pool<...>`-shaped --
            // resolved through `infer_result_expr`/`infer_value_type`,
            // never by recursing into this function.
            Expr::Try(_)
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

    /// "did you mean X?" candidate for an unresolved pool/variable name --
    /// pools, pool bindings, strands, and sequences are all valid targets
    /// for `Expr::Variable`/pool-source references, so the suggestion
    /// pool spans all of them, not just one namespace.
    fn suggest_pool_name(&self, target: &str) -> Option<String> {
        let mut candidates: Vec<String> = self.pools.keys()
            .chain(self.pool_bindings.keys())
            .chain(self.strands.keys())
            .chain(self.sequences.keys())
            .map(|name| names::first_name(name).to_string())
            .collect();
        candidates.sort_unstable();
        suggest_name(target, &candidates)
    }

    fn suggest_simulated_pool(&self, target: &str) -> Option<String> {
        let mut candidates: Vec<String> = self.pool_bindings.keys().map(|name| names::first_name(name).to_string()).collect();
        candidates.sort_unstable();
        suggest_name(target, &candidates)
    }

    /// `'x' is not declared`, for a pool that is not in sight where `span` is, or
    /// why it is not: something else has the name, or it is declared further
    /// down.
    fn undeclared_pool(&self, name: &str, span: Span) -> String {
        if let Some(ty) = self.type_called(name) {
            return format!("'{}' is a {} here, and no pool", names::first_name(name), crate::docgen::render_type(&ty));
        }
        match self.program_pools.get(name).filter(|at| at.line > 0) {
            Some(at) if (at.line, at.column) > (span.line, span.column) => {
                format!("'{name}' is declared further down, on line {}: a pool can only be used below its declaration, by functions too", at.line)
            }
            // Its `let` was refused, and what it was to hold is not known.
            Some(at) => format!("'{name}' is not the pool declared on line {} here: a `let` has taken the name, and that has an error", at.line),
            None => format!("'{name}' is not declared{}", did_you_mean(self.suggest_pool_name(name))),
        }
    }

    /// The type of the value that has the name `name`. A pool the program
    /// declares is none of these.
    fn type_called(&self, name: &str) -> Option<TypeExpr> {
        self.bindings.get(name).map(|binding| binding.annotation.clone())
            .or_else(|| self.result_bindings.get(name).map(|(ok, err)| TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()))))
            .or_else(|| self.enum_bindings.get(name).map(|name| TypeExpr::Enum(name.clone())))
            .or_else(|| self.pool_bindings.get(name).map(|pool| TypeExpr::Pool(pool.as_type())))
            .or_else(|| self.strands.contains_key(name).then_some(TypeExpr::Strand))
            .or_else(|| self.sequences.contains_key(name).then_some(TypeExpr::Sequence))
    }

    /// `'x' is not declared`, for a name of any kind.
    fn undeclared_name(&self, name: &str) -> String {
        let mut names: Vec<String> =
            self.bindings.keys().chain(self.pool_bindings.keys()).chain(self.pools.keys()).map(|name| names::first_name(name).to_string()).collect();
        names.sort_unstable();
        format!("'{name}' is not declared{}", did_you_mean(suggest_name(name, &names)))
    }

    /// What `name` is, if it is something that has no reads and so no error
    /// rate.
    fn why_no_rate(&self, name: &str) -> Option<String> {
        if let Some(pool) = self.pools.get(name).filter(|_| !self.hidden_pools.contains_key(name)) {
            return Some(format!("'{name}' is a declared pool, which has none until it is read: bind `simulate {name} under {}` with a `let` and use that", pool.profile));
        }
        self.bindings.get(name).map(|binding| format!("'{name}' is a {}", crate::docgen::render_type(&binding.annotation)))
    }

    /// Resolves a call target against user-declared functions first, then
    /// falls back to the built-ins (`stdlib::builtin_functions`) -- a
    /// program redeclaring a built-in's name shadows it, the same
    /// precedence `effects::function_table` gives it.
    ///
    /// Not so a built-in one: see `names::BuiltIn`.
    fn lookup_function(&self, name: &str) -> Option<Rc<FunctionDecl>> {
        match BuiltIn::named(name) {
            Some(_) => crate::stdlib::built_in(name).cloned().map(Rc::new),
            None => self.functions.get(name).cloned(),
        }
    }

    /// Every name `Expr::FunctionCall` could resolve to -- user-declared
    /// functions plus built-ins -- for "did you mean X?" suggestions on
    /// an undeclared/typo'd call.
    fn function_name_candidates(&self) -> Vec<String> {
        self.functions.keys().cloned().chain(crate::stdlib::builtin_functions().into_keys()).collect()
    }

    /// Warns of a `simulate` whose result has fewer errors than the pool it is
    /// of. The profile says how the reads come out, and a pool with errors of
    /// its own has those as well.
    fn check_simulated_rate(&mut self, name: &str, profile: Profile, span: Span) {
        // That of a pool of this name, which a `Void` may not stand for.
        if self.is_void(name) {
            return;
        }
        let (own, of) = match (self.pool_bindings.get(name), self.pools.get(name)) {
            (Some(pool), _) => (pool.error_rate_percent, pool.state.to_string()),
            (None, Some(declared)) => (Some(profile_error_rate_percent(declared.profile)), declared.profile.to_string()),
            (None, None) => return,
        };
        let rate = profile_error_rate_percent(profile);
        if let Some(own) = own.filter(|own| *own > rate + RATE_TOLERANCE_PERCENT) {
            self.report.warning(span, "E-SIMULATE-CLEANER", format!(
                "the result has the {}% error of {profile}, though '{name}' is a {of} pool with {}%; simulate it under its own profile to keep that",
                percent(rate), percent(own)
            ));
        }
    }

    /// `consensus_vote(source, coverage)`'s intrinsic return-type
    /// computation -- see the call site in `infer_expr` for why this
    /// can't just be `func.return_type`. Both arguments are exactly what
    /// the parser's `consensus_vote(...)` desugaring always produces
    /// (`Expr::Variable`, `Expr::Number`); the fallback error branches
    /// below only matter if that invariant is ever violated (e.g. by a
    /// future change letting `consensus_vote` be called via the general
    /// `name(args...)` syntax with arbitrary expressions), so they report
    /// a clear diagnostic instead of panicking rather than because
    /// they're expected to fire today.
    fn infer_consensus_vote(&mut self, args: &[Expr], span: Span) -> Option<ProbPoolType> {
        let source_name = match args.first() {
            Some(Expr::Variable(name)) => name.clone(),
            _ => {
                self.report.error(span, "E-CONSENSUS-INVALID-SOURCE", "consensus_vote's first argument must be a probabilistic pool binding");
                return None;
            }
        };
        let coverage = match args.get(1) {
            Some(Expr::Number(value)) => *value as usize,
            _ => {
                self.report.error(span, "E-CONSENSUS-INVALID-COVERAGE", "consensus_vote's second argument must be a coverage number");
                return None;
            }
        };
        let of_a_void = self.hidden_pools.get(&source_name).filter(|hidden| !hidden.declared && self.is_void(&source_name)).cloned();
        let source_type = match of_a_void {
            Some(hidden) if hidden.known => Some(hidden.pool),
            Some(hidden) => Some(self.void_as_pool(&source_name, "consensus_vote takes the reads of a".to_string(), hidden.pool, true, span)),
            None => self.pool_bindings.get(&source_name).cloned(),
        };
        let Some(source_type) = source_type else {
            let message = match self.why_no_rate(&source_name) {
                Some(why) => format!("consensus_vote takes the reads of a pool, and {why}"),
                None => format!("consensus_vote source '{source_name}' is not a probabilistic pool binding{}", did_you_mean(self.suggest_simulated_pool(&source_name))),
            };
            self.report.error(span, "E-CONSENSUS-INVALID-SOURCE", message);
            return None;
        };
        // A consensus has used the reads up: what is left of them is one
        // sequence for each strand.
        let voted_on = source_type.state == PoolState::Recovered;
        if voted_on {
            let rate = source_type.error_rate_percent.map_or_else(|| "its error rate".to_string(), |rate| format!("its {}% error", percent(rate)));
            self.report.warning(span, "E-CONSENSUS-REPEATED", format!(
                "'{source_name}' is already a consensus, and voting on it again brings no new reads: {rate} stays what it is; `sequence` it again for more"
            ));
        } else if coverage == 1 {
            self.report.warning(span, "E-CONSENSUS-NOOP-COVERAGE", format!(
                "consensus_vote on '{}' uses 1x coverage; error budget is unchanged",
                source_name
            ));
        }
        Some(ProbPoolType {
            state: PoolState::Recovered,
            error_rate_percent: source_type.error_rate_percent.map(|rate| if voted_on { rate } else { consensus_error_rate_percent(rate, coverage) }),
            rate_in_1_0: consensus_error_rate_percent(source_type.rate_in_1_0, coverage),
        })
    }

    /// Makes `param` visible to the body being checked, in the binding
    /// table its type belongs to. `span` stands in for the parameter's
    /// own, which `FnParam` does not carry: the enclosing function's or
    /// closure's.
    fn bind_param(&mut self, param: &FnParam, span: Span) {
        // Inside the body the name is the parameter, whatever a closure
        // captured, or the program declared, under the same name.
        let hidden = self.pool_called(&param.name);
        self.hide_name(&param.name);
        if let (Some(pool), false) = (hidden, matches!(param.ty, TypeExpr::Pool(_))) {
            self.hidden_pools.insert(&param.name, pool);
        }
        match &param.ty {
            TypeExpr::Pool(pool_type) => {
                self.pool_bindings.insert(param.name.clone(), ProbPoolType::of_type(pool_type));
            }
            TypeExpr::Sequence => {
                self.sequences.insert(param.name.clone(), span);
            }
            TypeExpr::Strand => {
                self.strands.insert(param.name.clone(), span);
            }
            // A `Fn(...)`-typed parameter -- what makes calling
            // `func` "higher-order": whatever closure the caller
            // passes becomes callable by this parameter's own name
            // inside the body, resolved through `infer_expr`/
            // `infer_result_expr`'s closures-first `FunctionCall`
            // lookup exactly like a `let`-bound closure already is.
            // An unannotated one is `Pure` inside the body: each call site
            // adds the closure it passes (see `effects::Scope::bind_param`).
            TypeExpr::Fn(param_types, return_type, _) => {
                self.closures.insert(param.name.clone(), (Vec::new(), param_types.clone(), (**return_type).clone()));
                // Its declared type, so `let again: Fn() -> Void = action`
                // can give the parameter a second name, which must repeat
                // its type, ceiling included.
                self.bindings.insert(param.name.clone(), LetDecl {
                    name: param.name.clone(),
                    annotation: param.ty.clone(),
                    expr: Expr::Variable(param.name.clone()),
                    span,
                });
            }
            // A user-enum-typed parameter -- see
            // `TypeChecker::enum_bindings`'s own doc comment.
            TypeExpr::Enum(enum_name) => {
                self.enum_bindings.insert(param.name.clone(), enum_name.clone());
                // Its declared type, so `let held: Job = job` can give the
                // parameter a second name.
                self.bindings.insert(param.name.clone(), LetDecl {
                    name: param.name.clone(),
                    annotation: param.ty.clone(),
                    expr: Expr::Variable(param.name.clone()),
                    span,
                });
            }
            TypeExpr::Result(ok, err) => {
                self.result_bindings.insert(param.name.clone(), ((**ok).clone(), (**err).clone()));
                self.bindings.insert(param.name.clone(), LetDecl {
                    name: param.name.clone(),
                    annotation: param.ty.clone(),
                    expr: Expr::Variable(param.name.clone()),
                    span,
                });
            }
            _ => {
                self.bindings.insert(param.name.clone(), LetDecl {
                    name: param.name.clone(),
                    annotation: param.ty.clone(),
                    expr: Expr::Variable(param.name.clone()),
                    span,
                });
            }
        }
    }

    /// What the program's functions can name at this point: its
    /// compile-time constants declared so far (simulated and recovered
    /// pools, strands, sequences), and not what a body binds by the same
    /// names.
    fn constants(&self) -> Constants {
        self.constants.clone().unwrap_or_else(|| self.constants_here())
    }

    fn constants_here(&self) -> Constants {
        Constants { pools: self.pools.clone(), pool_bindings: self.pool_bindings.clone(), strands: self.strands.clone(), sequences: self.sequences.clone() }
    }

    /// The checker a named function's body starts from: compile-time
    /// constants, but no top-level run-time values,
    /// because each call starts from an empty run-time environment.
    fn function_body_checker(&self, constants: Constants) -> TypeChecker {
        // A `let` in the body can take the name of one of them.
        let mut earlier_copy = Names::new();
        earlier_copy.extend(constants.pools.keys().chain(constants.pool_bindings.keys()).map(|name| (name, ())));
        TypeChecker {
            earlier_copy,
            pools: constants.pools.clone(),
            pool_bindings: constants.pool_bindings.clone(),
            strands: constants.strands.clone(),
            sequences: constants.sequences.clone(),
            constants: Some(constants),
            declared_with: self.declared_with.clone(),
            functions: self.functions.clone(),
            enums: self.enums.clone(),
            instances: self.instances.clone(),
            rates: self.rates.clone(),
            voids: self.voids.clone(),
            program_enums: self.program_enums.clone(),
            program_pools: self.program_pools.clone(),
            folder: self.folder.clone(),
            in_callable: true,
            ..Default::default()
        }
    }

    /// The checker a closure's body starts from: a snapshot of everything
    /// in scope where it is checked. That snapshot *is* capture (see
    /// `Expr::Closure`'s doc comment for why capture-by-snapshot is
    /// correct for this language).
    fn closure_body_checker(&self) -> TypeChecker {
        TypeChecker {
            pools: self.pools.clone(),
            functions: self.functions.clone(),
            constants: Some(self.constants()),
            declared_with: self.declared_with.clone(),
            pool_bindings: self.pool_bindings.clone(),
            hidden_pools: self.hidden_pools.clone(),
            bindings: self.bindings.clone(),
            result_bindings: self.result_bindings.clone(),
            strands: self.strands.clone(),
            sequences: self.sequences.clone(),
            closures: self.closures.clone(),
            generic_closures: self.generic_closures.clone(),
            closure_bodies: self.closure_bodies.clone(),
            guarantees: self.guarantees.clone(),
            enums: self.enums.clone(),
            enum_bindings: self.enum_bindings.clone(),
            instances: self.instances.clone(),
            rates: self.rates.clone(),
            voids: self.voids.clone(),
            program_enums: self.program_enums.clone(),
            program_pools: self.program_pools.clone(),
            folder: self.folder.clone(),
            any_profile: self.any_profile,
            type_substitution: self.type_substitution.clone(),
            nested_functions: self.nested_functions.clone(),
            loop_vars: self.loop_vars.clone(),
            earlier_copy: self.earlier_copy.clone(),
            in_callable: true,
            ..Default::default()
        }
    }

    /// Reports the diagnostics a generic body raises only once its type
    /// parameters are concrete, such as a Nanopore-only warning that
    /// cannot fire against an abstract `P`. Checks the body twice from the
    /// scope it is written in (`scope`), once as declared and once
    /// with `substitution` applied to its parameters, and reports at the
    /// call's `span` each diagnostic that only the concrete check raised.
    /// Does nothing while a type parameter is still abstract (a call from
    /// inside another generic body): that body's own instantiations reach
    /// this one with concrete profiles.
    ///
    /// The generic calls the body makes with its profiles are instances to
    /// check in turn. Each one reached from a call in the program is checked
    /// once for it, however many paths of calls lead there, and complained
    /// about by the first path that does. `declared` tells apart functions
    /// and closures that share a name.
    fn check_instantiation(
        &mut self,
        scope: TypeChecker,
        declared: &str,
        callee: &Rc<FunctionDecl>,
        substitution: &HashMap<String, PoolState>,
        taken_in_1_0: bool,
        span: Span,
    ) {
        if substitution.is_empty() || substitution.values().any(|state| matches!(state, PoolState::Var(_))) {
            return;
        }
        let mut bound: Vec<String> = substitution.iter().map(|(t, state)| format!("{} = {}", t, state)).collect();
        bound.sort();
        let instance = format!("{}<{}>", callee.name, bound.join(", "));
        let in_1_0 = taken_in_1_0 && !self.instances.beyond_1_0;
        let key = format!("{declared} {}:{} {instance} {in_1_0}", callee.span.line, callee.span.column);
        // By position, so that a closure bound in the body is the same one
        // when the body is checked again.
        let call = format!("{}:{} {instance} at {}:{}", callee.span.line, callee.span.column, span.line, span.column);
        if let Some(noting) = &self.instances.noting {
            noting.borrow_mut().insert(call);
            return;
        }
        if self.instances.as_declared.contains(&call) {
            return;
        }
        let mut path = vec![Step::Call { instance, call: span }];
        let mut found = Instance { key, callee: callee.clone(), substitution: substitution.clone(), in_1_0, scope, path: Vec::new() };
        if let Some(waiting) = &self.instances.waiting {
            path.extend((0..self.instances.untaken).map(|_| Step::Untaken));
            found.path = path;
            waiting.borrow_mut().push_back(found);
            return;
        }
        found.path = path;
        self.check_instances(found);
    }

    /// Checks `root` and every instance its body leads to, one after another.
    fn check_instances(&mut self, root: Instance) {
        // An error met inside a branch not taken is a warning, so an
        // instance first met there is checked again when code that runs
        // reaches it.
        let mut checked: HashMap<String, usize> = HashMap::new();
        let waiting = Rc::new(RefCell::new(VecDeque::from([root])));
        loop {
            let Some(Instance { key, callee, substitution, in_1_0, scope, path }) = waiting.borrow_mut().pop_front() else { return };
            let untaken = path.iter().filter(|step| matches!(step, Step::Untaken)).count();
            // Inside a branch not taken, a branch not taken reports nothing.
            if untaken > 1 || checked.get(&key).is_some_and(|&before| before <= untaken) {
                continue;
            }
            checked.insert(key, untaken);

            let check = |params: &[FnParam], types: &HashMap<String, PoolState>, body: Vec<Declaration>, instances: Instances| -> Vec<Diagnostic> {
                let mut checker = scope.clone();
                checker.instances = instances;
                checker.any_profile = std::ptr::eq(params, &callee.params[..]);
                checker.type_substitution = types.clone();
                if let TypeExpr::Result(ok, err) = &callee.return_type {
                    checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
                }
                for param in params {
                    checker.bind_param(param, callee.span);
                }
                checker.check_block(body);
                checker.report.diagnostics
            };
            let noted = Rc::new(RefCell::new(HashSet::new()));
            let generic = check(&callee.params, &HashMap::new(), callee.body.clone(), Instances { noting: Some(noted.clone()), ..Default::default() });
            let raised = |found: Vec<Diagnostic>| -> Vec<Diagnostic> {
                found.into_iter().filter(|diagnostic| !generic.iter().any(|g| g.code == diagnostic.code && g.span == diagnostic.span)).collect()
            };
            let params = |with: fn(&TypeExpr, &HashMap<String, PoolState>) -> TypeExpr| -> Vec<FnParam> {
                callee.params.iter().map(|p| FnParam { name: p.name.clone(), ty: with(&p.ty, &substitution) }).collect()
            };
            let found_before = waiting.borrow().len();
            let as_declared = Rc::new(noted.take());
            let mut body = callee.body.clone();
            // Those it can name from around it, unless a parameter hides them.
            let mut generic_around: HashMap<String, Vec<String>> = scope.generic_closures.iter().map(|(name, closure)| (name.to_string(), closure.decl.type_params.clone())).collect();
            callee.params.iter().for_each(|param| drop(generic_around.remove(&param.name)));
            with_profiles(&mut body, &substitution, &mut generic_around);
            let mut found = raised(check(&params(substitute), &HashMap::new(), body, Instances { as_declared: as_declared.clone(), waiting: Some(waiting.clone()), beyond_1_0: !in_1_0, ..Default::default() }));
            // 1.0 left the types of closures as they are written, so a pool of
            // another profile went into one unseen. What it took is warned of.
            if in_1_0 && found.iter().any(|d| d.level == DiagnosticLevel::Error) {
                let then = check(&params(substitute_pool_state), &substitution, callee.body.clone(), Instances { as_declared, waiting: Some(Rc::default()), as_1_0: true, ..Default::default() });
                if !raised(then).iter().any(|d| d.level == DiagnosticLevel::Error) {
                    found.iter_mut().for_each(|d| d.level = DiagnosticLevel::Warning);
                }
            }
            for diagnostic in found {
                let arrived = path.iter().try_fold(diagnostic, |diagnostic, step| match step {
                    Step::Call { instance, call } => Some(Diagnostic {
                        message: format!("in {}, line {}: {}", instance, diagnostic.span.line, diagnostic.message),
                        span: *call,
                        ..diagnostic
                    }),
                    Step::Untaken => in_untaken_branch(diagnostic),
                });
                self.report.diagnostics.extend(arrived);
            }
            for inner in waiting.borrow_mut().iter_mut().skip(found_before) {
                inner.path.extend(path.iter().cloned());
            }
        }
    }

    /// Whether a function declared here is one nothing can call, neither
    /// this program, a `test` in it nor one that imports it: those only know
    /// of the program's own functions. A `test` block's are called in it.
    fn cannot_be_called(&self) -> bool {
        self.in_callable || (self.functions_predeclared && self.in_block)
    }

    /// Checks a function's body and returns the function resolved. One that
    /// nothing can call must not become one of the program's when the block
    /// it is in is written out, so it is left to be looked at and dropped.
    #[inline(never)]
    fn check_function(&mut self, func: &mut FunctionDecl) {
        let around = self.report.diagnostics.len();
        let duplicate = self.functions.contains_key(&func.name) && !self.functions_predeclared;
        if let Some(mut body_checker) = self.function_checker(func) {
            func.body = body_checker.check_block(std::mem::take(&mut func.body));
            self.check_what_it_gives(func, body_checker);
        }
        if self.cannot_be_called() && !duplicate {
            self.report_uncalled(around, &func.name);
        }
    }

    /// What was said since `around` of a function that nothing can call.
    #[inline(never)]
    fn report_uncalled(&mut self, around: usize, name: &str) {
        let inside = self.report.diagnostics.split_off(around);
        self.report.diagnostics.extend(inside.into_iter().filter_map(|diagnostic| in_uncalled_function(diagnostic, name)));
    }

    /// Checks what is written of a function apart from its body, and gives the
    /// checker for that. `None` if another has its name.
    #[inline(never)]
    fn function_checker(&mut self, func: &FunctionDecl) -> Option<Box<TypeChecker>> {
        if self.functions_predeclared && self.in_block {
            self.report.warning(func.span, "E-FUNCTION-NESTED", format!(
                "function '{}' is declared inside an `if` or a loop, where nothing can call it; declare it outside, or bind a closure with `let`",
                func.name
            ));
            self.nested_functions.insert(func.name.clone());
        } else if self.functions_predeclared {
            // A different span under this name is the duplicate already
            // diagnosed by `predeclare_functions`.
            if self.functions.get(&func.name).is_some_and(|decl| decl.span != func.span) {
                return None;
            }
        } else {
            if self.functions.contains_key(&func.name) {
                self.report.error(func.span, "E-FUNCTION-DUPLICATE", format!("function '{}' is declared more than once", func.name));
                return None;
            }
            if self.in_callable {
                // Only the program's own functions exist when it runs. One
                // that is never called did no harm in 1.0, so declaring it
                // is a warning; calling it always failed, and is
                // `E-FUNCTION-UNDECLARED`.
                self.report.warning(func.span, "E-FUNCTION-NESTED", format!(
                    "function '{}' is declared inside another function or closure, where nothing can call it; declare it at the top level, or bind a closure with `let`",
                    func.name
                ));
                self.nested_functions.insert(func.name.clone());
            } else {
                Rc::make_mut(&mut self.functions).insert(func.name.clone(), Rc::new(func.clone()));
            }
        }

        let mut param_names = HashSet::new();
        for param in &func.params {
            if !param_names.insert(&param.name) {
                self.report.error(func.span, "E-PARAM-DUPLICATE", format!("duplicate parameter name '{}' in function '{}'", param.name, func.name));
            }
        }

        for ty in func.params.iter().map(|param| &param.ty).chain([&func.return_type]) {
            self.check_type_names(ty, func.span);
        }

        let constants = self.constants_here();
        if !self.nested_functions.contains(&func.name) {
            self.declared_with.insert(&func.name, constants.clone());
        }
        let mut body_checker = Box::new(self.function_body_checker(constants));
        body_checker.any_profile = !func.type_params.is_empty();
        // Must be set before the body is checked below (not after): it's
        // what `check_try` (reached through `check_let`, reached through
        // `check_declaration`) reads to validate every `?` inside
        // this function's body.
        if let TypeExpr::Result(ok, err) = &func.return_type {
            body_checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
        }
        for param in &func.params {
            body_checker.bind_param(param, func.span);
        }
        Some(body_checker)
    }

    /// Holds what a function's body, which `body_checker` has been through,
    /// gives back to the type the function says.
    #[inline(never)]
    fn check_what_it_gives(&mut self, func: &FunctionDecl, body_checker: Box<TypeChecker>) {
        let desugared_body = &func.body[..];
        // A value that is wrong in itself is reported as that, and not again
        // for giving nothing of the type the function returns.
        let tail_is_wrong = body_checker.tail_is_wrong(desugared_body);

        // Return-type validation: the language has no explicit `return`
        // expression (a function body is a statement sequence), so the only
        // well-defined case to check is a `Pool<...>`-returning function
        // whose last statement is a `let` binding producing a pool type —
        // that's the shape every current example uses to "return" a value.
        // A `Void`/`File`/`DnaFile`/etc. return type, or a body ending in a
        // non-`let` statement (e.g. `store ... into ...`), isn't validated:
        // there's no reliable inferred value to compare against without
        // inventing semantics the AST doesn't otherwise support.
        if let (TypeExpr::Pool(expected), false) = (&func.return_type, tail_is_wrong) {
            match ends_in(desugared_body) {
                Some(last_binding) => {
                    match body_checker.pool_bindings.get(&last_binding.name) {
                        Some(actual) => {
                            if actual.state != expected.state {
                                self.report.error(last_binding.span, "E-RETURN-TYPE-MISMATCH", format!(
                                    "function '{}' is declared to return Pool<{}> but its body produces Pool<{}>",
                                    func.name, expected.state, actual.state
                                ));
                            }
                        }
                        None => {
                            self.report.error(last_binding.span, "E-RETURN-TYPE-MISMATCH", format!(
                                "function '{}' is declared to return Pool<{}> but its last binding does not produce a pool type",
                                func.name, expected.state
                            ));
                        }
                    }
                }
                _ => {
                    self.report.error(func.span, "E-RETURN-TYPE-MISMATCH", format!(
                        "function '{}' is declared to return Pool<{}> but its body does not end in a binding that produces one",
                        func.name, expected.state
                    ));
                }
            }
        }

        self.check_rate_given_back(&func.return_type, &body_checker, desugared_body, &format!("function '{}'", func.name));

        // Same idea as the `Pool<...>` case above, extended to `Result<T,
        // E>`: the body's last `let` is the implicit return. Two valid
        // shapes -- still-wrapped (`let x: Result<T,E> = store f into p`,
        // no `?`) or already-unwrapped via `?` (`let x: T = <fallible>?`,
        // the actual acceptance-example shape) -- since a Result-returning
        // function auto-wraps a successful unwrapped tail into `Ok(...)`
        // at the call boundary (see `codegen::call_user_function`).
        if let (TypeExpr::Result(expected_ok, expected_err), false) = (&func.return_type, tail_is_wrong) {
            match ends_in(desugared_body) {
                Some(last_binding)
                    if matches!(last_binding.expr, Expr::Try(_))
                        || (matches!(last_binding.expr, Expr::Match { .. }) && !matches!(last_binding.annotation, TypeExpr::Result(_, _))) =>
                {
                    // The inner fallible expression's Err type was already
                    // checked against `expected_err` by `check_try` (via
                    // `enclosing_result_return`, set above) while checking
                    // this binding -- only the Ok side is left to verify
                    // here, against the function's declared Ok type
                    // specifically (not just "whatever `?` unwrapped to",
                    // which `check_let` already confirmed equals this
                    // binding's own annotation). A `match` tail whose
                    // unified type isn't itself `Result<...>` (i.e. both
                    // arms already unwrapped, e.g. `Ok(x) => x`) is the
                    // exact same shape -- `check_match`/`check_let` already
                    // validated it, only the Ok side needs checking here.
                    // A `match` tail whose unified type *is* `Result<...>`
                    // (both arms still-wrapped) instead falls through to
                    // the generic arm below, since `check_let`'s `Match`
                    // branch already populated `result_bindings` for it.
                    if !same_but_rates(expected_ok, &last_binding.annotation) {
                        self.report.error(last_binding.span, "E-RETURN-TYPE-RESULT-MISMATCH", format!(
                            "function '{}' is declared to return Result<{}, {}> but its unwrapped tail produces {}",
                            func.name, crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err),
                            crate::docgen::render_type(&last_binding.annotation)
                        ));
                    }
                }
                Some(last_binding) => match body_checker.result_bindings.get(&last_binding.name) {
                    Some((actual_ok, actual_err)) => {
                        if !same_but_rates(expected_ok, actual_ok) || !same_but_rates(expected_err, actual_err) {
                            self.report.error(last_binding.span, "E-RETURN-TYPE-RESULT-MISMATCH", format!(
                                "function '{}' is declared to return Result<{}, {}> but its body produces Result<{}, {}>",
                                func.name,
                                crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err),
                                crate::docgen::render_type(actual_ok), crate::docgen::render_type(actual_err),
                            ));
                        }
                    }
                    None => {
                        self.report.error(last_binding.span, "E-RETURN-TYPE-NOT-RESULT", format!(
                            "function '{}' is declared to return Result<{}, {}> but its last binding does not produce a Result",
                            func.name, crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err)
                        ));
                    }
                },
                _ => {
                    self.report.error(func.span, "E-RETURN-TYPE-NOT-RESULT", format!(
                        "function '{}' is declared to return Result<{}, {}> but its body does not end in a binding that produces one",
                        func.name, crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err)
                    ));
                }
            }
        }

        // Every remaining non-Void return shape uses the same implicit
        // return convention as runtime execution: the last `let` value
        // (operations after it do not replace it). Pool and Result have
        // richer validation above; ordinary values compare directly.
        if !tail_is_wrong && !matches!(func.return_type, TypeExpr::Void | TypeExpr::Pool(_) | TypeExpr::Result(_, _)) {
            let actual = body_checker.given_back(desugared_body);
            if actual.is_none_or(|(actual, _)| actual != Some(&func.return_type)) {
                let (actual, span) = actual.unwrap_or((None, func.span));
                let produced = actual.map_or("no value".to_string(), crate::docgen::render_type);
                self.report.error(span, "E-RETURN-TYPE-MISMATCH", format!(
                    "function '{}' is declared to return {} but its body produces {}",
                    func.name,
                    crate::docgen::render_type(&func.return_type),
                    produced
                ));
            }
        }

        self.report.diagnostics.extend(body_checker.report.diagnostics);
    }

    fn check_strand(&mut self, strand: &StrandDecl) {
        if self.strands.insert(&strand.name, strand.span).is_some() {
            self.report.error(strand.span, "E-STRAND-DUPLICATE", format!("strand '{}' is declared more than once", strand.name));
        }
        let parsed = match DnaStrand::from_str(&strand.sequence) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.report.error(strand.span, "E-STRAND-INVALID-DNA", format!("strand '{}' is not valid DNA: {}", strand.name, err));
                return;
            }
        };
        let validator = ConstraintValidator::new(nuclescript_constraints());
        let result = validator.validate(&parsed);
        for violation in result.violations {
            self.report.error(strand.span, "E-STRAND-CONSTRAINT-VIOLATION", format!(
                "strand '{}' violates NucleScript biological constraint: {}",
                strand.name, violation
            ));
        }
    }

    fn check_sequence(&mut self, sequence: &SequenceDecl) {
        if self.sequences.insert(sequence.name.clone(), sequence.span).is_some() {
            self.report.error(sequence.span, "E-SEQUENCE-DUPLICATE", format!("sequence '{}' is declared more than once", sequence.name));
        }
        let normalized = match normalize_sequence_literal(&sequence.sequence) {
            Ok(normalized) => normalized,
            Err(err) => {
                self.report.error(sequence.span, "E-SEQUENCE-INVALID-DNA", format!("sequence '{}' is not valid DNA: {}", sequence.name, err));
                return;
            }
        };
        let parsed = match DnaStrand::from_str(&normalized) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.report.error(sequence.span, "E-SEQUENCE-INVALID-DNA", format!("sequence '{}' is not valid DNA: {}", sequence.name, err));
                return;
            }
        };
        let validator = ConstraintValidator::new(sequence_literal_constraints());
        let result = validator.validate(&parsed);
        for violation in result.violations {
            self.report.error(sequence.span, "E-SEQUENCE-CONSTRAINT-VIOLATION", format!(
                "sequence '{}' violates NucleScript biological constraint: {}",
                sequence.name, violation
            ));
        }
    }

    /// The pool that `name` stands for, or stood for before a parameter took it.
    fn pool_called(&self, name: &str) -> Option<HiddenPool> {
        if let Some(pool) = self.pool_bindings.get(name) {
            return Some(HiddenPool { pool: pool.clone(), declared: false, known: false });
        }
        self.hidden_pools.get(name).map(|hidden| HiddenPool { known: false, ..hidden.clone() }).or_else(|| {
            let profile = self.pools.get(name)?.profile;
            Some(HiddenPool { pool: ProbPoolType::new(PoolState::Profile(profile), profile_error_rate_percent(profile)), declared: true, known: false })
        })
    }

    /// Whether a pool can be named by `name`: one that is declared, or
    /// simulated, or a `Void` with the name of one, which means what it was
    /// given, or one that a `let` has bound to a simulated pool.
    fn is_pool(&self, name: &str) -> bool {
        self.pools.contains_key(name) || self.pool_bindings.contains_key(name) || self.is_void(name) && self.hidden_pools.contains_key(name)
    }

    /// The simulated pool that a `let` has bound the `Void` called `name` to.
    fn known_pool(&self, name: &str) -> Option<&ProbPoolType> {
        self.hidden_pools.get(name).filter(|hidden| hidden.known).map(|hidden| &hidden.pool)
    }

    fn is_void(&self, name: &str) -> bool {
        self.bindings.get(name).is_some_and(|binding| binding.annotation == TypeExpr::Void)
    }

    /// Keeps that the statement at `span` takes `name` for a file or a pool, if
    /// it is a `Void`.
    fn note_void(&self, name: &str, role: Role, span: Span) {
        if self.is_void(name) {
            self.voids.borrow_mut().uses.push(Use { span, name: names::first_name(name).to_string(), role });
        }
    }

    fn note_voids(&self, file: &FileArg, pool: &str, span: Span) {
        if let FileArg::Name(name) = file {
            self.note_void(name, Role::File, span);
        }
        self.note_void(pool, Role::Pool, span);
    }

    fn check_store(&mut self, store: &StoreOp) {
        self.note_voids(&store.file, &store.pool, store.span);
        self.check_given_twice(&store.options.given_twice);
        let effect = operation_effect(&Operation::Store(store.clone()));
        if effect == Effect::Synthesis && !store.simulate {
            self.report.warning(store.span, "E-STORE-SYNTHESIS-WITHOUT-SIMULATE", format!(
                "store '{}' puts the file's strands into the pool, in software. On hardware that is DNA synthesis (`nucle hardware export` writes the order). `simulate store` tries the file at the pool's error rate and keeps nothing",
                store.file
            ));
        }
        // Whether the pool is one this name only stands for, a parameter or a
        // second name, so that its storage conditions are not known here. The
        // run looks at those of the pool it is given.
        let mut passed = false;
        // A binding hides a declared pool of its name.
        let of_a_void = || self.pool_called(&store.pool).filter(|pool| !pool.declared && self.is_void(&store.pool)).map(|hidden| hidden.pool);
        let pool = if let Some(binding) = self.pool_bindings.get(&store.pool).cloned().or_else(of_a_void) {
            passed = true;
            let profile = match binding.state {
                PoolState::Profile(p) => p,
                _ => Profile::Illumina,
            };
            PoolDecl {
                name: store.pool.clone(),
                codec: Codec::Ternary,
                redundancy: store.options.redundancy.unwrap_or(2),
                profile,
                // Synthesized from a probabilistic `let` binding, not a
                // real `pool` declaration -- there is no separate span to
                // point to, so borrow the enclosing `store`'s.
                storage: None,
                given_twice: Vec::new(),
                span: store.span,
                doc: None,
            }
        } else if let Some(pool) = self.pools.get(&store.pool).cloned() {
            pool
        } else {
            self.report.error(store.span, "E-STORE-POOL-UNDECLARED", format!("store target pool {}", self.undeclared_pool(&store.pool, store.span)));
            return;
        };
        let redundancy = store.options.redundancy.unwrap_or(pool.redundancy);
        if redundancy == 1 && store.options.tags.iter().any(|tag| tag.eq_ignore_ascii_case("critical")) {
            self.report.warning(store.span, "E-STORE-CRITICAL-LOW-REDUNDANCY", format!(
                "store '{}' is tagged critical but uses only 1x redundancy",
                store.file
            ));
        }
        if let Some(years) = store.options.retain_years {
            if years <= 0.0 {
                self.report.error(store.span, "E-RETAIN-INVALID", format!(
                    "store '{}' asks to retain for {} years; retention must be positive",
                    store.file, years
                ));
            } else if pool.storage.is_none() && !passed {
                self.report.error(store.span, "E-RETAIN-WITHOUT-STORAGE", format!(
                    "store '{}' sets retain: {}y but pool '{}' declares no storage conditions; add e.g. `storage: encapsulated at 4C`",
                    store.file, years, store.pool
                ));
            }
        }
        let coverage = store.options.coverage.unwrap_or(redundancy);
        let codec = (!passed).then_some(pool.codec);
        // Of a pool that is passed, the profile is known if its type says it.
        let profile = match self.pool_bindings.get(&store.pool) {
            Some(ProbPoolType { state: PoolState::Profile(profile), .. }) => Some(*profile),
            Some(_) => None,
            None => Some(pool.profile),
        };
        let warned = store.options.expect_recovery_gt.is_some_and(|target| self.check_recovery_target(store, target, profile, (!passed).then_some(pool.redundancy), codec));
        if !warned && !passed {
            self.check_expected_recovery(store, &pool, redundancy);
        }
        self.check_guarantee(store, profile);
        if let Some(asked) = store.options.coverage.filter(|&asked| store.simulate && asked > MOST_READS_SIMULATED) {
            self.report.warning(store.span, "E-STORE-COVERAGE-HIGH", format!(
                "simulate store '{}' asks for {asked} reads of each strand, and the simulator makes {MOST_READS_SIMULATED}: more change nothing in what comes back",
                store.file
            ));
        }
        if store.simulate && store.options.coverage.is_none() {
            self.report.warning(store.span, "E-STORE-IMPLICIT-COVERAGE", format!(
                "simulate store '{}' uses implicit {}x coverage from redundancy",
                store.file, coverage
            ));
        }
    }

    /// Warns of an `expect recovery` that the reads and the parity of the store
    /// cannot meet: not for any file, or only for a small one. How large the
    /// file is shows when it is stored, and the run compares the two then.
    /// `redundancy` and `codec` are the pool's own, if the pool is known. A
    /// Fountain file does not come back by its parity, and is judged by the files
    /// that were counted ([`Self::check_expected_recovery`]). Whether it warned.
    fn check_recovery_target(&mut self, store: &StoreOp, target: f64, profile: Option<Profile>, redundancy: Option<usize>, codec: Option<Codec>) -> bool {
        let code = "E-STORE-UNSATISFIABLE-RECOVERY";
        if target >= 100.0 {
            self.report.warning(store.span, code, format!("expect recovery > {target}% can never be met: a file that always comes back is recovered 100% of the time"));
            return true;
        }
        if codec == Some(Codec::Fountain) {
            return false;
        }
        let asked = store.options.redundancy.or(redundancy);
        let (Some(profile), Some(coverage)) = (profile, store.options.coverage.or(asked)) else { return false };
        let parity = redundancy_written(profile, coverage, asked.unwrap_or(0));
        let unread = recovery::unread(profile, coverage);
        let Some(most) = recovery::most_data_strands(unread, parity, target) else { return false };
        // Only strands without a read are counted. What errors in the reads
        // cost hangs on the codec and shows when the file is stored.
        let (files, smaller) = if most == 0 {
            ("any file".to_string(), "")
        } else {
            (format!("a file of more than about {most} strands of data"), ", so a smaller file can fall short too")
        };
        let at_least = if asked.is_some() { "" } else { "at least " };
        self.report.warning(store.span, code, format!(
            "expect recovery > {target}% cannot be met for {files}: at {coverage}x coverage about {:.1}% of the strands of '{}' ({profile}) get no read, and it has {at_least}{parity} parity strands a stripe to make up for them. Errors in the reads come on top of that{smaller}. Raise `coverage`, or plan the parity with `nucle parity`",
            unread * 100.0, store.pool
        ));
        true
    }

    /// Warns of a store that is not expected to bring its file back: as often
    /// as it asks for, or 95% of the time. That hangs on how large the file is.
    /// If it is not there to see, the warning says up to which size one comes
    /// back. A store that is not simulated says how often it is read only with
    /// a `coverage` of its own.
    fn check_expected_recovery(&mut self, store: &StoreOp, pool: &PoolDecl, redundancy: usize) {
        let Some(coverage) = store.options.coverage.or(store.simulate.then_some(redundancy)) else { return };
        if pool.codec == Codec::Fountain {
            return self.check_fountain_recovery(store, pool.profile, coverage);
        }
        let parity = redundancy_written(pool.profile, coverage, redundancy);
        let of = |bytes: usize| recovery::expected(pool.codec, pool.profile, coverage, parity, recovery::data_strands(pool.codec, bytes));
        let size = self.size_of(&store.file);
        let bytes = size.unwrap_or(recovery::UNSEEN_BYTES);
        let Some(expected) = of(bytes) else { return };
        let target = store.options.expect_recovery_gt.unwrap_or(recovery::EXPECTED_PERCENT);
        if expected.percent >= target {
            return;
        }
        let back = match size {
            Some(_) => format!("A file of its size, {}, comes back {}", recovery::size_text(bytes), recovery::how_often(expected.percent)),
            None => {
                let most = recovery::most_bytes(target, |bytes| Some(of(bytes)?.percent));
                let up_to = if most == 0 { format!("none comes back {target}% of the time") } else { format!("up to about {} it comes back {target}% of the time", recovery::size_text(most)) };
                format!("The file is not here to see how large it is: {up_to}, and at {} {}", recovery::size_text(bytes), recovery::how_often(expected.percent))
            }
        };
        self.report.warning(store.span, "E-STORE-UNLIKELY-RECOVERY", format!(
            "'{}' may not give '{}' back: at {coverage}x coverage ({}) about {:.0}% of the strands are lost or read wrong, and it gets {parity} parity strands a stripe. {back}; {}",
            store.pool, store.file, pool.profile, expected.missing, expected.advice(size.is_none().then_some(bytes))
        ));
    }

    /// [`Self::check_expected_recovery`] of a Fountain file: by files that were
    /// counted, and no more than they show.
    fn check_fountain_recovery(&mut self, store: &StoreOp, profile: Profile, coverage: usize) {
        let files = recovery::fountain_files(profile, coverage);
        let size = self.size_of(&store.file);
        let Some(like) = recovery::fountain_like(&files, size.unwrap_or(recovery::UNSEEN_BYTES)) else { return };
        if like.percent() >= store.options.expect_recovery_gt.unwrap_or(recovery::EXPECTED_PERCENT) {
            return;
        }
        let file = size.map_or_else(|| "The file is not here to see how large it is".to_string(), |bytes| format!("This one has {}", recovery::size_text(bytes)));
        self.report.warning(store.span, "E-STORE-UNLIKELY-RECOVERY", format!(
            "'{}' may not give '{}' back: of Fountain files at {coverage}x coverage ({profile}) {} came back when they were counted. {file}. {}",
            store.pool, store.file, recovery::fountain_counts(&files), recovery::FOUNTAIN_ADVICE
        ));
    }

    /// How many bytes the file has that a store names, if the program says
    /// outright which it is and it lies where the run would look. Only a path
    /// that goes on from the program's folder is looked at: an editor checks a
    /// program that it only opens, and another one can lead to any machine.
    fn size_of(&self, file: &FileArg) -> Option<usize> {
        let path = match file {
            FileArg::Quoted(path) => path,
            FileArg::Name(name) => self.path_in(name)?,
        };
        let path = Path::new(path);
        if path.components().any(|part| matches!(part, Component::Prefix(_) | Component::RootDir)) {
            return None;
        }
        let found = std::fs::metadata(self.folder.as_ref()?.join(path)).ok().filter(std::fs::Metadata::is_file)?;
        usize::try_from(found.len()).ok()
    }

    /// The path that the variable `name` holds, if it was given one as text or
    /// is another name for one that was. What a parameter holds is not known.
    fn path_in(&self, name: &str) -> Option<&str> {
        /// Names that one can be another of, and no further.
        const MOST_NAMES: usize = 16;
        let mut name = name;
        for _ in 0..MOST_NAMES {
            name = match &self.bindings.get(name)?.expr {
                Expr::StringLiteral(path) => return Some(path),
                Expr::Variable(other) if other != name => other,
                Expr::FunctionCall { name, args, .. } if BuiltIn::named(name) == Some(BuiltIn::Protect) => match args.first()? {
                    Expr::Variable(data) => data,
                    _ => return None,
                },
                _ => return None,
            };
        }
        None
    }

    /// Warns of a store whose reads leave more errors than the guarantee its
    /// file was protected for (`protect data for guarantee`) has. Without a
    /// `coverage` of its own, a store says nothing of how often it is read.
    fn check_guarantee(&mut self, store: &StoreOp, profile: Option<Profile>) {
        let FileArg::Name(name) = &store.file else { return };
        let (Some(&guaranteed), Some(profile), Some(coverage)) = (self.guarantees.get(name), profile, store.options.coverage) else { return };
        let left = consensus_error_rate_percent(profile_error_rate_percent(profile), coverage);
        if left > guaranteed + RATE_TOLERANCE_PERCENT {
            self.report.warning(store.span, "E-PROTECT-UNMET", format!(
                "'{name}' is protected for a recovery with {}% error, and a consensus of {coverage} reads from '{}' ({profile}) leaves {}%; raise `coverage`, or protect it for less",
                percent(guaranteed), store.pool, percent(left)
            ));
        }
    }

    fn check_delete(&mut self, delete: &DeleteOp) {
        self.note_voids(&delete.file, &delete.pool, delete.span);
        if !self.is_pool(&delete.pool) {
            self.report.error(delete.span, "E-DELETE-POOL-UNDECLARED", format!("delete target pool {}", self.undeclared_pool(&delete.pool, delete.span)));
        }
        if !delete_has_required_confirmation(delete) {
            self.report.error(delete.span, "E-DELETE-UNCONFIRMED", format!(
                "delete '{}' from '{}' has Destructive effect and requires explicit physical key confirmation",
                delete.file, delete.pool
            ));
        }
    }

    fn check_retrieve(&mut self, retrieve: &RetrieveOp) {
        self.note_void(&retrieve.pool, Role::Pool, retrieve.span);
        if !self.is_pool(&retrieve.pool) {
            self.report.error(retrieve.span, "E-RETRIEVE-POOL-UNDECLARED", format!("retrieve source pool {}", self.undeclared_pool(&retrieve.pool, retrieve.span)));
        }
        for condition in &retrieve.query {
            let Some(why) = crate::query::never_holds(condition) else { continue };
            match condition.field.to_ascii_lowercase().as_str() {
                "tag" | "date" | "size" | "name" | "type" => {
                    self.report.warning(retrieve.span, "E-RETRIEVE-CONDITION", format!("this condition holds for no file: {why}"));
                }
                other => self.report.warning(retrieve.span, "E-RETRIEVE-UNINDEXED-FIELD", format!(
                    "query field '{other}' is not indexed by the current VFS search backend, so no file is found: {why}"
                )),
            }
        }
    }

    fn check_pipeline(&mut self, pipeline: &PipelineDecl) {
        let mut saw_encode = false;
        let mut saw_protect = false;
        let mut saw_store = false;
        for step in &pipeline.steps {
            match step {
                PipelineStep::Encode { .. } => {
                    saw_encode = true;
                }
                PipelineStep::Protect { redundancy } => {
                    saw_protect = true;
                    if *redundancy == 1 {
                        self.report.warning(pipeline.span, "E-PIPELINE-LOW-REDUNDANCY", format!("pipeline '{}' protects with only 1x redundancy", pipeline.name));
                    }
                }
                PipelineStep::Store { pool } => {
                    saw_store = true;
                    self.note_void(pool, Role::Pool, pipeline.span);
                    if !self.is_pool(pool) {
                        self.report.error(pipeline.span, "E-PIPELINE-POOL-UNDECLARED", format!("pipeline '{}' stores into an undeclared pool: {}", pipeline.name, self.undeclared_pool(pool, pipeline.span)));
                    }
                }
                PipelineStep::VerifyRoundtrip => {}
            }
        }
        if saw_store && !saw_encode {
            self.report.error(pipeline.span, "E-PIPELINE-STORE-BEFORE-ENCODE", format!("pipeline '{}' stores data before an encode step", pipeline.name));
        }
        if saw_store && !saw_protect {
            self.report.warning(pipeline.span, "E-PIPELINE-STORE-WITHOUT-PROTECT", format!("pipeline '{}' stores without an explicit protect step", pipeline.name));
        }
    }
}

/// Levenshtein edit distance (case-insensitive), used only for "did you
/// mean X?" suggestions -- inputs are identifier-length strings against at
/// most a few dozen candidates per scope, so the classic O(nm) DP table is
/// plenty fast; no need for a fuzzy-matching crate at this scale.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_ascii_lowercase().chars().collect();
    let b: Vec<char> = b.to_ascii_lowercase().chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        curr[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            curr[j] = (prev[j] + 1).min(curr[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// The closest name to `target` among `candidates` within edit distance 2
/// (typo-sized) -- `None` if nothing is close enough to be worth
/// suggesting, so a "did you mean X?" never fires on a wild guess. Of several
/// that are equally close it is the first by the alphabet: many candidates come
/// out of a hash map, which has them in another order each time.
pub(crate) fn suggest_name(target: &str, candidates: &[String]) -> Option<String> {
    candidates
        .iter()
        .map(|c| (c.clone(), edit_distance(target, c)))
        .filter(|(_, dist)| *dist <= 2 && *dist > 0)
        .min_by(|(name, dist), (other, far)| dist.cmp(far).then_with(|| name.cmp(other)))
        .map(|(name, _)| name)
}

pub(crate) fn did_you_mean(suggestion: Option<String>) -> String {
    match suggestion {
        Some(name) => format!(" (did you mean '{}'?)", name),
        None => String::new(),
    }
}

/// The loop variable `name` stands for here, if it does.
fn loop_var<'a>(name: &str, vars: &'a [LoopVar]) -> Option<&'a LoopVar> {
    vars.iter().rev().find(|var| var.name == name).filter(|var| !var.hidden)
}

fn write_out_name(name: &mut String, vars: &[LoopVar]) {
    if let Some(var) = loop_var(name, vars) {
        *name = var.item.clone();
    }
}

/// A quoted file name is never a loop variable, whatever it says.
fn write_out_file(file: &mut FileArg, vars: &[LoopVar]) {
    if let FileArg::Name(name) = file {
        if let Some(var) = loop_var(name, vars) {
            *file = if var.quoted { FileArg::Quoted(var.item.clone()) } else { FileArg::Name(var.item.clone()) };
        }
    }
}

/// Whether an operation is written in `expr`, outside closures, or anything
/// else that is done with a pool by its name.
fn has_operation(expr: &Expr) -> bool {
    match expr {
        Expr::StoreExpr(_) | Expr::RetrieveExpr(_) | Expr::DeleteExpr(_) | Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => true,
        Expr::FunctionCall { args, .. } => args.iter().any(has_operation),
        Expr::BinaryOp { left, right, .. } => has_operation(left) || has_operation(right),
        Expr::Chain { terms, .. } => terms.iter().any(has_operation),
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => has_operation(inner),
        Expr::EnumConstruct { payload, .. } => payload.as_deref().is_some_and(has_operation),
        Expr::Match { scrutinee, arms } => has_operation(scrutinee) || arms.iter().any(|arm| has_operation(&arm.body)),
        Expr::Variable(_) | Expr::StringLiteral(_) | Expr::Number(_) | Expr::Closure { .. } => false,
    }
}

/// Whether a closure literal is written in `expr`.
fn has_closure(expr: &Expr) -> bool {
    match expr {
        Expr::Closure { .. } => true,
        Expr::FunctionCall { args, .. } => args.iter().any(has_closure),
        Expr::BinaryOp { left, right, .. } => has_closure(left) || has_closure(right),
        Expr::Chain { terms, .. } => terms.iter().any(has_closure),
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => has_closure(inner),
        Expr::EnumConstruct { payload, .. } => payload.as_deref().is_some_and(has_closure),
        Expr::Match { scrutinee, arms } => has_closure(scrutinee) || arms.iter().any(|arm| has_closure(&arm.body)),
        Expr::SimulatePool { .. }
        | Expr::SynthesizePool { .. }
        | Expr::SequencePool { .. }
        | Expr::Variable(_)
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_) => false,
    }
}

/// Whether anything in `body`, closures and blocks included, takes `name`:
/// a declaration, a closure's parameter, a pattern or a loop.
fn takes_name(body: &[Declaration], name: &str) -> bool {
    fn within(expr: &Expr, name: &str) -> bool {
        match expr {
            Expr::Closure { params, body, .. } => params.iter().any(|param| param.name == name) || takes_name(body, name),
            Expr::Match { scrutinee, arms } => {
                within(scrutinee, name) || arms.iter().any(|arm| arm.binding.as_deref() == Some(name) || within(&arm.body, name))
            }
            Expr::FunctionCall { args, .. } => args.iter().any(|arg| within(arg, name)),
            Expr::BinaryOp { left, right, .. } => within(left, name) || within(right, name),
            Expr::Chain { terms, .. } => terms.iter().any(|term| within(term, name)),
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => within(inner, name),
            Expr::EnumConstruct { payload, .. } => payload.as_deref().is_some_and(|inner| within(inner, name)),
            Expr::SimulatePool { .. }
            | Expr::SynthesizePool { .. }
            | Expr::SequencePool { .. }
            | Expr::Variable(_)
            | Expr::StringLiteral(_)
            | Expr::Number(_)
            | Expr::StoreExpr(_)
            | Expr::RetrieveExpr(_)
            | Expr::DeleteExpr(_) => false,
        }
    }
    body.iter().any(|decl| match decl {
        Declaration::Let(d) => d.name == name || within(&d.expr, name),
        Declaration::Pool(d) => d.name == name,
        Declaration::Strand(d) => d.name == name,
        Declaration::Sequence(d) => d.name == name,
        Declaration::If(d) => takes_name(&d.then_branch, name) || d.else_branch.as_deref().is_some_and(|branch| takes_name(branch, name)),
        Declaration::For(d) => d.binding == name || takes_name(&d.body, name),
        Declaration::Test(d) => takes_name(&d.body, name),
        // A function's body sees none of the names around it, and an
        // operation binds none.
        Declaration::Function(_) | Declaration::Operation(_) | Declaration::Pipeline(_) | Declaration::Import(_) | Declaration::Enum(_) => false,
    })
}

/// A `let` annotation with its type parameters replaced by the profiles
/// they stand for, as NucleScript 1.0 did it: a `Pool<P>`, also inside a
/// `Result`. It left a `Fn(...)` type alone (see `with_profiles`).
fn substitute_annotation(ty: &TypeExpr, substitution: &HashMap<String, PoolState>) -> TypeExpr {
    match ty {
        TypeExpr::Result(ok, err) => {
            TypeExpr::Result(Box::new(substitute_annotation(ok, substitution)), Box::new(substitute_annotation(err, substitution)))
        }
        _ => substitute_pool_state(ty, substitution),
    }
}

/// `ty` with its type parameters replaced by the profiles they stand for,
/// wherever in it they are.
fn substitute(ty: &TypeExpr, types: &HashMap<String, PoolState>) -> TypeExpr {
    match ty {
        TypeExpr::Result(ok, err) => TypeExpr::Result(Box::new(substitute(ok, types)), Box::new(substitute(err, types))),
        TypeExpr::Fn(params, returns, ceiling) => TypeExpr::Fn(params.iter().map(|param| substitute(param, types)).collect(), Box::new(substitute(returns, types)), *ceiling),
        _ => substitute_pool_state(ty, types),
    }
}

/// Writes the body of a generic function or closure out for one call, with the
/// profile that each type parameter stands for in its place, in the closures
/// there too. A closure or function that declares a type parameter of its own
/// keeps that, and so does the annotation of a name for one: `generic` has the
/// names for such closures so far, and what they declare.
fn with_profiles(body: &mut [Declaration], types: &HashMap<String, PoolState>, generic: &mut HashMap<String, Vec<String>>) {
    for decl in body {
        match decl {
            Declaration::Let(binding) => {
                let own = match &binding.expr {
                    Expr::Closure { type_params, .. } => type_params.clone(),
                    Expr::Variable(name) => generic.get(name).cloned().unwrap_or_default(),
                    _ => Vec::new(),
                };
                binding.annotation = substitute(&binding.annotation, &without(types, &own));
                closures_with_profiles(&mut binding.expr, types, generic);
                if own.is_empty() {
                    generic.remove(&binding.name);
                } else {
                    generic.insert(binding.name.clone(), own);
                }
            }
            Declaration::Operation(Operation::Assert(assert)) => closures_with_profiles(&mut assert.condition, types, generic),
            Declaration::If(d) => {
                with_profiles(&mut d.then_branch, types, generic);
                with_profiles(d.else_branch.as_deref_mut().unwrap_or_default(), types, generic);
            }
            Declaration::For(d) => with_profiles(&mut d.body, types, generic),
            Declaration::Test(d) => with_profiles(&mut d.body, types, &mut generic.clone()),
            Declaration::Function(d) => {
                let types = without(types, &d.type_params);
                d.params.iter_mut().for_each(|param| param.ty = substitute(&param.ty, &types));
                d.return_type = substitute(&d.return_type, &types);
                with_profiles(&mut d.body, &types, &mut HashMap::new());
            }
            Declaration::Operation(_)
            | Declaration::Pipeline(_)
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Enum(_) => {}
        }
    }
}

/// The same for the closures in an expression.
fn closures_with_profiles(expr: &mut Expr, types: &HashMap<String, PoolState>, generic: &HashMap<String, Vec<String>>) {
    let within = |inner: &mut Expr| closures_with_profiles(inner, types, generic);
    match expr {
        Expr::Closure { type_params, params, return_type, body, span: _ } => {
            let types = without(types, type_params);
            let mut generic = generic.clone();
            for param in params {
                param.ty = substitute(&param.ty, &types);
                generic.remove(&param.name);
            }
            *return_type = substitute(return_type, &types);
            with_profiles(body, &types, &mut generic);
        }
        Expr::FunctionCall { name: _, args, explicit_type_args: _ } => args.iter_mut().for_each(within),
        Expr::Chain { op: _, terms } => terms.iter_mut().for_each(within),
        Expr::BinaryOp { op: _, left, right } => {
            within(left);
            within(right);
        }
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => within(inner),
        Expr::EnumConstruct { enum_name: _, variant: _, payload } => payload.iter_mut().for_each(|inner| within(inner)),
        Expr::Match { scrutinee, arms } => {
            within(scrutinee);
            arms.iter_mut().for_each(|arm| within(&mut arm.body));
        }
        Expr::SimulatePool { .. }
        | Expr::SynthesizePool { .. }
        | Expr::SequencePool { .. }
        | Expr::Variable(_)
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_) => {}
    }
}

/// `types` for a scope that declares the type parameters `own` itself.
fn without(types: &HashMap<String, PoolState>, own: &[String]) -> HashMap<String, PoolState> {
    types.iter().filter(|(name, _)| !own.contains(name)).map(|(name, state)| (name.clone(), state.clone())).collect()
}

/// Resolves a generic function's return type for one specific call, by
/// replacing any `PoolState::Var` it contains with the concrete state
/// `substitution` unified for that variable at this call site (see
/// `infer_expr`'s `FunctionCall` arm). A no-op for a non-generic
/// function's return type (nothing to substitute), and for a `Var` that
/// -- despite `E-TYPE-PARAM-UNRESOLVED` guarding against this at the one
/// call site above -- somehow isn't in `substitution`, in which case the
/// type is returned unchanged rather than panicking. Only `TypeExpr::Pool`
/// can ever contain a `PoolState`, so this is the only case that does
/// anything.
fn substitute_pool_state(ty: &TypeExpr, substitution: &HashMap<String, PoolState>) -> TypeExpr {
    match ty {
        TypeExpr::Pool(pool_type) => match &pool_type.state {
            PoolState::Var(t) => match substitution.get(t) {
                Some(resolved) => TypeExpr::Pool(PoolType { state: resolved.clone(), error_rate_percent: pool_type.error_rate_percent }),
                None => ty.clone(),
            },
            _ => ty.clone(),
        },
        _ => ty.clone(),
    }
}

fn nuclescript_constraints() -> ConstraintConfig {
    ConstraintConfig {
        gc_min: 0.40,
        gc_max: 0.60,
        max_homopolymer: 3,
        max_palindrome: 6,
        min_strand_length: 150,
        max_strand_length: 200,
        gc_window_size: 20,
    }
}

fn sequence_literal_constraints() -> ConstraintConfig {
    ConstraintConfig {
        gc_min: 0.40,
        gc_max: 0.60,
        max_homopolymer: 3,
        max_palindrome: 8,
        min_strand_length: 1,
        max_strand_length: 500,
        gc_window_size: 20,
    }
}

fn normalize_sequence_literal(sequence: &str) -> Result<String, String> {
    let mut normalized = String::new();
    for ch in sequence.chars() {
        match ch {
            'A' | 'a' => normalized.push('A'),
            'T' | 't' => normalized.push('T'),
            'G' | 'g' => normalized.push('G'),
            'C' | 'c' => normalized.push('C'),
            '-' | '_' | ' ' | '\t' | '\n' | '\r' => {}
            other => return Err(format!("invalid nucleotide character '{}'", other)),
        }
    }
    if normalized.is_empty() {
        return Err("empty sequence literal".into());
    }
    Ok(normalized)
}

/// The type a `match` produces from two arm types: identical types join to
/// themselves, and two pools in the same state join to that state at the
/// higher of their error rates (unknown if either is unknown), in a `Result`
/// too. Anything else does not join.
fn join_arm_types(a: &TypeExpr, b: &TypeExpr) -> Option<TypeExpr> {
    match (a, b) {
        (TypeExpr::Pool(x), TypeExpr::Pool(y)) if x.state == y.state => {
            let error_rate_percent = x.error_rate_percent.zip(y.error_rate_percent).map(|(p, q)| p.max(q));
            Some(TypeExpr::Pool(PoolType { state: x.state.clone(), error_rate_percent }))
        }
        (TypeExpr::Result(ok, err), TypeExpr::Result(other_ok, other_err)) => {
            Some(TypeExpr::Result(Box::new(join_arm_types(ok, other_ok)?), Box::new(join_arm_types(err, other_err)?)))
        }
        _ => (a == b).then(|| a.clone()),
    }
}

/// Whether two types are the same but for the error rates of pools.
fn same_but_rates(one: &TypeExpr, other: &TypeExpr) -> bool {
    match (one, other) {
        (TypeExpr::Pool(one), TypeExpr::Pool(other)) => one.state == other.state,
        (TypeExpr::Result(ok, err), TypeExpr::Result(other_ok, other_err)) => same_but_rates(ok, other_ok) && same_but_rates(err, other_err),
        _ => one == other,
    }
}

/// A `Recovery` guarantee is supplied as a recovered pool: the
/// `Pool<Recovered>` bindings packages export as recovery profiles.
fn stands_for_recovery(expected: &TypeExpr, given: &TypeExpr) -> bool {
    matches!((expected, given), (TypeExpr::Recovery, TypeExpr::Pool(pool)) if pool.state == PoolState::Recovered)
}

/// The pool in a value of this type, by itself or in a `Result`.
fn given_pool(ty: &TypeExpr) -> Option<&PoolType> {
    match ty {
        TypeExpr::Pool(pool) => Some(pool),
        TypeExpr::Result(ok, _) => if let TypeExpr::Pool(pool) = ok.as_ref() { Some(pool) } else { None },
        _ => None,
    }
}

/// `ty` with that pool replaced.
fn with_given_pool(ty: TypeExpr, replace: impl Fn(&PoolType) -> PoolType) -> TypeExpr {
    match ty {
        TypeExpr::Pool(pool) => TypeExpr::Pool(replace(&pool)),
        TypeExpr::Result(ok, err) => TypeExpr::Result(Box::new(with_given_pool(*ok, replace)), err),
        ty => ty,
    }
}

/// The names of the enums a program declares at its top level, there or in an
/// `if` or a loop.
fn enum_names(declarations: &[Declaration]) -> HashSet<String> {
    let mut names = HashSet::new();
    for declaration in declarations {
        match declaration {
            Declaration::Enum(decl) => {
                names.insert(decl.name.clone());
            }
            Declaration::If(d) => {
                names.extend(enum_names(&d.then_branch));
                names.extend(enum_names(d.else_branch.as_deref().unwrap_or_default()));
            }
            Declaration::For(d) => names.extend(enum_names(&d.body)),
            _ => {}
        }
    }
    names
}

/// The two pools, if both types are of one in the same state. Their error
/// rates may still differ.
fn same_state<'a>(annotation: &'a TypeExpr, inferred: &'a TypeExpr) -> Option<(&'a PoolType, &'a PoolType)> {
    match (annotation, inferred) {
        (TypeExpr::Pool(want), TypeExpr::Pool(got)) if want.state == got.state => Some((want, got)),
        _ => None,
    }
}

/// An error rate for a message: enough places to tell it from the next.
fn percent(rate: f64) -> String {
    let places = if rate == 0.0 { 2 } else { (3 - rate.abs().log10().floor() as i32).clamp(2, 12) as usize };
    let text = format!("{rate:.places$}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catches_undeclared_pool() {
        let program = Program {
            declarations: vec![Declaration::Operation(Operation::Store(StoreOp {
                simulate: false,
                file: "a.txt".into(),
                pool: "archive".into(),
                options: StoreOptions::default(),
                span: Span::default(),
            }))],
        };
        assert!(check_program(&program).has_errors());
    }

    #[test]
    fn accepts_probabilistic_pool_flow() {
        let program = Program {
            declarations: vec![
                Declaration::Pool(PoolDecl {
                    name: "archive".into(),
                    codec: Codec::Ternary,
                    redundancy: 3,
                    profile: Profile::Illumina,
                    storage: None,
                    given_twice: Vec::new(),
                    span: Span::default(),
                    doc: None,
                }),
                Declaration::Let(LetDecl {
                    name: "noisy".into(),
                    annotation: TypeExpr::Pool(PoolType {
                        state: PoolState::Profile(Profile::Illumina),
                        error_rate_percent: Some(0.35),
                    }),
                    expr: Expr::SimulatePool {
                        pool: "archive".into(),
                        profile: Profile::Illumina,
                    },
                    span: Span::default(),
                }),
                Declaration::Let(LetDecl {
                    name: "recovered".into(),
                    annotation: TypeExpr::Pool(PoolType {
                        state: PoolState::Recovered,
                        error_rate_percent: None,
                    }),
                    expr: Expr::FunctionCall {
                        name: "consensus_vote".into(),
                        args: vec![Expr::Variable("noisy".into()), Expr::Number(10.0)],
                        explicit_type_args: Vec::new(),
                    },
                    span: Span::default(),
                }),
            ],
        };
        assert!(!check_program(&program).has_errors());
    }

    #[test]
    fn rejects_wrong_probabilistic_error_annotation() {
        let program = Program {
            declarations: vec![
                Declaration::Pool(PoolDecl {
                    name: "archive".into(),
                    codec: Codec::Ternary,
                    redundancy: 3,
                    profile: Profile::Illumina,
                    storage: None,
                    given_twice: Vec::new(),
                    span: Span::default(),
                    doc: None,
                }),
                Declaration::Let(LetDecl {
                    name: "noisy".into(),
                    annotation: TypeExpr::Pool(PoolType {
                        state: PoolState::Profile(Profile::Illumina),
                        error_rate_percent: Some(9.0),
                    }),
                    expr: Expr::SimulatePool {
                        pool: "archive".into(),
                        profile: Profile::Illumina,
                    },
                    span: Span::default(),
                }),
            ],
        };
        assert!(check_program(&program).has_errors());
    }

    #[test]
    fn rejects_unconfirmed_hardware_effect() {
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
                        confirmed: false,
                    },
                    span: Span::default(),
                }),
            ],
        };
        assert!(check_program(&program).has_errors());
    }

    #[test]
    fn accepts_confirmed_effects() {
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
                Declaration::Operation(Operation::Delete(DeleteOp {
                    file: "old.bin".into(),
                    pool: "archive".into(),
                    confirmed: true,
                    span: Span::default(),
                })),
            ],
        };
        assert!(!check_program(&program).has_errors());
    }

    #[test]
    fn rejects_unconfirmed_destructive_effect() {
        let program = Program {
            declarations: vec![
                Declaration::Pool(PoolDecl {
                    name: "archive".into(),
                    codec: Codec::Ternary,
                    redundancy: 3,
                    profile: Profile::Illumina,
                    storage: None,
                    given_twice: Vec::new(),
                    span: Span::default(),
                    doc: None,
                }),
                Declaration::Operation(Operation::Delete(DeleteOp {
                    file: "old.bin".into(),
                    pool: "archive".into(),
                    confirmed: false,
                    span: Span::default(),
                })),
            ],
        };
        assert!(check_program(&program).has_errors());
    }

    #[test]
    fn validates_package_imports() {
        let program = Program {
            declarations: vec![Declaration::Import(ImportDecl {
                source: "nuclescript/presets".into(),
                items: vec![ImportItem {
                    name: "medical_archive".into(),
                    alias: None,
                }],
                span: Span::default(),
            })],
        };
        assert!(!check_program(&program).has_errors());
    }

    #[test]
    fn rejects_unknown_package_imports() {
        let program = Program {
            declarations: vec![Declaration::Import(ImportDecl {
                source: "nuclescript/presets".into(),
                items: vec![ImportItem {
                    name: "missing".into(),
                    alias: None,
                }],
                span: Span::default(),
            })],
        };
        assert!(check_program(&program).has_errors());
    }
}
