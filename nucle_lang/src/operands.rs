//! What the names in a `store` or `delete` hold when the program runs.
//!
//! The type checker settles what type each name has. Two mistakes need
//! more than the type, so this pass walks the checked program once more,
//! keeping the scope the interpreter will have at each point:
//!
//! - **A file name that is no variable.** `store genmoe into hot`, where
//!   the variable is `genome`, stores the file called `genmoe`. Programs
//!   written for 1.0 name files that way on purpose, so it still does, with
//!   an `E-FILE-NAME-UNDECLARED` warning that quoting the name removes.
//! - **A store into a pool that holds no files.** A pool that `simulate`,
//!   `synthesise`, `sequence` or `consensus_vote` gives back has the type
//!   of a real one, and exists only while checking. Storing into one is an
//!   `E-STORE-POOL-SIMULATED` error, and so is passing one to a function or
//!   closure that is certain to store into it. "Certain" leaves out the
//!   arms of a `match` and loops over a pool's files, which may never run;
//!   those fail when they do.

use crate::ast::*;
use crate::typeck::{did_you_mean, suggest_name, TypeReport};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Adds this pass's diagnostics for `program`, which has been checked and
/// has no `if` or list `for` left in it, to `report`.
pub fn check(program: &Program, report: &mut TypeReport) {
    let mut walk = Walk { functions: functions_in(&program.declarations), ..Walk::default() };
    let mut scope = Scope::new();
    walk.block(&program.declarations, &mut scope);
    for finding in walk.findings {
        match finding {
            Finding::NoSuchFile { span, message } => report.warning(span, "E-FILE-NAME-UNDECLARED", message),
            Finding::HoldsNoFiles { span, message } => report.error(span, "E-STORE-POOL-SIMULATED", message),
        }
    }
}

fn functions_in(declarations: &[Declaration]) -> HashMap<String, Rc<FunctionDecl>> {
    declarations.iter().filter_map(|d| if let Declaration::Function(f) = d { Some((f.name.clone(), Rc::new(f.clone()))) } else { None }).collect()
}

/// What is known of a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PoolKind {
    Declared,
    /// Exists only while checking.
    Simulated,
    /// Simulated, and handed to the function being followed by its caller,
    /// who is the one to tell.
    Passed,
    /// A parameter, seen from inside a function nobody has called yet.
    Unknown,
}

impl PoolKind {
    fn holds_no_files(self) -> bool {
        matches!(self, PoolKind::Simulated | PoolKind::Passed)
    }
}

/// What a name holds.
#[derive(Clone)]
enum Held {
    File,
    Pool(PoolKind),
    Closure(Rc<Literal>),
    /// Something no store or delete can use as a file, by its type.
    Other(String),
    /// A `match` pattern's name, or a value this pass does not follow.
    Unknown,
}

/// A closure literal and the scope it captured.
struct Literal {
    /// Tells it from the others, to remember what calls to it do.
    id: usize,
    params: Vec<FnParam>,
    return_type: TypeExpr,
    body: Vec<Declaration>,
    scope: Scope,
}

type Scope = HashMap<String, Held>;

#[derive(PartialEq)]
enum Finding {
    NoSuchFile { span: Span, message: String },
    HoldsNoFiles { span: Span, message: String },
}

/// What a call does with the pools passed to it.
#[derive(Clone, Copy)]
struct Followed {
    returns: PoolKind,
    /// It stores into one that holds no files.
    stores: bool,
}

#[derive(Default)]
struct Walk {
    functions: HashMap<String, Rc<FunctionDecl>>,
    pools: HashSet<String>,
    /// The top-level pools a function's body can name, all of them simulated
    /// as far as it is concerned: it starts without the program's variables.
    outer_pools: Scope,
    findings: Vec<Finding>,
    /// Set while following a call into a body: only what the call's own
    /// pools lead to is of interest, since the body was walked by itself.
    following: Option<bool>,
    /// The code at hand may never run.
    uncertain: bool,
    /// Calls already followed, by callee and the pools passed; `None` while
    /// one is in progress.
    followed: HashMap<(String, Vec<Option<PoolKind>>), Option<Followed>>,
    literals: usize,
    in_function: bool,
}

