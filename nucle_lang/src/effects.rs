//! Effect classification and confirmation checks for NucleScript.

use crate::ast::{
    DeleteOp, Declaration, Effect, EnumDecl, Expr, FnEffectAnnotation, FnParam, FunctionDecl, LetDecl, MatchArm, Operation, PipelineStep, Program, TypeExpr,
};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;

/// Maps a function's declared name to its declaration, built once per
/// program and threaded through effect classification so a call site can
/// see what the callee's body actually does instead of assuming `Pure`.
pub type FunctionTable = HashMap<String, FunctionDecl>;

/// Every kind of effect a piece of code may have, each tracked on its own.
/// `Effect` orders them (`Destructive > Synthesis > Sequencing > Pure`)
/// and keeps only the worst, which is all confirmation needs, since each
/// operation carries its own. An effect ceiling needs every kind: a
/// closure that stores and deletes needs both `confirm hardware` and
/// `confirm physical_key`, so neither ceiling alone covers it, though its
/// worst effect alone would fit `confirm physical_key`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EffectSet {
    synthesis: bool,
    sequencing: bool,
    destructive: bool,
}

impl EffectSet {
    pub fn of(effect: Effect) -> Self {
        EffectSet {
            synthesis: effect == Effect::Synthesis,
            sequencing: effect == Effect::Sequencing,
            destructive: effect == Effect::Destructive,
        }
    }

    /// No effect at all.
    pub fn is_empty(self) -> bool {
        !self.synthesis && !self.sequencing && !self.destructive
    }

    /// Every effect: what a call through a closure the analysis cannot see
    /// into may do.
    pub fn all() -> Self {
        EffectSet { synthesis: true, sequencing: true, destructive: true }
    }

    pub fn union(self, other: Self) -> Self {
        EffectSet {
            synthesis: self.synthesis || other.synthesis,
            sequencing: self.sequencing || other.sequencing,
            destructive: self.destructive || other.destructive,
        }
    }

    /// The worst effect in the set, as `join_effects` orders them.
    pub fn worst(self) -> Effect {
        if self.destructive {
            Effect::Destructive
        } else if self.synthesis {
            Effect::Synthesis
        } else if self.sequencing {
            Effect::Sequencing
        } else {
            Effect::Pure
        }
    }

    /// Whether every effect in the set falls within `ceiling`.
    pub fn within(self, ceiling: FnEffectAnnotation) -> bool {
        [(self.synthesis, Effect::Synthesis), (self.sequencing, Effect::Sequencing), (self.destructive, Effect::Destructive)]
            .into_iter()
            .all(|(present, effect)| !present || effect_satisfies_annotation(effect, ceiling))
    }
}

impl std::fmt::Display for EffectSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kinds: Vec<&str> = [(self.sequencing, "Sequencing"), (self.synthesis, "Synthesis"), (self.destructive, "Destructive")]
            .into_iter()
            .filter_map(|(present, name)| present.then_some(name))
            .collect();
        if kinds.is_empty() {
            write!(f, "Pure")
        } else {
            write!(f, "{}", kinds.join(" and "))
        }
    }
}

/// Every function a program can call: the built-ins
/// (`stdlib::builtin_functions`) plus whatever `fn` declarations the
/// program itself declares. Built-ins are seeded first so a program
/// redeclaring one of their names (unusual, but not forbidden) shadows
/// it, the same precedence an ordinary language stdlib gives user code.
pub fn function_table(program: &Program) -> FunctionTable {
    let mut table = crate::stdlib::builtin_functions();
    // Imported functions too, spliced in as the checker splices them, so a
    // call to one resolves to its body instead of an untraceable callable.
    let expanded = crate::imports::expand_imports(program);
    table.extend(expanded.declarations.iter().filter_map(|decl| match decl {
        Declaration::Function(func) => Some((func.name.clone(), func.clone())),
        _ => None,
    }));
    table
}

/// Does `actual` fall within what `declared` promises? `Pure` always
/// satisfies any ceiling (it's the empty case); `Synthesis`/`Sequencing`
/// only satisfy `Hardware` (the language's own `confirm hardware` already
/// treats them identically); `Destructive` only satisfies `PhysicalKey`.
pub fn effect_satisfies_annotation(actual: Effect, declared: FnEffectAnnotation) -> bool {
    match actual {
        Effect::Pure => true,
        Effect::Synthesis => matches!(declared, FnEffectAnnotation::Hardware | FnEffectAnnotation::Synthesis),
        Effect::Sequencing => matches!(declared, FnEffectAnnotation::Hardware | FnEffectAnnotation::Sequencing),
        Effect::Destructive => declared == FnEffectAnnotation::PhysicalKey,
    }
}

impl FnEffectAnnotation {
    /// Every effect this ceiling allows: what a call through a parameter
    /// or binding with this ceiling may do.
    pub fn allowed(self) -> EffectSet {
        EffectSet {
            synthesis: effect_satisfies_annotation(Effect::Synthesis, self),
            sequencing: effect_satisfies_annotation(Effect::Sequencing, self),
            destructive: effect_satisfies_annotation(Effect::Destructive, self),
        }
    }
}

pub fn operation_effect(operation: &Operation) -> Effect {
    match operation {
        Operation::Store(store) if store.simulate => Effect::Pure,
        Operation::Store(_) => Effect::Synthesis,
        Operation::Retrieve(_) => Effect::Pure,
        Operation::Delete(_) => Effect::Destructive,
        Operation::Assert(_) => Effect::Pure,
        Operation::Decode(_) => Effect::Pure,
    }
}

