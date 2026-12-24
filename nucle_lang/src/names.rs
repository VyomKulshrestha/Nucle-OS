//! What names mean while a program runs, in one place.
//!
//! The interpreter (`codegen`) keeps a value behind each name, and the
//! effect walk (`effects`) keeps what calling that value may do. The walk's
//! answers are only worth something if a name leads both to the same
//! binding, so neither has rules of its own: both open the scope of a body,
//! an arm or a loop's pass with the functions here, and both ask
//! [`callee`] what a call reaches.
//!
//! The rules, for whatever stands behind the names:
//!
//! - A binding hides every other of its name until its scope ends. Scopes
//!   are maps, so the innermost binding is the only one there is.
//! - A function's body sees its parameters and nothing around it.
//! - A closure's body sees what was in scope where it is written, then its
//!   own name if a `let` bound it, then its parameters.
//! - An arm of a `match` sees its pattern's name only when the variant
//!   carries something.
//! - A pass of a loop over a pool's files starts from what the loop started
//!   from, so what one pass binds is gone in the next and after the loop.
//! - A `let` anywhere else adds to the scope it is in, and an `if` or a loop
//!   over a list has no scope of its own.
//! - A call runs the closure its name holds. If the name holds something
//!   else, or nothing, the call is to the program's function of that name.

use crate::ast::{Declaration, Expr, FileArg, FnParam, LetDecl, MatchArm, Operation, PipelineStep};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

/// The names in scope and what stands behind each.
///
/// A scope is copied for every closure, arm and branch, so a copy shares
/// everything with the original and costs nothing, and a name bound in one
/// is not seen in the other. It is a search tree over the names' hashes, in
/// which binding a name makes new nodes on the way to it and leaves the old
/// ones as they are.
pub struct Names<V>(Option<Rc<Node<V>>>);

struct Node<V> {
    hash: u64,
    name: Rc<str>,
    /// `None` for a name that was taken out again.
    value: Option<Rc<V>>,
    /// The names before this one, by hash, and those after it.
    before: Names<V>,
    after: Names<V>,
}

impl<V> Clone for Names<V> {
    fn clone(&self) -> Self {
        Names(self.0.clone())
    }
}

impl<V> Default for Names<V> {
    fn default() -> Self {
        Names(None)
    }
}

impl<V> Names<V> {
    pub fn new() -> Self {
        Self::default()
    }

    fn hash(name: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        hasher.finish()
    }

    fn find(&self, name: &str) -> Option<&Rc<V>> {
        let hash = Self::hash(name);
        let mut at = self.0.as_deref();
        while let Some(node) = at {
            at = match (hash, name).cmp(&(node.hash, &node.name)) {
                Ordering::Less => node.before.0.as_deref(),
                Ordering::Greater => node.after.0.as_deref(),
                Ordering::Equal => return node.value.as_ref(),
            };
        }
        None
    }