impl Walk {
    /// Walks `body`, leaving what it binds in `scope`; gives back what its
    /// last `let` holds.
    fn block(&mut self, body: &[Declaration], scope: &mut Scope) -> Held {
        let mut last = Held::Unknown;
        for decl in body {
            match decl {
                Declaration::Pool(pool) => {
                    self.pools.insert(pool.name.clone());
                }
                Declaration::Let(binding) => {
                    let value = self.expr(&binding.expr, scope, binding.span);
                    last = bound(&binding.annotation, value);
                    if let (Held::Pool(_), false) = (&last, self.in_function) {
                        self.outer_pools.insert(binding.name.clone(), Held::Pool(PoolKind::Simulated));
                    }
                    scope.insert(binding.name.clone(), last.clone());
                }
                Declaration::Operation(Operation::Store(op)) => self.store(op, scope),
                Declaration::Operation(Operation::Delete(op)) => self.file(&op.file, op.span, scope),
                Declaration::Pipeline(pipeline) => {
                    for step in &pipeline.steps {
                        if let PipelineStep::Store { pool } = step {
                            self.target(pool, pipeline.span, scope);
                        }
                    }
                }
                Declaration::Function(f) => self.callable(&f.params, &f.body, self.outer_pools.clone()),
                Declaration::For(for_decl) => {
                    let mut inner = scope.clone();
                    inner.insert(for_decl.binding.clone(), Held::File);
                    let outer = std::mem::replace(&mut self.uncertain, true);
                    self.block(&for_decl.body, &mut inner);
                    self.uncertain = outer;
                }
                // Its own program, with everything declared before it.
                Declaration::Test(test) => {
                    let outer = (self.functions.clone(), self.outer_pools.clone());
                    self.functions.extend(functions_in(&test.body));
                    self.block(&test.body, &mut scope.clone());
                    (self.functions, self.outer_pools) = outer;
                }
                Declaration::Operation(Operation::Retrieve(_) | Operation::Assert(_) | Operation::Decode(_))
                | Declaration::Import(_)
                | Declaration::Strand(_)
                | Declaration::Sequence(_)
                | Declaration::If(_)
                | Declaration::Enum(_) => {}
            }
        }
        last
    }

    /// Walks the body of a function or closure by itself, with parameters
    /// that could be anything of their type.
    fn callable(&mut self, params: &[FnParam], body: &[Declaration], mut scope: Scope) {
        scope.extend(params.iter().map(|p| (p.name.clone(), bound(&p.ty, Held::Unknown))));
        let outer = (std::mem::replace(&mut self.in_function, true), std::mem::take(&mut self.uncertain));
        self.block(body, &mut scope);
        (self.in_function, self.uncertain) = outer;
    }

    /// What `expr` gives back, after looking at every operation in it.
    fn expr(&mut self, expr: &Expr, scope: &Scope, span: Span) -> Held {
        match expr {
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } => Held::Pool(PoolKind::Simulated),
            Expr::Variable(name) => match scope.get(name) {
                Some(held) => held.clone(),
                None if self.pools.contains(name) => Held::Pool(PoolKind::Declared),
                None => Held::Unknown,
            },
            Expr::StringLiteral(_) => Held::File,
            Expr::Closure { params, return_type, body, .. } => {
                if self.following.is_none() {
                    self.callable(params, body, scope.clone());
                }
                self.literals += 1;
                Held::Closure(Rc::new(Literal { id: self.literals, params: params.clone(), return_type: return_type.clone(), body: body.clone(), scope: scope.clone() }))
            }
            Expr::FunctionCall { name, args, .. } => self.call(name, args, scope, span),
            Expr::Match { scrutinee, arms } => {
                self.expr(scrutinee, scope, span);
                let outer = std::mem::replace(&mut self.uncertain, true);
                let mut held = Vec::new();
                for arm in arms {
                    let mut inner = scope.clone();
                    if let Some(name) = &arm.binding {
                        inner.insert(name.clone(), Held::Unknown);
                    }
                    held.push(self.expr(&arm.body, &inner, span));
                }
                self.uncertain = outer;
                // A pool that holds no files whichever arm runs.
                let kinds: Vec<PoolKind> = held.iter().map(|h| if let Held::Pool(kind) = h { *kind } else { PoolKind::Unknown }).collect();
                match kinds.first() {
                    Some(first) if kinds.iter().all(|kind| kind.holds_no_files()) => Held::Pool(*first),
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
                self.file(&op.file, op.span, scope);
                Held::Unknown
            }
            Expr::RetrieveExpr(_) | Expr::Number(_) => Held::Unknown,
        }
    }