pub fn delete_has_required_confirmation(delete: &DeleteOp) -> bool {
    delete.confirmed
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeclEffect {
    pub name: String,
    pub kind: String,
    /// The worst of `effects`.
    pub effect: Effect,
    /// Every kind of effect the declaration may have.
    #[serde(skip)]
    pub effects: EffectSet,
    pub confirmation_required: bool,
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EffectSummary {
    pub declarations: Vec<DeclEffect>,
}

pub fn join_effects(a: Effect, b: Effect) -> Effect {
    match (a, b) {
        (Effect::Destructive, _) | (_, Effect::Destructive) => Effect::Destructive,
        (Effect::Synthesis, _) | (_, Effect::Synthesis) => Effect::Synthesis,
        (Effect::Sequencing, _) | (_, Effect::Sequencing) => Effect::Sequencing,
        _ => Effect::Pure,
    }
}

/// What running a piece of code may do.
#[derive(Debug, Clone, PartialEq)]
pub struct Does {
    /// The effects of its own operations and of everything it calls.
    pub effects: EffectSet,
    /// Whether every operation those effects come from carries its
    /// confirmation.
    pub confirmed: bool,
    /// The `Fn` parameters without a ceiling it may call, by the number
    /// `Scope::bind_param` gave each. What such a parameter holds is not
    /// known where it is called, so `effects` leaves it out, and each call
    /// that passes it a closure adds that closure. Under a ceiling it
    /// counts as every effect (see [`Callable::under_ceiling`]).
    calls: BTreeSet<u32>,
}

impl Does {
    fn nothing() -> Self {
        Does { effects: EffectSet::default(), confirmed: true, calls: BTreeSet::new() }
    }

    fn operation(effect: Effect, confirmed: bool) -> Self {
        Does { effects: EffectSet::of(effect), confirmed, calls: BTreeSet::new() }
    }

    fn add(&mut self, other: Does) {
        self.effects = self.effects.union(other.effects);
        self.confirmed &= other.confirmed;
        self.calls.extend(other.calls);
    }

    fn and(mut self, other: Does) -> Does {
        self.add(other);
        self
    }
}

/// How a callee treats one of its parameters, as far as the closures passed
/// to it go.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Param {
    /// A `Fn` without a ceiling: the call counts the closure it passes.
    Free,
    /// A `Fn` with a ceiling: the callee's body already counts everything
    /// the ceiling allows, and the closure was held to it where it was
    /// passed.
    Held,
    /// Not a `Fn`. The checker lets no closure through here; one that got
    /// here would count, like one passed to `Free`.
    Value,
}

/// Which of the closures a call passes the callee may run.
#[derive(Debug, Clone, PartialEq)]
enum Takes {
    /// The callee's body is known: what its parameters say.
    Params(Vec<Param>),
    /// Nothing is known about the callee, a parameter without a ceiling or
    /// a closure from out of sight: all of them.
    Anything,
    /// The callee is known only by its ceiling: none, since a closure that
    /// calls its arguments fits no ceiling.
    Nothing,
}

/// What calling a function, a closure or a parameter may do, worked out
/// once, where it is declared or bound. A closure's body means what it says
/// where it is written, so its names are resolved there and not again at
/// each call, where the same names may stand for something else.
#[derive(Debug, Clone, PartialEq)]
pub struct Callable {
    does: Does,
    /// Whether it calls a parameter of its own that has no ceiling.
    calls_own: bool,
    takes: Takes,
}

impl Callable {
    /// A closure the analysis cannot see into: returned by a function,
    /// taken out of an enum or a `Result`, or bound through an unannotated
    /// `Fn` type to one of those. It may do anything and call any closure
    /// passed to it, so it fits no ceiling. Its own operations carried
    /// their confirmations where they were written.
    fn untraced() -> Self {
        Callable {
            does: Does { effects: EffectSet::all(), confirmed: true, calls: BTreeSet::new() },
            calls_own: false,
            takes: Takes::Anything,
        }
    }

    /// A closure known only by the ceiling it was held to where it was
    /// bound (see `typeck::TypeChecker::check_fn_effect_compatibility`).
    fn held_to(ceiling: FnEffectAnnotation) -> Self {
        Callable {
            does: Does { effects: ceiling.allowed(), confirmed: true, calls: BTreeSet::new() },
            calls_own: false,
            takes: Takes::Nothing,
        }
    }

    /// Whatever closure the parameter without a ceiling numbered `id` holds.
    fn parameter(id: u32) -> Self {
        Callable {
            does: Does { effects: EffectSet::default(), confirmed: true, calls: BTreeSet::from([id]) },
            calls_own: false,
            takes: Takes::Anything,
        }
    }

    /// A function or closure with these parameters and a body that has not
    /// been looked at yet.
    fn unseen(params: &[FnParam]) -> Self {
        let takes = params
            .iter()
            .map(|param| match &param.ty {
                TypeExpr::Fn(_, _, None) => Param::Free,
                TypeExpr::Fn(_, _, Some(_)) => Param::Held,
                _ => Param::Value,
            })
            .collect();
        Callable { does: Does::nothing(), calls_own: false, takes: Takes::Params(takes) }
    }

    /// A value of type `ty` that came from out of sight, if it is a closure.
    fn of_type(ty: &TypeExpr) -> Option<Self> {
        match ty {
            TypeExpr::Fn(_, _, Some(ceiling)) => Some(Self::held_to(*ceiling)),
            TypeExpr::Fn(_, _, None) => Some(Self::untraced()),
            _ => None,
        }
    }

    /// Either of two, when it is not known which.
    fn or(self, other: Callable) -> Callable {
        let takes = match (self.takes, other.takes) {
            (Takes::Nothing, Takes::Nothing) => Takes::Nothing,
            (Takes::Params(a), Takes::Params(b)) if a == b => Takes::Params(a),
            _ => Takes::Anything,
        };
        Callable { does: self.does.and(other.does), calls_own: self.calls_own || other.calls_own, takes }
    }

    /// The effects a call may have, closures passed to it aside.
    pub fn effects(&self) -> EffectSet {
        self.does.effects
    }

    /// Whether every operation a call may run carries its confirmation.
    pub fn confirmed(&self) -> bool {
        self.does.confirmed
    }

    /// The effects a call may have as a ceiling must see them. Reporting
    /// can leave a parameter without a ceiling to the call that passes it a
    /// closure; a ceiling cannot, because whatever closure the parameter
    /// holds runs under it. So calling one, in scope or its own, counts as
    /// every effect here.
    pub fn under_ceiling(&self) -> EffectSet {
        if self.calls_own || !self.does.calls.is_empty() {
            EffectSet::all()
        } else {
            self.does.effects
        }
    }

    /// Whether anything is known about what it does, from its body or from
    /// a ceiling.
    pub fn is_traced(&self) -> bool {
        self.takes != Takes::Anything
    }
}

/// What a name means where it is used, as a [`Scope`] holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Bound {
    /// The type its declaration gives it; `None` for a pattern whose
    /// scrutinee's type the walk does not know.
    ty: Option<TypeExpr>,
    /// What calling it does, when it holds a closure.
    closure: Option<Callable>,
    /// Whether a call through the name may reach the top-level function of
    /// that name instead: when it holds no closure, or may hold none.
    or_function: bool,
}

