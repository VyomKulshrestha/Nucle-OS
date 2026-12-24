//! What the names in a `store` or `delete` hold when the program runs.
//!
//! The type checker settles what type each name has. Two mistakes need
//! more than the type, so this pass walks the checked program once more,
//! keeping the scope the interpreter will have at each point (both by the
//! rules in `names`):
//!
//! - **A file name that is no variable.** `store genmoe into hot`, where
//!   the variable is `genome`, stores the file called `genmoe`. Programs
//!   written for 1.0 name files that way on purpose, so it still does, with
//!   an `E-FILE-NAME-UNDECLARED` warning that quoting the name removes.
//! - **A store into or a delete from a pool that holds no files.** A pool
//!   that `simulate`, `synthesise`, `sequence` or `consensus_vote` gives back
//!   has the type of a real one, and exists only while checking. One declared
//!   in the body of a function or a closure does not exist when the program
//!   runs either, which only makes the program's own. Storing into one is an
//!   `E-STORE-POOL-SIMULATED` error and deleting from one an
//!   `E-DELETE-POOL-SIMULATED` error, and so is passing one to a function or
//!   closure that is certain to do it. "Certain" leaves out the arms of a
//!   `match` and loops over a pool's files, which may never run; those fail
//!   when they do.

use crate::ast::*;
use crate::names::{self, BuiltIn, Callee, Names};
use crate::typeck::{did_you_mean, in_uncalled_function, suggest_name, Diagnostic, DiagnosticLevel, TypeReport};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// How far a pool is followed through the functions it is passed to (see
/// `names::Followed`). What one further down does with it is only found when
/// the program runs.
const MAX_DEPTH_FOLLOWED: usize = 256;

/// Adds this pass's diagnostics for `program`, which has been checked and
/// has no `if` or list `for` left in it, to `report`.
pub fn check(program: &Program, report: &mut TypeReport) {
    let mut walk = Walk {
        functions: functions_in(&program.declarations),
        pools: HashSet::new(),
        outer_pools: Scope::new(),
        findings: Vec::new(),
        following: None,
        uncertain: false,
        followed: names::Followed::up_to(MAX_DEPTH_FOLLOWED),
        within: HashSet::new(),
        literals: 0,
        inside: false,
        in_body: false,
        uncalled: None,
    };
    let mut scope = Scope::new();
    walk.block(&program.declarations, &mut scope);
    for finding in walk.findings {
        match finding {
            Finding::NoSuchFile { span, message } => report.warning(span, "E-FILE-NAME-UNDECLARED", message),
            Finding::HoldsNoFiles { span, code, message, uncalled } => {
                let error = Diagnostic { level: DiagnosticLevel::Error, code: code.to_string(), message, span };
                report.diagnostics.extend(match uncalled {
                    Some(name) => in_uncalled_function(error, &name),
                    None => Some(error),
                });
            }
            Finding::PoolInABody { span, message } => report.warning(span, "E-POOL-NESTED", message),
        }
    }
}

fn functions_in(declarations: &[Declaration]) -> HashMap<String, &FunctionDecl> {
    declarations.iter().filter_map(|d| if let Declaration::Function(f) = d { Some((f.name.clone(), f)) } else { None }).collect()
}

/// What is known of a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PoolKind {
    Declared,
    /// Exists only while checking.
    Simulated,
    /// Declared in the body of a function or a closure.
    InABody,
    /// Simulated, and handed to the function being followed by its caller,
    /// who is the one to tell.
    Passed,
    /// A parameter, seen from inside a function nobody has called yet.
    Unknown,
}

impl PoolKind {
    fn holds_no_files(self) -> bool {
        matches!(self, PoolKind::Simulated | PoolKind::InABody | PoolKind::Passed)
    }

    /// Why it holds no files, after "is".
    fn why(self) -> &'static str {
        match self {
            PoolKind::InABody => "declared inside a function or a closure, where it does not exist when the program runs",
            _ => "a simulated, synthesized, sequenced or recovered pool, which holds no files",
        }
    }
}