    fn call(&mut self, name: &str, args: &[Expr], scope: &Scope, span: Span) -> Held {
        let passed: Vec<Held> = args.iter().map(|arg| self.expr(arg, scope, span)).collect();
        let kinds: Vec<Option<PoolKind>> = passed.iter().map(|held| if let Held::Pool(kind) = held { Some(*kind) } else { None }).collect();
        let (key, params, body, inner, return_type) = match scope.get(name) {
            Some(Held::Closure(literal)) => (format!("#{}", literal.id), literal.params.clone(), literal.body.clone(), literal.scope.clone(), literal.return_type.clone()),
            Some(_) => return Held::Unknown,
            None => match self.functions.get(name).cloned() {
                Some(f) => (f.name.clone(), f.params.clone(), f.body.clone(), self.outer_pools.clone(), f.return_type.clone()),
                None if name == "consensus_vote" => return Held::Pool(PoolKind::Simulated),
                None => return Held::Unknown,
            },
        };
        // Following a call is only worth it for the pools it is passed and
        // the pool it gives back.
        let passes = kinds.iter().flatten().any(|kind| kind.holds_no_files());
        if !passes && !matches!(return_type, TypeExpr::Pool(_)) {
            return Held::Unknown;
        }
        let followed = self.follow(key, &params, &body, inner, &kinds);
        let from_caller = kinds.contains(&Some(PoolKind::Passed));
        if followed.stores && !self.uncertain {
            match &mut self.following {
                Some(stores) => *stores |= from_caller,
                None => {
                    let simulated: Vec<String> = args
                        .iter()
                        .zip(&kinds)
                        .filter(|(_, kind)| kind.is_some_and(PoolKind::holds_no_files))
                        .map(|(arg, _)| if let Expr::Variable(name) = arg { format!("'{name}'") } else { "a pool made on the spot".to_string() })
                        .collect();
                    self.find(Finding::HoldsNoFiles {
                        span,
                        message: format!(
                            "'{name}' stores into the pool it is given, and this call gives it {}, which is simulated, synthesized, sequenced or recovered and holds no files; pass a declared pool",
                            simulated.join(" and ")
                        ),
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

    /// Follows a call into `body` with the pools it is passed.
    fn follow(&mut self, callee: String, params: &[FnParam], body: &[Declaration], mut scope: Scope, kinds: &[Option<PoolKind>]) -> Followed {
        const NOTHING: Followed = Followed { returns: PoolKind::Unknown, stores: false };
        let key = (callee, kinds.to_vec());
        if let Some(known) = self.followed.get(&key) {
            // A call to itself adds nothing the first one does not.
            return known.unwrap_or(NOTHING);
        }
        self.followed.insert((key.0.clone(), key.1.clone()), None);
        for (param, kind) in params.iter().zip(kinds) {
            let held = match kind {
                Some(kind) if kind.holds_no_files() => Held::Pool(PoolKind::Passed),
                Some(kind) => Held::Pool(*kind),
                None => Held::Unknown,
            };
            scope.insert(param.name.clone(), bound(&param.ty, held));
        }
        let outer = (self.following.replace(false), std::mem::take(&mut self.uncertain), std::mem::replace(&mut self.in_function, true));
        let last = self.block(body, &mut scope);
        let stores = self.following == Some(true);
        (self.following, self.uncertain, self.in_function) = outer;
        let followed = Followed { returns: if let Held::Pool(kind) = last { kind } else { PoolKind::Unknown }, stores };
        self.followed.insert(key, Some(followed));
        followed
    }

    fn store(&mut self, op: &StoreOp, scope: &Scope) {
        self.file(&op.file, op.span, scope);
        self.target(&op.pool, op.span, scope);
    }

    fn target(&mut self, pool: &str, span: Span, scope: &Scope) {
        match (scope.get(pool), &mut self.following) {
            (Some(Held::Pool(PoolKind::Passed)), Some(stores)) if !self.uncertain => *stores = true,
            (Some(Held::Pool(PoolKind::Simulated)), None) => self.find(Finding::HoldsNoFiles {
                span,
                message: format!("store target '{pool}' is a simulated, synthesized, sequenced or recovered pool, which holds no files; store into a declared pool"),
            }),
            _ => {}
        }
    }

    fn file(&mut self, file: &FileArg, span: Span, scope: &Scope) {
        let FileArg::Name(name) = file else { return };
        let why = match scope.get(name) {
            Some(Held::File | Held::Unknown) => return,
            Some(Held::Other(ty)) => format!("'{name}' is a {ty}, not a file"),
            Some(Held::Pool(_)) => format!("'{name}' is a pool, not a file"),
            Some(Held::Closure(_)) => format!("'{name}' is a closure, not a file"),
            None => {
                let files: Vec<String> = scope.iter().filter(|(_, held)| matches!(held, Held::File)).map(|(name, _)| name.clone()).collect();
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

/// What a name of type `ty` holds once bound to `value`.
fn bound(ty: &TypeExpr, value: Held) -> Held {
    match (ty, value) {
        (TypeExpr::File | TypeExpr::DnaFile | TypeExpr::Str, _) => Held::File,
        (TypeExpr::Pool(_), Held::Pool(kind)) => Held::Pool(kind),
        (TypeExpr::Pool(_), _) => Held::Pool(PoolKind::Unknown),
        (TypeExpr::Fn(..), closure @ Held::Closure(_)) => closure,
        (TypeExpr::Fn(..), _) => Held::Other("closure".to_string()),
        (ty, _) => Held::Other(crate::docgen::render_type(ty)),
    }
}