impl Bound {
    fn new(ty: Option<TypeExpr>, closure: Option<Callable>) -> Rc<Self> {
        let or_function = ty.is_none() || closure.is_none();
        Rc::new(Bound { ty, closure, or_function })
    }
}

/// The names in scope at a point of a program and what each means there,
/// the innermost binding of a name hiding the others, as in the interpreter
/// (`codegen::eval_expr`): a call runs the closure its name holds, and a
/// name that is not bound, or holds something else, calls the top-level
/// function of that name. A function's body starts from an empty scope, a
/// closure's from the scope it is written in.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    names: HashMap<Rc<str>, Rc<Bound>>,
    /// The number the next parameter without a ceiling gets. Two parameters
    /// that are in scope together never share one, whatever their names.
    next_param: u32,
}

impl Scope {
    /// Makes `name` mean `bound` from here on, and returns what it meant.
    /// `None` leaves it to the function of that name, if there is one.
    pub fn set(&mut self, name: &str, bound: Option<Rc<Bound>>) -> Option<Rc<Bound>> {
        match bound {
            Some(bound) => self.names.insert(name.into(), bound),
            None => self.names.remove(name),
        }
    }

    /// Binds a function's or closure's own parameter.
    pub fn bind_param(&mut self, name: &str, ty: &TypeExpr) {
        let closure = match ty {
            TypeExpr::Fn(_, _, None) => {
                self.next_param += 1;
                Some(Callable::parameter(self.next_param - 1))
            }
            _ => Callable::of_type(ty),
        };
        self.set(name, Some(Bound::new(Some(ty.clone()), closure)));
    }

    /// Binds a name to a value taken from out of sight: what a `match`
    /// pattern takes out of its scrutinee, or a loop's file. Without a type
    /// it may be a closure.
    pub fn bind_value(&mut self, name: &str, ty: Option<&TypeExpr>) {
        let closure = match ty {
            Some(ty) => Callable::of_type(ty),
            None => Some(Callable::untraced()),
        };
        self.set(name, Some(Bound::new(ty.cloned(), closure)));
    }

    /// The scope after an `if`, whose branches' names stay in scope after
    /// it: a name the two leave with different meanings may have either.
    /// Only the branch taken is type-checked with what follows, so a name
    /// one branch leaves unbound is the other's, or a function's.
    fn either(self, other: Scope) -> Scope {
        let mut names = other.names;
        for (name, bound) in self.names {
            let joined = match names.remove(&name) {
                Some(theirs) if Rc::ptr_eq(&theirs, &bound) => bound,
                Some(theirs) => Rc::new(Bound {
                    ty: if theirs.ty == bound.ty { bound.ty.clone() } else { None },
                    closure: match (&bound.closure, &theirs.closure) {
                        (Some(a), Some(b)) => Some(a.clone().or(b.clone())),
                        (a, b) => a.clone().or_else(|| b.clone()),
                    },
                    or_function: bound.or_function || theirs.or_function,
                }),
                None => Rc::new(Bound { or_function: true, ..(*bound).clone() }),
            };
            names.insert(name, joined);
        }
        Scope { names, next_param: self.next_param.max(other.next_param) }
    }
}

/// What an expression does when it is evaluated, and what is known about
/// its value.
struct Walked {
    does: Does,
    ty: Option<TypeExpr>,
    /// What calling its value does, when that is a closure.
    closure: Option<Callable>,
}

impl Walked {
    /// A value of type `ty`, and what it takes to get it.
    fn value(does: Does, ty: Option<TypeExpr>) -> Self {
        let closure = ty.as_ref().and_then(Callable::of_type);
        Walked { does, ty, closure }
    }
}