    pub fn get(&self, name: &str) -> Option<&V> {
        self.find(name).map(Rc::as_ref)
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    /// Binds `name`, and returns what stood behind it.
    pub fn insert(&mut self, name: impl AsRef<str>, value: V) -> Option<Rc<V>> {
        self.put(name.as_ref(), Some(Rc::new(value)))
    }

    /// Takes `name` out of scope, and returns what stood behind it.
    pub fn remove(&mut self, name: &str) -> Option<Rc<V>> {
        if self.contains_key(name) {
            self.put(name, None)
        } else {
            None
        }
    }

    fn put(&mut self, name: &str, value: Option<Rc<V>>) -> Option<Rc<V>> {
        fn replaced<V>(tree: &Names<V>, hash: u64, name: &str, value: Option<Rc<V>>, before: &mut Option<Rc<V>>) -> Names<V> {
            let Some(node) = &tree.0 else {
                return Names(Some(Rc::new(Node { hash, name: name.into(), value, before: Names(None), after: Names(None) })));
            };
            let mut copy = Node { hash: node.hash, name: node.name.clone(), value: node.value.clone(), before: node.before.clone(), after: node.after.clone() };
            match (hash, name).cmp(&(node.hash, &node.name)) {
                Ordering::Less => copy.before = replaced(&node.before, hash, name, value, before),
                Ordering::Greater => copy.after = replaced(&node.after, hash, name, value, before),
                Ordering::Equal => *before = std::mem::replace(&mut copy.value, value),
            }
            Names(Some(Rc::new(copy)))
        }
        let mut before = None;
        *self = replaced(self, Self::hash(name), name, value, &mut before);
        before
    }

    /// The names that may stand for different things here and in `other`. If
    /// one is a copy of the other with some names bound since, or both are
    /// of a third, that is what this looks at, and not the whole scope.
    pub fn unlike<'a>(&'a self, other: &'a Self) -> Vec<&'a str> {
        fn compare<'a, V>(one: &'a Names<V>, other: &'a Names<V>, unlike: &mut Vec<&'a str>) {
            match (&one.0, &other.0) {
                (Some(a), Some(b)) if Rc::ptr_eq(a, b) => {}
                (Some(a), Some(b)) if a.name == b.name => {
                    if !matches!((&a.value, &b.value), (Some(a), Some(b)) if Rc::ptr_eq(a, b)) {
                        unlike.push(&a.name);
                    }
                    compare(&a.before, &b.before, unlike);
                    compare(&a.after, &b.after, unlike);
                }
                _ => unlike.extend(one.keys().chain(other.keys())),
            }
        }
        let mut unlike = Vec::new();
        compare(self, other, &mut unlike);
        unlike.sort_unstable();
        unlike.dedup();
        unlike
    }

    /// Every name in scope with what stands behind it, in no useful order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        let mut waiting: Vec<&Node<V>> = self.0.as_deref().into_iter().collect();
        std::iter::from_fn(move || loop {
            let node = waiting.pop()?;
            waiting.extend(node.before.0.as_deref().into_iter().chain(node.after.0.as_deref()));
            if let Some(value) = &node.value {
                return Some((&*node.name, &**value));
            }
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.iter().map(|(name, _)| name)
    }
}

impl<V, S: AsRef<str>> Extend<(S, V)> for Names<V> {
    fn extend<I: IntoIterator<Item = (S, V)>>(&mut self, bindings: I) {
        for (name, value) in bindings {
            self.insert(name, value);
        }
    }
}

impl<V, S: AsRef<str>> FromIterator<(S, V)> for Names<V> {
    fn from_iter<I: IntoIterator<Item = (S, V)>>(bindings: I) -> Self {
        let mut names = Names::new();
        names.extend(bindings);
        names
    }
}

impl<V, S: AsRef<str>, const N: usize> From<[(S, V); N]> for Names<V> {
    fn from(bindings: [(S, V); N]) -> Self {
        bindings.into_iter().collect()
    }
}

impl<V: Clone> Names<V> {
    /// Everything in scope that the source has a name for, as an ordinary
    /// map.
    pub(crate) fn written(&self) -> HashMap<String, V> {
        self.iter().filter(|(name, _)| first_name(name) == *name).map(|(name, value)| (name.to_string(), value.clone())).collect()
    }
}

impl<V: PartialEq> PartialEq for Names<V> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().all(|(name, value)| other.get(name) == Some(value)) && other.keys().all(|name| self.contains_key(name))
    }
}

impl<V: std::fmt::Debug> std::fmt::Debug for Names<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// What sets a second name for something off from the first. No identifier
/// has one in it, so nothing in a program can take such a name.
const SECOND: char = '\u{2032}';

/// A name nothing in a program can take, for what `name` stands for; `n` is
/// a number no other one has.
pub(crate) fn second_name(name: &str, n: u64) -> String {
    format!("{name}{SECOND}{n}")
}

/// The name in the source for what `name` stands for.
pub(crate) fn first_name(name: &str) -> &str {
    name.split(SECOND).next().unwrap_or(name)
}