/// What a name holds.
#[derive(Clone)]
enum Held<'p> {
    File,
    Pool(PoolKind),
    Closure(Rc<Literal<'p>>),
    /// A closure whose body is out of sight.
    UnseenClosure,
    /// Something no store or delete can use as a file, by its type.
    Other(String),
    /// A parameter that is a `Void`: a call can pass a file for it all the
    /// same, and that is what it names then.
    Void,
    /// What `retrieve` gives, or an enum value, for a name of another type. 1.0
    /// dropped such a name.
    Nothing,
    /// A `match` pattern's name, or a value this pass does not follow.
    Unknown,
}

/// A closure literal and the scope it captured.
struct Literal<'p> {
    /// Tells it from the others, to remember what calls to it do.
    id: usize,
    /// The name of the `let` it is written in.
    own: Option<&'p str>,
    params: &'p [FnParam],
    return_type: &'p TypeExpr,
    body: &'p [Declaration],
    scope: Scope<'p>,
}

type Scope<'p> = Names<Held<'p>>;

#[derive(PartialEq)]
enum Finding {
    NoSuchFile { span: Span, message: String },
    /// ...in the function `uncalled`, if it is in one nothing can call.
    HoldsNoFiles { span: Span, code: &'static str, message: String, uncalled: Option<String> },
    PoolInABody { span: Span, message: String },
}

/// What a call does with the pools passed to it.
#[derive(Clone, Copy)]
struct Followed {
    returns: PoolKind,
    uses: Uses,
}

/// What code is certain to do with a pool passed to it that holds no files.
#[derive(Clone, Copy, Default, PartialEq)]
struct Uses {
    stores: bool,
    deletes: bool,
}

struct Walk<'p> {
    functions: HashMap<String, &'p FunctionDecl>,
    pools: HashSet<String>,
    /// The program's own pools that a function's body can name, all of them
    /// simulated as far as it is concerned: it starts without the program's
    /// variables.
    outer_pools: Scope<'p>,
    findings: Vec<Finding>,
    /// Set while following a call into a body: only what the call's own
    /// pools lead to is of interest, since the body was walked by itself.
    following: Option<Uses>,
    /// The code at hand may never run.
    uncertain: bool,
    /// Calls already followed, by callee and the pools passed.
    followed: names::Followed<(String, Vec<Option<PoolKind>>), Followed>,
    /// Those being followed.
    within: HashSet<(String, Vec<Option<PoolKind>>)>,
    literals: usize,
    /// In a body or a `test`, whose names are not the program's.
    inside: bool,
    /// In the body of a function or closure, where a function that is
    /// declared cannot be called,
    in_body: bool,
    /// and in the body of one, its name.
    uncalled: Option<&'p str>,
}