/// `Result<ok, Str>`, the type of a `store`, a `delete` or an `Ok(...)`.
fn result_of(ok: TypeExpr) -> TypeExpr {
    TypeExpr::Result(Box::new(ok), Box::new(TypeExpr::Str))
}

/// What each function of a program does, and with it what any expression or
/// declaration of the program does in a given [`Scope`].
#[derive(Debug, Clone, Default)]
pub struct ProgramEffects {
    functions: HashMap<String, Function>,
    /// Each enum's variants with their payload types, for `match` patterns.
    enums: HashMap<String, HashMap<String, Option<TypeExpr>>>,
}

#[derive(Debug, Clone)]
struct Function {
    call: Callable,
    returns: TypeExpr,
}

impl ProgramEffects {
    /// The effects of `program`, its imported functions and enums included.
    pub fn of(program: &Program) -> Self {
        let expanded = crate::imports::expand_imports(program);
        let enums = expanded.declarations.iter().filter_map(|decl| if let Declaration::Enum(e) = decl { Some(e) } else { None });
        Self::new(&function_table(program), enums)
    }

    /// The effects of `functions`, and the built-in ones they do not
    /// redeclare, in a program with these enums.
    pub fn new<'a>(functions: &FunctionTable, enums: impl IntoIterator<Item = &'a EnumDecl>) -> Self {
        let enums = enums.into_iter().map(|e| (e.name.clone(), e.variants.iter().map(|v| (v.name.clone(), v.payload.clone())).collect()));
        ProgramEffects { functions: HashMap::new(), enums: enums.collect() }.with_functions(functions)
    }

    /// The same program with `functions` for its functions. They may call
    /// one another, however recursively: their effects are the least ones
    /// that agree with every body. Each function starts out doing nothing,
    /// and one whose callee turns out to do more is looked at again, so a
    /// recursive call adds nothing of its own while every operation the
    /// functions reach still counts. A function's effects can only grow, by
    /// three effects and one lost confirmation, so this ends after a few
    /// looks at each body, not one for every path of calls that leads to it.
    pub fn with_functions(&self, functions: &FunctionTable) -> Self {
        let builtin = crate::stdlib::builtin_functions();
        let functions: HashMap<&str, &FunctionDecl> = builtin.iter().chain(functions).map(|(name, func)| (name.as_str(), func)).collect();
        let mut effects = ProgramEffects {
            functions: functions
                .iter()
                .map(|(name, func)| (name.to_string(), Function { call: Callable::unseen(&func.params), returns: func.return_type.clone() }))
                .collect(),
            enums: self.enums.clone(),
        };
        let mut queue: VecDeque<&str> = functions.keys().copied().collect();
        queue.make_contiguous().sort_unstable();
        let mut queued: HashSet<&str> = queue.iter().copied().collect();
        let mut callers: HashMap<String, BTreeSet<&str>> = HashMap::new();
        while let Some(name) = queue.pop_front() {
            queued.remove(name);
            let walk = Walk { program: &effects, called: RefCell::default() };
            let call = walk.callable(&functions[name].params, &functions[name].body, &Scope::default());
            for callee in walk.called.into_inner() {
                callers.entry(callee).or_default().insert(name);
            }
            let known = effects.functions.get_mut(name).expect("every queued function is in the table");
            if known.call != call {
                known.call = call;
                for &caller in callers.get(name).into_iter().flatten() {
                    if queued.insert(caller) {
                        queue.push_back(caller);
                    }
                }
            }
        }
        effects
    }

    fn walk(&self) -> Walk<'_> {
        Walk { program: self, called: RefCell::default() }
    }

    /// What calling the function `name` does, if the program has one.
    pub fn function(&self, name: &str) -> Option<&Callable> {
        self.functions.get(name).map(|f| &f.call)
    }

    /// What evaluating `expr` in `scope` does.
    pub fn expr(&self, expr: &Expr, scope: &Scope) -> Does {
        self.walk().expr(expr, scope).does
    }

    /// What calling the value of `expr` does, when that is a closure.
    pub fn closure(&self, expr: &Expr, scope: &Scope) -> Option<Callable> {
        self.walk().expr(expr, scope).closure
    }

    /// What evaluating the expression of `binding` in `scope` does, and
    /// what its name means afterwards.
    pub fn let_binding(&self, binding: &LetDecl, scope: &Scope) -> (Does, Rc<Bound>) {
        self.walk().let_binding(binding, scope)
    }

    /// What `decl` does in `scope`, to which it adds what it binds.
    pub fn declaration(&self, decl: &Declaration, scope: &mut Scope) -> DeclEffect {
        let (name, kind) = match decl {
            Declaration::Pool(d) => (d.name.clone(), "pool"),
            Declaration::Strand(d) => (d.name.clone(), "strand"),
            Declaration::Sequence(d) => (d.name.clone(), "sequence"),
            Declaration::Let(d) => (d.name.clone(), "let"),
            Declaration::Operation(Operation::Store(op)) => (op.file.to_string(), "store"),
            Declaration::Operation(Operation::Retrieve(op)) => (op.pool.clone(), "retrieve"),
            Declaration::Operation(Operation::Delete(op)) => (op.file.to_string(), "delete"),
            Declaration::Operation(Operation::Decode(op)) => (op.reads.clone(), "decode"),
            Declaration::Operation(Operation::Assert(op)) => (op.message.clone().unwrap_or_else(|| "assert".into()), "assert"),
            Declaration::Pipeline(d) => (d.name.clone(), "pipeline"),
            Declaration::Function(d) => (d.name.clone(), "function"),
            Declaration::Import(d) => (d.source.clone(), "import"),
            Declaration::If(_) => ("if".into(), "if"),
            Declaration::For(d) => (d.binding.clone(), "for"),
            Declaration::Test(d) => (d.name.clone(), "test"),
            Declaration::Enum(d) => (d.name.clone(), "enum"),
        };
        let does = self.walk().declaration(decl, scope);
        let effect = does.effects.worst();
        DeclEffect {
            name,
            kind: kind.into(),
            effect,
            effects: does.effects,
            confirmation_required: effect != Effect::Pure,
            confirmed: does.confirmed,
        }
    }
}