/// `message` with the names the source has, and no second ones.
pub(crate) fn with_first_names(message: &str) -> String {
    let mut parts = message.split(SECOND);
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |message, part| message + part.trim_start_matches(|c: char| c.is_ascii_digit()))
}

/// The name an enum's declaration is kept under in a scope. No program can
/// write it.
pub(crate) fn of_enum(name: &str) -> String {
    format!("enum {name}")
}

/// How many calls of functions and closures can be in progress at once.
/// Recursion that ends (a function calling itself with another variant of an
/// enum, a closure retrying with a fallback) stays far below it; one that
/// never does stops here with an error.
pub(crate) const MAX_CALL_DEPTH: usize = 64;

/// The scope a function's body starts in, given what the call passes.
pub(crate) fn in_function<V>(params: &[FnParam], passed: impl IntoIterator<Item = V>) -> Names<V> {
    params.iter().map(|param| &param.name).zip(passed).collect()
}

/// Which `let` of `body` holds what a call of it gives back: the last one that
/// runs, whatever comes after it. The checkers of types and of effects, the plan
/// and the run all ask here, so that none can take another for it.
///
/// A program as it is written may end in an `if` or a loop over a list, and then
/// has one for each way through. The checker resolves those, so a body that has
/// been checked has one at most.
pub(crate) fn given_back(body: &[Declaration]) -> Vec<&LetDecl> {
    fn last_of<'a>(body: &'a [Declaration], found: &mut Vec<&'a LetDecl>) -> bool {
        body.iter().rev().any(|decl| match decl {
            Declaration::Let(binding) => {
                found.push(binding);
                true
            }
            _ if crate::typeck::never_runs(decl).is_some() => false,
            Declaration::If(d) => {
                let then = last_of(&d.then_branch, found);
                last_of(d.else_branch.as_deref().unwrap_or_default(), found) && then
            }
            // A list can be empty. A pass over the files of a pool keeps what
            // it binds.
            Declaration::For(d) if d.files_of.is_none() => last_of(&d.body, found) && !d.items.is_empty(),
            Declaration::For(_)
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Enum(_)
            | Declaration::Function(_)
            | Declaration::Pipeline(_)
            | Declaration::Operation(_)
            | Declaration::Test(_) => false,
        })
    }
    let mut found = Vec::new();
    last_of(body, &mut found);
    found
}

/// Whether `decl` is the `let` that `body` gives back, for a walk that comes to
/// it.
pub(crate) fn gives_back(given: &[&LetDecl], decl: &Declaration) -> bool {
    matches!(decl, Declaration::Let(binding) if given.iter().any(|last| std::ptr::eq(*last, binding)))
}

/// The scope a closure's body starts in: `written_in` is the one the literal
/// is written in, and `own` the name its `let` gave it, with the closure
/// itself.
pub(crate) fn in_closure<V>(written_in: &Names<V>, own: Option<(&str, V)>, params: &[FnParam], passed: impl IntoIterator<Item = V>) -> Names<V> {
    let mut names = written_in.clone();
    names.extend(own);
    names.extend(params.iter().map(|param| &param.name).zip(passed));
    names
}

/// The scope of a `match` arm that ran because of a variant carrying
/// `payload`. `None` for a variant that carries nothing: a pattern's name is
/// then not bound, and still means whatever it meant outside.
pub(crate) fn in_arm<V>(around: &Names<V>, arm: &MatchArm, payload: Option<V>) -> Names<V> {
    let mut names = around.clone();
    if let (Some(name), Some(payload)) = (&arm.binding, payload) {
        names.insert(name, payload);
    }
    names
}

/// Whether an arm uses what the variant carries: whether the name its pattern
/// gives it is used in the text of its body, in the closures there too. One
/// that something in the body hides counts as used.
pub(crate) fn uses_payload(arm: &MatchArm) -> bool {
    arm.binding.as_deref().is_some_and(|name| used_in(&arm.body, name))
}

