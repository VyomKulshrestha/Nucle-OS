//! Effect classification and confirmation checks for NucleScript.

use crate::ast::{DeleteOp, Declaration, Effect, Expr, FnEffectAnnotation, FnParam, FunctionDecl, LetDecl, Operation, PipelineStep, Program, TypeExpr};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

thread_local! {
    /// The enum variants whose payload is a closure, set from the program
    /// being analysed by [`set_closure_payloads`]: a `match` arm that binds
    /// one of these knows its binding is a closure.
    static CLOSURE_PAYLOADS: std::cell::RefCell<HashSet<String>> = std::cell::RefCell::new(HashSet::new());
}

/// Records which enum variants of `program` carry a closure, for the
/// `match` arms that take one out (see [`expr_effects`]).
pub fn set_closure_payloads(program: &Program) {
    let payloads: HashSet<String> = program
        .declarations
        .iter()
        .filter_map(|decl| if let Declaration::Enum(e) = decl { Some(e) } else { None })
        .flat_map(|e| e.variants.iter())
        .filter(|v| matches!(v.payload, Some(TypeExpr::Fn(..))))
        .map(|v| v.name.clone())
        .collect();
    CLOSURE_PAYLOADS.with(|p| *p.borrow_mut() = payloads);
}

/// Maps a function's declared name to its declaration, built once per
/// program and threaded through effect classification so a call site can
/// see what the callee's body actually does instead of assuming `Pure`.
pub type FunctionTable = HashMap<String, FunctionDecl>;

/// Tracks functions currently being resolved, so a (mutually-)recursive
/// call can be detected instead of recursing forever. Must be the SAME set
/// threaded through every nested call in one top-level resolution — never
/// a fresh one per call, or the cycle guard can't see the call in progress.
pub type ResolvingSet = HashSet<String>;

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