/// One walk over a piece of a program. `expr` and `declaration` match every
/// form there is with no catch-all arm, so a form added to the language
/// does not compile until it says here what it does.
struct Walk<'p> {
    program: &'p ProgramEffects,
    /// The functions the walk looked up, which its result depends on.
    called: RefCell<BTreeSet<String>>,
}

impl Walk<'_> {
    /// What a call to `name` may run, and the type it returns if that is
    /// known. A name bound nowhere is reported by the checker
    /// (`E-FUNCTION-UNDECLARED`); here it may do anything.
    fn callee(&self, name: &str, scope: &Scope) -> (Callable, Option<TypeExpr>) {
        let bound = scope.names.get(name);
        let closure = bound.and_then(|b| b.closure.clone());
        let mut returns = match bound.and_then(|b| b.ty.as_ref()) {
            Some(TypeExpr::Fn(_, returns, _)) => Some((**returns).clone()),
            _ => None,
        };
        let function = match bound {
            Some(b) if !b.or_function => None,
            _ => {
                self.called.borrow_mut().insert(name.to_string());
                self.program.functions.get(name)
            }
        };
        let callable = match (closure, function) {
            (Some(closure), None) => closure,
            (None, Some(function)) => {
                returns = Some(function.returns.clone());
                function.call.clone()
            }
            (Some(closure), Some(function)) => {
                if returns.as_ref() != Some(&function.returns) {
                    returns = None;
                }
                closure.or(function.call.clone())
            }
            (None, None) => Callable::untraced(),
        };
        (callable, returns)
    }

    fn expr(&self, expr: &Expr, scope: &Scope) -> Walked {
        match expr {
            Expr::SimulatePool { .. } | Expr::Number(_) => Walked::value(Does::nothing(), None),
            Expr::StringLiteral(_) => Walked::value(Does::nothing(), Some(TypeExpr::Str)),
            Expr::SynthesizePool { confirmed, .. } => Walked::value(Does::operation(Effect::Synthesis, *confirmed), None),
            Expr::SequencePool { confirmed, .. } => Walked::value(Does::operation(Effect::Sequencing, *confirmed), None),
            // `store` needs no confirmation, only a warning, and `retrieve`
            // changes nothing.
            Expr::StoreExpr(op) => {
                Walked::value(Does::operation(operation_effect(&Operation::Store(op.clone())), true), Some(result_of(TypeExpr::DnaFile)))
            }
            Expr::RetrieveExpr(_) => Walked::value(Does::nothing(), None),
            Expr::DeleteExpr(op) => Walked::value(Does::operation(Effect::Destructive, op.confirmed), Some(result_of(TypeExpr::Void))),
            Expr::Variable(name) => {
                let bound = scope.names.get(name.as_str());
                Walked { does: Does::nothing(), ty: bound.and_then(|b| b.ty.clone()), closure: bound.and_then(|b| b.closure.clone()) }
            }
            // A call evaluates its arguments, then runs its callee, which
            // may run the closures among them (see `Takes`).
            Expr::FunctionCall { name, args, explicit_type_args: _ } => {
                let (callee, returns) = self.callee(name, scope);
                let mut does = callee.does;
                for (i, arg) in args.iter().enumerate() {
                    let arg = self.expr(arg, scope);
                    does.add(arg.does);
                    let runs = match &callee.takes {
                        Takes::Anything => arg.closure,
                        Takes::Nothing => None,
                        Takes::Params(params) => match params.get(i) {
                            Some(Param::Held) => None,
                            // What the callee will call is here even when
                            // the walk cannot say what it is.
                            Some(Param::Free) => Some(arg.closure.unwrap_or_else(Callable::untraced)),
                            Some(Param::Value) | None => arg.closure,
                        },
                    };
                    if let Some(closure) = runs {
                        does.add(closure.does);
                    }
                }
                Walked::value(does, returns)
            }
            // Defining a closure runs nothing. Calling it does what its
            // body does here, where it is written.
            Expr::Closure { type_params: _, params, return_type, body, span: _ } => Walked {
                does: Does::nothing(),
                ty: Some(TypeExpr::Fn(params.iter().map(|p| p.ty.clone()).collect(), Box::new(return_type.clone()), None)),
                closure: Some(self.callable(params, body, scope)),
            },
            Expr::BinaryOp { op: _, left, right } => {
                Walked::value(self.expr(left, scope).does.and(self.expr(right, scope).does), None)
            }
            Expr::Not(inner) => Walked::value(self.expr(inner, scope).does, None),
            // `?`, `Ok`, `Err` and enum constructors do nothing themselves.
            Expr::Try(inner) => {
                let inner = self.expr(inner, scope);
                let ok = match inner.ty {
                    Some(TypeExpr::Result(ok, _)) => Some(*ok),
                    _ => None,
                };
                Walked::value(inner.does, ok)
            }
            Expr::Ok(inner) => {
                let inner = self.expr(inner, scope);
                Walked::value(inner.does, inner.ty.map(result_of))
            }
            Expr::Err(inner) => Walked::value(self.expr(inner, scope).does, None),
            Expr::EnumConstruct { enum_name, variant: _, payload } => {
                let does = payload.as_deref().map_or_else(Does::nothing, |inner| self.expr(inner, scope).does);
                Walked::value(does, Some(TypeExpr::Enum(enum_name.clone())))
            }
            // The scrutinee and every arm, taken or not, as for `if`.
            Expr::Match { scrutinee, arms } => {
                let scrutinee = self.expr(scrutinee, scope);
                let (mut does, mut ty) = (scrutinee.does, None);
                for arm in arms {
                    let body = match self.arm_scope(arm, scrutinee.ty.as_ref(), scope) {
                        Some(inner) => self.expr(&arm.body, &inner),
                        None => self.expr(&arm.body, scope),
                    };
                    does.add(body.does);
                    // The arms agree on their type; the first that says
                    // what it is will do.
                    ty = ty.or(body.ty);
                }
                Walked::value(does, ty)
            }
        }
    }

    /// The scope of a `match` arm that binds a name, given the type of what
    /// is matched on. `None` when it binds nothing: a wildcard, or a variant
    /// without a payload, for which a run leaves the pattern's name alone.
    fn arm_scope(&self, arm: &MatchArm, matched: Option<&TypeExpr>, scope: &Scope) -> Option<Scope> {
        let (variant, name) = (arm.variant.as_ref()?, arm.binding.as_ref()?);
        let payload = match matched {
            Some(TypeExpr::Result(ok, _)) if variant == "Ok" => Some(&**ok),
            Some(TypeExpr::Result(_, err)) if variant == "Err" => Some(&**err),
            Some(TypeExpr::Enum(e)) => match self.program.enums.get(e).and_then(|variants| variants.get(variant)) {
                Some(Some(payload)) => Some(payload),
                Some(None) => return None,
                None => None,
            },
            _ => None,
        };
        let mut inner = scope.clone();
        inner.bind_value(name, payload);
        Some(inner)
    }

    /// What calling a function or closure with this body does, `scope`
    /// being the scope it is written in.
    fn callable(&self, params: &[FnParam], body: &[Declaration], scope: &Scope) -> Callable {
        let mut inner = scope.clone();
        for param in params {
            inner.bind_param(&param.name, &param.ty);
        }
        let mut does = self.block(body, &mut inner);
        // Its own parameters are filled by each call to it, so they are not
        // among the ones it leaves to the calls around it.
        let own = does.calls.split_off(&scope.next_param);
        Callable { does, calls_own: !own.is_empty(), ..Callable::unseen(params) }
    }

    /// Every declaration of a block in turn, each in the scope the ones
    /// before it leave.
    fn block(&self, block: &[Declaration], scope: &mut Scope) -> Does {
        let mut does = Does::nothing();
        for decl in block {
            does.add(self.declaration(decl, scope));
        }
        does
    }

    fn declaration(&self, decl: &Declaration, scope: &mut Scope) -> Does {
        match decl {
            Declaration::Import(_) | Declaration::Pool(_) | Declaration::Strand(_) | Declaration::Sequence(_) | Declaration::Enum(_) => Does::nothing(),
            Declaration::Let(binding) => {
                let (does, bound) = self.let_binding(binding, scope);
                scope.set(&binding.name, Some(bound));
                does
            }
            Declaration::Operation(op) => match op {
                Operation::Store(_) | Operation::Retrieve(_) | Operation::Decode(_) => Does::operation(operation_effect(op), true),
                Operation::Delete(delete) => Does::operation(operation_effect(op), delete.confirmed),
                Operation::Assert(assert) => self.expr(&assert.condition, scope).does,
            },
            // A pipeline with a `store into` step writes for real
            // (`middle::lower_pipeline` never simulates one): the same
            // Synthesis, needing the same no confirmation, as a `store`.
            // Its steps hold no expressions.
            Declaration::Pipeline(pipeline) => {
                let stores = pipeline.steps.iter().any(|step| match step {
                    PipelineStep::Store { pool: _ } => true,
                    PipelineStep::Encode { .. } | PipelineStep::Protect { .. } | PipelineStep::VerifyRoundtrip => false,
                });
                Does::operation(if stores { Effect::Synthesis } else { Effect::Pure }, true)
            }
            // A function sees none of the names around it. A top-level
            // one's calls resolve through the program's functions; what
            // one declared in a body does counts where it is declared.
            Declaration::Function(func) => self.callable(&func.params, &func.body, &Scope::default()).does,
            // `if` and list `for` are resolved while checking
            // (`typeck::check_and_desugar`), but the program as written
            // still has them, as `nucle explain` and the body of a function
            // not yet checked do. Every branch counts, and what a branch
            // binds stays in scope after it, as it does once resolved.
            Declaration::If(if_decl) => {
                let mut does = self.expr(&if_decl.condition, scope).does;
                let (mut then_scope, mut else_scope) = (scope.clone(), std::mem::take(scope));
                does.add(self.block(&if_decl.then_branch, &mut then_scope));
                does.add(self.block(if_decl.else_branch.as_deref().unwrap_or_default(), &mut else_scope));
                *scope = then_scope.either(else_scope);
                does
            }
            // Unrolled as the checker unrolls it: one copy of the body per
            // item, one after another in the same scope.
            Declaration::For(for_decl) if for_decl.files_of.is_none() && !for_decl.items.is_empty() => {
                let mut does = Does::nothing();
                for (i, item) in for_decl.items.iter().enumerate() {
                    let literal = for_decl.literal_items.get(i).copied().unwrap_or(false);
                    for decl in crate::typeck::substitute_block(&for_decl.body, &for_decl.binding, item, literal) {
                        does.add(self.declaration(&decl, scope));
                    }
                }
                does
            }
            // A loop over a pool's files runs its body zero times or more;
            // the names it binds end with it. (So does a list with nothing
            // in it, whose body still counts.)
            Declaration::For(for_decl) => {
                let mut inner = scope.clone();
                inner.bind_value(&for_decl.binding, Some(&TypeExpr::File));
                self.block(&for_decl.body, &mut inner)
            }
            Declaration::Test(test) => self.block(&test.body, &mut scope.clone()),
        }
    }

    /// `let name: T = expr`. A closure literal, or another name for a
    /// closure in scope, stands for exactly what that closure does, whatever
    /// ceiling `T` names; any other closure is known by `T` alone.
    fn let_binding(&self, binding: &LetDecl, scope: &Scope) -> (Does, Rc<Bound>) {
        let LetDecl { name, annotation, expr, span: _ } = binding;
        let walked = match expr {
            // A closure bound by `let` can call itself. As for a function,
            // the call adds nothing to what the rest of the body does.
            Expr::Closure { params, .. } => {
                let mut inner = scope.clone();
                inner.set(name, Some(Bound::new(Some(annotation.clone()), Some(Callable::unseen(params)))));
                self.expr(expr, &inner)
            }
            _ => self.expr(expr, scope),
        };
        let closure = match expr {
            Expr::Closure { .. } | Expr::Variable(_) if walked.closure.is_some() => walked.closure,
            _ => Callable::of_type(annotation),
        };
        (walked.does, Bound::new(Some(annotation.clone()), closure))
    }
}