fn used_in(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Variable(used) => used == name,
        Expr::SimulatePool { pool: used, .. } | Expr::SynthesizePool { source: used, .. } | Expr::SequencePool { source: used, .. } => used == name,
        Expr::FunctionCall { name: callee, args, .. } => callee == name || args.iter().any(|arg| used_in(arg, name)),
        Expr::Closure { body, .. } => used_in_block(body, name),
        Expr::BinaryOp { left, right, .. } => used_in(left, name) || used_in(right, name),
        Expr::Chain { terms, .. } => terms.iter().any(|term| used_in(term, name)),
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => used_in(inner, name),
        Expr::EnumConstruct { payload, .. } => payload.as_deref().is_some_and(|inner| used_in(inner, name)),
        Expr::Match { scrutinee, arms } => used_in(scrutinee, name) || arms.iter().any(|arm| used_in(&arm.body, name)),
        Expr::StoreExpr(op) => file_is(&op.file, name) || op.pool == name,
        Expr::DeleteExpr(op) => file_is(&op.file, name) || op.pool == name,
        Expr::RetrieveExpr(op) => op.pool == name,
        Expr::StringLiteral(_) | Expr::Number(_) => false,
    }
}

fn used_in_block(block: &[Declaration], name: &str) -> bool {
    block.iter().any(|decl| match decl {
        Declaration::Let(d) => used_in(&d.expr, name),
        Declaration::Operation(op) => match op {
            Operation::Store(op) => file_is(&op.file, name) || op.pool == name,
            Operation::Delete(op) => file_is(&op.file, name) || op.pool == name,
            Operation::Retrieve(op) => op.pool == name,
            Operation::Assert(op) => used_in(&op.condition, name),
            // It names two files, both quoted.
            Operation::Decode(_) => false,
        },
        Declaration::Pipeline(d) => d.steps.iter().any(|step| match step {
            PipelineStep::Store { pool } => pool == name,
            PipelineStep::Encode { .. } | PipelineStep::Protect { .. } | PipelineStep::VerifyRoundtrip => false,
        }),
        Declaration::If(d) => used_in(&d.condition, name) || used_in_block(&d.then_branch, name) || used_in_block(d.else_branch.as_deref().unwrap_or_default(), name),
        Declaration::For(d) => {
            d.files_of.as_deref() == Some(name)
                || d.items.iter().enumerate().any(|(i, item)| item == name && d.literal_items.get(i) != Some(&true))
                || used_in_block(&d.body, name)
        }
        Declaration::Test(d) => used_in_block(&d.body, name),
        Declaration::Function(d) => used_in_block(&d.body, name),
        Declaration::Import(_) | Declaration::Pool(_) | Declaration::Strand(_) | Declaration::Sequence(_) | Declaration::Enum(_) => false,
    })
}

/// What a pass has worked out about bodies it went into from the calls to
/// them, and how far down it is.
///
/// Such a pass has every body on the stack until those it calls are done, so
/// it stops at a depth: that of all the bodies' nesting together. What it then
/// finds for the bodies on the way is short of what lies further down, and
/// would not be from a call nearer the top. So a result that was cut short is
/// kept with the depth it was found at, and stands only from there down.
#[derive(Debug)]
pub(crate) struct Followed<K, V> {
    known: HashMap<K, (V, Option<usize>)>,
    limit: usize,
    depth: usize,
    /// Whether anything below the body at hand was left out.
    cut: bool,
}

/// What a call itself adds to the depth.
const CALL_HEIGHT: usize = 8;

impl<K: Eq + Hash + Clone, V: Clone> Followed<K, V> {
    pub(crate) fn up_to(limit: usize) -> Self {
        Followed { known: HashMap::new(), limit, depth: 0, cut: false }
    }

    pub(crate) fn known(&mut self, key: &K) -> Option<V> {
        let (value, cut_at) = self.known.get(key)?;
        if cut_at.is_some_and(|depth| self.depth < depth) {
            return None;
        }
        self.cut |= cut_at.is_some();
        Some(value.clone())
    }