impl<'p> Walk<'p> {
    /// Walks `body`, leaving what it binds in `scope`, and gives back what it
    /// does (`names::given_back`).
    fn block(&mut self, body: &'p [Declaration], scope: &mut Scope<'p>) -> Held<'p> {
        let given = names::given_back(body);
        let mut gives = Held::Unknown;
        for decl in body {
            match decl {
                Declaration::Pool(pool) if self.in_body => {
                    scope.insert(&pool.name, Held::Pool(PoolKind::InABody));
                    self.find(Finding::PoolInABody {
                        span: pool.span,
                        message: format!(
                            "pool '{}' is declared inside a function or a closure, where nothing can be stored in it: only the pools a program declares at its top level exist when it runs; declare it there, and pass it if need be",
                            pool.name
                        ),
                    });
                }
                Declaration::Pool(pool) => {
                    self.pools.insert(pool.name.clone());
                }
                Declaration::Let(binding) => {
                    let value = match &binding.expr {
                        Expr::Closure { params, return_type, body, .. } => self.closure(Some(&binding.name), params, return_type, body, scope),
                        expr => self.expr(expr, scope, binding.span),
                    };
                    let held = bound(&binding.annotation, value);
                    if let (Held::Pool(_), false) = (&held, self.inside) {
                        self.outer_pools.insert(&binding.name, Held::Pool(PoolKind::Simulated));
                    }
                    scope.insert(&binding.name, held.clone());
                    if names::gives_back(&given, decl) {
                        gives = held;
                    }
                }
                Declaration::Operation(Operation::Store(op)) => self.store(op, scope),
                Declaration::Operation(Operation::Delete(op)) => self.delete(op, scope),
                Declaration::Pipeline(pipeline) => {
                    for step in &pipeline.steps {
                        if let PipelineStep::Store { pool } = step {
                            self.target(pool, false, pipeline.span, scope);
                        }
                    }
                }
                Declaration::Function(f) => {
                    let inside = self.in_function(&f.params, anything(&f.params));
                    let outer = self.uncalled;
                    if self.in_body {
                        self.uncalled = Some(&f.name);
                    }
                    self.callable(&f.body, inside);
                    self.uncalled = outer;
                }
                Declaration::For(for_decl) => {
                    let mut inner = names::in_pass(scope, &for_decl.binding, Held::File);
                    let outer = std::mem::replace(&mut self.uncertain, true);
                    self.block(&for_decl.body, &mut inner);
                    self.uncertain = outer;
                }
                // Its own program, with everything declared before it.
                Declaration::Test(test) => {
                    let outer = (self.functions.clone(), std::mem::replace(&mut self.inside, true));
                    self.functions.extend(functions_in(&test.body));
                    self.block(&test.body, &mut scope.clone());
                    (self.functions, self.inside) = outer;
                }
                Declaration::Operation(Operation::Retrieve(_) | Operation::Assert(_) | Operation::Decode(_))
                | Declaration::Import(_)
                | Declaration::Strand(_)
                | Declaration::Sequence(_)
                | Declaration::If(_)
                | Declaration::Enum(_) => {}
            }
        }
        gives
    }

    /// The scope a function's body starts in.
    fn in_function(&self, params: &[FnParam], passed: Vec<Held<'p>>) -> Scope<'p> {
        let mut scope = self.outer_pools.clone();
        for (name, held) in names::in_function(params, passed).iter() {
            scope.insert(name, held.clone());
        }
        scope
    }

    /// A closure written in `scope`, `own` being the name a `let` gives it.
    fn closure(&mut self, own: Option<&'p str>, params: &'p [FnParam], return_type: &'p TypeExpr, body: &'p [Declaration], scope: &Scope<'p>) -> Held<'p> {
        if self.following.is_none() {
            let itself = own.map(|own| (own, Held::UnseenClosure));
            self.callable(body, names::in_closure(scope, itself, params, anything(params)));
        }
        self.literals += 1;
        Held::Closure(Rc::new(Literal {
            id: self.literals,
            own,
            params,
            return_type,
            body,
            scope: scope.clone(),
        }))
    }

    /// Walks the body of a function or closure by itself, in `scope`.
    fn callable(&mut self, body: &'p [Declaration], mut scope: Scope<'p>) {
        let outer = (std::mem::replace(&mut self.inside, true), std::mem::replace(&mut self.in_body, true), std::mem::take(&mut self.uncertain));
        self.block(body, &mut scope);
        (self.inside, self.in_body, self.uncertain) = outer;
    }

    /// What `expr` gives back, after looking at every operation in it.
    fn expr(&mut self, expr: &'p Expr, scope: &Scope<'p>, span: Span) -> Held<'p> {
        match expr {
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => Held::Pool(PoolKind::Simulated),
            Expr::Variable(name) => match scope.get(name) {
                Some(held) => held.clone(),
                None if self.pools.contains(name) => Held::Pool(PoolKind::Declared),
                None => Held::Unknown,
            },
            Expr::StringLiteral(_) => Held::File,
            Expr::Closure { params, return_type, body, .. } => self.closure(None, params, return_type, body, scope),
            Expr::FunctionCall { name, args, .. } => self.call(name, args, scope, span),
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee, scope, span);
                let outer = std::mem::replace(&mut self.uncertain, true);
                let mut held = Vec::new();
                for arm in arms {
                    let inner = names::in_arm(scope, arm, Some(Held::Unknown));
                    held.push(self.expr(&arm.body, &inner, span));
                }
                self.uncertain = outer;
                // A pool that holds no files whichever arm runs.
                let kinds: Vec<PoolKind> = held.iter().map(|h| if let Held::Pool(kind) = h { *kind } else { PoolKind::Unknown }).collect();
                match kinds.first() {
                    Some(first) if kinds.iter().all(|kind| kind.holds_no_files()) => Held::Pool(*first),
                    _ if !held.is_empty() && held.iter().all(|h| matches!(h, Held::Nothing)) => Held::Nothing,
                    _ => Held::Unknown,
                }
            }
            Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) | Expr::Not(inner) => {
                self.expr(inner, scope, span);
                Held::Unknown
            }
            Expr::EnumConstruct { payload, .. } => {
                if let Some(inner) = payload {
                    self.expr(inner, scope, span);
                }
                Held::Nothing
            }
            Expr::Chain { terms, .. } => {
                terms.iter().for_each(|term| {
                    self.expr(term, scope, span);
                });
                Held::Unknown
            }
            Expr::BinaryOp { left, right, .. } => {
                self.expr(left, scope, span);
                self.expr(right, scope, span);
                Held::Unknown
            }
            Expr::StoreExpr(op) => {
                self.store(op, scope);
                Held::Unknown
            }
            Expr::DeleteExpr(op) => {
                self.delete(op, scope);
                Held::Unknown
            }
            Expr::RetrieveExpr(_) => Held::Nothing,
            Expr::Number(_) => Held::Unknown,
        }
    }

    fn call(&mut self, name: &str, args: &'p [Expr], scope: &Scope<'p>, span: Span) -> Held<'p> {
        let passed: Vec<Held> = args.iter().map(|arg| self.expr(arg, scope, span)).collect();
        let kinds: Vec<Option<PoolKind>> = passed.iter().map(|held| if let Held::Pool(kind) = held { Some(*kind) } else { None }).collect();
        let held = match scope.get(name) {
            Some(Held::Closure(literal)) => names::Held::Closure(literal),
            // Perhaps a closure, but not one whose body can be followed.
            Some(Held::UnseenClosure | Held::Unknown) => return Held::Unknown,
            Some(Held::File | Held::Pool(_) | Held::Other(_) | Held::Void | Held::Nothing) | None => names::Held::NoClosure,
        };
        let (key, body, inner, return_type) = match names::callee(name, held, &self.functions) {
            Callee::Closure(literal) | Callee::Either(literal, _) => {
                let itself = literal.own.map(|own| (own, Held::Closure(literal.clone())));
                let inner = names::in_closure(&literal.scope, itself, literal.params, passed_as(literal.params, &kinds));
                (format!("#{}", literal.id), literal.body, inner, literal.return_type)
            }
            Callee::Function(f) => {
                let f: &'p FunctionDecl = f;
                (f.name.clone(), &f.body[..], self.in_function(&f.params, passed_as(&f.params, &kinds)), &f.return_type)
            }
            Callee::BuiltIn(BuiltIn::ConsensusVote) => return Held::Pool(PoolKind::Simulated),
            Callee::BuiltIn(BuiltIn::Protect) | Callee::Nothing => return Held::Unknown,
        };
        // Following a call is only worth it for the pools it is passed and
        // the pool it gives back.
        let passes = kinds.iter().flatten().any(|kind| kind.holds_no_files());
        if !passes && !matches!(return_type, TypeExpr::Pool(_)) {
            return Held::Unknown;
        }
        let followed = self.follow(key, body, inner, &kinds);
        let from_caller = kinds.contains(&Some(PoolKind::Passed));
        if followed.uses != Uses::default() && !self.uncertain {
            match &mut self.following {
                Some(uses) if from_caller => {
                    uses.stores |= followed.uses.stores;
                    uses.deletes |= followed.uses.deletes;
                }
                Some(_) => {}
                None => {
                    let simulated: Vec<String> = args
                        .iter()
                        .zip(&kinds)
                        .filter(|(_, kind)| kind.is_some_and(PoolKind::holds_no_files))
                        .map(|(arg, _)| if let Expr::Variable(name) = arg { format!("'{name}'") } else { "a pool made on the spot".to_string() })
                        .collect();
                    let kind = kinds.iter().flatten().find(|kind| kind.holds_no_files()).copied().unwrap_or(PoolKind::Simulated);
                    let (code, does) = if followed.uses.stores { ("E-STORE-POOL-SIMULATED", "stores into") } else { ("E-DELETE-POOL-SIMULATED", "deletes from") };
                    self.find(Finding::HoldsNoFiles {
                        span,
                        code,
                        message: format!(
                            "'{name}' {does} the pool it is given, and this call gives it {}, which is {}; pass a declared pool",
                            simulated.join(" and "),
                            kind.why()
                        ),
                        uncalled: self.uncalled.map(str::to_string),
                    });
                }
            }
        }
        match (return_type, followed.returns) {
            (TypeExpr::Pool(_), PoolKind::Passed) if !from_caller => Held::Pool(PoolKind::Simulated),
            (TypeExpr::Pool(_), kind) => Held::Pool(kind),
            _ => Held::Unknown,
        }
    }

    /// Follows a call into `body`, whose scope holds the pools it is passed.
    fn follow(&mut self, callee: String, body: &'p [Declaration], mut scope: Scope<'p>, kinds: &[Option<PoolKind>]) -> Followed {
        const NOTHING: Followed = Followed { returns: PoolKind::Unknown, uses: Uses { stores: false, deletes: false } };
        let key = (callee, kinds.to_vec());
        if let Some(known) = self.followed.known(&key) {
            return known;
        }
        // A call to itself adds nothing the first one does not.
        if self.within.contains(&key) {
            return NOTHING;
        }
        let Some(entered) = self.followed.enter(body) else { return NOTHING };
        self.within.insert(key.clone());
        let outer = (self.following.replace(Uses::default()), std::mem::take(&mut self.uncertain), std::mem::replace(&mut self.inside, true));
        let last = self.block(body, &mut scope);
        let uses = self.following.unwrap_or_default();
        (self.following, self.uncertain, self.inside) = outer;
        let followed = Followed { returns: if let Held::Pool(kind) = last { kind } else { PoolKind::Unknown }, uses };
        self.within.remove(&key);
        self.followed.leave(key, followed, entered);
        followed
    }

    fn store(&mut self, op: &StoreOp, scope: &Scope<'p>) {
        self.file(&op.file, op.span, scope);
        self.target(&op.pool, false, op.span, scope);
    }

    fn delete(&mut self, op: &DeleteOp, scope: &Scope<'p>) {
        self.file(&op.file, op.span, scope);
        self.target(&op.pool, true, op.span, scope);
    }

    /// The pool a store goes into, or a delete takes from.
    fn target(&mut self, pool: &str, deletes: bool, span: Span, scope: &Scope<'p>) {
        match (scope.get(pool), &mut self.following) {
            (Some(Held::Pool(PoolKind::Passed)), Some(uses)) if !self.uncertain => {
                uses.stores |= !deletes;
                uses.deletes |= deletes;
            }
            (Some(Held::Pool(kind @ (PoolKind::Simulated | PoolKind::InABody))), None) => self.find(Finding::HoldsNoFiles {
                span,
                code: if deletes { "E-DELETE-POOL-SIMULATED" } else { "E-STORE-POOL-SIMULATED" },
                message: if deletes {
                    format!("'{pool}', which this deletes from, is {}; delete from a declared pool", kind.why())
                } else {
                    format!("store target '{pool}' is {}; store into a declared pool", kind.why())
                },
                uncalled: self.uncalled.map(str::to_string),
            }),
            _ => {}
        }
    }

    fn file(&mut self, file: &FileArg, span: Span, scope: &Scope<'p>) {
        let FileArg::Name(name) = file else { return };
        let why = match scope.get(name) {
            Some(Held::File | Held::Unknown) => return,
            Some(Held::Void) => {
                let message = format!("'{name}' is a Void, so this means the file that a call passes for it, and the file called \"{name}\" if it passes none; give the parameter the type File");
                return self.find(Finding::NoSuchFile { span, message });
            }
            Some(Held::Nothing) => format!("'{name}' holds nothing"),
            Some(Held::Other(ty)) => format!("'{name}' is a {ty}, not a file"),
            Some(Held::Pool(_)) => format!("'{name}' is a pool, not a file"),
            Some(Held::Closure(_) | Held::UnseenClosure) => format!("'{name}' is a closure, not a file"),
            None => {
                let mut files: Vec<String> = scope.iter().filter(|(_, held)| matches!(held, Held::File)).map(|(name, _)| name.to_string()).collect();
                files.sort_unstable();
                format!("there is no variable '{name}' here{}", did_you_mean(suggest_name(name, &files)))
            }
        };
        self.find(Finding::NoSuchFile { span, message: format!("{why}, so this means the file called \"{name}\"; quote the name if that is the one you mean") });
    }

    /// Records a finding once: a loop over a list leaves a copy of its body
    /// for each item. A body followed from a call was walked by itself.
    fn find(&mut self, finding: Finding) {
        if self.following.is_none() && !self.findings.contains(&finding) {
            self.findings.push(finding);
        }
    }
}