pub fn effect_summary(program: &Program) -> EffectSummary {
    let effects = ProgramEffects::of(program);
    let mut scope = Scope::default();
    EffectSummary { declarations: program.declarations.iter().map(|decl| effects.declaration(decl, &mut scope)).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;

    fn effect_in(call: &Expr, funcs: &FunctionTable, scope: &Scope) -> Does {
        ProgramEffects::new(funcs, []).expr(call, scope)
    }

    fn effect(call: &Expr, funcs: &FunctionTable) -> Effect {
        effect_in(call, funcs, &Scope::default()).effects.worst()
    }

    fn confirmed(call: &Expr, funcs: &FunctionTable) -> bool {
        effect_in(call, funcs, &Scope::default()).confirmed
    }

    fn destructive_delete_fn(name: &str, confirmed: bool) -> FunctionDecl {
        FunctionDecl {
            name: name.to_string(),
            type_params: vec![],
            params: vec![],
            return_type: TypeExpr::Void,
            body: vec![Declaration::Operation(Operation::Delete(DeleteOp {
                file: "archive.bin".into(),
                pool: "archive".into(),
                confirmed,
                span: Span::default(),
            }))],
            span: Span::default(),
            doc: None,
        }
    }

    #[test]
    fn function_call_inherits_destructive_effect_from_body() {
        let mut funcs = FunctionTable::new();
        funcs.insert("wipe".into(), destructive_delete_fn("wipe", true));
        let call = Expr::FunctionCall { name: "wipe".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect(&call, &funcs), Effect::Destructive);
    }

    #[test]
    fn unconfirmed_destructive_call_is_not_confirmed_at_call_site() {
        let mut funcs = FunctionTable::new();
        funcs.insert("wipe".into(), destructive_delete_fn("wipe", false));
        let call = Expr::FunctionCall { name: "wipe".into(), args: vec![], explicit_type_args: vec![] };
        assert!(!confirmed(&call, &funcs));
    }

    #[test]
    fn confirmed_destructive_call_is_confirmed_at_call_site() {
        let mut funcs = FunctionTable::new();
        funcs.insert("wipe".into(), destructive_delete_fn("wipe", true));
        let call = Expr::FunctionCall { name: "wipe".into(), args: vec![], explicit_type_args: vec![] };
        assert!(confirmed(&call, &funcs));
    }

    #[test]
    fn pure_function_call_needs_no_confirmation() {
        let mut funcs = FunctionTable::new();
        funcs.insert(
            "noop".into(),
            FunctionDecl { name: "noop".into(), type_params: vec![], params: vec![], return_type: TypeExpr::Void, body: vec![], span: Span::default(), doc: None },
        );
        let call = Expr::FunctionCall { name: "noop".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect(&call, &funcs), Effect::Pure);
        assert!(confirmed(&call, &funcs));
    }

    #[test]
    fn undeclared_function_call_does_not_panic() {
        // The checker reports the name itself (E-FUNCTION-UNDECLARED); the
        // effect walk assumes the worst of it and asks for no confirmation.
        let funcs = FunctionTable::new();
        let call = Expr::FunctionCall { name: "missing".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect(&call, &funcs), Effect::Destructive);
        assert!(confirmed(&call, &funcs));
    }

    #[test]
    fn pure_self_recursive_function_reaches_the_neutral_fixed_point() {
        let mut funcs = FunctionTable::new();
        funcs.insert(
            "loop_fn".into(),
            FunctionDecl {
                name: "loop_fn".into(),
                type_params: vec![],
                params: vec![],
                return_type: TypeExpr::Void,
                body: vec![Declaration::Let(LetDecl {
                    name: "x".into(),
                    annotation: TypeExpr::Void,
                    expr: Expr::FunctionCall { name: "loop_fn".into(), args: vec![], explicit_type_args: vec![] },
                    span: Span::default(),
                })],
                span: Span::default(),
                doc: None,
            },
        );
        let call = Expr::FunctionCall { name: "loop_fn".into(), args: vec![], explicit_type_args: vec![] };
        // Must terminate (no stack overflow); the recursive edge itself is
        // effect-free, so an otherwise empty body reaches Pure/confirmed.
        assert_eq!(effect(&call, &funcs), Effect::Pure);
        assert!(confirmed(&call, &funcs));
    }

    #[test]
    fn recursive_component_still_reports_its_concrete_destructive_effect() {
        let mut recursive = destructive_delete_fn("loop_fn", false);
        recursive.body.push(Declaration::Let(LetDecl {
            name: "again".into(),
            annotation: TypeExpr::Void,
            expr: Expr::FunctionCall { name: "loop_fn".into(), args: vec![], explicit_type_args: vec![] },
            span: Span::default(),
        }));
        let mut funcs = FunctionTable::new();
        funcs.insert("loop_fn".into(), recursive);
        let call = Expr::FunctionCall { name: "loop_fn".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect(&call, &funcs), Effect::Destructive);
        assert!(!confirmed(&call, &funcs));
    }

    #[test]
    fn effect_summary_reflects_function_body_effect() {
        let program = Program {
            declarations: vec![Declaration::Function(destructive_delete_fn("wipe", false))],
        };
        let summary = effect_summary(&program);
        let wipe = summary.declarations.iter().find(|d| d.name == "wipe").unwrap();
        assert_eq!(wipe.effect, Effect::Destructive);
        assert!(wipe.confirmation_required);
        assert!(!wipe.confirmed);
    }

    // -------------------------------------------------------------
    // Parameters -- a call to a name in scope that holds a closure
    // (exactly the shape a `Fn(...)`-typed parameter's call has)
    // resolves to the declared ceiling, never to Pure.
    // -------------------------------------------------------------

    #[test]
    fn an_untraceable_call_has_every_effect() {
        // A closure value from a function's return or an enum: the walk
        // cannot see its body, so it may do anything.
        let funcs = FunctionTable::new();
        let call = Expr::FunctionCall { name: "made".into(), args: vec![], explicit_type_args: vec![] };
        let effects = effect_in(&call, &funcs, &Scope::default()).effects;
        assert_eq!(effects, EffectSet::all());
        assert!(!effects.within(FnEffectAnnotation::Hardware) && !effects.within(FnEffectAnnotation::PhysicalKey));
    }

    #[test]
    fn an_unannotated_fn_parameter_is_pure_inside_its_function() {
        // Its closures count where the function is called, not here.
        let mut scope = Scope::default();
        scope.bind_param("attempt_fn", &TypeExpr::Fn(vec![], Box::new(TypeExpr::Void), None));
        let call = Expr::FunctionCall { name: "attempt_fn".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect_in(&call, &FunctionTable::new(), &scope).effects.worst(), Effect::Pure);
    }

    #[test]
    fn an_unresolvable_call_with_a_declared_fn_param_effect_resolves_to_it() {
        let funcs = FunctionTable::new();
        let mut scope = Scope::default();
        scope.bind_param("attempt_fn", &TypeExpr::Fn(vec![], Box::new(TypeExpr::Void), Some(FnEffectAnnotation::PhysicalKey)));
        let call = Expr::FunctionCall { name: "attempt_fn".into(), args: vec![], explicit_type_args: vec![] };
        // The actual fix: an effect-annotated `Fn(...)`-typed
        // parameter's call resolves to its declared ceiling, and is
        // trusted as already-confirmed (soundly, since every concrete
        // closure ever bound into that slot was checked against the
        // ceiling at its own binding site -- see
        // `typeck::TypeChecker::check_fn_effect_compatibility`).
        let does = effect_in(&call, &funcs, &scope);
        assert_eq!(does.effects.worst(), Effect::Destructive);
        assert!(does.confirmed);
    }

    #[test]
    fn a_named_functions_own_declared_fn_param_effect_propagates_to_its_caller() {
        // The end-to-end demonstration: a plain named function whose
        // body calls its OWN Fn(...)-typed parameter now correctly
        // reports the parameter's declared effect as its own -- before
        // this fix, `run_with_confirm`'s effect would always resolve to
        // Pure regardless of what the parameter's own annotation
        // promised.
        let mut funcs = FunctionTable::new();
        funcs.insert(
            "run_with_confirm".into(),
            FunctionDecl {
                name: "run_with_confirm".into(),
                type_params: vec![],
                params: vec![FnParam {
                    name: "op".into(),
                    ty: TypeExpr::Fn(vec![], Box::new(TypeExpr::Void), Some(FnEffectAnnotation::PhysicalKey)),
                }],
                return_type: TypeExpr::Void,
                body: vec![Declaration::Let(LetDecl {
                    name: "x".into(),
                    annotation: TypeExpr::Void,
                    expr: Expr::FunctionCall { name: "op".into(), args: vec![], explicit_type_args: vec![] },
                    span: Span::default(),
                })],
                span: Span::default(),
                doc: None,
            },
        );
        let call = Expr::FunctionCall { name: "run_with_confirm".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(effect(&call, &funcs), Effect::Destructive);
        assert!(confirmed(&call, &funcs));
    }
}