/// `closures` resolves a call to a `let`-bound closure literal to its own
/// real effect, computed by recursing into its actual body -- the one
/// case this analysis CAN see through, because the body is right there
/// in the AST. `fn_param_effects` resolves a call to an *effect-
/// annotated* `Fn(...)`-typed parameter (`Fn(...) -> T confirm
/// hardware`/`confirm physical_key`) to the ceiling its declaration
/// promised -- sound because every concrete closure ever bound into such
/// an annotated slot was already checked against that ceiling at its own
/// binding site (see `typeck::TypeChecker::check_fn_effect_compatibility`).
/// An *unannotated* `Fn(...)`-typed parameter's call still falls through
/// to `function_call_effect`'s "can't resolve" fallback -- no worse than
/// the pre-existing behavior for any other unresolvable name, just an
/// explicit, still-accepted opt-in boundary now rather than the only
/// option. `effect_summary` (used by `nucle explain`) and `body_effect`
/// build `closures` up as they walk, so a call to a closure bound earlier
/// in the same block resolves to its body (see `block_effect`).
pub fn expr_effect(expr: &Expr, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> Effect {
    expr_effects(expr, funcs, closures, fn_param_effects, resolving).worst()
}

/// Every kind of effect `expr` may have; see [`EffectSet`].
pub fn expr_effects(expr: &Expr, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> EffectSet {
    match expr {
        Expr::SimulatePool { .. } => EffectSet::default(),
        Expr::SynthesizePool { .. } => EffectSet::of(Effect::Synthesis),
        Expr::SequencePool { .. } => EffectSet::of(Effect::Sequencing),
        // A call evaluates its arguments first, so whatever they do counts,
        // besides what the callee does and what it may run of the closures
        // among them.
        Expr::FunctionCall { name, args, .. } => {
            let call = function_call_effects(name, funcs, closures, fn_param_effects, resolving)
                .0
                .union(closure_args_effect(name, args, funcs, closures, fn_param_effects, resolving));
            args.iter().fold(call, |acc, arg| acc.union(expr_effects(arg, funcs, closures, fn_param_effects, resolving)))
        }
        Expr::Variable(_) | Expr::StringLiteral(_) | Expr::Number(_) => EffectSet::default(),
        // Defining a closure is always inert -- nothing runs until it's
        // called. The call site (`Expr::FunctionCall` above) is where its
        // real effect gets resolved, via `closures`.
        Expr::Closure { .. } => EffectSet::default(),
        Expr::BinaryOp { left, right, .. } => {
            expr_effects(left, funcs, closures, fn_param_effects, resolving).union(expr_effects(right, funcs, closures, fn_param_effects, resolving))
        }
        Expr::Not(inner) => expr_effects(inner, funcs, closures, fn_param_effects, resolving),
        // Wrapping something in `?` never changes its effect classification
        // -- `?` is purely a control-flow/unwrap operator, not an operation
        // in its own right, so this forwards to the inner expression.
        Expr::Try(inner) => expr_effects(inner, funcs, closures, fn_param_effects, resolving),
        // Constructing a Result is inert on its own -- same reasoning as
        // `Try`'s forwarding arm; only what's already inside could have
        // an effect.
        Expr::Ok(inner) => expr_effects(inner, funcs, closures, fn_param_effects, resolving),
        Expr::Err(inner) => expr_effects(inner, funcs, closures, fn_param_effects, resolving),
        // Constructing a user enum instance is inert the same
        // way -- only its payload (if any) could have an effect.
        Expr::EnumConstruct { payload, .. } => payload.as_deref().map_or(EffectSet::default(), |inner| expr_effects(inner, funcs, closures, fn_param_effects, resolving)),
        // The expression-position and statement-position forms of these
        // operations share the identical `StoreOp`/`RetrieveOp`/`DeleteOp`
        // payload, so they get the identical effect via the same
        // `operation_effect` the statement form already uses -- one
        // resolution path, not two.
        Expr::StoreExpr(op) => EffectSet::of(operation_effect(&Operation::Store(op.clone()))),
        Expr::RetrieveExpr(op) => EffectSet::of(operation_effect(&Operation::Retrieve(op.clone()))),
        Expr::DeleteExpr(op) => EffectSet::of(operation_effect(&Operation::Delete(op.clone()))),
        // Joins the scrutinee and every arm's body unconditionally
        // (generalized from a fixed two-arm join to N arms), mirroring
        // `Declaration::If`'s existing branch-join: this
        // analysis has never modeled "this branch might not run" (an
        // `If`'s untaken branch already counts), so a `Destructive`
        // operation in any one arm still requires confirmation.
        // A closure an arm takes out of the enum is one the analysis cannot
        // see into: a call through it has every effect, as before, and so
        // does a call it is passed to.
        Expr::Match { scrutinee, arms } => arms.iter().fold(expr_effects(scrutinee, funcs, closures, fn_param_effects, resolving), |acc, arm| {
            let closure_binding = match (&arm.variant, &arm.binding) {
                (Some(variant), Some(binding)) if CLOSURE_PAYLOADS.with(|p| p.borrow().contains(variant)) => Some(binding),
                _ => None,
            };
            let arm_effects = match closure_binding {
                Some(binding) => {
                    let mut scoped = fn_param_effects.clone();
                    scoped.insert(binding.clone(), EffectSet::all());
                    expr_effects(&arm.body, funcs, closures, &scoped, resolving)
                }
                None => expr_effects(&arm.body, funcs, closures, fn_param_effects, resolving),
            };
            acc.union(arm_effects)
        }),
    }
}

/// What the closures a call passes to its callee's *unannotated*
/// `Fn(...)` parameters do: inside the callee those parameters' calls
/// resolve to `Pure` (their bodies aren't known there), so the call site,
/// which knows each concrete closure, joins their real effects in. An
/// inline literal's body is resolved directly; a name resolves the way a
/// call to it would (a `let`-bound closure, or a parameter forwarded from
/// an enclosing function). Annotated parameters need nothing here: the
/// callee's body already counts their declared ceiling. Joined whether or
/// not the callee calls the parameter on every path, the same
/// over-approximation an untaken `if` branch gets.
///
/// A call through a parameter or a closure the analysis cannot see into
/// has no body here to say which arguments it calls, so every closure
/// passed to it counts: the closure it holds may call any of them, and no
/// other call site knows they reach it. A callee held to a ceiling is the
/// exception, since a closure that calls its arguments fits no ceiling.
fn closure_args_effect(name: &str, args: &[Expr], funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> EffectSet {
    let Some(callee) = funcs.get(name).or_else(|| closures.get(name)) else {
        // Unless it is held to a ceiling: a closure that calls its
        // arguments fits none, so one that fits never runs them.
        if fn_param_effects.get(name).is_some_and(|e| !e.is_empty() && *e != EffectSet::all()) {
            return EffectSet::default();
        }
        return args.iter().fold(EffectSet::default(), |acc, arg| {
            let effect = match arg {
                Expr::Closure { params, body, .. } => body_effects(body, funcs, closures, &scoped_fn_param_effects(params, fn_param_effects), resolving).0,
                Expr::Variable(bound) if funcs.contains_key(bound) || closures.contains_key(bound) || fn_param_effects.contains_key(bound) => {
                    function_call_effects(bound, funcs, closures, fn_param_effects, resolving).0
                }
                _ => EffectSet::default(),
            };
            acc.union(effect)
        });
    };
    callee.params.iter().zip(args).fold(EffectSet::default(), |acc, (param, arg)| {
        if !matches!(param.ty, TypeExpr::Fn(_, _, None)) {
            return acc;
        }
        let effect = match arg {
            Expr::Closure { params, body, .. } => body_effects(body, funcs, closures, &scoped_fn_param_effects(params, fn_param_effects), resolving).0,
            Expr::Variable(bound) => function_call_effects(bound, funcs, closures, fn_param_effects, resolving).0,
            _ => EffectSet::default(),
        };
        acc.union(effect)
    })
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

/// The ceilings of the `Fn` parameters and bindings in scope, as the
/// effects a call through each may have. An unannotated `Fn` parameter is
/// entered with no effects: its call sites add whatever closure they pass.
pub type ParamEffects = HashMap<String, EffectSet>;

/// The `fn_param_effects` a callable's *own* body should be resolved
/// against: its own annotated `Fn(...)`-typed parameters (always
/// authoritative, since a name collision with an outer scope's own
/// `fn_param_effects` entry could only ever type-check if this callable
/// *itself* also declares that name -- a named function's body can never
/// reference an outer scope's binding at all, and a closure's own
/// parameter shadows whatever it captured) layered over whatever the
/// enclosing scope already had (meaningful only for a closure, which
/// really does capture lexically; harmless-but-unreachable for a named
/// function, which never captures anything, so nothing in `outer` could
/// ever be referenced by its body regardless).
///
/// An unannotated `Fn(...)` parameter is entered as `Pure`: inside the
/// callee its call adds nothing, because every call site joins the effect
/// of the closure it passes (`closure_args_effect`). A callable name found
/// nowhere, neither here nor among functions and `let`-bound closures, is
/// a closure value the analysis cannot trace, and has every effect (see
/// `function_call_effects`).
pub fn scoped_fn_param_effects(params: &[FnParam], outer: &ParamEffects) -> ParamEffects {
    let mut scoped = outer.clone();
    for param in params {
        if let TypeExpr::Fn(_, _, annotation) = &param.ty {
            scoped.insert(param.name.clone(), annotation.map_or(EffectSet::default(), |a| a.allowed()));
        }
    }
    scoped
}

/// `fn_param_effects` as an effect ceiling must see it: without the
/// parameters that have no ceiling of their own (entered as `Pure`), so a
/// call through one counts as every effect. Reporting can leave such a
/// parameter's closure to the call site that passed it; a ceiling cannot,
/// because whatever closure the parameter holds runs under the ceiling.
pub fn ceiling_view(fn_param_effects: &ParamEffects) -> ParamEffects {
    fn_param_effects.iter().filter(|(_, effects)| !effects.is_empty()).map(|(name, effects)| (name.clone(), *effects)).collect()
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

pub fn expr_has_required_confirmation(expr: &Expr, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> bool {
    match expr {
        Expr::SimulatePool { .. } => true,
        Expr::SynthesizePool { confirmed, .. } | Expr::SequencePool { confirmed, .. } => *confirmed,
        Expr::FunctionCall { name, args, .. } => {
            function_call_effect(name, funcs, closures, fn_param_effects, resolving).1
                && args.iter().all(|arg| expr_has_required_confirmation(arg, funcs, closures, fn_param_effects, resolving))
        }
        Expr::Variable(_) | Expr::StringLiteral(_) | Expr::Number(_) => true,
        // Same reasoning as `expr_effect`'s `Closure` arm: defining one is
        // always inert.
        Expr::Closure { .. } => true,
        Expr::BinaryOp { left, right, .. } => {
            expr_has_required_confirmation(left, funcs, closures, fn_param_effects, resolving) && expr_has_required_confirmation(right, funcs, closures, fn_param_effects, resolving)
        }
        Expr::Not(inner) => expr_has_required_confirmation(inner, funcs, closures, fn_param_effects, resolving),
        Expr::Try(inner) => expr_has_required_confirmation(inner, funcs, closures, fn_param_effects, resolving),
        Expr::Ok(inner) => expr_has_required_confirmation(inner, funcs, closures, fn_param_effects, resolving),
        Expr::Err(inner) => expr_has_required_confirmation(inner, funcs, closures, fn_param_effects, resolving),
        Expr::EnumConstruct { payload, .. } => payload.as_deref().is_none_or(|inner| expr_has_required_confirmation(inner, funcs, closures, fn_param_effects, resolving)),
        // Store's "confirmed" is always true today (see decl_effect_info's
        // Operation::Store arm below) -- store never hard-blocks on
        // confirmation the way Delete/Synthesize/Sequence do, it only
        // drives a separate warning. Retrieve is always Pure, so it's
        // trivially "confirmed". Delete mirrors the statement form exactly.
        Expr::StoreExpr(_) => true,
        Expr::RetrieveExpr(_) => true,
        Expr::DeleteExpr(op) => op.confirmed,
        // The scrutinee and every arm's body must already be confirmed
        // (generalized from a fixed two-arm AND to N arms) -- same
        // conservative "every declaration in this join counts"
        // reasoning as `expr_effect`'s `Match` arm above.
        Expr::Match { scrutinee, arms } => {
            expr_has_required_confirmation(scrutinee, funcs, closures, fn_param_effects, resolving)
                && arms.iter().all(|arm| expr_has_required_confirmation(&arm.body, funcs, closures, fn_param_effects, resolving))
        }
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

/// The effect and confirmation state of calling `name`, computed by joining
/// the effects of every declaration in its body. `resolving` guards against
/// infinite recursion on a (mutually-)recursive function. A back-edge is
/// the neutral element (`Pure`, confirmed): the enclosing DFS still visits
/// every concrete operation in the recursive component and joins its real
/// effect, while the call edge itself contributes no new operation. This is
/// the least fixed point of the effect lattice, and avoids inventing a
/// destructive effect for a genuinely pure recursive component. The SAME
/// `resolving` set must be threaded through every nested lookup within one
/// resolution (never a fresh one per call), or the cycle can't be detected.
///
/// `pub` (not private) so `typeck::TypeChecker::check_fn_effect_
/// compatibility` can resolve a named reference to a let-bound closure
/// the identical way a real call to it already would, when validating a
/// concrete closure bound into an effect-annotated `Fn(...)`-typed slot.
pub fn function_call_effect(name: &str, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> (Effect, bool) {
    let (effects, confirmed) = function_call_effects(name, funcs, closures, fn_param_effects, resolving);
    (effects.worst(), confirmed)
}

/// `function_call_effect` with every kind of effect kept; see [`EffectSet`].
pub fn function_call_effects(name: &str, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> (EffectSet, bool) {
    // Global functions take priority (matches typeck's own closures-
    // *before*-global lookup order for resolving *what* gets called --
    // but here it doesn't actually matter which table wins first, since
    // a name can only ever be in one of the two by the time typeck has
    // validated the program: `self.closures`' own duplicate-binding
    // check already rejects a closure shadowing anything, so this `or`
    // is never ambiguous in practice).
    let Some(func) = funcs.get(name).or_else(|| closures.get(name)) else {
        // Undeclared function, or an *unannotated* `Fn(...)`-typed
        // parameter's call (its real body isn't knowable here, only at
        // runtime): typeck's `infer_expr` already reports the former as
        // its own error. An *annotated* one resolves via
        // `fn_param_effects` below instead of reaching here at all; this
        // fallback is now specifically the still-accepted "didn't opt
        // in" case, not the only option -- see `expr_effect`'s doc
        // comment.
        return match fn_param_effects.get(name) {
            Some(&effects) => (effects, true),
            // A closure value from somewhere the analysis cannot see into:
            // returned by a function, taken out of an enum, or bound
            // through an unannotated `Fn` type to any of those. It may do
            // anything, so it fits no effect ceiling. Its own operations
            // still carried their confirmations where they were written.
            None => (EffectSet::all(), true),
        };
    };
    if !resolving.insert(name.to_string()) {
        return (EffectSet::default(), true);
    }
    let scoped = scoped_fn_param_effects(&func.params, fn_param_effects);
    let (joint_effect, confirmed) = body_effects(&func.body, funcs, closures, &scoped, resolving);
    resolving.remove(name);
    (joint_effect, confirmed)
}

/// The effect and confirmation state of a callable's own body -- joining
/// every declaration in it, exactly as `function_call_effect` already
/// did for a *named* callable's body. Extracted so a closure *literal*'s
/// body (which has no name of its own to resolve a call against) can be
/// effect-computed the identical way, from `typeck::TypeChecker::
/// check_fn_effect_compatibility` -- the one place this analysis needs
/// to inspect a concrete closure's real effect without first resolving
/// it by name. `closures` are the closures in scope where the body is
/// written; ones the body binds itself are added as the walk reaches them.
pub fn body_effect(body: &[Declaration], funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> (Effect, bool) {
    let (effects, confirmed) = body_effects(body, funcs, closures, fn_param_effects, resolving);
    (effects.worst(), confirmed)
}

/// `body_effect` with every kind of effect kept; see [`EffectSet`].
pub fn body_effects(body: &[Declaration], funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> (EffectSet, bool) {
    let (effects, _, confirmed) = block_effect(body, funcs, closures, fn_param_effects, resolving);
    (effects, confirmed)
}

/// Joins every declaration in `block` in the order it runs, adding each
/// closure a `let` binds to the scope of the declarations after it, so a
/// later call to that closure resolves to its body instead of to nothing.
/// Returns the joined effect, whether anything in it needs confirmation,
/// and whether everything that does has it.
fn block_effect(block: &[Declaration], funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> (EffectSet, bool, bool) {
    let mut scope = closures.clone();
    let mut ceilings = fn_param_effects.clone();
    let (mut effect, mut required, mut confirmed) = (EffectSet::default(), false, true);
    for decl in block {
        let info = decl_effect_info(decl, funcs, &scope, &ceilings, resolving);
        effect = effect.union(info.effects);
        if info.confirmation_required {
            required = true;
            confirmed &= info.confirmed;
        }
        bind_callable(&mut scope, &mut ceilings, decl);
    }
    (effect, required, confirmed)
}

/// Adds what a `let` makes callable to the scope of the declarations after
/// it: a closure literal by its body; another name for a closure or
/// parameter already in scope, as that one; any other value of an
/// annotated `Fn(...) -> T confirm ...` type, by its ceiling, which the
/// checker enforced where the value was bound; any other `Fn` value as
/// doing anything. Other values are not callable.
pub fn bind_callable(scope: &mut FunctionTable, ceilings: &mut ParamEffects, decl: &Declaration) {
    let Declaration::Let(LetDecl { name, annotation, expr, .. }) = decl else { return };
    match expr {
        Expr::Closure { type_params, params, return_type, body, span } => {
            scope.insert(name.clone(), FunctionDecl {
                name: name.clone(),
                type_params: type_params.clone(),
                params: params.clone(),
                return_type: return_type.clone(),
                body: body.clone(),
                span: *span,
                doc: None,
            });
        }
        Expr::Variable(other) if scope.contains_key(other) => {
            let aliased = scope[other].clone();
            scope.insert(name.clone(), aliased);
        }
        Expr::Variable(other) if ceilings.contains_key(other) => {
            let ceiling = ceilings[other];
            ceilings.insert(name.clone(), ceiling);
        }
        _ => match annotation {
            TypeExpr::Fn(_, _, Some(ceiling)) => {
                ceilings.insert(name.clone(), ceiling.allowed());
            }
            // A closure the analysis cannot see into: a call through it
            // has every effect either way, and naming it here lets a call
            // it is passed to count it as well.
            TypeExpr::Fn(_, _, None) => {
                ceilings.insert(name.clone(), EffectSet::all());
            }
            _ => {}
        },
    }
}

/// `closures` are the `let`-bound closures in scope at `decl`.
pub fn decl_effect_info(decl: &Declaration, funcs: &FunctionTable, closures: &FunctionTable, fn_param_effects: &ParamEffects, resolving: &mut ResolvingSet) -> DeclEffect {
    match decl {
        Declaration::Pool(pool) => DeclEffect {
            name: pool.name.clone(),
            kind: "pool".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
        Declaration::Strand(strand) => DeclEffect {
            name: strand.name.clone(),
            kind: "strand".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
        Declaration::Sequence(seq) => DeclEffect {
            name: seq.name.clone(),
            kind: "sequence".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
        Declaration::Let(binding) => {
            let effects = expr_effects(&binding.expr, funcs, closures, fn_param_effects, resolving);
            let eff = effects.worst();
            let req = eff == Effect::Synthesis || eff == Effect::Sequencing || eff == Effect::Destructive;
            let conf = expr_has_required_confirmation(&binding.expr, funcs, closures, fn_param_effects, resolving);
            DeclEffect {
                name: binding.name.clone(),
                kind: "let".into(),
                effect: eff,
                effects,
                confirmation_required: req,
                confirmed: conf,
            }
        }
        Declaration::Operation(Operation::Store(store)) => {
            let eff = operation_effect(&Operation::Store(store.clone()));
            let req = eff == Effect::Synthesis && !store.simulate;
            DeclEffect {
                name: store.file.to_string(),
                kind: "store".into(),
                effect: eff,
                effects: EffectSet::of(eff),
                confirmation_required: req,
                confirmed: true,
            }
        }
        Declaration::Operation(Operation::Retrieve(retrieve)) => DeclEffect {
            name: retrieve.pool.clone(),
            kind: "retrieve".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
        Declaration::Operation(Operation::Delete(delete)) => {
            let eff = Effect::Destructive;
            DeclEffect {
                name: delete.file.to_string(),
                kind: "delete".into(),
                effect: eff,
                effects: EffectSet::of(eff),
                confirmation_required: true,
                confirmed: delete.confirmed,
            }
        }
        Declaration::Operation(Operation::Decode(decode)) => DeclEffect {
            name: decode.reads.clone(),
            kind: "decode".into(),
            effect: Effect::Pure,
            effects: EffectSet::default(),
            confirmation_required: false,
            confirmed: true,
        },
        // A condition holds no operation in a program that checks, and one
        // that does not check should still say what is written in it.
        Declaration::Operation(Operation::Assert(assert)) => {
            let effects = expr_effects(&assert.condition, funcs, closures, fn_param_effects, resolving);
            DeclEffect {
                name: assert.message.clone().unwrap_or_else(|| "assert".into()),
                kind: "assert".into(),
                effect: effects.worst(),
                effects,
                confirmation_required: !effects.is_empty(),
                confirmed: expr_has_required_confirmation(&assert.condition, funcs, closures, fn_param_effects, resolving),
            }
        }
        // A pipeline with a `store into` step writes for real
        // (`middle::lower_pipeline` never simulates one): the same
        // Synthesis, needing the same no confirmation, as a `store`.
        Declaration::Pipeline(pipeline) => {
            let stores = pipeline.steps.iter().any(|step| matches!(step, PipelineStep::Store { .. }));
            DeclEffect {
                name: pipeline.name.clone(),
                kind: "pipeline".into(),
                effect: if stores { Effect::Synthesis } else { Effect::Pure },
                effects: EffectSet::of(if stores { Effect::Synthesis } else { Effect::Pure }),
                confirmation_required: stores,
                confirmed: true,
            }
        }
        Declaration::Function(func) => {
            if !resolving.insert(func.name.clone()) {
                return DeclEffect {
                    name: func.name.clone(),
                    kind: "function".into(),
                    effect: Effect::Destructive,
                    effects: EffectSet::of(Effect::Destructive),
                    confirmation_required: true,
                    confirmed: false,
                };
            }
            // Note for `?`/Result: a body like `let x = risky()?;
            // delete_something();` needs no special-casing here -- this
            // loop already joins EVERY declaration in the body
            // unconditionally, regardless of whether an earlier `?` might
            // short-circuit before `delete_something()` ever runs (it
            // doesn't model "declaration N might not execute" at all,
            // exactly like `If`'s untaken branch above still counts). So a
            // Destructive effect after a `?` still requires confirmation --
            // conservatively correct, and free: `Expr::Try`'s own
            // `expr_effect` arm just forwards to its inner expression's
            // effect, contributing nothing extra to this join.
            //
            // `func`'s own annotated `Fn(...)`-typed parameters (if any)
            // are scoped in here via `scoped_fn_param_effects` -- the
            // same call `function_call_effect` makes for a real call --
            // so this reporting-only walk resolves an effect-annotated
            // parameter's call just as accurately as the real
            // confirmation gate does, not just as blindly as it used to.
            let scoped = scoped_fn_param_effects(&func.params, fn_param_effects);
            let (effects, conf) = body_effects(&func.body, funcs, closures, &scoped, resolving);
            let joint_effect = effects.worst();
            let req = joint_effect == Effect::Synthesis || joint_effect == Effect::Sequencing || joint_effect == Effect::Destructive;
            resolving.remove(&func.name);
            DeclEffect {
                name: func.name.clone(),
                kind: "function".into(),
                effect: joint_effect,
                effects,
                confirmation_required: req,
                confirmed: conf,
            }
        }
        Declaration::Import(import) => DeclEffect {
            name: import.source.clone(),
            kind: "import".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
        // `if`/`for` are resolved away by `typeck::check_and_desugar` before
        // codegen ever runs, but effect classification can still see the
        // pre-desugared form (e.g. via `nucle-cli explain` on raw source),
        // so this joins across every branch/the loop body conservatively --
        // a function's effect is the worst case over anything it might run.
        Declaration::If(if_decl) => {
            let condition = expr_effects(&if_decl.condition, funcs, closures, fn_param_effects, resolving);
            let condition_conf = expr_has_required_confirmation(&if_decl.condition, funcs, closures, fn_param_effects, resolving);
            let (then_effect, then_req, then_conf) = block_effect(&if_decl.then_branch, funcs, closures, fn_param_effects, resolving);
            let (else_effect, else_req, else_conf) = block_effect(if_decl.else_branch.as_deref().unwrap_or_default(), funcs, closures, fn_param_effects, resolving);
            DeclEffect {
                name: "if".into(),
                kind: "if".into(),
                effect: condition.union(then_effect).union(else_effect).worst(),
                effects: condition.union(then_effect).union(else_effect),
                confirmation_required: !condition.is_empty() || then_req || else_req,
                confirmed: condition_conf && then_conf && else_conf,
            }
        }
        Declaration::For(for_decl) => {
            let (effect, req, conf) = block_effect(&for_decl.body, funcs, closures, fn_param_effects, resolving);
            DeclEffect { name: for_decl.binding.clone(), kind: "for".into(), effect: effect.worst(), effects: effect, confirmation_required: req, confirmed: conf }
        }
        // A test's own effect is the worst case over its body, same
        // reasoning as `if`/`for` above -- a test that stores/deletes
        // something for real should still surface as non-`Pure` in an
        // effect summary, not be hidden just because it's wrapped in
        // `test { ... }`.
        Declaration::Test(test) => {
            let (effect, req, conf) = block_effect(&test.body, funcs, closures, fn_param_effects, resolving);
            DeclEffect { name: test.name.clone(), kind: "test".into(), effect: effect.worst(), effects: effect, confirmation_required: req, confirmed: conf }
        }
        Declaration::Enum(decl) => DeclEffect {
            name: decl.name.clone(),
            kind: "enum".into(),
            effect: Effect::Pure,
            effects: EffectSet::of(Effect::Pure),
            confirmation_required: false,
            confirmed: true,
        },
    }
}

pub fn effect_summary(program: &Program) -> EffectSummary {
    set_closure_payloads(program);
    let funcs = function_table(program);
    let (mut closures, mut ceilings) = (FunctionTable::new(), HashMap::new());
    let mut declarations = Vec::new();
    for decl in &program.declarations {
        declarations.push(decl_effect_info(decl, &funcs, &closures, &ceilings, &mut ResolvingSet::new()));
        bind_callable(&mut closures, &mut ceilings, decl);
    }
    EffectSummary { declarations }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::*;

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
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Destructive);
    }

    #[test]
    fn unconfirmed_destructive_call_is_not_confirmed_at_call_site() {
        let mut funcs = FunctionTable::new();
        funcs.insert("wipe".into(), destructive_delete_fn("wipe", false));
        let call = Expr::FunctionCall { name: "wipe".into(), args: vec![], explicit_type_args: vec![] };
        assert!(!expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
    }

    #[test]
    fn confirmed_destructive_call_is_confirmed_at_call_site() {
        let mut funcs = FunctionTable::new();
        funcs.insert("wipe".into(), destructive_delete_fn("wipe", true));
        let call = Expr::FunctionCall { name: "wipe".into(), args: vec![], explicit_type_args: vec![] };
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
    }

    #[test]
    fn pure_function_call_needs_no_confirmation() {
        let mut funcs = FunctionTable::new();
        funcs.insert(
            "noop".into(),
            FunctionDecl { name: "noop".into(), type_params: vec![], params: vec![], return_type: TypeExpr::Void, body: vec![], span: Span::default(), doc: None },
        );
        let call = Expr::FunctionCall { name: "noop".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Pure);
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
    }

    #[test]
    fn undeclared_function_call_does_not_panic() {
        // The checker reports the name itself (E-FUNCTION-UNDECLARED); the
        // effect walk assumes the worst of it and asks for no confirmation.
        let funcs = FunctionTable::new();
        let call = Expr::FunctionCall { name: "missing".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Destructive);
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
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
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Pure);
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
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
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Destructive);
        assert!(!expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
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
    // fn_param_effects -- the actual proof the closure-call gap is
    // closed, at the level this analysis operates: a populated
    // `fn_param_effects` table makes a call to an otherwise-
    // unresolvable name (exactly the shape a `Fn(...)`-typed
    // parameter's call has) resolve to the declared ceiling instead
    // of silently falling back to Pure.
    // -------------------------------------------------------------

    #[test]
    fn an_untraceable_call_has_every_effect() {
        // A closure value from a function's return or an enum: the walk
        // cannot see its body, so it may do anything.
        let funcs = FunctionTable::new();
        let call = Expr::FunctionCall { name: "made".into(), args: vec![], explicit_type_args: vec![] };
        let effects = expr_effects(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new());
        assert_eq!(effects, EffectSet::all());
        assert!(!effects.within(FnEffectAnnotation::Hardware) && !effects.within(FnEffectAnnotation::PhysicalKey));
    }

    #[test]
    fn an_unannotated_fn_parameter_is_pure_inside_its_function() {
        // Its closures count where the function is called, not here.
        let params = [FnParam { name: "attempt_fn".into(), ty: TypeExpr::Fn(vec![], Box::new(TypeExpr::Void), None) }];
        let scoped = scoped_fn_param_effects(&params, &HashMap::new());
        let call = Expr::FunctionCall { name: "attempt_fn".into(), args: vec![], explicit_type_args: vec![] };
        assert_eq!(expr_effect(&call, &FunctionTable::new(), &FunctionTable::new(), &scoped, &mut ResolvingSet::new()), Effect::Pure);
    }

    #[test]
    fn an_unresolvable_call_with_a_declared_fn_param_effect_resolves_to_it() {
        let funcs = FunctionTable::new();
        let mut fn_param_effects = HashMap::new();
        fn_param_effects.insert("attempt_fn".to_string(), EffectSet::of(Effect::Destructive));
        let call = Expr::FunctionCall { name: "attempt_fn".into(), args: vec![], explicit_type_args: vec![] };
        // The actual fix: an effect-annotated `Fn(...)`-typed
        // parameter's call resolves to its declared ceiling, and is
        // trusted as already-confirmed (soundly, since every concrete
        // closure ever bound into that slot was checked against the
        // ceiling at its own binding site -- see
        // `typeck::TypeChecker::check_fn_effect_compatibility`).
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &fn_param_effects, &mut ResolvingSet::new()), Effect::Destructive);
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &fn_param_effects, &mut ResolvingSet::new()));
    }

    #[test]
    fn a_named_functions_own_declared_fn_param_effect_propagates_to_its_caller() {
        // The end-to-end demonstration: a plain named function whose
        // body calls its OWN Fn(...)-typed parameter now correctly
        // reports the parameter's declared effect as its own -- before
        // this fix, `run_with_confirm`'s effect would always resolve to
        // Pure regardless of what the parameter's own annotation
        // promised, since nothing populated `fn_param_effects` for it at
        // all.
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
        assert_eq!(expr_effect(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()), Effect::Destructive);
        assert!(expr_has_required_confirmation(&call, &funcs, &FunctionTable::new(), &HashMap::new(), &mut ResolvingSet::new()));
    }
}