/// What parameters hold in a body nobody has called: anything of their type.
fn anything<'p>(params: &[FnParam]) -> Vec<Held<'p>> {
    params.iter().map(|param| passed(&param.ty, Held::Unknown)).collect()
}

/// What parameters hold in a body called with these pools.
fn passed_as<'p>(params: &[FnParam], kinds: &[Option<PoolKind>]) -> Vec<Held<'p>> {
    let held = |kind: &Option<PoolKind>| match kind {
        Some(kind) if kind.holds_no_files() => Held::Pool(PoolKind::Passed),
        Some(kind) => Held::Pool(*kind),
        None => Held::Unknown,
    };
    params.iter().zip(kinds).map(|(param, kind)| passed(&param.ty, held(kind))).collect()
}

fn passed<'p>(ty: &TypeExpr, value: Held<'p>) -> Held<'p> {
    if *ty == TypeExpr::Void { Held::Void } else { bound(ty, value) }
}

/// What a name of type `ty` holds once bound to `value`.
fn bound<'p>(ty: &TypeExpr, value: Held<'p>) -> Held<'p> {
    match (ty, value) {
        (TypeExpr::File | TypeExpr::DnaFile | TypeExpr::Str, Held::Nothing) => Held::Nothing,
        (TypeExpr::File | TypeExpr::DnaFile | TypeExpr::Str, _) => Held::File,
        (TypeExpr::Pool(_), Held::Pool(kind)) => Held::Pool(kind),
        (TypeExpr::Pool(_), _) => Held::Pool(PoolKind::Unknown),
        (TypeExpr::Fn(..), closure @ Held::Closure(_)) => closure,
        (TypeExpr::Fn(..), _) => Held::UnseenClosure,
        (ty, _) => Held::Other(crate::docgen::render_type(ty)),
    }
}