    /// Goes into `body`, unless that is too far down. What it gives back is for
    /// [`Followed::leave`].
    pub(crate) fn enter(&mut self, body: &[Declaration]) -> Option<(usize, bool)> {
        let height = CALL_HEIGHT + height(body);
        if self.depth + height > self.limit {
            self.cut = true;
            return None;
        }
        self.depth += height;
        Some((height, std::mem::take(&mut self.cut)))
    }

    pub(crate) fn leave(&mut self, key: K, value: V, (height, cut_before): (usize, bool)) {
        self.depth -= height;
        self.known.insert(key, (value, self.cut.then_some(self.depth)));
        self.cut |= cut_before;
    }
}

/// How deep the declarations, expressions and closures of a block nest.
pub(crate) fn height(block: &[Declaration]) -> usize {
    let tallest = |heights: &mut dyn Iterator<Item = usize>| heights.max().unwrap_or(0);
    let inside = |decl: &Declaration| match decl {
        Declaration::Let(d) => height_of(&d.expr),
        Declaration::Operation(Operation::Assert(op)) => height_of(&op.condition),
        Declaration::If(d) => height_of(&d.condition).max(height(&d.then_branch)).max(height(d.else_branch.as_deref().unwrap_or_default())),
        Declaration::For(d) => height(&d.body),
        Declaration::Test(d) => height(&d.body),
        Declaration::Function(d) => height(&d.body),
        Declaration::Operation(_)
        | Declaration::Pipeline(_)
        | Declaration::Import(_)
        | Declaration::Pool(_)
        | Declaration::Strand(_)
        | Declaration::Sequence(_)
        | Declaration::Enum(_) => 0,
    };
    1 + tallest(&mut block.iter().map(inside))
}

fn height_of(expr: &Expr) -> usize {
    let tallest = |exprs: &[Expr]| exprs.iter().map(height_of).max().unwrap_or(0);
    1 + match expr {
        Expr::FunctionCall { args, .. } => tallest(args),
        Expr::Chain { terms, .. } => tallest(terms),
        Expr::Closure { body, .. } => height(body),
        Expr::BinaryOp { left, right, .. } => height_of(left).max(height_of(right)),
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => height_of(inner),
        Expr::EnumConstruct { payload, .. } => payload.as_deref().map_or(0, height_of),
        Expr::Match { scrutinee, arms } => arms.iter().map(|arm| height_of(&arm.body)).fold(height_of(scrutinee), usize::max),
        Expr::SimulatePool { .. }
        | Expr::SynthesizePool { .. }
        | Expr::SequencePool { .. }
        | Expr::Variable(_)
        | Expr::StringLiteral(_)
        | Expr::Number(_)
        | Expr::StoreExpr(_)
        | Expr::RetrieveExpr(_)
        | Expr::DeleteExpr(_) => 0,
    }
}

fn file_is(file: &FileArg, name: &str) -> bool {
    matches!(file, FileArg::Name(file) if file == name)
}

/// The scope of one pass of `for file in files of ...`.
pub(crate) fn in_pass<V>(around: &Names<V>, file: &str, value: V) -> Names<V> {
    let mut names = around.clone();
    names.insert(file, value);
    names
}

/// What the binding of a name holds, as far as a call through it goes.
pub(crate) enum Held<C> {
    Closure(C),
    /// Nothing that can be called, or no binding at all.
    NoClosure,
    /// One or the other. Only the effect walk is ever unsure.
    PerhapsClosure(C),
}

/// A function of the language's own with a way of writing it that no other call
/// has: `protect file for guarantee` and `consensus_vote(pool, coverage: 10x)`.
/// That is what it runs, whatever a program calls `protect` or `consensus_vote`
/// itself: no other call can be written with those names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BuiltIn {
    Protect,
    ConsensusVote,
}

impl BuiltIn {
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "protect" => Some(BuiltIn::Protect),
            "consensus_vote" => Some(BuiltIn::ConsensusVote),
            _ => None,
        }
    }
}

