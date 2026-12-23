//! Semantic analysis and biological constraint checking for NucleScript.

use crate::ast::*;
use crate::effects::{delete_has_required_confirmation, enums_in, operation_effect, Bound, EffectSet, ProgramEffects, Scope};
use crate::package::{package_exists, resolve_import};
use crate::probabilistic::{consensus_error_rate_percent, profile_error_rate_percent, ProbPoolType};
use nucle_codec::base::DnaStrand;
use nucle_codec::constraints::{ConstraintConfig, ConstraintValidator};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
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
    check_and_desugar(program).0
}

/// Type-checks `program` and resolves every `if`/`for` away, producing a
/// plain, control-flow-free `Program` -- `codegen`/`middle`/`sim_backend`
/// consume this output, never the original `program`, so they never need
/// to know `Declaration::If`/`Declaration::For` exist. See `IfDecl`'s and
/// `ForDecl`'s doc comments in `ast.rs` for why this is a compile-time
/// desugaring pass rather than runtime branching.
pub fn check_and_desugar(program: &Program) -> (TypeReport, Program) {
    let mut checker = TypeChecker::default();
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
    let mut checker = TypeChecker::default();
    let _ = checker.check(program);
    let symbols = SymbolTable {
        pools: checker.pools,
        functions: Rc::unwrap_or_clone(checker.functions),
        strands: checker.strands,
        sequences: checker.sequences,
        bindings: checker.bindings,
        enums: checker.enums,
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

#[derive(Default, Clone)]
struct TypeChecker {
    pools: HashMap<String, PoolDecl>,
    pool_bindings: HashMap<String, ProbPoolType>,
    bindings: HashMap<String, LetDecl>,
    strands: HashMap<String, Span>,
    sequences: HashMap<String, Span>,
    /// Shared by the checker of every body, which only read it.
    functions: Rc<HashMap<String, FunctionDecl>>,
    /// True while the program-level pass is checking bodies after first
    /// collecting every top-level function signature. A `test` block's
    /// functions are still registered as its fresh body checker meets them.
    functions_predeclared: bool,
    /// Bindings whose inferred type is `Result<Ok, Err>` -- parallel to
    /// `pool_bindings`, but for the structurally different "this is a
    /// Result, not a pool" shape `infer_expr` has no room for (see
    /// `infer_result_expr`).
    result_bindings: HashMap<String, (TypeExpr, TypeExpr)>,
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
    closures: HashMap<String, (Vec<String>, Vec<TypeExpr>, TypeExpr)>,
    /// The bodies of the closure literals `let`-bound in scope, each with a
    /// number of its own, so a call to a generic one can check its body
    /// again with the call's profiles (`check_instantiation`). What a
    /// closure does when called is in `scope`, not here.
    closure_decls: HashMap<String, (u64, FunctionDecl)>,
    /// What each function of the program does when called.
    effects: Rc<ProgramEffects>,
    /// What each name in scope does when called: closures, `Fn` parameters,
    /// and names that hold something else and so hide a closure. It follows
    /// the same rule as `closures` (the innermost binding of a name is what
    /// a call runs), and `effects` reads it.
    scope: Scope,
    /// The `(Ok, Err)` pair of the function/closure currently being
    /// type-checked, if it declares a `Result<...>` return type -- `None`
    /// at top level (a `?` outside any function) and for a non-`Result`-
    /// returning function/closure, both of which make `?` invalid. Set
    /// once in `check_function`/`check_closure_expr` before the body is
    /// checked, from that function/closure's *own* declared return type
    /// -- a closure's `?` always validates against the closure's own
    /// signature, never an outer function's, even though the closure's
    /// checker otherwise inherits the outer scope's bindings for capture.
    enclosing_result_return: Option<(TypeExpr, TypeExpr)>,
    /// User-declared `enum`s, registered incrementally as
    /// `check_declaration_single` walks `Declaration::Enum` entries --
    /// same "declare before use" convention `pools`/`functions` already
    /// have. `Result<T, E>` is never an entry here; see `TypeExpr::Enum`'s
    /// own doc comment for why it stays its own privileged type.
    enums: HashMap<String, EnumDecl>,
    /// User-enum-typed `let` bindings AND function/closure *parameters*
    /// -- parallel to `pool_bindings`/`result_bindings`, but
    /// specifically for the case a parameter has no `LetDecl` of its own
    /// to register in `self.bindings` (which only ever holds real `let`
    /// declarations, so a `RecoveryPlan`-typed parameter would otherwise
    /// be invisible to `infer_scrutinee_kind`'s `Expr::Variable` lookup).
    /// A `let`-bound enum variable is tracked here too (redundantly with
    /// `self.bindings`) purely so `infer_scrutinee_kind` has one map to
    /// check regardless of which kind of binding it is.
    enum_bindings: HashMap<String, String>,
    /// Which instances of generic bodies are covered already; see
    /// `check_instantiation`.
    instances: Instances,
    /// The profiles a generic body is being checked with, while
    /// `check_instantiation` checks it concretely: a `let` annotation
    /// naming a type parameter means that profile there.
    type_substitution: HashMap<String, PoolState>,
    /// The body of each closure literal in the `let` being checked, with
    /// its `if`s and list `for`s resolved, so the program that runs holds
    /// these and not what the source had. Keyed by the address of the
    /// literal's own body, which identifies it for as long as the `let` is
    /// borrowed: its span does not, since every declaration spliced in by
    /// an `import` has the import's.
    resolved_closures: HashMap<usize, Vec<Declaration>>,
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
    report: TypeReport,
}

/// One variant's name and (optional) payload type, in declaration order
/// -- the "shape" a `match`'s scrutinee is checked against,
/// whether that shape comes from the built-in Result pseudo-enum or a
/// real user `EnumDecl`. See `TypeChecker::check_match`.
struct VariantSignature {
    name: String,
    payload_ty: Option<TypeExpr>,
}

/// What a name stood for in every table before an inner binding took it:
/// see `TypeChecker::hide_name`.
struct HiddenName {
    binding: Option<LetDecl>,
    pool: Option<ProbPoolType>,
    result: Option<(TypeExpr, TypeExpr)>,
    enum_name: Option<String>,
    closure: Option<(Vec<String>, Vec<TypeExpr>, TypeExpr)>,
    closure_decl: Option<(u64, FunctionDecl)>,
    strand: Option<Span>,
    sequence: Option<Span>,
    does: Option<Rc<Bound>>,
    loop_vars: Vec<LoopVar>,
}

/// The variable of a loop over a list while a copy of the body is checked.
/// The program that runs has no such variable: wherever the source names
/// it, the copy names the item (see `TypeChecker::written_out`).
#[derive(Debug, Clone)]
struct LoopVar {
    name: String,
    /// What the copy says instead, and whether that is a quoted name.
    item: String,
    quoted: bool,
    /// The item holds a closure, so a call through the variable is one too.
    /// Otherwise the call means what it means without the loop.
    callable: bool,
    /// Another name for what the item names, bound before the first copy
    /// when something in the body takes the item's name. From there on it
    /// stands in for the item.
    spare: Option<Rc<Spare>>,
    /// Something in the body has taken the variable's own name.
    hidden: bool,
}

#[derive(Debug)]
struct Spare {
    name: String,
    used: Cell<bool>,
}

impl LoopVar {
    /// Follows a binding of `name`, which hides the variable or its item.
    fn hide(&mut self, name: &str) {
        self.hidden |= self.name == name;
        self.hide_item(name);
    }

    fn hide_item(&mut self, name: &str) {
        if !self.quoted && self.item == name {
            if let Some(spare) = &self.spare {
                spare.used.set(true);
                self.item = spare.name.clone();
            }
        }
    }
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
}

/// One generic body to check with the profiles a call gives it
/// (`archive<P = Nanopore>`).
struct Instance {
    /// Tells the instance from every other, those of other functions and
    /// closures of the same name included.
    key: String,
    callee: FunctionDecl,
    substitution: HashMap<String, PoolState>,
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
fn in_untaken_branch(diagnostic: Diagnostic) -> Option<Diagnostic> {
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

impl TypeChecker {
    /// Type-checks every declaration and returns the desugared program:
    /// each `Declaration::If`/`Declaration::For` is replaced by the
    /// declarations of its resolved branch/unrolled iterations, so the
    /// result never contains either variant.
    fn check(&mut self, program: &Program) -> Program {
        let expanded = crate::imports::expand_imports(program);
        let program = &expanded;
        NEXT_NUMBER.with(|n| n.set(0));
        self.predeclare_functions(program);
        let enums = enums_in(&program.declarations);
        self.effects = Rc::new(ProgramEffects::new(&self.functions, enums.iter().copied()));
        // What a function does is what its body does once its blocks are
        // resolved. Which branch an `if` takes does not depend on effects,
        // so a first look at the program resolves them, and what it
        // complains about is left for the second to say.
        if self.functions.values().any(|func| has_blocks(&func.body)) {
            let resolved: HashMap<String, FunctionDecl> = self
                .clone()
                .check_declarations(program)
                .into_iter()
                .filter_map(|decl| if let Declaration::Function(func) = decl { Some((func.name.clone(), func)) } else { None })
                .collect();
            self.effects = Rc::new(ProgramEffects::new(&resolved, enums));
        }
        let checked = Program { declarations: self.check_declarations(program) };
        self.functions_predeclared = false;
        crate::operands::check(&checked, &mut self.report);
        checked
    }

    fn check_declarations(&mut self, program: &Program) -> Vec<Declaration> {
        program.declarations.iter().flat_map(|declaration| self.check_declaration_single(declaration)).collect()
    }

    /// Collect top-level signatures before checking any body, making
    /// forward calls and mutually-referenced signatures independent of
    /// source order while keeping duplicate diagnostics deterministic.
    fn predeclare_functions(&mut self, program: &Program) {
        self.functions_predeclared = true;
        for declaration in &program.declarations {
            let Declaration::Function(function) = declaration else { continue };
            if self.functions.contains_key(&function.name) {
                self.report.error(function.span, "E-FUNCTION-DUPLICATE", format!(
                    "function '{}' is declared more than once", function.name
                ));
            } else {
                Rc::make_mut(&mut self.functions).insert(function.name.clone(), function.clone());
            }
        }
    }

    /// Checks one declaration and returns its desugared form: every
    /// variant except `If`/`For` type-checks itself and passes through
    /// unchanged (as a one-element `Vec`); `If`/`For` expand into zero or
    /// more declarations from their resolved branch/unrolled body. A
    /// nested `Function`'s body is recursively desugared the same way, so
    /// control flow inside a function body is resolved too.
    fn check_declaration_single(&mut self, declaration: &Declaration) -> Vec<Declaration> {
        let written_out = self.written_out(declaration);
        let declaration = written_out.as_ref().unwrap_or(declaration);
        match declaration {
            Declaration::Import(import) => {
                self.check_import(import);
                vec![declaration.clone()]
            }
            Declaration::Pool(pool) => {
                self.check_pool(pool);
                vec![declaration.clone()]
            }
            Declaration::Strand(strand) => {
                self.check_strand(strand);
                vec![declaration.clone()]
            }
            Declaration::Sequence(sequence) => {
                self.check_sequence(sequence);
                vec![declaration.clone()]
            }
            Declaration::Let(binding) => {
                self.resolved_closures.clear();
                self.check_let(binding);
                self.loop_vars.iter_mut().for_each(|var| var.hide(&binding.name));
                let expr = with_resolved_closures(&binding.expr, &self.resolved_closures);
                vec![Declaration::Let(LetDecl { expr, ..binding.clone() })]
            }
            Declaration::Operation(Operation::Store(store)) => {
                self.check_store(store);
                vec![declaration.clone()]
            }
            Declaration::Operation(Operation::Retrieve(retrieve)) => {
                self.check_retrieve(retrieve);
                vec![declaration.clone()]
            }
            Declaration::Operation(Operation::Delete(delete)) => {
                self.check_delete(delete);
                vec![declaration.clone()]
            }
            Declaration::Operation(Operation::Assert(assert)) => {
                self.check_assert(assert);
                vec![declaration.clone()]
            }
            Declaration::Operation(Operation::Decode(decode)) => {
                if decode.expect_recovery_gt.is_some_and(|p| !(0.0..100.0).contains(&p)) {
                    self.report.error(decode.span, "E-DECODE-EXPECT-INVALID", "decode reads can only expect recovery above a percentage from 0 up to, but not including, 100");
                }
                vec![declaration.clone()]
            }
            Declaration::Pipeline(pipeline) => {
                self.check_pipeline(pipeline);
                vec![declaration.clone()]
            }
            // One in an `if` or a loop is not one of the program's functions,
            // and must not become one when the block is written out.
            Declaration::Function(func) if self.functions_predeclared && self.in_block => {
                self.check_function(func);
                vec![]
            }
            Declaration::Function(func) => vec![Declaration::Function(self.check_function(func))],
            Declaration::If(if_decl) => self.check_if(if_decl),
            Declaration::For(for_decl) => self.check_for(for_decl),
            Declaration::Test(test) => vec![Declaration::Test(self.check_test(test))],
            Declaration::Enum(enum_decl) => {
                self.check_enum(enum_decl);
                vec![declaration.clone()]
            }
        }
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
        match self.eval_condition(&assert.condition, assert.span, "assert") {
            Some(true) | None => {}
            Some(false) => {
                let message = assert.message.clone().unwrap_or_else(|| "assertion failed".to_string());
                self.report.error(assert.span, "E-ASSERTION-FAILED", message);
            }
        }
    }

    /// Type-checks a test body in a scope that inherits everything the
    /// program declared at top level before it: pools, functions, enums,
    /// and top-level `let`/`strand`/`seq` bindings, including probabilistic
    /// pools, so `assert noisy < 1.0` can inspect a pool the program
    /// simulated. `codegen::execute_test` runs it with the same names. Each
    /// test gets its own copy, so one test's local `let`s are never visible
    /// to another.
    fn check_test(&mut self, test: &TestDecl) -> TestDecl {
        let mut body_checker = TypeChecker {
            pools: self.pools.clone(),
            pool_bindings: self.pool_bindings.clone(),
            bindings: self.bindings.clone(),
            strands: self.strands.clone(),
            sequences: self.sequences.clone(),
            result_bindings: self.result_bindings.clone(),
            closures: self.closures.clone(),
            closure_decls: self.closure_decls.clone(),
            effects: self.effects.clone(),
            scope: self.scope.clone(),
            functions: self.functions.clone(),
            enums: self.enums.clone(),
            enum_bindings: self.enum_bindings.clone(),
            loop_vars: self.loop_vars.clone(),
            ..Default::default()
        };

        let mut desugared_body = Vec::new();
        for decl in &test.body {
            desugared_body.extend(body_checker.check_declaration_single(decl));
        }
        self.report.diagnostics.extend(body_checker.report.diagnostics);

        TestDecl { name: test.name.clone(), body: desugared_body, span: test.span }
    }

    /// Evaluates `condition` at compile time and keeps only the taken
    /// branch (see `IfDecl`'s doc comment). Returns that branch's desugared
    /// declarations, or an empty `Vec` if `condition` couldn't be evaluated
    /// (the error is already recorded by `eval_condition`).
    ///
    /// The untaken branch is checked too, on a copy of the checker so that
    /// nothing it declares leaks into the program, and each error it would
    /// raise is reported as an `E-IF-UNTAKEN-BRANCH` warning. NucleScript
    /// 1.x promises no new errors on programs 1.0 accepted, so a mistake
    /// in a branch that does not run is a warning until 2.0.
    fn check_if(&mut self, if_decl: &IfDecl) -> Vec<Declaration> {
        let Some(taken) = self.eval_condition(&if_decl.condition, if_decl.span, "if") else {
            return Vec::new();
        };
        let else_branch = if_decl.else_branch.as_deref().unwrap_or(&[]);
        let (branch, untaken): (&[Declaration], &[Declaration]) =
            if taken { (&if_decl.then_branch, else_branch) } else { (else_branch, &if_decl.then_branch) };
        let around = std::mem::replace(&mut self.in_block, true);
        self.check_untaken_branch(untaken);
        let mut out = Vec::new();
        for decl in branch {
            out.extend(self.check_declaration_single(decl));
        }
        self.in_block = around;
        out
    }

    /// Checks the branch an `if` does not take, on a copy of this checker,
    /// and reports each of its errors as an `E-IF-UNTAKEN-BRANCH` warning.
    fn check_untaken_branch(&mut self, branch: &[Declaration]) {
        if branch.is_empty() {
            return;
        }
        let mut shadow = self.clone();
        shadow.report = TypeReport::default();
        shadow.instances.untaken += 1;
        // A loop item's second name is only bound if what runs needs it.
        for var in &mut shadow.loop_vars {
            var.spare = var.spare.take().map(|spare| Rc::new(Spare { name: spare.name.clone(), used: Cell::new(false) }));
        }
        for decl in branch {
            shadow.check_declaration_single(decl);
        }
        self.report.diagnostics.extend(shadow.report.diagnostics.into_iter().filter_map(in_untaken_branch));
    }

    /// Writes the loop out: a copy of `body` per item, which names the item
    /// where the body names `binding`, each copy checked by itself -- see
    /// `ForDecl`'s doc comment.
    ///
    /// A loop body can bind a name every time round, the same as writing
    /// the unrolled copies one after another with shadowing: each
    /// iteration's `let` replaces the last one's when it is reached, and
    /// not before, since that is when it does as the copies run. The last
    /// iteration's bindings stay visible after the loop.
    ///
    /// The items mean what they mean before the loop. Where a parameter, a
    /// pattern or a `let` in the body has the name of one, that name means
    /// something else from there on, in this copy or, for a `let`, the next
    /// ones too, so the item gets a second name that nothing else has.
    fn check_for(&mut self, for_decl: &ForDecl) -> Vec<Declaration> {
        if let Some(pool) = &for_decl.files_of {
            return self.check_files_loop(for_decl, pool);
        }
        let body_lets: Vec<String> = for_decl
            .body
            .iter()
            .filter_map(|d| match d {
                Declaration::Let(l) => Some(l.name.clone()),
                _ => None,
            })
            .collect();
        let around = std::mem::replace(&mut self.in_block, true);
        let without_loop = self.scope.get(&for_decl.binding);
        let mut copies: Vec<LoopVar> = Vec::new();
        let mut spares: Vec<(Rc<Spare>, LetDecl)> = Vec::new();
        for (i, item) in for_decl.items.iter().enumerate() {
            let quoted = for_decl.literal_items.get(i).copied().unwrap_or(false);
            let mut copy = LoopVar { name: for_decl.binding.clone(), item: item.clone(), quoted, callable: false, spare: None, hidden: false };
            if !quoted {
                copy.callable = self.closures.contains_key(item);
                if let Some(seen) = copies.iter().find(|seen| !seen.quoted && seen.item == *item) {
                    copy.spare = seen.spare.clone();
                } else if takes_name(&for_decl.body, item) {
                    let bound = self.bind_spare(item, for_decl.span);
                    copy.spare = bound.as_ref().map(|(spare, _)| spare.clone());
                    // The name of a file, if of anything: there is no such
                    // variable for the body's to hide.
                    copy.quoted = bound.is_none();
                    spares.extend(bound);
                }
            }
            copies.push(copy);
        }
        // What each copy's variable stands for, worked out before the first
        // copy can bind anything.
        let held: Vec<Option<Rc<Bound>>> =
            copies.iter().map(|copy| if copy.quoted { Some(Scope::quoted_item()) } else { self.scope.get(&copy.item) }).collect();

        let mut out = Vec::new();
        let mut taken: HashSet<String> = HashSet::new();
        let mut without = without_loop;
        for (i, (mut copy, held)) in copies.into_iter().zip(held).enumerate() {
            taken.iter().for_each(|name| copy.hide_item(name));
            let variable = self.scope.bind_item(&for_decl.binding, held, without.as_ref());
            self.loop_vars.push(copy);
            for body_decl in &for_decl.body {
                if let Declaration::Let(binding) = body_decl {
                    // Any other name can be bound again as it is, and `let
                    // f: File = f` still needs what it stands for.
                    if i > 0 && body_lets.contains(&binding.name) && self.is_taken(&binding.name) {
                        self.forget_binding(&binding.name);
                    }
                }
                let checked = self.check_declaration_single(body_decl);
                taken.extend(checked.iter().filter_map(|decl| if let Declaration::Let(binding) = decl { Some(binding.name.clone()) } else { None }));
                out.extend(checked);
            }
            self.loop_vars.pop();
            // The variable ends with the copy, unless a `let` in it took
            // the name.
            let after = self.scope.get(&for_decl.binding);
            if !after.as_ref().is_some_and(|after| Rc::ptr_eq(after, &variable)) {
                without = after;
            }
            self.scope.set(&for_decl.binding, without.clone());
        }
        self.in_block = around;
        let spares = spares.into_iter().filter(|(spare, _)| spare.used.get()).map(|(_, binding)| Declaration::Let(binding));
        spares.chain(out).collect()
    }

    /// Binds a second name to what `item`, an unquoted item of the loop at
    /// `span`, names. `None` when it names nothing.
    fn bind_spare(&mut self, item: &str, span: Span) -> Option<(Rc<Spare>, LetDecl)> {
        let pool_type = |state: PoolState| TypeExpr::Pool(PoolType { state, error_rate_percent: None });
        let annotation = self
            .bindings
            .get(item)
            .map(|binding| binding.annotation.clone())
            .or_else(|| self.pool_bindings.get(item).map(|pool| pool_type(pool.state.clone())))
            .or_else(|| self.pools.get(item).map(|pool| pool_type(PoolState::Profile(pool.profile))))?;
        // No identifier has a quote in it.
        let name = format!("{item}'{}", next_number());
        let binding = LetDecl { name: name.clone(), annotation, expr: Expr::Variable(item.to_string()), span };
        fn copy<T: Clone>(table: &mut HashMap<String, T>, from: &str, to: &str) {
            if let Some(entry) = table.get(from).cloned() {
                table.insert(to.to_string(), entry);
            }
        }
        copy(&mut self.pool_bindings, item, &name);
        copy(&mut self.result_bindings, item, &name);
        copy(&mut self.enum_bindings, item, &name);
        copy(&mut self.closures, item, &name);
        copy(&mut self.closure_decls, item, &name);
        if let Some(pool) = self.pools.get(item).filter(|_| !self.bindings.contains_key(item) && !self.pool_bindings.contains_key(item)) {
            let as_declared = ProbPoolType::new(PoolState::Profile(pool.profile), profile_error_rate_percent(pool.profile));
            self.pool_bindings.insert(name.clone(), as_declared);
        }
        self.bindings.insert(name.clone(), binding.clone());
        let bound = self.scope.get(item);
        self.scope.set(&name, bound);
        Some((Rc::new(Spare { name, used: Cell::new(false) }), binding))
    }

    /// `declaration` with the variables of the loops around it written out as
    /// the items they stand for in this copy. `None` when there are none.
    /// Blocks and closures inside it are left as they are: what is in them
    /// is written out when it is checked, by when it is known which of the
    /// names something in between has taken.
    fn written_out(&self, declaration: &Declaration) -> Option<Declaration> {
        let vars = &self.loop_vars[..];
        if vars.is_empty() {
            return None;
        }
        Some(match declaration {
            Declaration::Let(d) => Declaration::Let(LetDecl { expr: write_out(&d.expr, vars), ..d.clone() }),
            Declaration::Operation(op) => Declaration::Operation(match op {
                Operation::Store(op) => Operation::Store(write_out_store(op, vars)),
                Operation::Retrieve(op) => Operation::Retrieve(write_out_retrieve(op, vars)),
                Operation::Delete(op) => Operation::Delete(write_out_delete(op, vars)),
                Operation::Assert(op) => Operation::Assert(AssertOp { condition: write_out(&op.condition, vars), ..op.clone() }),
                // Its two paths are string literals, never a loop variable.
                Operation::Decode(op) => Operation::Decode(op.clone()),
            }),
            // Its files are always quoted; its pools are names like any other.
            Declaration::Pipeline(d) => Declaration::Pipeline(PipelineDecl {
                steps: d
                    .steps
                    .iter()
                    .map(|step| match step {
                        PipelineStep::Store { pool } => PipelineStep::Store { pool: write_out_name(pool, vars) },
                        step => step.clone(),
                    })
                    .collect(),
                ..d.clone()
            }),
            Declaration::If(d) => Declaration::If(IfDecl { condition: write_out(&d.condition, vars), ..d.clone() }),
            // An unquoted item naming an outer loop's variable takes on the
            // outer item, quoted or not; a quoted one is never a variable.
            Declaration::For(d) => {
                let is_quoted = |i: usize| d.literal_items.get(i).copied().unwrap_or(false);
                let items = d.items.iter().enumerate().map(|(i, item)| match loop_var(item, vars) {
                    Some(var) if !is_quoted(i) => (var.item.clone(), var.quoted),
                    _ => (item.clone(), is_quoted(i)),
                });
                let (items, literal_items) = items.unzip();
                Declaration::For(ForDecl { items, literal_items, files_of: d.files_of.as_ref().map(|pool| write_out_name(pool, vars)), ..d.clone() })
            }
            Declaration::Test(_)
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Function(_)
            | Declaration::Enum(_) => return None,
        })
    }

    /// `for f in files of pool { ... }`, which runs once per file the pool
    /// holds when the program reaches it: the body is checked once, with
    /// `f` a `File`, and the loop is kept for the interpreter. Its effects
    /// are its body's, whether it runs zero times or many. Names the body
    /// binds, and the loop variable, end with the loop.
    fn check_files_loop(&mut self, for_decl: &ForDecl, pool: &str) -> Vec<Declaration> {
        if !self.pools.contains_key(pool) && !self.pool_bindings.contains_key(pool) {
            self.report.error(for_decl.span, "E-FOR-POOL-UNDECLARED", format!(
                "'for {} in files of {}' names a pool that is not declared{}",
                for_decl.binding, pool, did_you_mean(self.suggest_pool_name(pool))
            ));
        }
        let outside = self.clone();
        self.in_block = true;
        self.hide_name(&for_decl.binding);
        self.bindings.insert(for_decl.binding.clone(), LetDecl {
            name: for_decl.binding.clone(),
            annotation: TypeExpr::File,
            expr: Expr::Variable(for_decl.binding.clone()),
            span: for_decl.span,
        });
        self.scope.bind_value(&for_decl.binding, &TypeExpr::File);
        let mut body = Vec::new();
        for decl in &for_decl.body {
            body.extend(self.check_declaration_single(decl));
        }
        // Every name is what it was before the loop, those a `let` in the
        // body took included.
        let inside = std::mem::replace(self, outside);
        self.report = inside.report;
        self.nested_functions = inside.nested_functions;
        vec![Declaration::For(ForDecl { body, ..for_decl.clone() })]
    }

    /// Whether a `let` cannot take `name`: a pool, a `Result` or a closure
    /// has it.
    fn is_taken(&self, name: &str) -> bool {
        self.pool_bindings.contains_key(name) || self.pools.contains_key(name) || self.result_bindings.contains_key(name) || self.closures.contains_key(name)
    }

    /// Remove `name` from every binding scope map, so it can be bound again.
    fn forget_binding(&mut self, name: &str) {
        self.bindings.remove(name);
        self.pool_bindings.remove(name);
        self.result_bindings.remove(name);
        self.enum_bindings.remove(name);
        self.closures.remove(name);
        self.closure_decls.remove(name);
    }

    /// Takes `name` out of every table, for an inner binding of it that is
    /// about to go into the table its type belongs to: left in the others,
    /// the outer binding would still answer for the name there. Returns
    /// what it stood for, for `restore_name` to put back.
    fn hide_name(&mut self, name: &str) -> HiddenName {
        HiddenName {
            binding: self.bindings.remove(name),
            pool: self.pool_bindings.remove(name),
            result: self.result_bindings.remove(name),
            enum_name: self.enum_bindings.remove(name),
            closure: self.closures.remove(name),
            closure_decl: self.closure_decls.remove(name),
            strand: self.strands.remove(name),
            sequence: self.sequences.remove(name),
            does: self.scope.set(name, None),
            loop_vars: {
                let before = self.loop_vars.clone();
                self.loop_vars.iter_mut().for_each(|var| var.hide(name));
                before
            },
        }
    }

    fn restore_name(&mut self, name: &str, hidden: HiddenName) {
        fn put<T>(table: &mut HashMap<String, T>, name: &str, previous: Option<T>) {
            match previous {
                Some(previous) => table.insert(name.to_string(), previous),
                None => table.remove(name),
            };
        }
        put(&mut self.bindings, name, hidden.binding);
        put(&mut self.pool_bindings, name, hidden.pool);
        put(&mut self.result_bindings, name, hidden.result);
        put(&mut self.enum_bindings, name, hidden.enum_name);
        put(&mut self.closures, name, hidden.closure);
        put(&mut self.closure_decls, name, hidden.closure_decl);
        put(&mut self.strands, name, hidden.strand);
        put(&mut self.sequences, name, hidden.sequence);
        self.scope.set(name, hidden.does);
        self.loop_vars = hidden.loop_vars;
    }

    /// Resolves a numeric operand in an `if`/`assert` condition: either a
    /// literal number, or (the deliberate coercion this design relies on
    /// so a condition can inspect "the pool's observed error rate"
    /// without inventing general field-access syntax) a probabilistic
    /// pool binding's name, which resolves to its inferred
    /// `error_rate_percent`. `context` (`"if"`/`"assert"`) only affects
    /// error message wording -- both call sites share this one evaluator,
    /// reusing the same comparison operators rather than a separate
    /// assertion DSL.
    fn eval_numeric(&mut self, expr: &Expr, span: Span, context: &str) -> Option<f64> {
        match expr {
            Expr::Number(value) => Some(*value),
            Expr::Variable(name) => {
                if let Some(pool) = self.pool_bindings.get(name) {
                    Some(pool.error_rate_percent)
                } else {
                    let suggestion = self.suggest_pool_name(name);
                    self.report.error(span, "E-CONDITION-UNDECLARED", format!(
                        "{} condition references undeclared probabilistic pool binding '{}'{}",
                        context, name, did_you_mean(suggestion)
                    ));
                    None
                }
            }
            _ => {
                self.report.error(span, "E-CONDITION-NOT-NUMERIC", format!("expected a number or a probabilistic pool binding's error rate in this {} condition", context));
                None
            }
        }
    }

    /// Evaluates a loop-free boolean expression to a concrete `bool` at
    /// type-check time -- shared by `if`'s condition and `assert`'s
    /// condition (see `AssertOp`'s doc comment for why an assertion is
    /// evaluated here rather than deferred to a later "runtime" phase).
    /// `condition` must reduce entirely to comparisons/`&&`/`||`/`!` over
    /// numbers and pool bindings, since there is no runtime to defer
    /// evaluation to.
    fn eval_condition(&mut self, expr: &Expr, span: Span, context: &str) -> Option<bool> {
        match expr {
            Expr::BinaryOp { op: BinOp::And, left, right } => {
                let left = self.eval_condition(left, span, context);
                let right = self.eval_condition(right, span, context);
                Some(left? && right?)
            }
            Expr::BinaryOp { op: BinOp::Or, left, right } => {
                let left = self.eval_condition(left, span, context);
                let right = self.eval_condition(right, span, context);
                Some(left? || right?)
            }
            Expr::BinaryOp { op, left, right } => {
                let left = self.eval_numeric(left, span, context);
                let right = self.eval_numeric(right, span, context);
                let (left, right) = (left?, right?);
                Some(match op {
                    BinOp::Eq => (left - right).abs() < f64::EPSILON,
                    BinOp::Ne => (left - right).abs() >= f64::EPSILON,
                    BinOp::Lt => left < right,
                    BinOp::Gt => left > right,
                    BinOp::Le => left <= right,
                    BinOp::Ge => left >= right,
                    BinOp::And | BinOp::Or => unreachable!("handled above"),
                })
            }
            Expr::Not(inner) => self.eval_condition(inner, span, context).map(|value| !value),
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
        self.pools.insert(pool.name.clone(), pool.clone());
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
        if self.is_taken(&binding.name) {
            self.report.error(binding.span, "E-BINDING-DUPLICATE", format!("binding '{}' is declared more than once", binding.name));
            return;
        }

        // Effect/confirmation checking must run regardless of whether the
        // expression produces a Pool type: `infer_expr` returns `None` both
        // for genuine errors (already reported inside it) AND for a
        // perfectly valid call to a Void/DnaFile-returning function — the
        // common shape for a side-effecting function. Bailing out on `None`
        // before this check would silently skip confirmation checking for
        // exactly that case.
        let first_complaint = self.report.diagnostics.len();
        self.check_operations(&binding.expr);

        // A closure literal's own body can call it by the name this binds,
        // so for one the name is bound before the body is checked, as far as
        // the body says what it does before its blocks are resolved;
        // anywhere else the expression still sees whatever the name meant
        // before.
        let before = self.scope.get(&binding.name);
        if matches!(binding.expr, Expr::Closure { .. }) {
            let (_, itself) = self.effects.let_binding(binding, &self.scope);
            self.scope.set(&binding.name, Some(itself));
        }
        self.check_binding_type(binding);
        self.scope.set(&binding.name, before);

        // What it does, and what the name does from here on, by the bodies
        // that will run.
        let resolved = LetDecl { expr: with_resolved_closures(&binding.expr, &self.resolved_closures), ..binding.clone() };
        let (does, bound) = self.effects.let_binding(&resolved, &self.scope);
        self.scope.set(&binding.name, Some(bound));
        if !does.confirmed() {
            self.report.diagnostics.insert(first_complaint, Diagnostic {
                level: DiagnosticLevel::Error,
                code: "E-SYNTHESIS-UNCONFIRMED".to_string(),
                message: format!(
                    "binding '{}' has {} effect, and {}",
                    binding.name, does.effects.worst(), missing_confirmations(does.unconfirmed)
                ),
                span: binding.span,
            });
        }
        // The name may have stood for an enum value before.
        if !matches!(binding.annotation, TypeExpr::Enum(_)) {
            self.enum_bindings.remove(&binding.name);
        }
    }

    /// Checks every operation written anywhere in `expr` the way the
    /// statement form of the same operation is checked: its pool is
    /// declared, a `delete` is confirmed, a `store`'s options make sense.
    /// Working out an expression's type does not visit every operation in
    /// it (an argument's type can be known without looking inside it), so
    /// this walk is separate and matches every form of expression, with no
    /// catch-all arm: a new one does not compile until it says here where
    /// its operations are.
    fn check_operations(&mut self, expr: &Expr) {
        match expr {
            Expr::StoreExpr(op) => self.check_store(op),
            Expr::DeleteExpr(op) => self.check_delete(op),
            Expr::RetrieveExpr(op) => self.check_retrieve(op),
            // `infer_expr` checks the pool each of these reads, and their
            // confirmations are part of the binding's (`ProgramEffects::expr`).
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => {}
            Expr::Variable(_) | Expr::StringLiteral(_) | Expr::Number(_) => {}
            // A closure's body is a block of its own, which
            // `check_closure_expr` checks declaration by declaration. Every
            // place a closure literal can be written either does that or
            // reports the literal as out of place.
            Expr::Closure { .. } => {}
            Expr::FunctionCall { name: _, args, explicit_type_args: _ } => args.iter().for_each(|arg| self.check_operations(arg)),
            Expr::BinaryOp { op: _, left, right } => {
                self.check_operations(left);
                self.check_operations(right);
            }
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => self.check_operations(inner),
            Expr::EnumConstruct { enum_name: _, variant: _, payload } => {
                if let Some(inner) = payload {
                    self.check_operations(inner);
                }
            }
            Expr::Match { scrutinee, arms } => {
                self.check_operations(scrutinee);
                arms.iter().for_each(|arm| self.check_operations(&arm.body));
            }
        }
    }

    /// Checks `binding`'s expression against its annotation, and adds the
    /// name to the tables its type belongs to.
    fn check_binding_type(&mut self, binding: &LetDecl) {
        // `let x: T = <fallible>?` -- the unwrap form. Checked before
        // anything else since `?`'s own validity (is the inner expression
        // really Result-shaped? is there an enclosing Result-returning
        // function? does the Err type match it?) is entirely orthogonal to
        // whatever T is.
        if let Expr::Try(inner) = &binding.expr {
            if let Some(ok_ty) = self.check_try(inner, binding.span) {
                if ok_ty != binding.annotation {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but '?' unwraps to {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&ok_ty)
                    ));
                } else {
                    self.bindings.insert(binding.name.clone(), binding.clone());
                    self.bind_closure_value(binding);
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
            if let Some(matched_ty) = self.check_match(&binding.expr, binding.span) {
                if !satisfies_annotation(&binding.annotation, &matched_ty) {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but 'match' produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&matched_ty)
                    ));
                } else {
                    if let TypeExpr::Result(ok, err) = &matched_ty {
                        self.result_bindings.insert(binding.name.clone(), ((**ok).clone(), (**err).clone()));
                    }
                    // A pool-valued match is a probabilistic pool binding
                    // like any other, so conditions and return checks
                    // can read its (joined, worst-case) error rate.
                    if let TypeExpr::Pool(PoolType { state, error_rate_percent: Some(rate) }) = &matched_ty {
                        self.pool_bindings.insert(binding.name.clone(), ProbPoolType::new(state.clone(), *rate));
                    }
                    self.bindings.insert(binding.name.clone(), binding.clone());
                    self.bind_closure_value(binding);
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
            let expected_err = if let TypeExpr::Result(_, err) = &binding.annotation { Some(err.as_ref()) } else { None };
            if let Some((ok, err)) = self.check_ok_expr(inner, expected_err, binding.span) {
                let constructed = TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()));
                if constructed != binding.annotation {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but Ok(...) produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&constructed)
                    ));
                } else {
                    self.result_bindings.insert(binding.name.clone(), (ok, err));
                    self.bindings.insert(binding.name.clone(), binding.clone());
                }
            }
            return;
        }
        if let Expr::Err(inner) = &binding.expr {
            let expected_ok = if let TypeExpr::Result(ok, _) = &binding.annotation { Some(ok.as_ref()) } else { None };
            if let Some((ok, err)) = self.check_err_expr(inner, expected_ok, binding.span) {
                let constructed = TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()));
                if constructed != binding.annotation {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but Err(...) produces {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&constructed)
                    ));
                } else {
                    self.result_bindings.insert(binding.name.clone(), (ok, err));
                    self.bindings.insert(binding.name.clone(), binding.clone());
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
                    self.bindings.insert(binding.name.clone(), binding.clone());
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
            // Self-recursion: pre-register this binding's own name using
            // the ANNOTATION's declared signature (the body hasn't been
            // checked yet) so `check_closure_expr`'s internal clone of
            // `self.closures`/`self.closure_decls` (capture) already
            // includes this closure's own name pointing at itself --
            // exactly how a self-recursive named function already works,
            // just via `let`-binding instead of a top-level declaration.
            // Rolled back below if the body turns out not to actually
            // match its own declared type, so a broken self-reference
            // never leaks into whatever's checked next.
            let pre_registered = if let TypeExpr::Fn(param_types, ret, _) = &binding.annotation {
                self.closures.insert(binding.name.clone(), (type_params.clone(), param_types.clone(), (**ret).clone()));
                self.closure_decls.insert(binding.name.clone(), (next_number(), FunctionDecl {
                    name: binding.name.clone(),
                    type_params: type_params.clone(),
                    params: params.clone(),
                    return_type: return_type.clone(),
                    body: body.clone(),
                    span: *span,
                    doc: None,
                }));
                true
            } else {
                false
            };
            let closure_ty = self.check_closure_expr(type_params, params, return_type, body, *span);
            // A closure literal's own inferred type never carries an
            // effect annotation (see `check_closure_expr`'s own
            // construction site) -- only the *slot* it's bound into
            // does. So the annotation field is erased from the
            // BINDING's own declared type before this structural
            // comparison, and validated separately, right after, via
            // `check_fn_effect_compatibility` -- comparing them directly
            // would make any annotated `Fn(...)` binding permanently
            // unsatisfiable (`Some(...)` can never structurally equal
            // `None`).
            let annotation_erased = match &binding.annotation {
                TypeExpr::Fn(p, r, _) => TypeExpr::Fn(p.clone(), r.clone(), None),
                other => other.clone(),
            };
            let declared_effect = match &binding.annotation {
                TypeExpr::Fn(_, _, effect) => *effect,
                _ => None,
            };
            match closure_ty {
                Some(closure_ty) if closure_ty == annotation_erased => {
                    if let TypeExpr::Fn(param_types, ret, _) = closure_ty {
                        self.check_fn_effect_compatibility(declared_effect, &binding.expr, binding.span);
                        // A later check of a generic one's body starts from
                        // the body that runs: the variables of the loops
                        // around it mean nothing outside them.
                        let resolved = self.resolved_closures.get(&(body.as_ptr() as usize));
                        if let (Some(resolved), Some((_, decl))) = (resolved, self.closure_decls.get_mut(&binding.name)) {
                            decl.body = resolved.clone();
                        }
                        self.closures.insert(binding.name.clone(), (type_params.clone(), param_types, *ret));
                        self.bindings.insert(binding.name.clone(), binding.clone());
                    }
                }
                Some(closure_ty) => {
                    self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                        "binding '{}' is annotated as {} but this closure's own type is {}",
                        binding.name, crate::docgen::render_type(&binding.annotation), crate::docgen::render_type(&closure_ty)
                    ));
                    if pre_registered {
                        self.closures.remove(&binding.name);
                        self.closure_decls.remove(&binding.name);
                    }
                }
                None => {
                    if pre_registered {
                        self.closures.remove(&binding.name);
                        self.closure_decls.remove(&binding.name);
                    }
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
                    if &ok != expected_ok.as_ref() || &err != expected_err.as_ref() {
                        self.report.error(binding.span, "E-BINDING-RESULT-TYPE-MISMATCH", format!(
                            "binding '{}' is annotated as Result<{}, {}> but expression produces Result<{}, {}>",
                            binding.name,
                            crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err),
                            crate::docgen::render_type(&ok), crate::docgen::render_type(&err),
                        ));
                    } else {
                        self.result_bindings.insert(binding.name.clone(), (ok, err));
                        self.bindings.insert(binding.name.clone(), binding.clone());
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
        let Some(inferred) = inferred else { return };

        if let TypeExpr::Pool(expected) = &binding.annotation {
            if expected.state != inferred.state {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' is annotated as Pool<{}> but expression produces Pool<{}>",
                    binding.name, expected.state, inferred.state
                ));
            }
            if let Some(expected_error) = expected.error_rate_percent {
                let delta = (expected_error - inferred.error_rate_percent).abs();
                if delta > 0.01 {
                    self.report.error(binding.span, "E-BINDING-ERROR-RATE-MISMATCH", format!(
                        "binding '{}' is annotated with {:.4}% error but expression infers {:.4}%",
                        binding.name, expected_error, inferred.error_rate_percent
                    ));
                }
            }
        }

        self.pool_bindings.insert(binding.name.clone(), inferred);
        self.bindings.insert(binding.name.clone(), binding.clone());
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
            Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Not(_) => {
                self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                    "binding '{}' uses a condition-only numeric/boolean expression, which is not a storable NucleScript value",
                    binding.name
                ));
                return true;
            }
            Expr::Variable(name) => match self.bindings.get(name) {
                Some(existing) => existing.annotation.clone(),
                None => return false,
            },
            Expr::FunctionCall { name, args, .. } => {
                if name == "consensus_vote" {
                    return false;
                }
                if let Some((type_params, params, return_type)) = self.closures.get(name).cloned() {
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
                    let _ = self.infer_expr(&binding.expr, binding.span);
                    return_type
                } else {
                    // Produces the established E-FUNCTION-UNDECLARED path.
                    let _ = self.infer_expr(&binding.expr, binding.span);
                    return true;
                }
            }
            _ => return false,
        };

        if actual != binding.annotation {
            self.report.error(binding.span, "E-BINDING-TYPE-MISMATCH", format!(
                "binding '{}' is annotated as {} but the expression produces {}",
                binding.name,
                crate::docgen::render_type(&binding.annotation),
                crate::docgen::render_type(&actual)
            ));
        } else {
            if let TypeExpr::Enum(name) = &actual {
                self.enum_bindings.insert(binding.name.clone(), name.clone());
            }
            self.bind_closure_value(binding);
            self.bindings.insert(binding.name.clone(), binding.clone());
        }
        true
    }

    /// A closure value obtained from a call (`let f: Fn() -> T = make_f()`),
    /// `?`, a `match` or another binding is callable through `f()` the same
    /// way an `Fn`-typed parameter is: its signature comes from the type.
    /// What calling it does is up to `effects::ProgramEffects::bind`.
    fn bind_closure_value(&mut self, binding: &LetDecl) {
        if let TypeExpr::Fn(param_types, ret, _) = &binding.annotation {
            self.closures.insert(binding.name.clone(), (Vec::new(), param_types.clone(), (**ret).clone()));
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
            // `check_function`/`check_closure_expr`'s tail validation)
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
            // Closures resolve first, same priority as `infer_expr`'s own
            // `FunctionCall` arm -- see its comment for why.
            Expr::FunctionCall { name, args, .. } if self.closures.contains_key(name) => {
                let (type_params, param_types, return_type) = self.closures[name].clone();
                if !matches!(return_type, TypeExpr::Result(_, _)) {
                    return None;
                }
                let resolved_return = self.check_closure_call_args(name, &type_params, &param_types, &return_type, args, span);
                match resolved_return {
                    Some(TypeExpr::Result(ok, err)) => Some(((*ok).clone(), (*err).clone())),
                    _ => None,
                }
            }
            Expr::FunctionCall { name, .. } => {
                let func = self.lookup_function(name)?;
                if !matches!(func.return_type, TypeExpr::Result(_, _)) {
                    return None;
                }
                let return_type = func.return_type.clone();
                // `infer_expr` is the authoritative call validator even
                // when the call does not produce a Pool. Reusing it here
                // closes the old Result-only shortcut around arity,
                // generic unification, and ordinary argument checks.
                let _ = self.infer_expr(expr, span);
                match return_type {
                    TypeExpr::Result(ok, err) => Some((*ok, *err)),
                    _ => None,
                }
            }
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
        // Reuses the EXISTING, unchanged `infer_result_expr` first --
        // Result resolution is completely unaffected by user enums; every
        // expr shape it already recognizes (StoreExpr/DeleteExpr/Ok/Err/
        // nested Match/Variable/FunctionCall) keeps working exactly as
        // before.
        if let Some((ok_ty, err_ty)) = self.infer_result_expr(expr, span) {
            return Some(ScrutineeKind::Result { ok_ty, err_ty });
        }
        // Otherwise, is it enum-shaped? Mirrors `infer_result_expr`'s own
        // Variable/FunctionCall/nested-Match cases, but resolving against
        // `self.enums` instead of a fixed Ok/Err pair.
        let enum_name = match expr {
            Expr::EnumConstruct { enum_name, .. } => Some(enum_name.clone()),
            // Checks `enum_bindings` (covers both a `let`-bound enum
            // variable and a function/closure *parameter*, which has no
            // `LetDecl` of its own to look up in `self.bindings`) -- see
            // `TypeChecker::enum_bindings`'s own doc comment.
            Expr::Variable(name) => self.enum_bindings.get(name).cloned(),
            Expr::FunctionCall { name, args, .. } if self.closures.contains_key(name) => {
                let (type_params, params, return_type) = self.closures[name].clone();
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
            // A nested match whose own unified arm type is an enum --
            // composability, mirroring `infer_result_expr`'s own nested-
            // Match delegation.
            Expr::Match { .. } => match self.check_match(expr, span) {
                Some(TypeExpr::Enum(n)) => Some(n),
                _ => None,
            },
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

        let Some(kind) = self.infer_scrutinee_kind(scrutinee, span) else {
            self.report.error(span, "E-MATCH-UNRECOGNIZED-SCRUTINEE", "'match' can only scrutinize a Result<T, E>-typed expression or a declared enum-typed expression");
            return None;
        };
        let declared_variants: Vec<VariantSignature> = match &kind {
            ScrutineeKind::Result { ok_ty, err_ty } => vec![
                VariantSignature { name: "Ok".to_string(), payload_ty: Some(ok_ty.clone()) },
                VariantSignature { name: "Err".to_string(), payload_ty: Some(err_ty.clone()) },
            ],
            ScrutineeKind::UserEnum { decl } => {
                decl.variants.iter().map(|v| VariantSignature { name: v.name.clone(), payload_ty: v.payload.clone() }).collect()
            }
        };

        // Pass 1: shape-check the arm list itself -- unknown variant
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

        // Pass 2: exhaustiveness -- every declared variant needs a named
        // arm, unless a wildcard covers whatever's missing.
        if !wildcard_seen {
            for v in &declared_variants {
                if !seen_names.contains(&v.name) {
                    self.report.error(span, "E-MATCH-NON-EXHAUSTIVE", format!("match is missing an arm for variant '{}'", v.name));
                }
            }
        }

        // Pass 3: type-check each present arm's body, in source order.
        // `declared_variants` is static context known up front (the
        // scrutinee's own type), which is what makes the old two-arm
        // "hand Err the Ok arm's context" trick generalize cleanly to N
        // arms with no incremental accumulator needed -- see
        // `check_match_arm_general`'s own doc comment.
        let mut resolved: Vec<(Span, TypeExpr)> = Vec::new();
        let mut any_failed = false;
        for arm in arms {
            let pattern_ty = arm.variant.as_ref().and_then(|n| declared_variants.iter().find(|v| &v.name == n)).and_then(|v| v.payload_ty.clone());
            let hidden = arm.binding.as_deref().zip(pattern_ty.as_ref()).map(|(name, ty)| (name, self.bind_pattern(name, ty, arm.span)));
            let checked = self.check_match_arm_general(&arm.body, arm.binding.as_deref(), pattern_ty.as_ref(), &declared_variants, arm.span);
            if let Some((name, hidden)) = hidden {
                self.restore_name(name, hidden);
            }
            match checked {
                Some(ty) => resolved.push((arm.span, ty)),
                None => any_failed = true,
            }
        }
        if any_failed || resolved.is_empty() {
            return None;
        }

        // Pass 4: unify all resolved arm types -- generalizes the old
        // 2-way Ok/Err equality check to N arms.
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
    /// ceiling, which `check_enum_construct` enforced where the enum value
    /// was built. A payload with no table of values here (a pool, a strand
    /// or a sequence) only hides what the name stood for as a value, so
    /// that the name of a pool in scope can still be written after `into`.
    /// Returns what the name stood for, for `restore_name`.
    fn bind_pattern(&mut self, name: &str, ty: &TypeExpr, span: Span) -> HiddenName {
        let hidden = self.hide_name(name);
        match ty {
            TypeExpr::Pool(_) | TypeExpr::Strand | TypeExpr::Sequence => {
                self.pool_bindings.extend(hidden.pool.clone().map(|pool| (name.to_string(), pool)));
                self.strands.extend(hidden.strand.map(|span| (name.to_string(), span)));
                self.sequences.extend(hidden.sequence.map(|span| (name.to_string(), span)));
            }
            _ => self.bind_param(&FnParam { name: name.to_string(), ty: ty.clone() }, span),
        }
        // As a value from out of sight, not as a parameter a caller fills.
        self.scope.bind_value(name, ty);
        hidden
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
        // 1. The pattern's own bound name, used directly.
        if let (Some(pattern), Expr::Variable(name)) = (binding, body) {
            if name == pattern {
                return match pattern_ty {
                    Some(ty) => Some(ty.clone()),
                    None => {
                        self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "this arm's variant has no payload to bind, but its body uses the pattern name as a value");
                        None
                    }
                };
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
                    return None;
                };
                return Some(TypeExpr::Result(Box::new(ok_ty), Box::new(err_ty)));
            }
        }
        if let (Some(pattern), Expr::Err(inner)) = (binding, body) {
            if matches!(inner.as_ref(), Expr::Variable(name) if name == pattern) {
                let Some(ok_ty) = declared_variants.iter().find(|v| v.name == "Ok").and_then(|v| v.payload_ty.clone()) else {
                    self.report.error(span, "E-ERR-CONSTRUCTOR-AMBIGUOUS", "cannot infer Err(...)'s Ok type here -- this match's scrutinee has no declared Ok side");
                    return None;
                };
                let Some(err_ty) = pattern_ty.cloned() else {
                    self.report.error(span, "E-MATCH-ARM-UNTYPABLE", "this arm's variant has no payload to bind for Err(...) to re-wrap");
                    return None;
                };
                return Some(TypeExpr::Result(Box::new(ok_ty), Box::new(err_ty)));
            }
        }
        // 3. `EnumName::Variant(<pattern>)` -- the general form of (2),
        // for user enums. Needs no "other side" at all: constructing
        // `EnumName::Variant` just needs `EnumName`'s own name and this
        // variant's own declared payload type, both already known.
        if let (Some(pattern), Expr::EnumConstruct { enum_name, variant, payload: Some(inner) }) = (binding, body) {
            if matches!(inner.as_ref(), Expr::Variable(name) if name == pattern) {
                return self.check_enum_construct(enum_name, variant, Some(inner.as_ref()), span);
            }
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
            return self.check_match(body, span);
        }
        // 6. Result-shaped body.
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
        // 9. Pool-producing intrinsic expressions (simulate,
        // synthesize, sequence). Function calls and bound pool variables
        // already resolved through the general value path above.
        if let Some(pool_ty) = self.infer_expr(body, span) {
            return Some(TypeExpr::Pool(PoolType { state: pool_ty.state, error_rate_percent: Some(pool_ty.error_rate_percent) }));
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
            // `Fn` parameter: its signature must match, and a ceiling on
            // the payload type must cover what the closure does. Whatever
            // that reports, the value is still of this enum, so a later
            // `match` on it is not reported a second time.
            (Some(TypeExpr::Fn(params, ret, effect)), Some(payload_expr)) => {
                self.check_fn_typed_arg(params, ret, *effect, payload_expr, &format!("{enum_name}::{variant}"), span);
                Some(TypeExpr::Enum(enum_name.to_string()))
            }
            (Some(expected_ty), Some(payload_expr)) => match self.infer_value_type(payload_expr, span) {
                Some(ref ty) if ty == expected_ty => Some(TypeExpr::Enum(enum_name.to_string())),
                Some(ty) => {
                    self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!(
                        "'{}::{}' expects a payload of type {}, got {}",
                        enum_name, variant, crate::docgen::render_type(expected_ty), crate::docgen::render_type(&ty)
                    ));
                    None
                }
                None => {
                    // Its body was never looked at, so it cannot pass in
                    // silence.
                    if matches!(payload_expr, Expr::Closure { .. }) {
                        self.report.error(span, "E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH", format!(
                            "'{}::{}' expects a payload of type {}, got a closure",
                            enum_name, variant, crate::docgen::render_type(expected_ty)
                        ));
                    }
                    None
                }
            },
        }
    }

    /// Infers a value type for constructors and match arms: scalar
    /// strings, a bare bound variable, `?`, a validated function/closure
    /// call, a nested match, or a Result/enum/Pool-shaped expression.
    fn infer_value_type(&mut self, expr: &Expr, span: Span) -> Option<TypeExpr> {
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
            return self.bindings.get(name).map(|b| b.annotation.clone());
        }
        if matches!(expr, Expr::Match { .. }) {
            return self.check_match(expr, span);
        }
        if let Expr::EnumConstruct { enum_name, variant, payload } = expr {
            return self.check_enum_construct(enum_name, variant, payload.as_deref(), span);
        }
        if let Some((ok, err)) = self.infer_result_expr(expr, span) {
            return Some(TypeExpr::Result(Box::new(ok), Box::new(err)));
        }
        if let Expr::FunctionCall { name, args, .. } = expr {
            if let Some((type_params, params, return_type)) = self.closures.get(name).cloned() {
                return self.check_closure_call_args(name, &type_params, &params, &return_type, args, span);
            }
            let return_type = self.lookup_function(name).map(|function| function.return_type.clone());
            let inferred_pool = self.infer_expr(expr, span);
            // `consensus_vote`'s table entry carries a placeholder return
            // type (see `stdlib::consensus_vote_decl`); its real result is
            // the recovered pool `infer_expr` just computed.
            if name == "consensus_vote" {
                if let Some(pool_ty) = inferred_pool {
                    return Some(TypeExpr::Pool(PoolType {
                        state: pool_ty.state,
                        error_rate_percent: Some(pool_ty.error_rate_percent),
                    }));
                }
            }
            return match (return_type, inferred_pool) {
                (Some(TypeExpr::Pool(_)), Some(pool_ty)) => Some(TypeExpr::Pool(PoolType {
                    state: pool_ty.state,
                    error_rate_percent: Some(pool_ty.error_rate_percent),
                })),
                (Some(return_type), _) => Some(return_type),
                (None, _) => None,
            };
        }
        if let Some(pool_ty) = self.infer_expr(expr, span) {
            return Some(TypeExpr::Pool(PoolType { state: pool_ty.state, error_rate_percent: Some(pool_ty.error_rate_percent) }));
        }
        None
    }

    /// `Ok(<expr>)`'s validity: `<expr>`'s own type becomes the `Ok`
    /// side (via `infer_value_type`); the `Err` side is `expected_err`
    /// if the caller has context (`check_let`'s annotation,
    /// `check_function`/`check_closure_expr`'s declared return type) or
    /// defaults to `Str` -- the only error type anywhere in the language
    /// -- when it doesn't (`infer_result_expr`'s own generic path).
    fn check_ok_expr(&mut self, inner: &Expr, expected_err: Option<&TypeExpr>, span: Span) -> Option<(TypeExpr, TypeExpr)> {
        let Some(ok_ty) = self.infer_value_type(inner, span) else {
            self.report.error(span, "E-OK-CONSTRUCTOR-INVALID", "Ok(...)'s payload must be a typed NucleScript value expression");
            return None;
        };
        Some((ok_ty, expected_err.cloned().unwrap_or(TypeExpr::Str)))
    }

    /// `Err(<expr>)`'s validity: `<expr>` must resolve to `Str`. The `Ok`
    /// side has no sensible default and must come from `expected_ok`
    /// (context) -- `E-ERR-CONSTRUCTOR-AMBIGUOUS` if there isn't any.
    fn check_err_expr(&mut self, inner: &Expr, expected_ok: Option<&TypeExpr>, span: Span) -> Option<(TypeExpr, TypeExpr)> {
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

    /// `fn(params) -> return_type { body }` in expression position -- see
    /// `Expr::Closure`'s doc comment in ast.rs for the capture rationale.
    /// Returns the closure's own `Fn(param_types, return_type)` type on
    /// success. Deliberately its own small validation block rather than
    /// sharing `check_function`'s return-type-validation verbatim -- see
    /// this project's stated preference for additive changes over
    /// invasive refactors of already-well-tested code.
    /// `type_params` (`fn<T, U>(...)`) needs no special handling in this
    /// function's own body-checking: a `Pool<T>`-typed parameter's
    /// `PoolState::Var` already flows through `pool_bindings` completely
    /// generically (confirmed for named functions when generics first
    /// shipped), so the only place `type_params` actually matters is at
    /// the *call site* (`check_closure_call_args`), which needs the
    /// declared list to check every one was actually resolved -- the
    /// same reason `FunctionDecl::type_params` exists.
    fn check_closure_expr(&mut self, _type_params: &[String], params: &[FnParam], return_type: &TypeExpr, body: &[Declaration], span: Span) -> Option<TypeExpr> {
        let mut param_names = HashSet::new();
        for param in params {
            if !param_names.insert(&param.name) {
                self.report.error(span, "E-PARAM-DUPLICATE", format!("duplicate parameter name '{}' in this closure", param.name));
            }
        }

        // Capture: the closure's own checker starts as a full snapshot of
        // everything already in scope at this literal's own position --
        // params, `let` bindings of any shape, and other already-defined
        // closures.
        let mut closure_checker = self.closure_body_checker();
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
        }

        let mut desugared_body = Vec::new();
        for decl in body {
            desugared_body.extend(closure_checker.check_declaration_single(decl));
        }
        if !body.is_empty() {
            self.resolved_closures.insert(body.as_ptr() as usize, desugared_body.clone());
        }

        self.report.diagnostics.extend(closure_checker.report.diagnostics);

        // Mirrors `check_function`'s return validation, including the
        // "unwrapped tail auto-wraps at the boundary" rule for Result.
        let ok = match return_type {
            TypeExpr::Result(expected_ok, expected_err) => match desugared_body.last() {
                Some(Declaration::Let(last_binding))
                    if matches!(last_binding.expr, Expr::Try(_))
                        || (matches!(last_binding.expr, Expr::Match { .. }) && !matches!(last_binding.annotation, TypeExpr::Result(_, _))) =>
                {
                    &last_binding.annotation == expected_ok.as_ref()
                }
                Some(Declaration::Let(last_binding)) => closure_checker
                    .result_bindings
                    .get(&last_binding.name)
                    .is_some_and(|(ok, err)| ok == expected_ok.as_ref() && err == expected_err.as_ref()),
                _ => false,
            },
            TypeExpr::Pool(expected) => match desugared_body.last() {
                Some(Declaration::Let(last_binding)) => {
                    closure_checker.pool_bindings.get(&last_binding.name).is_some_and(|actual| actual.state == expected.state)
                }
                _ => false,
            },
            TypeExpr::Void => true,
            expected => desugared_body.iter().rev().find_map(|declaration| match declaration {
                Declaration::Let(binding) => Some(&binding.annotation),
                _ => None,
            }) == Some(expected),
        };

        if !ok {
            self.report.error(span, "E-CLOSURE-RETURN-TYPE-MISMATCH", format!(
                "this closure is declared to return {} but its body does not produce that",
                crate::docgen::render_type(return_type)
            ));
            return None;
        }
        Some(TypeExpr::Fn(params.iter().map(|p| p.ty.clone()).collect(), Box::new(return_type.clone()), None))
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
        for (expected, arg) in param_types.iter().zip(args.iter()) {
            match expected {
                TypeExpr::Pool(expected_pool) => {
                    let Some(inferred_arg) = self.infer_pool_argument(arg, span) else {
                        self.report.error(span, "E-ARG-TYPE-INVALID", format!("an argument for '{}' must be a Pool type", name));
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
                            }
                        }
                    }
                }
                TypeExpr::Fn(expected_params, expected_return, expected_effect) => {
                    self.check_fn_typed_arg(expected_params, expected_return, *expected_effect, arg, name, span);
                }
                TypeExpr::Void => self.check_void_argument(arg, name, span),
                _ => self.check_value_argument(expected, arg, name, span),
            }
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
            if let Some((number, closure)) = self.closure_decls.get(name).cloned() {
                self.check_instantiation(Self::closure_body_checker, &format!("closure {number}"), &closure, &substitution, span);
            }
        }
        Some(substitute_pool_state(return_type, &substitution))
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

    /// Checks an ordinary (non-Pool, non-Fn) call argument against its
    /// declared parameter type. String literals are contextually valid
    /// `File` arguments as well as `Str`; every other shape is exact.
    fn check_value_argument(&mut self, expected: &TypeExpr, arg: &Expr, param_name: &str, span: Span) {
        let actual = self.argument_type(arg, span);
        // A `Recovery` guarantee is supplied as a recovered pool: the
        // `Pool<Recovered>` bindings packages export as recovery profiles.
        let compatible = actual.as_ref().is_some_and(|actual| {
            actual == expected
                || (matches!(expected, TypeExpr::File) && matches!(actual, TypeExpr::Str))
                || (matches!(expected, TypeExpr::Recovery)
                    && matches!(actual, TypeExpr::Pool(p) if p.state == PoolState::Recovered))
        });
        if !compatible {
            let actual = actual.as_ref().map(crate::docgen::render_type)
                .unwrap_or_else(|| "an unsupported value".to_string());
            self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                "argument for parameter '{}' expects {}, but got {}",
                param_name, crate::docgen::render_type(expected), actual
            ));
        }
    }

    /// The type of an argument, checking everything in it on the way.
    fn argument_type(&mut self, arg: &Expr, span: Span) -> Option<TypeExpr> {
        match arg {
            Expr::StringLiteral(_) => Some(TypeExpr::Str),
            Expr::Variable(name) => self.bindings.get(name).map(|binding| binding.annotation.clone())
                .or_else(|| self.result_bindings.get(name).map(|(ok, err)| TypeExpr::Result(Box::new(ok.clone()), Box::new(err.clone()))))
                .or_else(|| self.enum_bindings.get(name).map(|name| TypeExpr::Enum(name.clone())))
                .or_else(|| self.pool_bindings.get(name).map(|pool| TypeExpr::Pool(PoolType {
                    state: pool.state.clone(),
                    error_rate_percent: Some(pool.error_rate_percent),
                })))
                .or_else(|| self.strands.contains_key(name).then_some(TypeExpr::Strand))
                .or_else(|| self.sequences.contains_key(name).then_some(TypeExpr::Sequence)),
            Expr::FunctionCall { name, args, .. } => {
                if let Some((type_params, params, return_type)) = self.closures.get(name).cloned() {
                    self.check_closure_call_args(name, &type_params, &params, &return_type, args, span)
                } else if let Some(function) = self.lookup_function(name) {
                    let return_type = function.return_type.clone();
                    // Scalar-returning calls still route through the
                    // shared call checker so nested calls cannot evade
                    // arity, generic, Pool, or argument validation.
                    let _ = self.infer_expr(arg, span);
                    Some(return_type)
                } else {
                    let _ = self.infer_expr(arg, span);
                    None
                }
            }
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

    /// Checks an argument for a `Void` parameter. What such a parameter
    /// takes is not held to a type (the built-ins declare their loosely
    /// typed parameters `Void`), but the argument runs like any other, so
    /// everything in it is checked: a call's own arguments, and the bodies
    /// of the closures among them. And it cannot be a closure itself, since
    /// a call in the callee to a function with the parameter's name would
    /// run it instead.
    fn check_void_argument(&mut self, arg: &Expr, param_name: &str, span: Span) {
        let ty = self.argument_type(arg, span);
        if matches!(arg, Expr::Closure { .. }) || matches!(ty, Some(TypeExpr::Fn(..))) {
            self.report.error(span, "E-ARG-TYPE-MISMATCH", format!("argument for parameter '{}' expects Void, but got a closure", param_name));
        }
    }

    /// Validates one `Fn(...)`-typed argument -- either a bare
    /// `Expr::Variable` naming an already-bound closure (looked up in
    /// `self.closures`) or an inline `Expr::Closure` literal (type-checked
    /// on the spot via `check_closure_expr`) -- against the parameter's
    /// declared signature. Reuses `E-ARG-TYPE-MISMATCH` for both "wrong
    /// signature" and "not a closure at all" -- the same code an ordinary
    /// mismatched argument already reports.
    fn check_fn_typed_arg(&mut self, expected_params: &[TypeExpr], expected_return: &TypeExpr, expected_effect: Option<FnEffectAnnotation>, arg: &Expr, param_name: &str, span: Span) {
        let actual = match arg {
            // Only the signature matters for this structural comparison
            // -- `type_params` is dropped. A generic closure argument's
            // own `Var`s are compared by name via `PartialEq` (`Var("T")
            // == Var("T")`), the same structural check that already lets
            // two identically-named-but-independently-declared type
            // parameters compare equal elsewhere in this file.
            Expr::Variable(name) => self.closures.get(name).cloned().map(|(_, params, ret)| (params, ret)),
            Expr::Closure { type_params, params, return_type, body, span: closure_span } => {
                match self.check_closure_expr(type_params, params, return_type, body, *closure_span) {
                    Some(TypeExpr::Fn(actual_params, actual_return, _)) => Some((actual_params, *actual_return)),
                    _ => return,
                }
            }
            _ => None,
        };
        match actual {
            Some((actual_params, actual_return)) => {
                if actual_params != expected_params || &actual_return != expected_return {
                    self.report.error(span, "E-ARG-TYPE-MISMATCH", format!(
                        "argument for parameter '{}' expects Fn({}) -> {}, but got Fn({}) -> {}",
                        param_name,
                        expected_params.iter().map(crate::docgen::render_type).collect::<Vec<_>>().join(", "),
                        crate::docgen::render_type(expected_return),
                        actual_params.iter().map(crate::docgen::render_type).collect::<Vec<_>>().join(", "),
                        crate::docgen::render_type(&actual_return),
                    ));
                } else {
                    self.check_fn_effect_compatibility(expected_effect, arg, span);
                }
            }
            None => {
                self.report.error(span, "E-ARG-TYPE-MISMATCH", format!("argument for parameter '{}' must be a closure", param_name));
            }
        }
    }

    /// The soundness-critical check that makes an effect-annotated
    /// `Fn(...)` type actually sound, not just decorative: whenever a
    /// concrete closure expression is bound into an annotated slot (an
    /// argument passed to an annotated parameter, a closure literal
    /// assigned to an annotated `let`, or an enum payload), everything a
    /// call to it may do must already be confirmed and must fall within the
    /// declared ceiling. This single check, reused at every
    /// concrete-binding site, is what lets a call to the *parameter itself*
    /// be trusted to stay within the ceiling inside `effects.rs` without
    /// ever needing to see the real body at that inner call site -- by
    /// induction, every value that could ever reach it was already checked
    /// here, wherever it was concretely bound.
    ///
    /// `expr` is resolved the same way regardless of shape: a literal by
    /// its body, a name by what it was bound to where it was bound (a
    /// `let`-bound closure's body, an annotated parameter's own ceiling, or
    /// nothing at all for a closure from out of sight). Its own parameters
    /// without a ceiling, and any it captured, count as every effect
    /// (`Callable::under_ceiling`).
    fn check_fn_effect_compatibility(&mut self, expected: Option<FnEffectAnnotation>, expr: &Expr, span: Span) {
        let Some(expected) = expected else { return };
        let Some(closure) = self.effects.closure(&with_resolved_closures(expr, &self.resolved_closures), &self.scope) else { return };
        let actual = closure.under_ceiling();
        match expr {
            Expr::Variable(name) if !closure.is_traced() => {
                self.report.error(span, "E-FN-EFFECT-ARG-MISMATCH", format!(
                    "'{}' holds a closure whose body the checker cannot see (a parameter without a ceiling, a function's return value, an enum payload, or a binding of one of these), so it may do anything; give the `Fn` type it comes through a `confirm {}` ceiling",
                    name,
                    expected.keyword(),
                ));
            }
            // Every kind of effect the closure may have must fit, not just
            // its worst: one that stores and deletes fits neither ceiling.
            _ if !actual.within(expected) => {
                self.report.error(span, "E-FN-EFFECT-ARG-MISMATCH", format!(
                    "this closure's real effect is {}, which doesn't fall within the parameter's declared confirm {}",
                    actual,
                    expected.keyword(),
                ));
            }
            _ if !closure.confirmed() => {
                self.report.error(span, "E-FN-EFFECT-ARG-MISMATCH", format!(
                    "this closure has {} effect but isn't itself confirmed (missing its own confirm inside its body)",
                    actual.worst(),
                ));
            }
            _ => {}
        }
    }

    /// `span` is the enclosing declaration's span (a `let` binding, or a
    /// function-call argument's own enclosing binding when called
    /// recursively) -- `Expr` itself carries no span of its own yet, so
    /// this is the finest location available for errors found while
    /// inferring an expression's type.
    fn infer_expr(&mut self, expr: &Expr, span: Span) -> Option<ProbPoolType> {
        match expr {
            Expr::SimulatePool { pool, profile } => {
                if !self.pools.contains_key(pool) && !self.pool_bindings.contains_key(pool) {
                    let suggestion = self.suggest_pool_name(pool);
                    self.report.error(span, "E-POOL-UNDECLARED", format!("simulate source pool '{}' is not declared{}", pool, did_you_mean(suggestion)));
                    return None;
                }
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            Expr::SynthesizePool { source, profile, .. } => {
                if !self.pools.contains_key(source) && !self.pool_bindings.contains_key(source) {
                    let suggestion = self.suggest_pool_name(source);
                    self.report.error(span, "E-POOL-UNDECLARED", format!("synthesise source pool '{}' is not declared{}", source, did_you_mean(suggestion)));
                    return None;
                }
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            Expr::SequencePool { source, profile, .. } => {
                if !self.pools.contains_key(source) && !self.pool_bindings.contains_key(source) {
                    let suggestion = self.suggest_pool_name(source);
                    self.report.error(span, "E-POOL-UNDECLARED", format!("sequence source pool '{}' is not declared{}", source, did_you_mean(suggestion)));
                    return None;
                }
                Some(ProbPoolType::new(
                    PoolState::Profile(*profile),
                    profile_error_rate_percent(*profile),
                ))
            }
            Expr::FunctionCall { name, args, explicit_type_args } => {
                // Closures resolve first: a name bound to a `let`-closure
                // or a `Fn(...)`-typed parameter shadows a same-named
                // global function/stdlib entry, exactly like typeck
                // resolves it consistently for `codegen::eval_expr`'s
                // own env-before-`funcs` lookup order. A name in neither
                // table falls through to the pre-existing
                // `E-FUNCTION-UNDECLARED` below, completely unaffected.
                if let Some((type_params, param_types, return_type)) = self.closures.get(name).cloned() {
                    let resolved_return = self.check_closure_call_args(name, &type_params, &param_types, &return_type, args, span);
                    return match resolved_return {
                        Some(TypeExpr::Pool(pool_type)) => Some(ProbPoolType {
                            state: pool_type.state.clone(),
                            error_rate_percent: pool_type.error_rate_percent.unwrap_or(0.0),
                        }),
                        _ => None,
                    };
                }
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
                if func.params.len() != args.len() {
                    self.report.error(span, "E-FUNCTION-ARITY", format!(
                        "function '{}' expects {} arguments, but {} were provided",
                        name, func.params.len(), args.len()
                    ));
                    return None;
                }
                // Generics: a `Pool<T>`-typed parameter's `PoolState::Var`
                // is unified against each argument's real concrete state
                // here, building `substitution`. The pre-existing
                // concrete-vs-concrete branch (now the `_` arm below) is
                // completely untouched.
                let mut substitution: HashMap<String, PoolState> = HashMap::new();
                // `name::<Illumina, Nanopore>(...)` -- explicit type
                // arguments, seeded *before* the per-argument inference
                // loop below so an explicit argument counts exactly like
                // an inferred one (a later inferred argument that
                // disagrees still reports `E-TYPE-PARAM-CONFLICT`). Only
                // needed when a type parameter can't be inferred from any
                // argument; a wrong count is `E-TYPE-PARAM-ARITY`.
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
                for (param, arg) in func.params.iter().zip(args.iter()) {
                    if let TypeExpr::Pool(expected_pool) = &param.ty {
                        let Some(inferred_arg) = self.infer_pool_argument(arg, span) else {
                            self.report.error(span, "E-ARG-TYPE-INVALID", format!(
                                "argument for parameter '{}' must be a Pool type",
                                param.name
                            ));
                            continue;
                        };
                        match &expected_pool.state {
                            PoolState::Var(t) => match substitution.get(t) {
                                Some(bound) if *bound != inferred_arg.state => {
                                    self.report.error(span, "E-TYPE-PARAM-CONFLICT", format!(
                                        "type parameter '{}' was already resolved to Pool<{}> by an earlier argument, but argument for parameter '{}' implies Pool<{}>",
                                        t, bound, param.name, inferred_arg.state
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
                                        "argument for parameter '{}' expects Pool<{}>, but got Pool<{}>",
                                        param.name, expected_pool.state, inferred_arg.state
                                    ));
                                }
                            }
                        }
                    } else if let TypeExpr::Fn(expected_params, expected_return, expected_effect) = &param.ty {
                        self.check_fn_typed_arg(expected_params, expected_return, *expected_effect, arg, &param.name, span);
                    } else if param.ty != TypeExpr::Void {
                        self.check_value_argument(&param.ty, arg, &param.name, span);
                    } else {
                        self.check_void_argument(arg, &param.name, span);
                    }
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
                    self.check_instantiation(Self::function_body_checker, "function", &func, &substitution, span);
                }

                let return_type = substitute_pool_state(&func.return_type, &substitution);
                match &return_type {
                    TypeExpr::Pool(pool_type) => Some(ProbPoolType {
                        state: pool_type.state.clone(),
                        error_rate_percent: pool_type.error_rate_percent.unwrap_or(0.0),
                    }),
                    _ => None,
                }
            }
            Expr::Variable(name) => {
                if let Some(pool) = self.pool_bindings.get(name).cloned() {
                    Some(pool)
                } else if self.strands.contains_key(name) || self.sequences.contains_key(name) || self.pools.contains_key(name) {
                    None
                } else {
                    let suggestion = self.suggest_pool_name(name);
                    self.report.error(span, "E-VARIABLE-UNDECLARED", format!("variable '{}' is undeclared{}", name, did_you_mean(suggestion)));
                    None
                }
            }
            // These never produce a `Pool<...>` value -- they only ever
            // appear as the plain string/boolean/numeric operands of an
            // `if` condition (see `eval_condition`/`eval_numeric`), which
            // is evaluated separately and doesn't route through here.
            Expr::StringLiteral(_) | Expr::Number(_) | Expr::BinaryOp { .. } | Expr::Not(_) => None,
            // Result<T,E>-shaped, not Pool<...>-shaped -- see
            // `infer_result_expr` for their actual (Ok, Err) inference.
            // `Match` can (rarely) itself be Pool-shaped -- see
            // `check_match_arm`'s own `infer_expr` fallback -- but that's
            // resolved through `check_match`, never by recursing into
            // this function, so it's `None` here too, same as `Try`.
            // `Closure` is `Fn(...)`-shaped, never `Pool<...>`-shaped --
            // resolved through `check_closure_expr`/`self.closures`,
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
        let candidates: Vec<String> = self.pools.keys()
            .chain(self.pool_bindings.keys())
            .chain(self.strands.keys())
            .chain(self.sequences.keys())
            .cloned()
            .collect();
        suggest_name(target, &candidates)
    }

    /// Resolves a call target against user-declared functions first, then
    /// falls back to the built-ins (`stdlib::builtin_functions`) -- a
    /// program redeclaring a built-in's name shadows it, the same
    /// precedence `effects::function_table` gives it.
    fn lookup_function(&self, name: &str) -> Option<FunctionDecl> {
        self.functions.get(name).cloned().or_else(|| crate::stdlib::builtin_functions().get(name).cloned())
    }

    /// Every name `Expr::FunctionCall` could resolve to -- user-declared
    /// functions plus built-ins -- for "did you mean X?" suggestions on
    /// an undeclared/typo'd call.
    fn function_name_candidates(&self) -> Vec<String> {
        self.functions.keys().cloned().chain(crate::stdlib::builtin_functions().into_keys()).collect()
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
        let Some(source_type) = self.pool_bindings.get(&source_name).cloned() else {
            self.report.error(span, "E-CONSENSUS-INVALID-SOURCE", format!("consensus_vote source '{}' is not a probabilistic pool binding", source_name));
            return None;
        };
        if coverage == 1 {
            self.report.warning(span, "E-CONSENSUS-NOOP-COVERAGE", format!(
                "consensus_vote on '{}' uses 1x coverage; error budget is unchanged",
                source_name
            ));
        }
        Some(ProbPoolType::new(PoolState::Recovered, consensus_error_rate_percent(source_type.error_rate_percent, coverage)))
    }

    /// Makes `param` visible to the body being checked, in the binding
    /// table its type belongs to. `span` stands in for the parameter's
    /// own, which `FnParam` does not carry: the enclosing function's or
    /// closure's.
    fn bind_param(&mut self, param: &FnParam, span: Span) {
        // Inside the body the name is the parameter, whatever a closure
        // captured, or the program declared, under the same name.
        self.hide_name(&param.name);
        self.scope.bind_param(&param.name, &param.ty);
        match &param.ty {
            TypeExpr::Pool(pool_type) => {
                self.pool_bindings.insert(
                    param.name.clone(),
                    ProbPoolType {
                        state: pool_type.state.clone(),
                        error_rate_percent: pool_type.error_rate_percent.unwrap_or(0.0),
                    },
                );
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

    /// The checker a named function's body starts from: the program's
    /// compile-time constants declared before it (simulated and recovered
    /// pools, strands, sequences), but no top-level run-time values,
    /// because each call starts from an empty run-time environment.
    fn function_body_checker(&self) -> TypeChecker {
        TypeChecker {
            pools: self.pools.clone(),
            pool_bindings: self.pool_bindings.clone(),
            strands: self.strands.clone(),
            sequences: self.sequences.clone(),
            functions: self.functions.clone(),
            enums: self.enums.clone(),
            effects: self.effects.clone(),
            instances: self.instances.clone(),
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
            pool_bindings: self.pool_bindings.clone(),
            bindings: self.bindings.clone(),
            result_bindings: self.result_bindings.clone(),
            strands: self.strands.clone(),
            sequences: self.sequences.clone(),
            closures: self.closures.clone(),
            closure_decls: self.closure_decls.clone(),
            effects: self.effects.clone(),
            scope: self.scope.clone(),
            enums: self.enums.clone(),
            enum_bindings: self.enum_bindings.clone(),
            instances: self.instances.clone(),
            type_substitution: self.type_substitution.clone(),
            nested_functions: self.nested_functions.clone(),
            loop_vars: self.loop_vars.clone(),
            in_callable: true,
            ..Default::default()
        }
    }

    /// Reports the diagnostics a generic body raises only once its type
    /// parameters are concrete, such as a Nanopore-only warning that
    /// cannot fire against an abstract `P`. Checks the body twice from the
    /// same starting scope (`make_checker`), once as declared and once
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
        make_checker: fn(&TypeChecker) -> TypeChecker,
        declared: &str,
        callee: &FunctionDecl,
        substitution: &HashMap<String, PoolState>,
        span: Span,
    ) {
        if substitution.is_empty() || substitution.values().any(|state| matches!(state, PoolState::Var(_))) {
            return;
        }
        let mut bound: Vec<String> = substitution.iter().map(|(t, state)| format!("{} = {}", t, state)).collect();
        bound.sort();
        let instance = format!("{}<{}>", callee.name, bound.join(", "));
        let key = format!("{declared} {}:{} {instance}", callee.span.line, callee.span.column);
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
        // The body has any loop variables written out already.
        let scope = TypeChecker { loop_vars: Vec::new(), ..make_checker(self) };
        let mut found = Instance { key, callee: callee.clone(), substitution: substitution.clone(), scope, path: Vec::new() };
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
            let Some(Instance { key, callee, substitution, scope, path }) = waiting.borrow_mut().pop_front() else { return };
            let untaken = path.iter().filter(|step| matches!(step, Step::Untaken)).count();
            // Inside a branch not taken, a branch not taken reports nothing.
            if untaken > 1 || checked.get(&key).is_some_and(|&before| before <= untaken) {
                continue;
            }
            checked.insert(key, untaken);

            let check = |params: &[FnParam], types: &HashMap<String, PoolState>, instances: Instances| -> Vec<Diagnostic> {
                let mut checker = scope.clone();
                checker.instances = instances;
                checker.type_substitution = types.clone();
                if let TypeExpr::Result(ok, err) = &callee.return_type {
                    checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
                }
                for param in params {
                    checker.bind_param(param, callee.span);
                }
                for decl in &callee.body {
                    checker.check_declaration_single(decl);
                }
                checker.report.diagnostics
            };
            let noted = Rc::new(RefCell::new(HashSet::new()));
            let generic = check(&callee.params, &HashMap::new(), Instances { noting: Some(noted.clone()), ..Default::default() });
            let concrete_params: Vec<FnParam> = callee.params.iter().map(|p| FnParam { name: p.name.clone(), ty: substitute_pool_state(&p.ty, &substitution) }).collect();
            let found_before = waiting.borrow().len();
            let instances = Instances { as_declared: Rc::new(noted.take()), waiting: Some(waiting.clone()), ..Default::default() };
            for diagnostic in check(&concrete_params, &substitution, instances) {
                if generic.iter().any(|g| g.code == diagnostic.code && g.span == diagnostic.span) {
                    continue;
                }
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

    fn check_function(&mut self, func: &FunctionDecl) -> FunctionDecl {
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
                return func.clone();
            }
        } else {
            if self.functions.contains_key(&func.name) {
                self.report.error(func.span, "E-FUNCTION-DUPLICATE", format!("function '{}' is declared more than once", func.name));
                return func.clone();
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
                Rc::make_mut(&mut self.functions).insert(func.name.clone(), func.clone());
                self.effects = Rc::new(self.effects.with_function(func));
            }
        }

        let mut param_names = HashSet::new();
        for param in &func.params {
            if !param_names.insert(&param.name) {
                self.report.error(func.span, "E-PARAM-DUPLICATE", format!("duplicate parameter name '{}' in function '{}'", param.name, func.name));
            }
        }

        let mut body_checker = self.function_body_checker();
        // Must be set before the body is checked below (not after): it's
        // what `check_try` (reached through `check_let`, reached through
        // `check_declaration_single`) reads to validate every `?` inside
        // this function's body.
        if let TypeExpr::Result(ok, err) = &func.return_type {
            body_checker.enclosing_result_return = Some(((**ok).clone(), (**err).clone()));
        }
        for param in &func.params {
            body_checker.bind_param(param, func.span);
        }

        let mut desugared_body = Vec::new();
        for decl in &func.body {
            desugared_body.extend(body_checker.check_declaration_single(decl));
        }

        // Return-type validation: the language has no explicit `return`
        // expression (a function body is a statement sequence), so the only
        // well-defined case to check is a `Pool<...>`-returning function
        // whose last statement is a `let` binding producing a pool type —
        // that's the shape every current example uses to "return" a value.
        // A `Void`/`File`/`DnaFile`/etc. return type, or a body ending in a
        // non-`let` statement (e.g. `store ... into ...`), isn't validated:
        // there's no reliable inferred value to compare against without
        // inventing semantics the AST doesn't otherwise support.
        if let TypeExpr::Pool(expected) = &func.return_type {
            match desugared_body.last() {
                Some(Declaration::Let(last_binding)) => {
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

        // Same idea as the `Pool<...>` case above, extended to `Result<T,
        // E>`: the body's last `let` is the implicit return. Two valid
        // shapes -- still-wrapped (`let x: Result<T,E> = store f into p`,
        // no `?`) or already-unwrapped via `?` (`let x: T = <fallible>?`,
        // the actual acceptance-example shape) -- since a Result-returning
        // function auto-wraps a successful unwrapped tail into `Ok(...)`
        // at the call boundary (see `codegen::call_user_function`).
        if let TypeExpr::Result(expected_ok, expected_err) = &func.return_type {
            match desugared_body.last() {
                Some(Declaration::Let(last_binding))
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
                    if &last_binding.annotation != expected_ok.as_ref() {
                        self.report.error(last_binding.span, "E-RETURN-TYPE-RESULT-MISMATCH", format!(
                            "function '{}' is declared to return Result<{}, {}> but its unwrapped tail produces {}",
                            func.name, crate::docgen::render_type(expected_ok), crate::docgen::render_type(expected_err),
                            crate::docgen::render_type(&last_binding.annotation)
                        ));
                    }
                }
                Some(Declaration::Let(last_binding)) => match body_checker.result_bindings.get(&last_binding.name) {
                    Some((actual_ok, actual_err)) => {
                        if actual_ok != expected_ok.as_ref() || actual_err != expected_err.as_ref() {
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
        if !matches!(func.return_type, TypeExpr::Void | TypeExpr::Pool(_) | TypeExpr::Result(_, _)) {
            let actual = desugared_body.iter().rev().find_map(|declaration| match declaration {
                Declaration::Let(binding) => Some((&binding.annotation, binding.span)),
                _ => None,
            });
            if actual.is_none_or(|(actual, _)| actual != &func.return_type) {
                let (span, produced) = actual.map_or((func.span, "no value".to_string()), |(actual, span)| {
                    (span, crate::docgen::render_type(actual))
                });
                self.report.error(span, "E-RETURN-TYPE-MISMATCH", format!(
                    "function '{}' is declared to return {} but its body produces {}",
                    func.name,
                    crate::docgen::render_type(&func.return_type),
                    produced
                ));
            }
        }

        self.report.diagnostics.extend(body_checker.report.diagnostics);

        FunctionDecl {
            name: func.name.clone(),
            type_params: func.type_params.clone(),
            params: func.params.clone(),
            return_type: func.return_type.clone(),
            body: desugared_body,
            span: func.span,
            doc: func.doc.clone(),
        }
    }

    fn check_strand(&mut self, strand: &StrandDecl) {
        if self.strands.insert(strand.name.clone(), strand.span).is_some() {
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

    fn check_store(&mut self, store: &StoreOp) {
        let effect = operation_effect(&Operation::Store(store.clone()));
        if effect == Effect::Synthesis && !store.simulate {
            self.report.warning(store.span, "E-STORE-SYNTHESIS-WITHOUT-SIMULATE", format!(
                "store '{}' has Synthesis effect; use simulate store for no-hardware execution",
                store.file
            ));
        }
        let pool = if let Some(pool) = self.pools.get(&store.pool).cloned() {
            pool
        } else if let Some(binding) = self.pool_bindings.get(&store.pool).cloned() {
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
                span: store.span,
                doc: None,
            }
        } else {
            let suggestion = self.suggest_pool_name(&store.pool);
            self.report.error(store.span, "E-STORE-POOL-UNDECLARED", format!("store target pool '{}' is not declared{}", store.pool, did_you_mean(suggestion)));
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
            } else if pool.storage.is_none() {
                self.report.error(store.span, "E-RETAIN-WITHOUT-STORAGE", format!(
                    "store '{}' sets retain: {}y but pool '{}' declares no storage conditions; add e.g. `storage: encapsulated at 4C`",
                    store.file, years, store.pool
                ));
            }
        }
        let coverage = store.options.coverage.unwrap_or(redundancy);
        if pool.profile == Profile::Nanopore
            && coverage <= 1
            && store.options.expect_recovery_gt.is_some_and(|recovery| recovery > 99.5)
        {
            self.report.warning(store.span, "E-STORE-UNSATISFIABLE-RECOVERY", format!(
                "expect recovery > 99.5% is statistically unsatisfiable for Nanopore at {}x coverage",
                coverage
            ));
        }
        if store.simulate && store.options.coverage.is_none() {
            self.report.warning(store.span, "E-STORE-IMPLICIT-COVERAGE", format!(
                "simulate store '{}' uses implicit {}x coverage from redundancy",
                store.file, coverage
            ));
        }
    }

    fn check_delete(&mut self, delete: &DeleteOp) {
        if !self.pools.contains_key(&delete.pool) && !self.pool_bindings.contains_key(&delete.pool) {
            let suggestion = self.suggest_pool_name(&delete.pool);
            self.report.error(delete.span, "E-DELETE-POOL-UNDECLARED", format!("delete target pool '{}' is not declared{}", delete.pool, did_you_mean(suggestion)));
        }
        if !delete_has_required_confirmation(delete) {
            self.report.error(delete.span, "E-DELETE-UNCONFIRMED", format!(
                "delete '{}' from '{}' has Destructive effect and requires explicit physical key confirmation",
                delete.file, delete.pool
            ));
        }
    }

    fn check_retrieve(&mut self, retrieve: &RetrieveOp) {
        if !self.pools.contains_key(&retrieve.pool) && !self.pool_bindings.contains_key(&retrieve.pool) {
            let suggestion = self.suggest_pool_name(&retrieve.pool);
            self.report.error(retrieve.span, "E-RETRIEVE-POOL-UNDECLARED", format!("retrieve source pool '{}' is not declared{}", retrieve.pool, did_you_mean(suggestion)));
        }
        for predicate in &retrieve.query {
            match predicate.field.to_ascii_lowercase().as_str() {
                "tag" | "date" | "size" | "name" | "type" => {}
                other => self.report.warning(retrieve.span, "E-RETRIEVE-UNINDEXED-FIELD", format!(
                    "query field '{}' is not indexed by the current VFS search backend",
                    other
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
                    if !self.pools.contains_key(pool) && !self.pool_bindings.contains_key(pool) {
                        let suggestion = self.suggest_pool_name(pool);
                        self.report.error(pipeline.span, "E-PIPELINE-POOL-UNDECLARED", format!("pipeline '{}' stores into undeclared pool '{}'{}", pipeline.name, pool, did_you_mean(suggestion)));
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

/// Which operations `unconfirmed` comes from, and what each has to say.
fn missing_confirmations(unconfirmed: EffectSet) -> String {
    let missing: Vec<&str> = unconfirmed
        .kinds()
        .map(|effect| match effect {
            Effect::Destructive => "a `delete` it runs lacks its confirmation, `confirm physical_key`",
            Effect::Synthesis => "a `synthesise` it runs lacks its confirmation, `confirm hardware`",
            Effect::Sequencing => "a `sequence` it runs lacks its confirmation, `confirm hardware`",
            Effect::Pure => unreachable!("Pure is no kind of effect"),
        })
        .collect();
    missing.join(", and ")
}

/// The closest name to `target` among `candidates` within edit distance 2
/// (typo-sized) -- `None` if nothing is close enough to be worth
/// suggesting, so a "did you mean X?" never fires on a wild guess.
pub(crate) fn suggest_name(target: &str, candidates: &[String]) -> Option<String> {
    candidates
        .iter()
        .map(|c| (c.clone(), edit_distance(target, c)))
        .filter(|(_, dist)| *dist <= 2 && *dist > 0)
        .min_by_key(|(_, dist)| *dist)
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

fn write_out_name(name: &str, vars: &[LoopVar]) -> String {
    loop_var(name, vars).map_or(name, |var| &var.item).to_string()
}

/// A quoted file name is never a loop variable, whatever it says.
fn write_out_file(file: &FileArg, vars: &[LoopVar]) -> FileArg {
    match file {
        FileArg::Name(name) => match loop_var(name, vars) {
            Some(var) if var.quoted => FileArg::Quoted(var.item.clone()),
            Some(var) => FileArg::Name(var.item.clone()),
            None => file.clone(),
        },
        FileArg::Quoted(_) => file.clone(),
    }
}

fn write_out_store(op: &StoreOp, vars: &[LoopVar]) -> StoreOp {
    StoreOp { file: write_out_file(&op.file, vars), pool: write_out_name(&op.pool, vars), ..op.clone() }
}

fn write_out_delete(op: &DeleteOp, vars: &[LoopVar]) -> DeleteOp {
    DeleteOp { file: write_out_file(&op.file, vars), pool: write_out_name(&op.pool, vars), ..op.clone() }
}

fn write_out_retrieve(op: &RetrieveOp, vars: &[LoopVar]) -> RetrieveOp {
    RetrieveOp { pool: write_out_name(&op.pool, vars), ..op.clone() }
}

/// `expr` with loop variables written out as the items they stand for; see
/// `TypeChecker::written_out`.
fn write_out(expr: &Expr, vars: &[LoopVar]) -> Expr {
    let within = |inner: &Expr| Box::new(write_out(inner, vars));
    match expr {
        Expr::SimulatePool { pool, profile } => Expr::SimulatePool { pool: write_out_name(pool, vars), profile: *profile },
        Expr::SynthesizePool { source, profile, confirmed } => {
            Expr::SynthesizePool { source: write_out_name(source, vars), profile: *profile, confirmed: *confirmed }
        }
        Expr::SequencePool { source, profile, confirmed } => {
            Expr::SequencePool { source: write_out_name(source, vars), profile: *profile, confirmed: *confirmed }
        }
        Expr::FunctionCall { name, args, explicit_type_args } => Expr::FunctionCall {
            name: loop_var(name, vars).filter(|var| var.callable).map_or(name, |var| &var.item).clone(),
            args: args.iter().map(|arg| write_out(arg, vars)).collect(),
            explicit_type_args: explicit_type_args.clone(),
        },
        // A string-literal item (`for f in ["a.txt"]`) becomes a string
        // value wherever the loop variable is used as an expression.
        Expr::Variable(name) => match loop_var(name, vars) {
            Some(var) if var.quoted => Expr::StringLiteral(var.item.clone()),
            Some(var) => Expr::Variable(var.item.clone()),
            None => expr.clone(),
        },
        Expr::BinaryOp { op, left, right } => Expr::BinaryOp { op: *op, left: within(left), right: within(right) },
        Expr::Not(inner) => Expr::Not(within(inner)),
        Expr::Try(inner) => Expr::Try(within(inner)),
        Expr::Ok(inner) => Expr::Ok(within(inner)),
        Expr::Err(inner) => Expr::Err(within(inner)),
        Expr::StoreExpr(op) => Expr::StoreExpr(write_out_store(op, vars)),
        Expr::RetrieveExpr(op) => Expr::RetrieveExpr(write_out_retrieve(op, vars)),
        Expr::DeleteExpr(op) => Expr::DeleteExpr(write_out_delete(op, vars)),
        // An arm whose pattern takes a name hides it there.
        Expr::Match { scrutinee, arms } => Expr::Match {
            scrutinee: within(scrutinee),
            arms: arms
                .iter()
                .map(|arm| {
                    let mut inside = vars.to_vec();
                    if let Some(name) = &arm.binding {
                        inside.iter_mut().for_each(|var| var.hide(name));
                    }
                    MatchArm { body: Box::new(write_out(&arm.body, &inside)), ..arm.clone() }
                })
                .collect(),
        },
        Expr::EnumConstruct { enum_name, variant, payload } => {
            Expr::EnumConstruct { enum_name: enum_name.clone(), variant: variant.clone(), payload: payload.as_deref().map(within) }
        }
        // `TypeChecker::check_closure_expr` writes out a closure's body.
        Expr::Closure { .. } | Expr::StringLiteral(_) | Expr::Number(_) => expr.clone(),
    }
}

/// Whether anything in `body` binds `name`: a `let`, a closure's parameter,
/// a pattern or a loop.
fn takes_name(body: &[Declaration], name: &str) -> bool {
    finds(
        body,
        &|decl| match decl {
            Declaration::Let(binding) => binding.name == name,
            Declaration::For(d) => d.binding == name,
            _ => false,
        },
        &|expr| match expr {
            Expr::Closure { params, .. } => params.iter().any(|param| param.name == name),
            Expr::Match { arms, .. } => arms.iter().any(|arm| arm.binding.as_deref() == Some(name)),
            _ => false,
        },
    )
}

/// Whether `body` holds an `if` or a loop over a list, which the checker
/// resolves, in it or in a closure.
fn has_blocks(body: &[Declaration]) -> bool {
    finds(body, &|decl| matches!(decl, Declaration::If(_)) || matches!(decl, Declaration::For(d) if d.files_of.is_none()), &|_| false)
}

/// Whether some declaration or expression in `body` is one `in_decl` or
/// `in_expr` looks for, closures' bodies included and functions' left out.
fn finds(body: &[Declaration], in_decl: &dyn Fn(&Declaration) -> bool, in_expr: &dyn Fn(&Expr) -> bool) -> bool {
    fn within(expr: &Expr, in_decl: &dyn Fn(&Declaration) -> bool, in_expr: &dyn Fn(&Expr) -> bool) -> bool {
        let inside = |inner: &Expr| within(inner, in_decl, in_expr);
        in_expr(expr) || match expr {
            Expr::Closure { body, .. } => finds(body, in_decl, in_expr),
            Expr::Match { scrutinee, arms } => inside(scrutinee) || arms.iter().any(|arm| inside(&arm.body)),
            Expr::FunctionCall { args, .. } => args.iter().any(inside),
            Expr::BinaryOp { left, right, .. } => inside(left) || inside(right),
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => inside(inner),
            Expr::EnumConstruct { payload, .. } => payload.as_deref().is_some_and(inside),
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
    let inside = |body: &[Declaration]| finds(body, in_decl, in_expr);
    body.iter().any(|decl| in_decl(decl) || match decl {
        Declaration::Let(binding) => within(&binding.expr, in_decl, in_expr),
        Declaration::If(d) => inside(&d.then_branch) || d.else_branch.as_deref().is_some_and(inside),
        Declaration::For(d) => inside(&d.body),
        Declaration::Test(d) => inside(&d.body),
        Declaration::Operation(_)
        | Declaration::Pipeline(_)
        | Declaration::Function(_)
        | Declaration::Import(_)
        | Declaration::Pool(_)
        | Declaration::Strand(_)
        | Declaration::Sequence(_)
        | Declaration::Enum(_) => false,
    })
}

/// `expr` with each closure literal's body replaced by the one `resolved`
/// has for it (see `TypeChecker::resolved_closures`). A closure inside one
/// of those bodies was replaced when that body's own `let` was checked.
fn with_resolved_closures(expr: &Expr, resolved: &HashMap<usize, Vec<Declaration>>) -> Expr {
    let within = |inner: &Expr| Box::new(with_resolved_closures(inner, resolved));
    match expr {
        Expr::Closure { type_params, params, return_type, body, span } => Expr::Closure {
            type_params: type_params.clone(),
            params: params.clone(),
            return_type: return_type.clone(),
            body: resolved.get(&(body.as_ptr() as usize)).unwrap_or(body).clone(),
            span: *span,
        },
        Expr::FunctionCall { name, args, explicit_type_args } => Expr::FunctionCall {
            name: name.clone(),
            args: args.iter().map(|arg| with_resolved_closures(arg, resolved)).collect(),
            explicit_type_args: explicit_type_args.clone(),
        },
        Expr::BinaryOp { op, left, right } => Expr::BinaryOp { op: *op, left: within(left), right: within(right) },
        Expr::Not(inner) => Expr::Not(within(inner)),
        Expr::Try(inner) => Expr::Try(within(inner)),
        Expr::Ok(inner) => Expr::Ok(within(inner)),
        Expr::Err(inner) => Expr::Err(within(inner)),
        Expr::Match { scrutinee, arms } => Expr::Match {
            scrutinee: within(scrutinee),
            arms: arms.iter().map(|arm| MatchArm { body: within(&arm.body), ..arm.clone() }).collect(),
        },
        Expr::EnumConstruct { enum_name, variant, payload } => Expr::EnumConstruct {
            enum_name: enum_name.clone(),
            variant: variant.clone(),
            payload: payload.as_deref().map(within),
        },
        Expr::SimulatePool { .. }
        | Expr::SynthesizePool { .. }
        | Expr::SequencePool { .. }
        | Expr::Variable(_)
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_) => expr.clone(),
    }
}

/// A `let` annotation with its type parameters replaced by the profiles
/// they stand for: a `Pool<P>`, also inside a `Result`. A `Fn(...)` type is
/// left alone, since a generic closure's literal keeps its own `P`.
fn substitute_annotation(ty: &TypeExpr, substitution: &HashMap<String, PoolState>) -> TypeExpr {
    match ty {
        TypeExpr::Result(ok, err) => {
            TypeExpr::Result(Box::new(substitute_annotation(ok, substitution)), Box::new(substitute_annotation(err, substitution)))
        }
        _ => substitute_pool_state(ty, substitution),
    }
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
/// higher of their error rates (unknown if either is unknown). Anything else
/// does not join.
fn join_arm_types(a: &TypeExpr, b: &TypeExpr) -> Option<TypeExpr> {
    if a == b {
        return Some(a.clone());
    }
    match (a, b) {
        (TypeExpr::Pool(x), TypeExpr::Pool(y)) if x.state == y.state => {
            let error_rate_percent = match (x.error_rate_percent, y.error_rate_percent) {
                (Some(p), Some(q)) => Some(p.max(q)),
                _ => None,
            };
            Some(TypeExpr::Pool(PoolType { state: x.state.clone(), error_rate_percent }))
        }
        _ => None,
    }
}

/// Whether an inferred type satisfies a binding's annotation. Pools follow
/// the same rule `let` already applies: the state must match, and an
/// annotated error rate must agree to within 0.01 percentage points, while
/// an annotation without a rate accepts any.
fn satisfies_annotation(annotation: &TypeExpr, inferred: &TypeExpr) -> bool {
    match (annotation, inferred) {
        (TypeExpr::Pool(want), TypeExpr::Pool(got)) => {
            want.state == got.state
                && match (want.error_rate_percent, got.error_rate_percent) {
                    (Some(w), Some(g)) => (w - g).abs() <= 0.01,
                    (Some(_), None) => false,
                    (None, _) => true,
                }
        }
        _ => annotation == inferred,
    }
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
