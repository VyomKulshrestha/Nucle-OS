//! Effect classification and confirmation checks for NucleScript.
//!
//! One walk ([`Walk`]) works out what a piece of a program may do. It is
//! used twice. [`effect_summary`] walks a program as it is written, for
//! `nucle explain` and other reports. [`check`] walks the program that
//! runs, once its `if`s and loops over lists have been written out, and
//! holds every closure to the ceiling of the slot it goes into and every
//! operation to its confirmation. Its names are then the ones the
//! interpreter will look up, so what it decides about a call is about the
//! call that happens.

use crate::ast::{
    Declaration, DeleteOp, Effect, EnumDecl, Expr, FnEffectAnnotation, FnParam, ForDecl, FunctionDecl,
    IfDecl, LetDecl, MatchArm, Operation, PipelineStep, Program, Span, TestDecl, TypeExpr,
};
use crate::names::{self, Callee, Held, Names};
use crate::tables::Tables;
use crate::typeck::{never_runs, Diagnostic, DiagnosticLevel, NeverRuns};
use crate::value::same_kind;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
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

    /// Whether an operation with `effect` is one of them. `Pure` always is.
    pub fn allows(self, effect: Effect) -> bool {
        match effect {
            Effect::Pure => true,
            Effect::Synthesis => self.synthesis,
            Effect::Sequencing => self.sequencing,
            Effect::Destructive => self.destructive,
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

    /// The effects that are in both.
    pub(crate) fn in_both(self, other: Self) -> Self {
        EffectSet {
            synthesis: self.synthesis && other.synthesis,
            sequencing: self.sequencing && other.sequencing,
            destructive: self.destructive && other.destructive,
        }
    }

    /// Each kind of effect in the set.
    pub fn kinds(self) -> impl Iterator<Item = Effect> {
        [(self.destructive, Effect::Destructive), (self.synthesis, Effect::Synthesis), (self.sequencing, Effect::Sequencing)]
            .into_iter()
            .filter_map(|(present, effect)| present.then_some(effect))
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
    // Imported functions too, so a call to one resolves to its body instead of
    // an untraceable callable.
    Tables::of(program).functions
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
    /// Whether any of its effects is one a `confirm` has to be written for. A
    /// `store` needs none.
    #[serde(skip)]
    pub asks_for_confirmation: bool,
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Does {
    /// The effects of its own operations and of everything it calls.
    pub effects: EffectSet,
    /// The effects among those of operations that lack the confirmation they
    /// need.
    pub unconfirmed: EffectSet,
    /// The effects among those of operations a confirmation is written for,
    /// whether it is there or not: all but a `store`'s.
    pub asking: EffectSet,
    /// The `Fn` parameters without a ceiling it may call, by the number
    /// `Scope::bind_param` gave each. What such a parameter holds is not
    /// known where it is called, so `effects` leaves it out, and each call
    /// that passes it a closure adds that closure. Under a ceiling it
    /// counts as every effect (see [`Callable::under_ceiling`]).
    calls: BTreeSet<u32>,
    /// The closures it calls whose own bodies the walk is still inside, by
    /// the number each got: a closure bound by `let` can call itself. Like a
    /// recursive function's, the call adds nothing to the body it is in. A
    /// closure held to a ceiling in there waits for the rest of that body
    /// (see [`Checking`]).
    unfinished: BTreeSet<u32>,
}

impl Does {
    fn nothing() -> Self {
        Self::anything_in(EffectSet::default())
    }

    /// Any of `effects`, all confirmed.
    fn anything_in(effects: EffectSet) -> Self {
        Does { effects, asking: effects, ..Does::default() }
    }

    fn operation(effect: Effect, confirmed: bool) -> Self {
        let effects = EffectSet::of(effect);
        Does { effects, unconfirmed: if confirmed { EffectSet::default() } else { effects }, asking: effects, ..Does::default() }
    }

    /// A store, `simulate store` or not. It needs no confirmation.
    fn store(effect: Effect) -> Self {
        Does { effects: EffectSet::of(effect), ..Does::default() }
    }

    /// Whether every operation the effects come from carries its
    /// confirmation.
    pub fn confirmed(&self) -> bool {
        self.unconfirmed.is_empty()
    }

    fn add(&mut self, other: Does) {
        self.effects = self.effects.union(other.effects);
        self.unconfirmed = self.unconfirmed.union(other.unconfirmed);
        self.asking = self.asking.union(other.asking);
        self.calls.extend(other.calls);
        self.unfinished.extend(other.unfinished);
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
            does: Does::anything_in(EffectSet::all()),
            calls_own: false,
            takes: Takes::Anything,
        }
    }

    /// A closure known only by the ceiling it was held to where it was
    /// bound (see [`Walk::fits`]).
    fn held_to(ceiling: FnEffectAnnotation) -> Self {
        Callable {
            does: Does::anything_in(ceiling.allowed()),
            calls_own: false,
            takes: Takes::Nothing,
        }
    }

    /// Whatever closure the parameter without a ceiling numbered `id` holds.
    fn parameter(id: u32) -> Self {
        Callable {
            does: Does { calls: BTreeSet::from([id]), ..Does::nothing() },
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

    /// The closure with these parameters whose body the walk is inside,
    /// numbered `id`. It may call one of its parameters: held to a ceiling
    /// before its body has been seen, it is taken to.
    fn itself(id: u32, params: &[FnParam]) -> Self {
        Callable {
            does: Does { unfinished: BTreeSet::from([id]), ..Does::nothing() },
            calls_own: params.iter().any(|param| matches!(param.ty, TypeExpr::Fn(_, _, None))),
            ..Callable::unseen(params)
        }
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
        self.does.confirmed()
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
    /// What a call through the name does, if it holds a closure.
    closure: Option<Callable>,
    /// Whether it is certain to hold that closure. An annotation does not
    /// make it so, and neither does a branch that may not be taken: a run
    /// goes by the value it finds behind the name, and where that is no
    /// closure, the call is to the function of the name.
    certain: bool,
    /// The enum it was taken out of, if there are several of that name and
    /// what the closure may be given depends on which of them the value is of.
    /// A call through it may do anything, and it may not be passed on.
    unclear: Option<Rc<str>>,
}

impl Bound {
    /// A name of type `ty` whose value fits it: a parameter, whose argument
    /// was checked, or what a pattern takes out of a checked value.
    fn of_type(ty: &TypeExpr) -> Rc<Self> {
        Rc::new(Bound { ty: Some(ty.clone()), closure: Callable::of_type(ty), certain: true, unclear: None })
    }

    /// A name that may hold anything.
    pub(crate) fn unknown() -> Rc<Self> {
        Rc::new(Bound { ty: None, closure: Some(Callable::untraced()), certain: false, unclear: None })
    }

    /// A name that holds one of these closures, or, unless that is `certain`,
    /// something with one of them in it. `None` if there are none.
    pub(crate) fn one_of(closures: impl IntoIterator<Item = Rc<Bound>>, certain: bool) -> Option<Rc<Bound>> {
        let one = closures.into_iter().fold(None, |one, next| if one.is_none() { Some(next) } else { Bound::either(one, Some(next)) })?;
        Some(Rc::new(Bound { ty: None, certain, ..(*one).clone() }))
    }

    fn held(&self) -> Held<&Callable> {
        match &self.closure {
            Some(closure) if self.certain => Held::Closure(closure),
            Some(closure) => Held::PerhapsClosure(closure),
            None => Held::NoClosure,
        }
    }

    /// Either of two meanings, `None` being a name that is not bound.
    fn either(one: Option<Rc<Bound>>, other: Option<Rc<Bound>>) -> Option<Rc<Bound>> {
        match (one, other) {
            (Some(one), Some(other)) if Rc::ptr_eq(&one, &other) => Some(one),
            (Some(one), Some(other)) => Some(Rc::new(Bound {
                ty: if one.ty == other.ty { one.ty.clone() } else { None },
                closure: match (&one.closure, &other.closure) {
                    (Some(a), Some(b)) => Some(a.clone().or(b.clone())),
                    (a, b) => a.clone().or_else(|| b.clone()),
                },
                certain: one.certain && other.certain && one.closure.is_some() && other.closure.is_some(),
                unclear: one.unclear.clone().or_else(|| other.unclear.clone()),
            })),
            (Some(bound), None) | (None, Some(bound)) => Some(Rc::new(Bound { certain: false, ..(*bound).clone() })),
            (None, None) => None,
        }
    }
}

/// An enum's variants with their payload types.
type Variants = HashMap<String, Option<TypeExpr>>;

fn variants_of(decl: &EnumDecl) -> Variants {
    decl.variants.iter().map(|v| (v.name.clone(), v.payload.clone())).collect()
}

/// Whether two enums have the same variants with the same payloads.
fn alike(one: &Variants, other: &Variants) -> bool {
    one.len() == other.len()
        && one.iter().all(|(name, payload)| match (payload, other.get(name)) {
            (Some(one), Some(Some(other))) => same_kind(one, other) && same_ceilings(one, other),
            (None, Some(None)) => true,
            _ => false,
        })
}

/// The enums of a program.
///
/// Two bodies can each declare an enum of one name, with other payloads. An
/// enum is its declaration and not its name, so the walk gives each a name
/// of its own (`names::second_name`), and a type in the source means the
/// declaration that is in sight where the type is written. A signature may
/// well name an enum that no declaration in sight has: 1.0 took it, and the
/// type checker compares names, so a value of one enum can get to where one
/// of another is expected. What it carries was held to the payload type of
/// its own enum. So the payload of a type is only believed if every enum the
/// value may be of has the same.
#[derive(Debug, Clone, Default)]
struct Enums {
    /// Every declaration in code that runs, by the name in the source.
    all: Rc<HashMap<String, Vec<Variants>>>,
    /// The variants of each declaration the walk has come to, by the name it
    /// gave it, with the types in them resolved.
    known: Rc<RefCell<HashMap<String, Variants>>>,
    /// The enums, by either name, that a value of another may be taken for,
    mixed_up: Rc<BTreeSet<String>>,
    /// and those the current walk has found to be.
    found: Rc<RefCell<BTreeSet<String>>>,
}

/// What a `match` arm's pattern takes out of a value.
enum Carried {
    Nothing,
    Value(TypeExpr),
    /// A closure, but which ceilings its type has inside depends on which
    /// enum of the name the value is of.
    Unclear,
    Unknown,
}

impl Enums {
    fn of(declarations: &[Declaration], functions: &FunctionTable) -> Self {
        fn in_expr(expr: &Expr, all: &mut HashMap<String, Vec<Variants>>) {
            match expr {
                Expr::Closure { body, .. } => collect(body, all),
                Expr::FunctionCall { args, .. } => args.iter().for_each(|arg| in_expr(arg, all)),
                Expr::Chain { terms, .. } => terms.iter().for_each(|term| in_expr(term, all)),
                Expr::BinaryOp { left, right, .. } => {
                    in_expr(left, all);
                    in_expr(right, all);
                }
                Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => in_expr(inner, all),
                Expr::EnumConstruct { payload, .. } => payload.iter().for_each(|inner| in_expr(inner, all)),
                Expr::Match { scrutinee, arms } => {
                    in_expr(scrutinee, all);
                    arms.iter().for_each(|arm| in_expr(&arm.body, all));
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
        fn collect(declarations: &[Declaration], all: &mut HashMap<String, Vec<Variants>>) {
            for decl in declarations {
                match decl {
                    Declaration::Enum(decl) => {
                        let (known, variants) = (all.entry(decl.name.clone()).or_default(), variants_of(decl));
                        if !known.contains(&variants) {
                            known.push(variants);
                        }
                    }
                    Declaration::Function(d) => collect(&d.body, all),
                    Declaration::Test(d) => collect(&d.body, all),
                    Declaration::For(d) => collect(&d.body, all),
                    // No value comes out of code that never runs.
                    Declaration::If(_) if never_runs(decl).is_some() => {}
                    Declaration::If(d) => {
                        collect(&d.then_branch, all);
                        collect(d.else_branch.as_deref().unwrap_or_default(), all);
                    }
                    Declaration::Let(d) => in_expr(&d.expr, all),
                    Declaration::Operation(Operation::Assert(d)) => in_expr(&d.condition, all),
                    Declaration::Operation(_)
                    | Declaration::Pipeline(_)
                    | Declaration::Import(_)
                    | Declaration::Pool(_)
                    | Declaration::Strand(_)
                    | Declaration::Sequence(_) => {}
                }
            }
        }
        let mut all = HashMap::new();
        collect(declarations, &mut all);
        functions.values().for_each(|f| collect(&f.body, &mut all));
        Enums { all: Rc::new(all), ..Enums::default() }
    }

    /// Whether some name stands for enums that differ. If none does, which
    /// declaration a name means makes no difference.
    fn ambiguous(&self) -> bool {
        self.all.values().any(|declared| declared.len() > 1)
    }

    /// Adds `decl`, met where `scope` holds, and binds its name there.
    fn declare(&self, decl: &EnumDecl, scope: &mut Names<String>, program: &HashMap<String, String>) -> String {
        // The same declaration gets the same name every time: a loop's body
        // is walked once per item, and a function's more than once.
        let mut hasher = std::hash::DefaultHasher::new();
        let around: Vec<_> = decl.variants.iter().map(|v| v.payload.as_ref().map(|ty| resolved(ty, scope, &HashMap::new()))).collect();
        std::hash::Hash::hash(&format!("{:?} {:?} {around:?}", decl.span, decl.variants), &mut hasher);
        let id = names::second_name(&decl.name, std::hash::Hasher::finish(&hasher));
        scope.insert(&decl.name, id.clone());
        let variants = decl.variants.iter().map(|v| (v.name.clone(), v.payload.as_ref().map(|ty| resolved(ty, scope, program)))).collect();
        self.known.borrow_mut().insert(id.clone(), variants);
        id
    }

    /// The variants of the declaration `name` means, if a value of that type
    /// is certain to be one of it.
    fn certain(&self, name: &str) -> Option<Variants> {
        if self.mixed_up.contains(name) || self.mixed_up.contains(names::first_name(name)) {
            return None;
        }
        self.known.borrow().get(name).cloned()
    }

    /// Every set of variants a value of the type `name` may have.
    fn possible(&self, name: &str) -> Vec<Variants> {
        match self.certain(name) {
            Some(variants) => vec![variants],
            None => self.all.get(names::first_name(name)).cloned().unwrap_or_default(),
        }
    }

    /// What a pattern takes out of `variant` of a value of the type `name`,
    /// where `sight` is the enum its `match` is held to. A run stops at a
    /// payload of another kind than that one's if the arm uses it
    /// (`codegen::of_another_enum`), so what is used is of that kind, and only
    /// its ceilings may be another enum's.
    fn carried(&self, name: &str, sight: &str, variant: &str) -> Carried {
        let Some(expected) = self.known.borrow().get(sight).and_then(|variants| variants.get(variant)).cloned() else { return Carried::Unknown };
        let Some(expected) = expected else { return Carried::Nothing };
        if !may_hold_a_closure(&expected) {
            return Carried::Value(expected);
        }
        let made: Vec<TypeExpr> =
            self.possible(name).iter().filter_map(|variants| variants.get(variant).cloned().flatten()).filter(|ty| same_kind(ty, &expected)).collect();
        if made.iter().all(|ty| *ty == expected) {
            return Carried::Value(expected);
        }
        // Which enums the types in it mean is not known either.
        let expected = resolved(&expected, &Names::new(), &HashMap::new());
        if made.iter().all(|ty| same_ceilings(ty, &expected)) {
            return Carried::Value(expected);
        }
        match expected {
            // Closures that only differ in their own ceilings: one without.
            TypeExpr::Fn(params, returns, _) if made.iter().all(|ty| matches!(ty, TypeExpr::Fn(p, r, _) if same_signature((p, r), (&params, &returns)))) => {
                Carried::Value(TypeExpr::Fn(params, returns, None))
            }
            _ => Carried::Unclear,
        }
    }

    /// The name of the enum if a value of type `matched` may be of another one
    /// than that in sight of a `match` with these `arms`, and unlike it.
    fn may_clash(&self, matched: Option<&TypeExpr>, arms: &[MatchArm], in_sight: impl Fn(&str) -> String) -> Option<String> {
        let clashes = |name: &str| {
            let expected = self.known.borrow().get(&in_sight(name)).cloned();
            expected.is_some_and(|expected| self.possible(name).iter().any(|variants| !alike(variants, &expected)))
        };
        match matched {
            Some(TypeExpr::Enum(name)) => clashes(name).then(|| names::first_name(name).to_string()),
            Some(_) => None,
            // Any enum that has the variants the arms are for.
            None => {
                let has_them = |variants: &Variants| arms.iter().filter_map(|arm| arm.variant.as_ref()).all(|variant| variants.contains_key(variant));
                let mut names: Vec<&String> = self.all.iter().filter(|(_, all)| all.iter().any(has_them)).map(|(name, _)| name).collect();
                names.sort();
                names.into_iter().find(|name| clashes(name)).cloned()
            }
        }
    }

    /// Follows a value of type `from`, if that is known, to where one of type
    /// `to` is expected, and notes each enum it may be mistaken for.
    fn follow(&self, from: Option<&TypeExpr>, to: &TypeExpr) {
        if self.ambiguous() {
            match from {
                Some(from) => {
                    self.suits(from, to, &mut HashSet::new());
                }
                None => self.mix_up_all(to, false),
            }
        }
    }

    /// Whether a value of type `from` is what one of type `to` is taken for.
    fn suits(&self, from: &TypeExpr, to: &TypeExpr, seen: &mut HashSet<(String, String)>) -> bool {
        match (from, to) {
            (TypeExpr::Fn(p, r, k), TypeExpr::Fn(q, s, l)) => {
                let mut suits = p.len() == q.len() && l.is_none_or(|l| k.is_some_and(|k| k.allowed().within(l)));
                for (p, q) in p.iter().zip(q) {
                    // What is passed to it goes the other way.
                    suits &= self.suits(q, p, seen);
                }
                self.suits(r, s, seen) && suits
            }
            (TypeExpr::Result(ok, err), TypeExpr::Result(to_ok, to_err)) => {
                let ok = self.suits(ok, to_ok, seen);
                self.suits(err, to_err, seen) && ok
            }
            (TypeExpr::Enum(a), TypeExpr::Enum(b)) => {
                if a == b || !seen.insert((a.clone(), b.clone())) {
                    return true;
                }
                let Some(expected) = self.known.borrow().get(b).cloned() else { return true };
                let mut suits = true;
                for (name, payload) in self.possible(a).iter().flatten() {
                    suits &= match (payload, expected.get(name)) {
                        (Some(from), Some(Some(to))) => self.suits(from, to, seen),
                        (None, Some(None)) => true,
                        _ => false,
                    };
                }
                if !suits {
                    self.found.borrow_mut().insert(b.clone());
                }
                // Taken care of here, for whatever has it in it.
                true
            }
            (from, to) => same_kind(from, to),
        }
    }

    /// Notes every enum in `ty`, where a value of who knows what type is
    /// taken for one of it. What a closure is passed (`inward`) goes to
    /// parameters whose types are not known either.
    fn mix_up_all(&self, ty: &TypeExpr, inward: bool) {
        match ty {
            TypeExpr::Enum(name) => {
                self.found.borrow_mut().insert(if inward { names::first_name(name) } else { name }.to_string());
            }
            TypeExpr::Fn(params, returns, _) => {
                params.iter().for_each(|param| self.mix_up_all(param, true));
                self.mix_up_all(returns, inward);
            }
            TypeExpr::Result(ok, err) => {
                self.mix_up_all(ok, inward);
                self.mix_up_all(err, inward);
            }
            _ => {}
        }
    }
}

/// `ty` with the name of each enum in it replaced by the one the walk gave
/// the declaration that is in sight. A name nothing in sight has is left as
/// the source has it, and stands for any enum of that name.
fn resolved(ty: &TypeExpr, scope: &Names<String>, program: &HashMap<String, String>) -> TypeExpr {
    let within = |ty: &TypeExpr| resolved(ty, scope, program);
    match ty {
        TypeExpr::Enum(name) => {
            let name = names::first_name(name);
            TypeExpr::Enum(scope.get(name).or_else(|| program.get(name)).map_or_else(|| name.to_string(), String::clone))
        }
        TypeExpr::Fn(params, returns, ceiling) => TypeExpr::Fn(params.iter().map(within).collect(), Box::new(within(returns)), *ceiling),
        TypeExpr::Result(ok, err) => TypeExpr::Result(Box::new(within(ok)), Box::new(within(err))),
        ty => ty.clone(),
    }
}

/// The names in scope at a point of a program and what each means there. How
/// scopes open and what a call through a name reaches are the interpreter's
/// own rules, in [`crate::names`]; only what stands behind a name is the
/// walk's.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    names: Names<Rc<Bound>>,
    /// What each enum's name means here (see [`Enums`]), for those declared
    /// so far in the bodies and `test` blocks around this point.
    enums: Names<String>,
    /// The number the next parameter without a ceiling gets. Two parameters
    /// that are in scope together never share one, whatever their names.
    next_param: u32,
}

impl Scope {
    /// Makes `name` mean `bound` from here on, and returns what it meant.
    /// `None` leaves it to the function of that name, if there is one.
    pub fn set(&mut self, name: &str, bound: Option<Rc<Bound>>) -> Option<Rc<Bound>> {
        let before = match bound {
            Some(bound) => self.names.insert(name, bound),
            None => self.names.remove(name),
        };
        before.map(|before| (*before).clone())
    }

    pub fn get(&self, name: &str) -> Option<Rc<Bound>> {
        self.names.get(name).cloned()
    }

    /// What a function's or closure's own parameter of type `ty` holds.
    fn parameter(&mut self, ty: &TypeExpr) -> Rc<Bound> {
        match ty {
            TypeExpr::Fn(_, _, None) => {
                self.next_param += 1;
                Rc::new(Bound { ty: Some(ty.clone()), closure: Some(Callable::parameter(self.next_param - 1)), certain: true, unclear: None })
            }
            _ => Bound::of_type(ty),
        }
    }

    /// Binds a function's or closure's own parameter.
    pub fn bind_param(&mut self, name: &str, ty: &TypeExpr) {
        let bound = self.parameter(ty);
        self.set(name, Some(bound));
    }

    /// What a quoted item of a loop over a list stands for: a file's name.
    fn quoted_item() -> Rc<Bound> {
        Bound::of_type(&TypeExpr::Str)
    }

    /// Binds the variable of a loop over a list for one copy of the body.
    /// It has the item's value, and a call through it runs the closure the
    /// item holds; if that is none, the call is to whatever `variable` means
    /// `without` the loop. The checker writes a name for the item in the
    /// variable's place, and the interpreter never sees the variable (see
    /// `typeck::TypeChecker::check_for`), which is why it is not simply the
    /// innermost binding here.
    fn bind_item(&mut self, variable: &str, item: Option<Rc<Bound>>, without: Option<&Rc<Bound>>) -> Rc<Bound> {
        let bound = match &item {
            Some(bound) if matches!(bound.held(), Held::Closure(_)) => bound.clone(),
            Some(bound) if matches!(bound.held(), Held::PerhapsClosure(_)) => {
                Bound::either(item, without.cloned()).expect("`item` is bound")
            }
            _ => Rc::new(Bound {
                ty: item.and_then(|bound| bound.ty.clone()),
                closure: without.and_then(|bound| bound.closure.clone()),
                certain: without.is_some_and(|bound| bound.certain),
                unclear: None,
            }),
        };
        self.set(variable, Some(bound.clone()));
        bound
    }

    /// The scope a function's body starts in.
    fn in_function(params: &[FnParam], enums: Names<String>) -> Scope {
        let mut scope = Scope { enums, ..Scope::default() };
        let passed: Vec<_> = params.iter().map(|param| scope.parameter(&param.ty)).collect();
        Scope { names: names::in_function(params, passed), ..scope }
    }

    /// The scope the body of a closure written in this one starts in.
    fn in_closure(&self, own: Option<(&str, Rc<Bound>)>, params: &[FnParam]) -> Scope {
        let mut scope = Scope { names: Names::new(), ..self.clone() };
        let passed: Vec<_> = params.iter().map(|param| scope.parameter(&param.ty)).collect();
        Scope { names: names::in_closure(&self.names, own, params, passed), ..scope }
    }

    /// The scope after an `if`, whose branches' names stay in scope after
    /// it: a name the two leave with different meanings may have either.
    fn either(self, other: Scope) -> Scope {
        let mut names = self.names.clone();
        for name in self.names.unlike(&other.names) {
            match Bound::either(self.get(name), other.get(name)) {
                Some(bound) => names.insert(name, bound),
                None => names.remove(name),
            };
        }
        // Of two enums that share a name, or one that only a branch declares,
        // it is not known which is meant: neither of the two, and not the
        // program's own either. Nothing is known by this name.
        let mut enums = self.enums.clone();
        for name in self.enums.unlike(&other.enums) {
            if self.enums.get(name) != other.enums.get(name) {
                enums.insert(name, names::second_name(name, 0));
            }
        }
        Scope { names, enums, next_param: self.next_param.max(other.next_param) }
    }
}

/// What an expression does when it is evaluated, and what is known about
/// its value.
struct Walked {
    does: Does,
    ty: Option<TypeExpr>,
    /// What calling its value does, when that is a closure.
    closure: Option<Callable>,
    /// Whether it is certain to be that closure.
    certain: bool,
    /// See [`Bound::unclear`].
    unclear: Option<Rc<str>>,
}

impl Walked {
    /// A value of type `ty`, and what it takes to get it.
    fn value(does: Does, ty: Option<TypeExpr>) -> Self {
        let closure = ty.as_ref().and_then(Callable::of_type);
        Walked { does, ty, closure, certain: true, unclear: None }
    }

    fn unclear(self, unclear: Option<Rc<str>>) -> Self {
        Walked { unclear, ..self }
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
    /// The functions as they were given.
    declared: HashMap<String, Declared>,
    functions: HashMap<String, Function>,
    /// The enums the program itself declares: what their names mean where
    /// nothing nearer has them.
    own_enums: HashMap<String, String>,
    enums: Enums,
}

/// A function, and what the enums' names in its signature mean if they are
/// not the program's own: those of the `test` block that declares it.
#[derive(Debug, Clone)]
struct Declared {
    func: Rc<FunctionDecl>,
    enums: Names<String>,
}

#[derive(Debug, Clone)]
struct Function {
    call: Callable,
    takes: Vec<TypeExpr>,
    returns: TypeExpr,
}

impl ProgramEffects {
    /// The effects of `program`, its imported functions and enums included.
    pub fn of(program: &Program) -> Self {
        let expanded = crate::imports::expand_imports(program);
        Self::new(&function_table(program), &expanded.declarations)
    }

    /// The effects of `functions`, and the built-in ones they do not
    /// redeclare, in a program with these declarations.
    pub fn new(functions: &FunctionTable, declarations: &[Declaration]) -> Self {
        let mut declared = crate::stdlib::builtin_functions();
        declared.extend(functions.iter().map(|(name, func)| (name.clone(), func.clone())));
        let mut enums = Enums::of(declarations, &declared);
        let declared: HashMap<String, Declared> =
            declared.into_iter().map(|(name, func)| (name, Declared { func: Rc::new(func), enums: Names::new() })).collect();
        loop {
            let mut own_enums = HashMap::new();
            for decl in enums_in(declarations) {
                let id = enums.declare(decl, &mut Names::new(), &own_enums);
                own_enums.insert(decl.name.clone(), id);
            }
            // Once more, now that each payload can name any of them.
            for decl in enums_in(declarations) {
                enums.declare(decl, &mut Names::new(), &own_enums);
            }
            let effects = ProgramEffects::worked_out(declared.clone(), own_enums, enums.clone());
            if !enums.ambiguous() {
                return effects;
            }
            // Where a value of one enum gets to be taken for one of another
            // depends on nothing but types, and what the walk makes of a
            // payload depends on it: so it looks for all such places first.
            effects.walk().block(declarations, &mut Scope::default());
            let mixed_up: BTreeSet<String> = enums.mixed_up.union(&enums.found.borrow()).cloned().collect();
            if mixed_up == *enums.mixed_up {
                return effects;
            }
            enums.mixed_up = Rc::new(mixed_up);
        }
    }

    /// The same program with the functions and enums a `test` block
    /// declares, which exist while it runs.
    fn with_those_of(&self, test: &[Declaration], enums: Names<String>) -> Self {
        let mut declared = self.declared.clone();
        for decl in test {
            if let Declaration::Function(func) = decl {
                declared.insert(func.name.clone(), Declared { func: Rc::new(func.clone()), enums: enums.clone() });
            }
        }
        ProgramEffects::worked_out(declared, self.own_enums.clone(), self.enums.clone())
    }

    /// The effects of the functions `declared`. They may call
    /// one another, however recursively: their effects are the least ones
    /// that agree with every body. Each function starts out doing nothing,
    /// and one whose callee turns out to do more is looked at again, so a
    /// recursive call adds nothing of its own while every operation the
    /// functions reach still counts. A function's effects can only grow, by
    /// three effects and one lost confirmation, so this ends after a few
    /// looks at each body, not one for every path of calls that leads to it.
    fn worked_out(declared: HashMap<String, Declared>, own_enums: HashMap<String, String>, enums: Enums) -> Self {
        let mut effects = ProgramEffects {
            declared: HashMap::new(),
            functions: declared
                .iter()
                .map(|(name, Declared { func, enums })| {
                    let takes = func.params.iter().map(|param| resolved(&param.ty, enums, &own_enums)).collect();
                    let returns = resolved(&func.return_type, enums, &own_enums);
                    (name.clone(), Function { call: Callable::unseen(&func.params), takes, returns })
                })
                .collect(),
            own_enums,
            enums,
        };
        let mut queue: VecDeque<&str> = declared.keys().map(String::as_str).collect();
        queue.make_contiguous().sort_unstable();
        let mut queued: HashSet<&str> = queue.iter().copied().collect();
        let mut callers: HashMap<String, BTreeSet<&str>> = HashMap::new();
        while let Some(name) = queue.pop_front() {
            queued.remove(name);
            let walk = effects.walk();
            let call = walk.function(&declared[name].func, &declared[name].enums);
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
        effects.declared = declared;
        effects
    }

    fn walk(&self) -> Walk<'_> {
        Walk { program: self, called: RefCell::default(), checking: None }
    }

    /// What calling the function `name` does, if the program has one.
    pub fn function(&self, name: &str) -> Option<&Callable> {
        self.functions.get(name).map(|f| &f.call)
    }

    /// What evaluating `expr` in `scope` does.
    pub fn expr(&self, expr: &Expr, scope: &Scope) -> Does {
        self.walk().expr(expr, scope, Span::default()).does
    }

    /// What calling the value of `expr` does, when that is a closure.
    pub fn closure(&self, expr: &Expr, scope: &Scope) -> Option<Callable> {
        self.walk().expr(expr, scope, Span::default()).closure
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
            confirmed: does.confirmed(),
            asks_for_confirmation: !does.asking.is_empty(),
        }
    }
}

/// Checks what `declarations` do: the program that runs, except that code
/// that never does is still in it, to be complained about and not counted
/// (see `typeck::never_runs`).
///
/// - Every operation carries its confirmation.
/// - Every closure that goes into a slot with a ceiling, a parameter's, a
///   `let`'s or an enum payload's, stays within it.
///
/// Where a rule cannot be decided because the walk does not know what
/// something is, it is not taken to hold. The type checker refuses such
/// programs in its own words, so that comes second in the result: it only
/// matters if nothing else was found wrong.
pub(crate) fn check(declarations: &[Declaration]) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
    let effects = ProgramEffects::new(&Tables::of_declarations(declarations).functions, declarations);
    let checking = Checking::default();
    let walk = Walk { checking: Some(&checking), ..effects.walk() };
    walk.block(declarations, &mut Scope::default());
    (checking.complaints.into_inner(), checking.undecided.into_inner())
}

/// What a walk that checks has found, and what it has yet to decide.
#[derive(Default)]
struct Checking {
    complaints: RefCell<Vec<Diagnostic>>,
    undecided: RefCell<Vec<Diagnostic>>,
    /// Closures held to a ceiling inside a closure they may call, whose own
    /// effects are not known until the walk is through it.
    waiting: RefCell<Vec<Fitting>>,
    /// The number the next closure bound by `let` gets.
    next_closure: Cell<u32>,
    /// The code that never runs the walk is in, innermost last.
    never_runs: RefCell<Vec<NeverRuns>>,
}

/// A closure on its way into a slot with a ceiling.
struct Fitting {
    closure: Callable,
    /// The name it goes by, if it is not written in place.
    name: Option<String>,
    ceiling: FnEffectAnnotation,
    span: Span,
    never_runs: Vec<NeverRuns>,
}

impl Checking {
    fn complain(&self, code: &str, message: String, span: Span) {
        self.record(&self.complaints, &self.never_runs.borrow(), code, message, span);
    }

    /// Something 1.0 accepted that is likely a mistake.
    fn warn(&self, code: &str, message: String, span: Span) {
        if self.never_runs.borrow().is_empty() {
            self.complaints.borrow_mut().push(Diagnostic { level: DiagnosticLevel::Warning, code: code.to_string(), message, span });
        }
    }

    /// Something the walk needs to know and does not.
    fn cannot_tell(&self, what: String, span: Span) {
        self.record(&self.undecided, &self.never_runs.borrow(), "E-FN-EFFECT-ARG-MISMATCH", what, span);
    }

    fn record(&self, to: &RefCell<Vec<Diagnostic>>, never_runs: &[NeverRuns], code: &str, message: String, span: Span) {
        let diagnostic = Diagnostic { level: DiagnosticLevel::Error, code: code.to_string(), message, span };
        to.borrow_mut().extend(never_runs.iter().rev().try_fold(diagnostic, |diagnostic, code| code.warning(diagnostic)));
    }

    /// The soundness-critical check that makes an effect-annotated `Fn(...)`
    /// type more than decoration: everything a call to the closure may do is
    /// confirmed and falls within the ceiling. A call through the slot can
    /// then be trusted to stay within it without seeing the closure, since
    /// every closure that can reach it was checked here on the way in. Its
    /// own parameters without a ceiling, and any it captured, count as every
    /// effect ([`Callable::under_ceiling`]).
    fn decide(&self, fitting: Fitting) {
        let Fitting { closure, name, ceiling, span, never_runs } = fitting;
        let actual = closure.under_ceiling();
        let message = match name {
            Some(name) if !closure.is_traced() => format!(
                "'{name}' holds a closure whose body the checker cannot see (a parameter without a ceiling, a function's return value, an enum payload, or a binding of one of these), so it may do anything; give the `Fn` type it comes through a `confirm {}` ceiling, in each enum of that name if there are several",
                ceiling.keyword(),
            ),
            // Every kind of effect the closure may have must fit, not just
            // its worst: one that stores and deletes fits neither ceiling.
            _ if !actual.within(ceiling) => {
                format!("this closure's real effect is {actual}, which doesn't fall within the parameter's declared confirm {}", ceiling.keyword())
            }
            _ if !closure.confirmed() => {
                format!("this closure has {} effect but isn't itself confirmed (missing its own confirm inside its body)", actual.worst())
            }
            _ => return,
        };
        self.record(&self.complaints, &never_runs, "E-FN-EFFECT-ARG-MISMATCH", message, span);
    }

    /// The walk is through the body of the closure numbered `id`, which
    /// `does` this.
    fn finished(&self, id: u32, does: &Does) {
        let waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        for mut fitting in waiting {
            if fitting.closure.does.unfinished.remove(&id) {
                fitting.closure.does.add(does.clone());
            }
            self.hold(fitting);
        }
    }

    /// Decides on `fitting`, now or once what it depends on is known.
    fn hold(&self, fitting: Fitting) {
        if fitting.closure.does.unfinished.is_empty() {
            self.decide(fitting);
        } else {
            self.waiting.borrow_mut().push(fitting);
        }
    }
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

/// Whether `ty` names a ceiling, at the top or anywhere inside.
fn names_a_ceiling(ty: &TypeExpr) -> bool {
    match ty {
        TypeExpr::Fn(params, returns, ceiling) => ceiling.is_some() || params.iter().any(names_a_ceiling) || names_a_ceiling(returns),
        TypeExpr::Result(ok, err) => names_a_ceiling(ok) || names_a_ceiling(err),
        _ => false,
    }
}

/// Whether a value of type `ty` is a closure or has one in it.
fn holds_a_closure(ty: &TypeExpr) -> bool {
    match ty {
        TypeExpr::Fn(..) => true,
        TypeExpr::Result(ok, err) => holds_a_closure(ok) || holds_a_closure(err),
        _ => false,
    }
}

/// The same, where the variants of an enum are not at hand.
fn may_hold_a_closure(ty: &TypeExpr) -> bool {
    match ty {
        TypeExpr::Fn(..) | TypeExpr::Enum(_) => true,
        TypeExpr::Result(ok, err) => may_hold_a_closure(ok) || may_hold_a_closure(err),
        _ => false,
    }
}

/// Whether two types have the same ceilings in the same places. The profiles
/// and error rates of pools are not the walk's business: the type checker
/// compares those, and works out the ones a generic call has.
fn same_ceilings(one: &TypeExpr, other: &TypeExpr) -> bool {
    match (one, other) {
        (TypeExpr::Fn(p, r, k), TypeExpr::Fn(q, s, l)) => k == l && same_signature((p, r), (q, s)),
        (TypeExpr::Result(ok, err), TypeExpr::Result(other_ok, other_err)) => same_ceilings(ok, other_ok) && same_ceilings(err, other_err),
        (TypeExpr::Pool(_), TypeExpr::Pool(_)) => true,
        // Which declarations they are is for `Enums::follow` to go into.
        (TypeExpr::Enum(one), TypeExpr::Enum(other)) => names::first_name(one) == names::first_name(other),
        (one, other) => one == other,
    }
}

/// The same for what two closures take and give back, their own ceilings
/// aside.
fn same_signature(one: (&[TypeExpr], &TypeExpr), other: (&[TypeExpr], &TypeExpr)) -> bool {
    one.0.len() == other.0.len() && one.0.iter().zip(other.0).all(|(a, b)| same_ceilings(a, b)) && same_ceilings(one.1, other.1)
}

fn unclear(name: &str) -> String {
    format!("there are several enums called '{name}', and which closures this one takes under which ceilings depends on which of them the value is of; declare '{name}' once, at the top level")
}

/// What a call to a name may run, and what is known of its type.
struct Called {
    closure: Callable,
    takes: Option<Vec<TypeExpr>>,
    returns: Option<TypeExpr>,
}

/// One walk over a piece of a program. `expr` and `declaration` match every
/// form there is with no catch-all arm, so a form added to the language
/// does not compile until it says here what it does. A closure's body is
/// walked once, where it is written.
struct Walk<'p> {
    program: &'p ProgramEffects,
    /// The functions the walk looked up, which its result depends on.
    called: RefCell<BTreeSet<String>>,
    /// Set for the walk that checks the program (see [`check`]).
    checking: Option<&'p Checking>,
}

impl Walk<'_> {
    /// What a call to `name` may run. A name bound nowhere is reported by
    /// the checker (`E-FUNCTION-UNDECLARED`); here it may do anything.
    fn callee(&self, name: &str, scope: &Scope) -> Called {
        let bound = scope.names.get(name);
        let held = bound.map_or(Held::NoClosure, |bound| bound.held());
        if !matches!(held, Held::Closure(_)) {
            self.called.borrow_mut().insert(name.to_string());
        }
        let (takes, returns) = match bound.and_then(|bound| bound.ty.as_ref()) {
            Some(TypeExpr::Fn(takes, returns, _)) => (Some(takes.clone()), Some((**returns).clone())),
            _ => (None, None),
        };
        match names::callee(name, held, &self.program.functions) {
            Callee::BuiltIn(_) => {
                let decl = crate::stdlib::built_in(name).expect("every built-in function is declared");
                Called { closure: Callable::unseen(&decl.params), takes: Some(decl.params.iter().map(|param| param.ty.clone()).collect()), returns: Some(decl.return_type.clone()) }
            }
            Callee::Closure(closure) => Called { closure: closure.clone(), takes, returns },
            Callee::Function(f) => Called { closure: f.call.clone(), takes: Some(f.takes.clone()), returns: Some(f.returns.clone()) },
            Callee::Either(closure, f) => Called {
                closure: closure.clone().or(f.call.clone()),
                takes: takes.filter(|takes| *takes == f.takes),
                returns: returns.filter(|returns| *returns == f.returns),
            },
            Callee::Nothing => Called { closure: Callable::untraced(), takes: None, returns: None },
        }
    }

    /// Holds `value`, written as `expr`, to what the type of the slot it
    /// goes into says about closures.
    fn fits(&self, slot: Option<&TypeExpr>, expr: &Expr, value: &Walked, span: Span) {
        if let Some(slot) = slot {
            self.program.enums.follow(value.ty.as_ref(), slot);
        }
        let Some(checking) = self.checking else { return };
        if let Some(name) = &value.unclear {
            checking.cannot_tell(unclear(name), span);
        }
        let Some(slot) = slot else {
            if value.closure.is_some() {
                checking.cannot_tell("a closure goes where the checker does not know which effects it may have".to_string(), span);
            }
            return;
        };
        if !names_a_ceiling(slot) {
            return;
        }
        let fits = match (slot, &value.ty) {
            // Its own ceiling is what the closure is held to below.
            (TypeExpr::Fn(p, r, _), Some(TypeExpr::Fn(q, s, _))) => same_signature((p, r), (q, s)),
            (slot, Some(ty)) => same_ceilings(slot, ty),
            (_, None) => false,
        };
        let closure = match (slot, &value.closure) {
            (TypeExpr::Fn(_, _, Some(ceiling)), Some(closure)) if value.certain => Some((*ceiling, closure)),
            (TypeExpr::Fn(_, _, Some(_)), _) => None,
            _ if fits => return,
            _ => None,
        };
        match closure {
            Some((ceiling, closure)) if fits => checking.hold(Fitting {
                closure: closure.clone(),
                name: if let Expr::Variable(name) = expr { Some(name.clone()) } else { None },
                ceiling,
                span,
                never_runs: checking.never_runs.borrow().clone(),
            }),
            _ => checking.cannot_tell(format!("the checker cannot tell that this is a {}", crate::docgen::render_type(slot)), span),
        }
    }

    /// What evaluating `expr` does where its value goes into a slot of type
    /// `slot`, which says what the closures in it may do. A value that is put
    /// together in place is held to the slot piece by piece: what an `Ok` holds
    /// to what the slot has there, and each arm of a `match` to all of it. So a
    /// closure is held to its ceiling where it is still known what it does, and
    /// an `Err`, which has no closure, to nothing.
    fn given(&self, slot: Option<&TypeExpr>, expr: &Expr, scope: &Scope, span: Span) -> Walked {
        let holding = |inner: Walked| Walked::value(inner.does, slot.cloned()).unclear(inner.unclear);
        match (expr, slot) {
            (Expr::Ok(inner), Some(TypeExpr::Result(ok, _))) => holding(self.given(Some(ok), inner, scope, span)),
            (Expr::Err(inner), Some(TypeExpr::Result(_, err))) => holding(self.given(Some(err), inner, scope, span)),
            (Expr::Match { scrutinee, arms }, Some(_)) => self.matched(scrutinee, arms, slot, scope, span),
            _ => {
                let value = self.expr(expr, scope, span);
                self.fits(slot, expr, &value, span);
                value
            }
        }
    }

    /// What evaluating `expr` does. `span` is where the declaration or the
    /// `match` arm it is in is, for complaints.
    ///
    /// Each form has a function of its own, so that an expression many levels
    /// deep costs the stack only what the forms it is made of need (see
    /// `parser::MAX_NESTING`).
    fn expr(&self, expr: &Expr, scope: &Scope, span: Span) -> Walked {
        match expr {
            Expr::FunctionCall { name, args, explicit_type_args: _ } => self.call(name, args, scope, span),
            Expr::Closure { type_params: _, params, return_type, body, span: _ } => self.literal(params, return_type, body, scope, span),
            Expr::Chain { .. } | Expr::BinaryOp { .. } | Expr::Not(_) => self.condition(expr, scope, span),
            Expr::Try(_) | Expr::Ok(_) | Expr::Err(_) => self.wrapped(expr, scope, span),
            Expr::EnumConstruct { enum_name, variant, payload } => self.variant(enum_name, variant, payload.as_deref(), scope, span),
            Expr::Match { scrutinee, arms } => self.matched(scrutinee, arms, None, scope, span),
            Expr::SimulatePool { .. }
            | Expr::Number(_)
            | Expr::StringLiteral(_)
            | Expr::SynthesizePool { .. }
            | Expr::SequencePool { .. }
            | Expr::StoreExpr(_)
            | Expr::RetrieveExpr(_)
            | Expr::DeleteExpr(_)
            | Expr::Variable(_) => self.innermost(expr, scope),
        }
    }

    /// An expression with no others in it.
    #[inline(never)]
    fn innermost(&self, expr: &Expr, scope: &Scope) -> Walked {
        match expr {
            Expr::StringLiteral(_) => Walked::value(Does::nothing(), Some(TypeExpr::Str)),
            Expr::SynthesizePool { confirmed, .. } => Walked::value(Does::operation(Effect::Synthesis, *confirmed), None),
            Expr::SequencePool { confirmed, .. } => Walked::value(Does::operation(Effect::Sequencing, *confirmed), None),
            // `store` needs no confirmation, only a warning, and `retrieve`
            // changes nothing.
            Expr::StoreExpr(op) => {
                Walked::value(Does::store(operation_effect(&Operation::Store(op.clone()))), Some(result_of(TypeExpr::DnaFile)))
            }
            Expr::DeleteExpr(op) => Walked::value(Does::operation(Effect::Destructive, op.confirmed), Some(result_of(TypeExpr::Void))),
            Expr::Variable(name) => {
                let Some(bound) = scope.names.get(name) else { return Walked::value(Does::nothing(), None) };
                match &bound.ty {
                    // What a call through a loop variable reaches is not
                    // always its value (see `Walk::list_loop`).
                    Some(ty) if !matches!(ty, TypeExpr::Fn(..)) => Walked::value(Does::nothing(), Some(ty.clone())),
                    ty => Walked { does: Does::nothing(), ty: ty.clone(), closure: bound.closure.clone(), certain: bound.certain, unclear: bound.unclear.clone() },
                }
            }
            _ => Walked::value(Does::nothing(), None),
        }
    }

    /// A call evaluates its arguments, then runs its callee, which may run the
    /// closures among them (see `Takes`).
    #[inline(never)]
    fn call(&self, name: &str, args: &[Expr], scope: &Scope, span: Span) -> Walked {
        let Called { closure: callee, takes, returns } = self.callee(name, scope);
        let mut does = callee.does;
        for (i, arg) in args.iter().enumerate() {
            let value = self.given(takes.as_ref().and_then(|takes| takes.get(i)), arg, scope, span);
            does.add(value.does);
            let runs = match &callee.takes {
                Takes::Anything => value.closure,
                Takes::Nothing => None,
                Takes::Params(params) => match params.get(i) {
                    Some(Param::Held) => None,
                    // What the callee will call is here even when the walk
                    // cannot say what it is.
                    Some(Param::Free) => Some(value.closure.unwrap_or_else(Callable::untraced)),
                    Some(Param::Value) | None => value.closure,
                },
            };
            if let Some(closure) = runs {
                does.add(closure.does);
            }
        }
        Walked::value(does, returns)
    }

    /// Defining a closure runs nothing. Calling it does what its body does
    /// here, where it is written.
    #[inline(never)]
    fn literal(&self, params: &[FnParam], return_type: &TypeExpr, body: &[Declaration], scope: &Scope, span: Span) -> Walked {
        Walked {
            does: Does::nothing(),
            ty: Some(self.meant(&closure_type(params, return_type), scope)),
            closure: Some(self.closure(None, params, return_type, body, scope, span)),
            certain: true,
            unclear: None,
        }
    }

    /// A chain, a comparison or a `!`.
    #[inline(never)]
    fn condition(&self, mut expr: &Expr, scope: &Scope, span: Span) -> Walked {
        while let Expr::Not(inner) = expr {
            expr = inner;
        }
        let mut does = Does::nothing();
        match expr {
            Expr::Chain { op: _, terms } => terms.iter().for_each(|term| self.also(&mut does, term, scope, span)),
            Expr::BinaryOp { op: _, left, right } => {
                self.also(&mut does, left, scope, span);
                self.also(&mut does, right, scope, span);
            }
            inner => self.also(&mut does, inner, scope, span),
        }
        Walked::value(does, None)
    }

    /// Adds what evaluating `expr` does to `does`.
    fn also(&self, does: &mut Does, expr: &Expr, scope: &Scope, span: Span) {
        does.add(self.expr(expr, scope, span).does);
    }

    /// `?`, `Ok` and `Err` do nothing themselves.
    #[inline(never)]
    fn wrapped(&self, expr: &Expr, scope: &Scope, span: Span) -> Walked {
        let (Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner)) = expr else { unreachable!("`expr` sends no other here") };
        let mut value = self.expr(inner, scope, span);
        // A closure in it is no longer one that can be called.
        value.ty = match (expr, value.ty.take()) {
            (Expr::Try(_), Some(TypeExpr::Result(ok, _))) => Some(*ok),
            (Expr::Ok(_), Some(ty)) => Some(result_of(ty)),
            _ => None,
        };
        value.closure = value.ty.as_ref().and_then(Callable::of_type);
        value.certain = true;
        value
    }

    /// Nor does an enum's constructor.
    #[inline(never)]
    fn variant(&self, enum_name: &str, variant: &str, payload: Option<&Expr>, scope: &Scope, span: Span) -> Walked {
        let mut does = Does::nothing();
        let ty = self.meant(&TypeExpr::Enum(enum_name.to_string()), scope);
        if let (Some(inner), TypeExpr::Enum(id)) = (payload, &ty) {
            // The payload the enum in sight has, whatever else is called that.
            let slot = self.program.enums.known.borrow().get(id).and_then(|variants| variants.get(variant)).cloned().flatten();
            does = self.given(slot.as_ref(), inner, scope, span).does;
        }
        Walked::value(does, Some(ty))
    }

    /// A `match`: the scrutinee and every arm, taken or not. With a `slot` for
    /// its value, each arm is held to that.
    fn matched(&self, scrutinee: &Expr, arms: &[MatchArm], slot: Option<&TypeExpr>, scope: &Scope, span: Span) -> Walked {
        let scrutinee = self.expr(scrutinee, scope, span);
        self.warn_of_clash(&scrutinee, arms, scope, span);
        let mut does = scrutinee.does;
        let mut types = Vec::new();
        let mut unclear = scrutinee.unclear;
        if let (Some(checking), Some(_), Some(name)) = (self.checking, slot, &unclear) {
            checking.cannot_tell(self::unclear(name), span);
        }
        for arm in arms {
            let payload = self.payload(arm, scrutinee.ty.as_ref(), scope);
            let inner = Scope { names: names::in_arm(&scope.names, arm, payload), ..scope.clone() };
            let body = match slot {
                Some(_) => self.given(slot, &arm.body, &inner, arm.span),
                None => self.expr(&arm.body, &inner, arm.span),
            };
            does.add(body.does);
            unclear = unclear.or(body.unclear);
            // An `Err` holds a message, and never a closure.
            if slot.is_some() || !matches!(*arm.body, Expr::Err(_)) {
                types.push(body.ty);
            }
        }
        self.of_arms(does, types, unclear, slot)
    }

    /// What a `match` gives whose arms do this together, and have these types.
    #[inline(never)]
    fn of_arms(&self, does: Does, types: Vec<Option<TypeExpr>>, unclear: Option<Rc<str>>, slot: Option<&TypeExpr>) -> Walked {
        if let Some(slot) = slot.filter(|slot| names_a_ceiling(slot)) {
            // Every arm has been held to it.
            return Walked::value(does, Some(slot.clone())).unclear(unclear);
        }
        // The arms agree on their type. If a closure is involved it is only
        // known if each of them says so, with the same ceilings.
        let ty = types.iter().flatten().next().cloned();
        if let Some(ty) = &ty {
            types.iter().for_each(|other| self.program.enums.follow(other.as_ref(), ty));
        }
        let alike = |ty: &TypeExpr| types.iter().all(|other| other.as_ref().is_some_and(|other| same_ceilings(ty, other)));
        Walked::value(does, ty.filter(|ty| !holds_a_closure(ty) || alike(ty))).unclear(unclear)
    }

    /// Warns of a value that may be of another enum than the arms are for.
    #[inline(never)]
    fn warn_of_clash(&self, scrutinee: &Walked, arms: &[MatchArm], scope: &Scope, span: Span) {
        let Some(checking) = self.checking else { return };
        if let Some(name) = self.program.enums.may_clash(scrutinee.ty.as_ref(), arms, |name| self.in_sight(name, scope)) {
            checking.warn("E-ENUM-NAME-CLASH", format!(
                "the value matched here may be of another enum called '{name}', with other variants or payloads; the run stops if no arm takes its variant, or if the arm uses what it carries and that is of another kind; declare '{name}' once, at the top level"
            ), span);
        }
    }

    /// `ty`, written where `scope` holds, with the enums it means.
    fn meant(&self, ty: &TypeExpr, scope: &Scope) -> TypeExpr {
        resolved(ty, &scope.enums, &self.program.own_enums)
    }

    /// The enum that `name`, one of the walk's or the source's, means where
    /// `scope` holds: the one the arms of a `match` there are held to.
    fn in_sight(&self, name: &str, scope: &Scope) -> String {
        let name = names::first_name(name);
        scope.enums.get(name).or_else(|| self.program.own_enums.get(name)).map_or_else(|| name.to_string(), String::clone)
    }

    /// What the variant a `match` arm names carries, given the type of what
    /// is matched on. `None` when it carries nothing.
    fn payload(&self, arm: &MatchArm, matched: Option<&TypeExpr>, scope: &Scope) -> Option<Rc<Bound>> {
        let variant = arm.variant.as_ref()?;
        match matched {
            Some(TypeExpr::Result(ok, _)) if variant == "Ok" => Some(Bound::of_type(ok)),
            Some(TypeExpr::Result(_, err)) if variant == "Err" => Some(Bound::of_type(err)),
            Some(TypeExpr::Enum(name)) => match self.program.enums.carried(name, &self.in_sight(name, scope), variant) {
                Carried::Nothing => None,
                Carried::Value(ty) => Some(Bound::of_type(&ty)),
                Carried::Unclear => Some(Rc::new(Bound { unclear: Some(names::first_name(name).into()), ..(*Bound::unknown()).clone() })),
                Carried::Unknown => Some(Bound::unknown()),
            },
            _ => Some(Bound::unknown()),
        }
    }

    /// What calling a closure written in `scope` does, `own` being the name
    /// a `let` binds it by, and what that name means in the body.
    fn closure(&self, own: Option<(&str, Rc<Bound>)>, params: &[FnParam], return_type: &TypeExpr, body: &[Declaration], scope: &Scope, span: Span) -> Callable {
        let mut inside = scope.in_closure(own, &self.params(params, scope));
        let mut does = self.block(body, &mut inside);
        self.gives(&self.meant(return_type, scope), body, &inside, span);
        // Its own parameters are filled by each call to it, so they are not
        // among the ones it leaves to the calls around it.
        let own = does.calls.split_off(&scope.next_param);
        Callable { does, calls_own: !own.is_empty(), ..Callable::unseen(params) }
    }

    /// What calling a function does, `enums` being what its signature's
    /// enums mean if they are not the program's own.
    fn function(&self, func: &FunctionDecl, enums: &Names<String>) -> Callable {
        let around = Scope { enums: enums.clone(), ..Scope::default() };
        let mut inside = Scope::in_function(&self.params(&func.params, &around), enums.clone());
        let mut does = self.block(&func.body, &mut inside);
        self.gives(&self.meant(&func.return_type, &around), &func.body, &inside, func.span);
        let own = std::mem::take(&mut does.calls);
        Callable { does, calls_own: !own.is_empty(), ..Callable::unseen(&func.params) }
    }

    fn params(&self, params: &[FnParam], scope: &Scope) -> Vec<FnParam> {
        params.iter().map(|param| FnParam { name: param.name.clone(), ty: self.meant(&param.ty, scope) }).collect()
    }

    /// Holds what a body gives back (`names::given_back`) to the ceilings its
    /// return type names. The binding was held to its own type. `inside` is
    /// the scope the body ends in.
    fn gives(&self, return_type: &TypeExpr, body: &[Declaration], inside: &Scope, span: Span) {
        let given: Vec<Option<TypeExpr>> = names::given_back(body).into_iter().map(|last| inside.get(&last.name).and_then(|bound| bound.ty.clone())).collect();
        // A `Result`'s value may have been unwrapped, and is wrapped again on
        // the way out.
        let expected = |last: &TypeExpr| match return_type {
            TypeExpr::Result(ok, _) if !matches!(last, TypeExpr::Result(..)) => (**ok).clone(),
            _ => return_type.clone(),
        };
        for last in given.iter().flatten() {
            self.program.enums.follow(Some(last), &expected(last));
        }
        let Some(checking) = self.checking else { return };
        let holds = !given.is_empty() && given.iter().all(|last| last.as_ref().is_some_and(|last| same_ceilings(&expected(last), last)));
        if names_a_ceiling(return_type) && !holds {
            checking.cannot_tell(format!("the checker cannot tell that this gives back a {}", crate::docgen::render_type(return_type)), span);
        }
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
            Declaration::Import(_) | Declaration::Pool(_) | Declaration::Strand(_) | Declaration::Sequence(_) => Does::nothing(),
            Declaration::Enum(decl) => {
                self.program.enums.declare(decl, &mut scope.enums, &self.program.own_enums);
                Does::nothing()
            }
            Declaration::Let(binding) => {
                let (does, bound) = self.let_binding(binding, scope);
                scope.set(&binding.name, Some(bound));
                does
            }
            Declaration::Operation(op) => match op {
                Operation::Store(_) | Operation::Retrieve(_) | Operation::Decode(_) => Does::store(operation_effect(op)),
                Operation::Delete(delete) => Does::operation(operation_effect(op), delete.confirmed),
                Operation::Assert(assert) => self.expr(&assert.condition, scope, assert.span).does,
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
                Does::store(if stores { Effect::Synthesis } else { Effect::Pure })
            }
            // A function sees none of the names around it. A top-level
            // one's calls resolve through the program's functions. Nothing
            // can call one declared in a body, but what it does counts where
            // it is declared, as it did in 1.0.
            Declaration::Function(func) => {
                let enums = self.program.declared.get(&func.name).filter(|declared| *declared.func == *func).map(|declared| declared.enums.clone());
                self.function(func, &enums.unwrap_or_else(|| scope.enums.clone())).does
            }
            // Left behind by an `if` that has been resolved, or a function
            // nothing can call.
            Declaration::If(_) if never_runs(decl).is_some() => self.what_never_runs(decl, scope),
            Declaration::If(if_decl) => self.branches(if_decl, scope),
            Declaration::For(for_decl) if for_decl.files_of.is_none() && !for_decl.items.is_empty() => self.list_loop(for_decl, scope),
            Declaration::For(for_decl) => self.files_loop(for_decl, scope),
            Declaration::Test(test) => self.test(test, scope),
        }
    }

    #[inline(never)]
    fn what_never_runs(&self, decl: &Declaration, scope: &Scope) -> Does {
        let Some((kind, code)) = never_runs(decl) else { return Does::nothing() };
        let counts = matches!(kind, NeverRuns::Function(_));
        if let Some(checking) = self.checking {
            checking.never_runs.borrow_mut().push(kind);
        }
        let does = self.block(code, &mut scope.clone());
        if let Some(checking) = self.checking {
            checking.never_runs.borrow_mut().pop();
        }
        // A function counts as in the program as written (above),
        // but for a confirmation it lacks: that stops nothing.
        if counts { Does { unconfirmed: EffectSet::default(), ..does } } else { Does::nothing() }
    }

    /// `if` and list `for` are resolved while checking
    /// (`typeck::check_and_desugar`), but the program as written still has
    /// them, as `nucle explain` does. Every branch counts, and what a branch
    /// binds stays in scope after it, as it does once resolved.
    #[inline(never)]
    fn branches(&self, if_decl: &IfDecl, scope: &mut Scope) -> Does {
        let mut does = self.expr(&if_decl.condition, scope, if_decl.span).does;
        let (mut then_scope, mut else_scope) = (scope.clone(), std::mem::take(scope));
        does.add(self.block(&if_decl.then_branch, &mut then_scope));
        does.add(self.block(if_decl.else_branch.as_deref().unwrap_or_default(), &mut else_scope));
        *scope = then_scope.either(else_scope);
        does
    }

    /// A loop over a pool's files runs its body zero times or more; the names
    /// it binds end with it. (So does a list with nothing in it, whose body
    /// still counts.) The enums it declares do not: the checker declares them
    /// again after it (`after_files_loop`).
    #[inline(never)]
    fn files_loop(&self, for_decl: &ForDecl, scope: &mut Scope) -> Does {
        let file = Bound::of_type(&TypeExpr::File);
        let mut inside = Scope { names: names::in_pass(&scope.names, &for_decl.binding, file), ..scope.clone() };
        let does = self.block(&for_decl.body, &mut inside);
        if for_decl.files_of.is_some() {
            scope.enums = inside.enums;
        }
        does
    }

    #[inline(never)]
    fn test(&self, test: &TestDecl, scope: &Scope) -> Does {
        if !test.body.iter().any(|decl| matches!(decl, Declaration::Function(_))) {
            return self.block(&test.body, &mut scope.clone());
        }
        // Its functions see its enums, wherever in it they are.
        let mut of_test = Names::new();
        for decl in enums_in(&test.body) {
            self.program.enums.declare(decl, &mut of_test, &self.program.own_enums);
        }
        let program = self.program.with_those_of(&test.body, of_test);
        Walk { checking: self.checking, ..program.walk() }.block(&test.body, &mut scope.clone())
    }

    /// `for item in [a, b] { ... }`, which the checker writes out as one
    /// copy of the body per item, one after another in the scope around it
    /// (`typeck::TypeChecker::check_for`). See `Scope::bind_item` for what
    /// the loop variable means in a copy.
    #[inline(never)]
    fn list_loop(&self, for_decl: &ForDecl, scope: &mut Scope) -> Does {
        let mut does = Does::nothing();
        let items: Vec<Option<Rc<Bound>>> = for_decl
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| if for_decl.literal_items.get(i) == Some(&true) { Some(Scope::quoted_item()) } else { scope.get(item) })
            .collect();
        let mut without = scope.get(&for_decl.binding);
        for item in items {
            let variable = scope.bind_item(&for_decl.binding, item, without.as_ref());
            does.add(self.block(&for_decl.body, scope));
            // A `let` in the body can take the variable's name, and then
            // keeps it when the copy ends. One inside an `if` may have.
            let after = scope.get(&for_decl.binding);
            if for_decl.body.iter().any(|decl| matches!(decl, Declaration::Let(binding) if binding.name == for_decl.binding)) {
                without = after;
            } else if !after.as_ref().is_some_and(|after| Rc::ptr_eq(after, &variable)) {
                without = Bound::either(without, after);
            }
        }
        scope.set(&for_decl.binding, without);
        does
    }

    /// `let name: T = expr`. A closure literal, or another name for a
    /// closure in scope, stands for exactly what that closure does, whatever
    /// ceiling `T` names; any other closure is known by the type of `expr`.
    /// `T` alone is a claim about the value, which the checker does not hold
    /// every expression to, so where the walk cannot tell that `expr` gives
    /// a closure, the name may hold anything.
    fn let_binding(&self, binding: &LetDecl, scope: &Scope) -> (Does, Rc<Bound>) {
        let LetDecl { name, annotation, expr, span } = binding;
        let annotation = &self.meant(annotation, scope);
        let ty = Some(annotation.clone());
        let value = match expr {
            // A closure bound by `let` can call itself. As for a function,
            // the call adds nothing to what the rest of the body does.
            Expr::Closure { params, return_type, body, .. } => {
                let id = self.checking.map(|checking| checking.next_closure.replace(checking.next_closure.get() + 1));
                let itself = id.map_or_else(|| Callable::unseen(params), |id| Callable::itself(id, params));
                let itself = Rc::new(Bound { ty: ty.clone(), closure: Some(itself), certain: true, unclear: None });
                let mut closure = self.closure(Some((name, itself)), params, return_type, body, scope, *span);
                if let (Some(checking), Some(id)) = (self.checking, id) {
                    closure.does.unfinished.remove(&id);
                    checking.finished(id, &closure.does);
                }
                let value = Walked { does: Does::nothing(), ty: Some(self.meant(&closure_type(params, return_type), scope)), closure: Some(closure), certain: true, unclear: None };
                self.fits(Some(annotation), expr, &value, *span);
                value
            }
            expr => self.given(Some(annotation), expr, scope, *span),
        };
        if let Some(checking) = self.checking.filter(|_| !value.does.confirmed()) {
            let missing = missing_confirmations(value.does.unconfirmed);
            checking.complain("E-SYNTHESIS-UNCONFIRMED", format!("binding '{name}' has {} effect, and {missing}", value.does.effects.worst()), *span);
        }
        let bound = match (annotation, value.closure) {
            (TypeExpr::Fn(..), Some(closure)) => Bound { ty, closure: Some(closure), certain: value.certain, unclear: value.unclear },
            (TypeExpr::Fn(..), None) => Bound { ty, closure: Some(Callable::untraced()), certain: false, unclear: value.unclear },
            _ => Bound { ty, closure: None, certain: true, unclear: value.unclear },
        };
        (value.does, Rc::new(bound))
    }
}

/// The type of a closure literal. It names no ceiling of its own: only the
/// slot it goes into does.
pub(crate) fn closure_type(params: &[FnParam], return_type: &TypeExpr) -> TypeExpr {
    TypeExpr::Fn(params.iter().map(|param| param.ty.clone()).collect(), Box::new(return_type.clone()), None)
}

/// The enums a program declares at its top level, there or in an `if` or a
/// loop. Of two that share a name (in the two branches of an `if`), a walk
/// that does not know which is meant keeps neither.
pub fn enums_in(declarations: &[Declaration]) -> Vec<&EnumDecl> {
    fn collect<'a>(declarations: &'a [Declaration], found: &mut Vec<&'a EnumDecl>) {
        for decl in declarations {
            match decl {
                Declaration::Enum(e) => found.push(e),
                Declaration::If(d) => {
                    collect(&d.then_branch, found);
                    collect(d.else_branch.as_deref().unwrap_or_default(), found);
                }
                Declaration::For(d) => collect(&d.body, found),
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    collect(declarations, &mut found);
    let shared = |e: &EnumDecl| found.iter().filter(|other| other.name == e.name).count() > 1;
    found.iter().filter(|e| !shared(e)).copied().collect()
}

pub fn effect_summary(program: &Program) -> EffectSummary {
    let effects = ProgramEffects::of(program);
    let mut scope = Scope::default();
    let mut written = program.declarations.iter().peekable();
    let mut declarations = Vec::new();
    // What an `import` brings in is in scope after it, and is not one of
    // the program's own declarations to report.
    for decl in &crate::imports::expand_imports(program).declarations {
        let effect = effects.declaration(decl, &mut scope);
        if written.next_if(|next| *next == decl).is_some() {
            declarations.push(effect);
        }
    }
    EffectSummary { declarations }
}

/// What `nucle explain` says of `program`, as it is written: of each of its
/// declarations, at least what a run is held to.
///
/// That is the report of the program once the checker has resolved it, which is
/// what runs. A report of the program as it is written counts the branches it
/// does not take as well, and comes from a walk through its `if`s and loops of
/// its own, so neither stands in for the other.
pub fn explained(program: &Program) -> EffectSummary {
    let mut summary = effect_summary(program);
    let (report, checked) = crate::typeck::check_and_desugar(program);
    // `nucle test` runs a program with a failed `assert`.
    if report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error && d.code != "E-ASSERTION-FAILED") {
        return summary;
    }
    for (decl, runs) in checked.declarations.iter().zip(effect_summary(&checked).declarations) {
        let Some(written) = written_in(program, decl).and_then(|at| summary.declarations.get_mut(at)) else { continue };
        written.effects = written.effects.union(runs.effects);
        written.effect = written.effects.worst();
        written.confirmation_required |= runs.confirmation_required;
        written.confirmed &= runs.confirmed;
        written.asks_for_confirmation |= runs.asks_for_confirmation;
    }
    summary
}

/// Which declaration of `program` one of the checked program comes from: itself,
/// or the `if`, the loop or the `import` it was written in.
pub fn written_in(program: &Program, checked: &Declaration) -> Option<usize> {
    let of = checked.span();
    program.declarations.iter().position(|decl| {
        let around = decl.span();
        (around.line, around.column) <= (of.line, of.column) && (of.end_line, of.end_column) <= (around.end_line, around.end_column)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;

    fn effect_in(call: &Expr, funcs: &FunctionTable, scope: &Scope) -> Does {
        ProgramEffects::new(funcs, &[]).expr(call, scope)
    }

    fn effect(call: &Expr, funcs: &FunctionTable) -> Effect {
        effect_in(call, funcs, &Scope::default()).effects.worst()
    }

    fn confirmed(call: &Expr, funcs: &FunctionTable) -> bool {
        effect_in(call, funcs, &Scope::default()).confirmed()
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

    /// `check` for a program that has not been through the type checker,
    /// which would refuse each of these first.
    fn undecided(src: &str) -> (Vec<Diagnostic>, Vec<Diagnostic>) {
        let program = crate::parser::Parser::new(crate::lexer::Lexer::new(src).tokenize().unwrap()).parse_program().unwrap();
        check(&program.declarations)
    }

    #[test]
    fn what_the_walk_does_not_know_fits_no_ceiling() {
        let held = "fn held(a: Fn() -> Void confirm hardware) returns Void { }\n";
        for src in [
            // No closure, or none known, where one is held to a ceiling.
            "let t: Void = held(missing)\n",
            "let t: Void = held(\"a.txt\")\n",
            "let k: Fn() -> Void confirm hardware = missing()\n",
            // A callee whose parameters are not known.
            "let t: Void = missing(fn() -> Void { })\n",
            // An enum or a variant nobody declared.
            "let j: Job = Job::Run(fn() -> Void { })\n",
            // Ceilings that are not the ones the type names.
            "let k: Fn(Fn() -> Void) -> Void = fn(a: Fn() -> Void) -> Void { }\nlet l: Fn(Fn() -> Void confirm hardware) -> Void = k\n",
            "let k: Fn() -> Fn() -> Void confirm hardware = fn() -> Fn() -> Void { }\n",
            // A body that does not end in what it says it gives back.
            "fn make() returns Fn() -> Void confirm hardware {\n    let k: Fn() -> Void = fn() -> Void { }\n}\n",
            "let k: Result<Fn() -> Void confirm hardware, Str> = Ok(missing)\n",
        ] {
            let (complaints, undecided) = undecided(&format!("{held}{src}"));
            assert!(!undecided.is_empty(), "{src} {complaints:?}");
            assert!(undecided.iter().all(|d| d.level == DiagnosticLevel::Error && d.code == "E-FN-EFFECT-ARG-MISMATCH"), "{undecided:?}");
        }
        for src in [
            "let k: Fn() -> Void confirm hardware = fn() -> Void { }\nlet t: Void = held(k)\n",
            "fn make() returns Fn() -> Void confirm hardware {\n    let k: Fn() -> Void confirm hardware = fn() -> Void { }\n}\nlet t: Void = held(fn() -> Void { })\nlet l: Fn() -> Void confirm hardware = make()\n",
            "enum Job {\n    Run(Fn() -> Void confirm hardware),\n}\nlet j: Job = Job::Run(fn() -> Void { })\nlet t: Void = match j {\n    Run(k) => held(k),\n}\n",
        ] {
            assert_eq!(undecided(&format!("{held}{src}")), (vec![], vec![]), "{src}");
        }
    }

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
        // `Walk::fits`).
        let does = effect_in(&call, &funcs, &scope);
        assert_eq!(does.effects.worst(), Effect::Destructive);
        assert!(does.confirmed());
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