/// What a call runs.
#[derive(Debug, PartialEq)]
pub(crate) enum Callee<C, F> {
    BuiltIn(BuiltIn),
    Closure(C),
    Function(F),
    Either(C, F),
    /// No closure and no function: the checker refuses such a call
    /// (`E-FUNCTION-UNDECLARED`).
    Nothing,
}

/// What a call through `name` runs, given what its binding holds and the
/// program's functions. Checker, plan and run all ask this and nothing else.
pub(crate) fn callee<'f, C, F>(name: &str, held: Held<C>, functions: &'f HashMap<String, F>) -> Callee<C, &'f F> {
    if let Some(built_in) = BuiltIn::named(name) {
        return Callee::BuiltIn(built_in);
    }
    match (held, functions.get(name)) {
        (Held::Closure(closure), _) | (Held::PerhapsClosure(closure), None) => Callee::Closure(closure),
        (Held::PerhapsClosure(closure), Some(function)) => Callee::Either(closure, function),
        (Held::NoClosure, Some(function)) => Callee::Function(function),
        (Held::NoClosure, None) => Callee::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, Span, TypeExpr};

    fn params(names: &[&str]) -> Vec<FnParam> {
        names.iter().map(|name| FnParam { name: name.to_string(), ty: TypeExpr::Void }).collect()
    }

    fn arm(binding: Option<&str>) -> MatchArm {
        MatchArm { variant: Some("Ok".into()), binding: binding.map(str::to_string), body: Box::new(Expr::Number(0.0)), span: Span::default() }
    }

    #[test]
    fn an_arm_uses_its_payload_wherever_its_name_is_used() {
        let arm = |body: &str| {
            let source = format!("let t: Void = match j {{ Run(g) => {body}, }}");
            let program = crate::parser::Parser::new(crate::lexer::Lexer::new(&source).tokenize().unwrap()).parse_program().unwrap();
            let Declaration::Let(crate::ast::LetDecl { expr: Expr::Match { arms, .. }, .. }) = &program.declarations[0] else { panic!("{source}") };
            arms[0].clone()
        };
        let closure = |statement: &str| format!("run(fn() -> Void {{ {statement} }})");
        for body in [
            "g",
            "g()",
            "f(g)",
            "f(f(g))",
            "Ok(g)",
            "Err(g)",
            "f(g)?",
            "L::Run(g)",
            "match g { Ok(a) => a, _ => b }",
            "match a { Ok(a) => g, _ => b }",
            "f(store g into p)",
            "f(store \"a\" into g)",
            "f(delete g from p)",
            "f(delete \"a\" from g)",
            "simulate g under Illumina",
            "synthesise g via Twist",
            "sequence g via Illumina",
            "consensus_vote(g, coverage: 3)",
            "f(retrieve from g)",
        ] {
            assert!(uses_payload(&arm(body)), "{body}");
        }
        for statement in [
            "let a: Void = g()",
            "store g into p",
            "store \"a\" into g",
            "delete g from p",
            "delete \"a\" from g",
            "retrieve from g",
            "assert g < 1.0, \"m\"",
            "if g < 1.0 { }",
            "if 1 < 2 { store g into p }",
            "if 1 < 2 { } else { store g into p }",
            "for f in files of g { }",
            "for f in [g] { }",
            "for f in files of p { delete g from p }",
            "pipeline a { encode \"a\" using Ternary, protect with redundancy 2x, store into g }",
            "let k: Fn(Str) -> Void = fn(g: Str) -> Void { let a: Void = f(g) }",
        ] {
            assert!(uses_payload(&arm(&closure(statement))), "{statement}");
        }
        for body in ["f()", "f(\"g\")", "f(store \"g\" into p)", "L::g", "run(fn(g: Str) -> Void { delete \"g\" from p })", "run(fn() -> Void { for f in [\"g\"] { } })"] {
            assert!(!uses_payload(&arm(body)), "{body}");
        }
    }

    #[test]
    fn a_copy_of_a_scope_does_not_see_what_the_other_binds() {
        let name = |i: usize| format!("n{i}");
        let one: Names<usize> = (0..100).map(|i| (name(i), i)).collect();
        let mut other = one.clone();
        for i in 0..100 {
            if i % 3 == 0 {
                assert_eq!(other.remove(&name(i)).as_deref(), Some(&i));
            } else {
                assert_eq!(other.insert(name(i), i + 1000).as_deref(), Some(&i));
            }
        }
        assert_eq!(other.remove("n0"), None);
        for i in 0..100 {
            assert_eq!(one.get(&name(i)), Some(&i));
            assert_eq!(other.get(&name(i)).copied(), (i % 3 != 0).then_some(i + 1000));
        }
        assert_eq!((one.iter().count(), other.iter().count()), (100, 66));
        assert_ne!(one, other);
        assert_eq!(other.written().len(), 66);
    }

    #[test]
    fn two_copies_of_a_scope_are_compared_by_what_was_bound_since() {
        let around: Names<i32> = (0..50).map(|i| (format!("n{i}"), i)).collect();
        assert_eq!(around.unlike(&around.clone()), Vec::<&str>::new());
        let (mut one, mut other) = (around.clone(), around.clone());
        one.insert("a", 1);
        one.insert("n7", 1);
        other.insert("b", 1);
        other.insert("c", 1);
        other.remove("n9");
        for (a, b) in [(&one, &other), (&other, &one)] {
            let unlike = a.unlike(b);
            assert!(["a", "b", "c", "n7", "n9"].iter().all(|name| unlike.contains(name)), "{unlike:?}");
            assert!(unlike.len() < 20, "{unlike:?}");
        }
        assert_eq!(Names::from([("x", 1)]).unlike(&Names::from([("y", 1)])), ["x", "y"]);
    }

    #[test]
    fn a_second_name_can_be_told_from_a_first() {
        let second = second_name("note", 12);
        assert_ne!(second, "note");
        assert_eq!((first_name(&second), first_name("note")), ("note", "note"));
        assert_eq!(Names::from([(second.as_str(), 1), ("note", 2)]).written(), HashMap::from([("note".to_string(), 2)]));
        assert_eq!(with_first_names(&format!("'{second}' is not '{second}'s 12")), "'note' is not 'note's 12");
    }

    #[test]
    fn a_functions_body_sees_only_its_parameters() {
        assert_eq!(in_function(&params(&["a", "b"]), [1, 2]), Names::from([("a", 1), ("b", 2)]));
    }

    #[test]
    fn a_closures_parameters_hide_its_own_name_which_hides_what_it_captured() {
        let around = Names::from([("a", 0), ("own", 0), ("kept", 0)]);
        let inside = in_closure(&around, Some(("own", 1)), &params(&["a"]), [2]);
        assert_eq!(inside, Names::from([("a", 2), ("own", 1), ("kept", 0)]));
        assert_eq!(in_closure(&around, Some(("own", 1)), &params(&["own"]), [2]).get("own"), Some(&2));
    }

    #[test]
    fn a_pattern_binds_only_what_the_variant_carries() {
        let around = Names::from([("x", 0)]);
        assert_eq!(in_arm(&around, &arm(Some("x")), Some(1)).get("x"), Some(&1));
        assert_eq!(in_arm(&around, &arm(Some("x")), None).get("x"), Some(&0));
        assert_eq!(in_arm(&around, &arm(None), Some(1)), around);
    }

    #[test]
    fn a_call_goes_to_the_closure_a_name_holds_and_else_to_the_function() {
        let functions = HashMap::from([("f".to_string(), 1)]);
        assert_eq!(callee("f", Held::Closure('c'), &functions), Callee::Closure('c'));
        assert_eq!(callee("f", Held::<char>::NoClosure, &functions), Callee::Function(&1));
        assert_eq!(callee("f", Held::PerhapsClosure('c'), &functions), Callee::Either('c', &1));
        assert_eq!(callee("g", Held::PerhapsClosure('c'), &functions), Callee::Closure('c'));
        assert_eq!(callee("g", Held::<char>::NoClosure, &functions), Callee::Nothing);
    }
}
