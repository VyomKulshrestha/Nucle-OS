//! Simulation backend for NucleScript programs.

use crate::ast::*;
use crate::effects::{function_table, FunctionTable};
use crate::middle::{lower_pipeline, lower_program, query_to_mir_search, redundancy_written, MirOp};
use crate::names::{self, first_name, Callee, Names, MAX_CALL_DEPTH};
use crate::stored_name::stored_name;
use crate::typeck::TypeReport;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub struct SimulationPlan {
    pub steps: Vec<SimulationStep>,
    pub optimiser_notes: Vec<String>,
    pub type_report: TypeReport,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SimulationStep {
    Pool {
        name: String,
        profile: String,
        redundancy: usize,
    },
    ProbabilisticBinding {
        name: String,
        state: String,
        error_rate_percent: f64,
        effect: String,
    },
    Store {
        file: String,
        pool: String,
        redundancy: usize,
        coverage: usize,
        profile: String,
        hardware_free: bool,
    },
    Retrieve {
        pool: String,
        query: String,
    },
    Delete {
        file: String,
        pool: String,
        hardware_free: bool,
    },
}

/// What a run of `program` does, in the order it does it, without a file
/// system or hardware: every pool, simulated pool, store, retrieve and delete,
/// wherever in the program it is written.
pub fn compile_simulation(program: Program, type_report: TypeReport) -> SimulationPlan {
    let mir = lower_program(&program);
    let mut simulated = mir.ops.into_iter().filter(|op| matches!(op, MirOp::ProbabilisticBind { .. })).peekable();
    let functions = function_table(&program);
    let mut planner = Planner {
        functions: &functions,
        pools: program.declarations.iter().filter_map(|decl| if let Declaration::Pool(pool) = decl { Some((pool.name.as_str(), pool)) } else { None }).collect(),
        steps: Vec::new(),
        notes: Vec::new(),
        calls: Vec::new(),
        followed: 0,
        depth: 0,
        unsure: false,
        files: Some(BTreeMap::new()),
    };
    let mut scope = Names::new();
    for declaration in &program.declarations {
        if let Declaration::Pool(pool) = declaration {
            planner.steps.push(SimulationStep::Pool { name: pool.name.clone(), profile: pool.profile.to_string(), redundancy: pool.redundancy });
        }
        planner.declaration(declaration, &mut scope);
        let Declaration::Let(binding) = declaration else { continue };
        if let Some(MirOp::ProbabilisticBind { name, state, error_rate_percent, effect }) =
            simulated.next_if(|op| matches!(op, MirOp::ProbabilisticBind { name, .. } if *name == binding.name))
        {
            planner.steps.push(SimulationStep::ProbabilisticBinding { name, state: state.to_string(), error_rate_percent, effect: effect.to_string() });
        }
    }

    let mut optimiser_notes = planner.notes;
    // Those about stores are the planner's, which finds them everywhere.
    optimiser_notes.extend(mir.notes.into_iter().filter(|note| !note.starts_with("optimiser raised")));
    SimulationPlan { steps: planner.steps, optimiser_notes, type_report }
}

/// How many calls a plan follows. A run makes no more than it can, but arms
/// that may or may not run can multiply the ways through a program.
const MAX_CALLS_FOLLOWED: usize = 20_000;

/// How deep the expressions and bodies around a call can be, one in another,
/// for a plan to follow it. A run has the stack for all the calls it allows
/// (`codegen::RUN_STACK`); a plan is made on the caller's, in a browser too.
const MAX_DEPTH_FOLLOWED: usize = 400;

/// Follows the program from the top, the way the interpreter runs it, and
/// notes each operation it comes to instead of doing it.
///
/// It keeps what every name holds as far as that is known without a file
/// system: files, pools, closures and enum values are, and whether a store or
/// a delete worked is not. A `match` on something unknown shows every arm, so
/// a plan has all that can run, in the order it would; where nothing is
/// unknown it is exactly what runs, if every store and delete works.
/// Scopes and what a call reaches are the interpreter's own rules (`names`).
struct Planner<'p> {
    functions: &'p FunctionTable,
    pools: HashMap<&'p str, &'p PoolDecl>,
    steps: Vec<SimulationStep>,
    notes: Vec<String>,
    /// The calls being followed, outermost first, by callee and what is known
    /// of the arguments.
    calls: Vec<(&'p str, Vec<String>)>,
    followed: usize,
    /// The expressions around the one at hand, across calls.
    depth: usize,
    /// Inside an arm that may not be the one that runs.
    unsure: bool,
    /// The files stored so far, as `(pool, name)`, for loops over them. `None`
    /// once that hangs on something unknown.
    files: Option<BTreeMap<(String, String), InPool>>,
}

/// Whether a file is really in its pool, and whether it is there as a simulated
/// one (see `simulated`).
#[derive(Default, Clone, Copy)]
struct InPool {
    real: bool,
    simulated: bool,
}

/// What a name holds.
#[derive(Clone)]
enum Held<'p> {
    /// A file on disk, or any string.
    Text(String),
    /// A file in a pool, by the name it has there, and whether a simulated
    /// store gave it.
    Stored(String, bool),
    Pool(&'p PoolDecl),
    Closure(Rc<Literal<'p>>),
    Variant(&'p str, Option<Rc<Held<'p>>>),
    /// The `Result` of an operation: this if it works.
    Attempt(Rc<Held<'p>>),
    Unknown,
}

impl Held<'_> {
    /// What is known of it, to tell whether two calls are the same.
    fn key(&self) -> String {
        match self {
            Held::Text(path) => format!("{path:?}"),
            Held::Stored(name, simulated) => format!("stored {name:?} {simulated}"),
            Held::Pool(pool) => format!("pool {}", pool.name),
            Held::Closure(closure) => format!("{:p}", closure.body),
            Held::Variant(variant, None) => variant.to_string(),
            Held::Variant(variant, Some(payload)) => format!("{variant}({})", payload.key()),
            Held::Attempt(held) => format!("{}?", held.key()),
            Held::Unknown => "?".to_string(),
        }
    }
}

struct Literal<'p> {
    own: Option<&'p str>,
    params: &'p [FnParam],
    return_type: &'p TypeExpr,
    body: &'p [Declaration],
    scope: Names<Held<'p>>,
}

impl<'p> Planner<'p> {
    /// What the last `let` of `body` holds.
    fn block(&mut self, body: &'p [Declaration], scope: &mut Names<Held<'p>>) -> Held<'p> {
        let mut last = Held::Unknown;
        for decl in body {
            if let Some(held) = self.declaration(decl, scope) {
                last = held;
            }
        }
        last
    }

    fn declaration(&mut self, decl: &'p Declaration, scope: &mut Names<Held<'p>>) -> Option<Held<'p>> {
        match decl {
            Declaration::Let(binding) => {
                let own = Some(binding.name.as_str());
                let held = match &binding.expr {
                    Expr::Closure { params, return_type, body, .. } => literal(own, params, return_type, body, scope),
                    expr => self.expr(expr, scope),
                };
                scope.insert(&binding.name, held.clone());
                return Some(held);
            }
            Declaration::Operation(Operation::Store(op)) => {
                self.store(op, scope);
            }
            Declaration::Operation(Operation::Delete(op)) => self.delete(op, scope),
            Declaration::Operation(Operation::Retrieve(op)) => self.retrieve(op, scope),
            Declaration::Pipeline(pipeline) => {
                let ops = lower_pipeline(pipeline, |name| self.pool(name, scope).cloned());
                for op in ops {
                    // Reading back what it just stored is no step of its own.
                    if let MirOp::Store { file, pool, redundancy, coverage, profile, .. } = op {
                        self.stored(&Held::Text(file), &pool, profile, redundancy, coverage, false);
                    }
                }
            }
            Declaration::For(for_decl) => {
                let pool = self.pool(for_decl.files_of.as_deref().unwrap_or_default(), scope).map(|pool| pool.name.clone());
                if let (Some(pool), Some(files)) = (&pool, &self.files) {
                    let names: Vec<String> = files.keys().filter(|(of, _)| of == pool).map(|(_, name)| name.clone()).collect();
                    for name in names {
                        self.block(&for_decl.body, &mut names::in_pass(scope, &for_decl.binding, Held::Stored(name, false)));
                    }
                } else {
                    // Once, for files that only the run knows.
                    let around = std::mem::replace(&mut self.unsure, true);
                    let each = Held::Stored(format!("(each file in {})", pool.unwrap_or_else(|| "the pool".to_string())), false);
                    self.block(&for_decl.body, &mut names::in_pass(scope, &for_decl.binding, each));
                    self.unsure = around;
                }
            }
            // An `if` is down to the branch it takes. The rest declare
            // something, or are worked out by the checker.
            Declaration::If(_)
            | Declaration::Operation(Operation::Assert(_) | Operation::Decode(_))
            | Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Function(_)
            | Declaration::Enum(_)
            | Declaration::Test(_) => {}
        }
        None
    }

    fn expr(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        self.depth += 1;
        let held = self.expr_here(expr, scope);
        self.depth -= 1;
        held
    }

    fn expr_here(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        match expr {
            Expr::StringLiteral(text) => Held::Text(text.clone()),
            Expr::Variable(name) => match scope.get(name) {
                Some(held) => held.clone(),
                None => self.pools.get(name.as_str()).map_or(Held::Unknown, |pool| Held::Pool(pool)),
            },
            Expr::StoreExpr(op) => Held::Attempt(Rc::new(self.store(op, scope))),
            Expr::DeleteExpr(op) => {
                self.delete(op, scope);
                Held::Attempt(Rc::new(Held::Unknown))
            }
            Expr::RetrieveExpr(op) => {
                self.retrieve(op, scope);
                Held::Unknown
            }
            Expr::Try(inner) => match self.expr(inner, scope) {
                Held::Attempt(held) | Held::Variant("Ok", Some(held)) => (*held).clone(),
                _ => Held::Unknown,
            },
            Expr::Ok(inner) => Held::Variant("Ok", Some(Rc::new(self.expr(inner, scope)))),
            Expr::Err(inner) => Held::Variant("Err", Some(Rc::new(self.expr(inner, scope)))),
            Expr::EnumConstruct { variant, payload, .. } => {
                let payload = payload.as_deref().map(|inner| Rc::new(self.expr(inner, scope)));
                Held::Variant(variant, payload)
            }
            Expr::Closure { params, return_type, body, .. } => literal(None, params, return_type, body, scope),
            Expr::Match { scrutinee, arms } => {
                let looked_at = self.expr(scrutinee, scope);
                self.arms(&looked_at, arms, scope)
            }
            Expr::FunctionCall { name, args, .. } => {
                let passed: Vec<Held> = args.iter().map(|arg| self.expr(arg, scope)).collect();
                self.call(name, passed, scope)
            }
            Expr::Chain { terms, .. } => {
                terms.iter().for_each(|term| {
                    self.expr(term, scope);
                });
                Held::Unknown
            }
            Expr::BinaryOp { left, right, .. } => {
                self.expr(left, scope);
                self.expr(right, scope);
                Held::Unknown
            }
            Expr::Not(inner) => {
                self.expr(inner, scope);
                Held::Unknown
            }
            // Pools that exist only while checking, and numbers.
            Expr::SimulatePool { .. } | Expr::SynthesizePool { .. } | Expr::SequencePool { .. } | Expr::Number(_) => Held::Unknown,
        }
    }

    /// The arm for a variant that is known, and otherwise every one, with
    /// what an operation gives if it works in the `Ok` one.
    fn arms(&mut self, looked_at: &Held<'p>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        if let Held::Variant(variant, payload) = looked_at {
            let arm = arms.iter().find(|arm| arm.variant.as_deref() == Some(variant)).or_else(|| arms.iter().find(|arm| arm.variant.is_none()));
            let Some(arm) = arm else { return Held::Unknown };
            let payload = payload.as_ref().map(|held| (**held).clone());
            return self.expr(&arm.body, &names::in_arm(scope, arm, payload));
        }
        let around = std::mem::replace(&mut self.unsure, true);
        let mut worked = Held::Unknown;
        for arm in arms {
            let ok = arm.variant.as_deref() == Some("Ok");
            let payload = match looked_at {
                Held::Attempt(held) if ok => (**held).clone(),
                _ => Held::Unknown,
            };
            let held = self.expr(&arm.body, &names::in_arm(scope, arm, Some(payload)));
            if ok {
                worked = held;
            }
        }
        self.unsure = around;
        // What comes after goes by the arm for an operation that worked.
        if matches!(looked_at, Held::Attempt(_)) { worked } else { Held::Unknown }
    }

    fn call(&mut self, name: &'p str, passed: Vec<Held<'p>>, scope: &Names<Held<'p>>) -> Held<'p> {
        // What it protects, a file, is what it gives back.
        if name == "protect" {
            return passed.into_iter().next().unwrap_or(Held::Unknown);
        }
        let held = match scope.get(name) {
            Some(Held::Closure(closure)) => names::Held::Closure(closure),
            _ => names::Held::NoClosure,
        };
        let (body, returns, mut inside) = match names::callee(name, held, self.functions) {
            Callee::Closure(closure) | Callee::Either(closure, _) => {
                let itself = closure.own.map(|own| (own, Held::Closure(closure.clone())));
                (closure.body, closure.return_type, names::in_closure(&closure.scope, itself, closure.params, passed.iter().cloned()))
            }
            Callee::Function(func) => (&func.body[..], &func.return_type, names::in_function(&func.params, passed.iter().cloned())),
            Callee::Nothing => return Held::Unknown,
        };
        // One that comes to itself again, with the same arguments, from an arm
        // that may not run could do so for ever, and has been shown. One that
        // is sure to ends where a run does.
        let call = (name, passed.iter().map(Held::key).collect());
        if (self.unsure && self.calls.contains(&call)) || self.calls.len() >= MAX_CALL_DEPTH {
            return Held::Unknown;
        }
        let limit = if self.followed >= MAX_CALLS_FOLLOWED {
            Some(format!("the plan leaves out what comes after {MAX_CALLS_FOLLOWED} calls"))
        } else if self.depth > MAX_DEPTH_FOLLOWED {
            Some(format!("the plan leaves out calls from more than {MAX_DEPTH_FOLLOWED} expressions deep"))
        } else {
            None
        };
        if let Some(note) = limit {
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
            return Held::Unknown;
        }
        self.followed += 1;
        self.calls.push(call);
        let last = self.block(body, &mut inside);
        self.calls.pop();
        // A function that returns a `Result` wraps what it ends on.
        match (returns, last) {
            (TypeExpr::Result(..), last @ (Held::Attempt(_) | Held::Variant("Ok" | "Err", _))) => last,
            (TypeExpr::Result(..), last) => Held::Attempt(Rc::new(last)),
            (_, last) => last,
        }
    }

    fn pool(&self, name: &str, scope: &Names<Held<'p>>) -> Option<&'p PoolDecl> {
        match scope.get(name) {
            Some(Held::Pool(pool)) => Some(pool),
            // Not known, or simulated and holding no files.
            Some(_) => None,
            None => self.pools.get(name).copied(),
        }
    }

    /// How a step names a file: by its path if that is known.
    fn file(&self, file: &FileArg, scope: &Names<Held<'p>>) -> Held<'p> {
        match file {
            FileArg::Quoted(path) => Held::Text(path.clone()),
            FileArg::Name(name) => match scope.get(name) {
                Some(held @ (Held::Text(_) | Held::Stored(..))) => held.clone(),
                _ => Held::Text(first_name(name).to_string()),
            },
        }
    }

    fn store(&mut self, op: &StoreOp, scope: &Names<Held<'p>>) -> Held<'p> {
        let file = self.file(&op.file, scope);
        let Some(pool) = self.pool(&op.pool, scope) else {
            // One the plan cannot tell goes by the name it has there.
            let asked = op.options.redundancy.unwrap_or(1);
            self.files = None;
            self.steps.push(SimulationStep::Store {
                file: file_name(&file),
                pool: first_name(&op.pool).to_string(),
                redundancy: asked,
                coverage: op.options.coverage.unwrap_or(asked),
                profile: "unknown".to_string(),
                hardware_free: op.simulate,
            });
            return Held::Unknown;
        };
        let asked = op.options.redundancy.unwrap_or(pool.redundancy);
        self.stored(&file, &pool.name, pool.profile, asked, op.options.coverage.unwrap_or(asked), op.simulate)
    }

    fn stored(&mut self, file: &Held<'p>, pool: &str, profile: Profile, asked: usize, coverage: usize, simulate: bool) -> Held<'p> {
        let redundancy = redundancy_written(profile, coverage, asked);
        if redundancy > asked {
            let note = format!("optimiser raised redundancy for '{}' from {asked}x to {redundancy}x under {profile}", file_name(file));
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
        }
        self.steps.push(SimulationStep::Store { file: file_name(file), pool: pool.to_string(), redundancy, coverage, profile: profile.to_string(), hardware_free: simulate });
        let name = kept_as(file);
        if self.unsure {
            self.files = None;
        } else if let Some(files) = &mut self.files {
            let file = files.entry((pool.to_string(), name.clone())).or_default();
            if simulate {
                file.simulated = true;
            } else {
                *file = InPool { real: true, simulated: false };
            }
        }
        Held::Stored(name, simulate)
    }

    fn delete(&mut self, op: &DeleteOp, scope: &Names<Held<'p>>) {
        let file = self.file(&op.file, scope);
        let pool = self.pool(&op.pool, scope).map_or_else(|| first_name(&op.pool).to_string(), |pool| pool.name.clone());
        self.steps.push(SimulationStep::Delete { file: file_name(&file), pool: pool.clone(), hardware_free: true });
        // One it does not find may be the end of a longer name, or fail.
        let key = (pool, kept_as(&file));
        let found = self.files.as_mut().and_then(|files| files.remove(&key));
        let Some(found) = found.filter(|_| !self.unsure) else {
            self.files = None;
            return;
        };
        // The file a simulated store gave leaves a real one where it is.
        if matches!(file, Held::Stored(_, true)) && found.simulated && found.real {
            if let Some(files) = &mut self.files {
                files.insert(key, InPool { real: true, simulated: false });
            }
        }
    }

    fn retrieve(&mut self, op: &RetrieveOp, scope: &Names<Held<'p>>) {
        let pool = self.pool(&op.pool, scope).map_or_else(|| first_name(&op.pool).to_string(), |pool| pool.name.clone());
        self.steps.push(SimulationStep::Retrieve { pool, query: query_to_mir_search(&op.query) });
    }
}

fn literal<'p>(own: Option<&'p str>, params: &'p [FnParam], return_type: &'p TypeExpr, body: &'p [Declaration], scope: &Names<Held<'p>>) -> Held<'p> {
    Held::Closure(Rc::new(Literal { own, params, return_type, body, scope: scope.clone() }))
}

/// How a step names a file: the path as it is written, or the name of a file
/// already in a pool.
fn file_name(file: &Held) -> String {
    match file {
        Held::Text(text) | Held::Stored(text, _) => text.clone(),
        _ => "an unknown file".to_string(),
    }
}

/// The name a pool gives it.
fn kept_as(file: &Held) -> String {
    match file {
        Held::Text(path) => stored_name(path),
        other => file_name(other),
    }
}

impl std::fmt::Display for SimulationPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.type_report.has_warnings() {
            writeln!(f, "NucleScript diagnostics:")?;
            writeln!(f, "{}", self.type_report)?;
        }
        if !self.optimiser_notes.is_empty() {
            writeln!(f, "Optimiser notes:")?;
            for note in &self.optimiser_notes {
                writeln!(f, "- {}", note)?;
            }
        }
        writeln!(f, "Simulation plan:")?;
        for step in &self.steps {
            writeln!(f, "- {}", step)?;
        }
        Ok(())
    }
}

impl std::fmt::Display for SimulationStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pool {
                name,
                profile,
                redundancy,
            } => write!(f, "pool {} profile={} redundancy={}x", name, profile, redundancy),
            Self::ProbabilisticBinding {
                name,
                state,
                error_rate_percent,
                effect,
            } => write!(
                f,
                "bind {} as Pool<{}> error={:.4}% effect={}",
                name, state, error_rate_percent, effect
            ),
            Self::Store {
                file,
                pool,
                redundancy,
                coverage,
                profile,
                hardware_free,
            } => write!(
                f,
                "store {} into {} redundancy={}x coverage={}x profile={} hardware_free={}",
                file, pool, redundancy, coverage, profile, hardware_free
            ),
            Self::Retrieve { pool, query } => write!(f, "retrieve from {} where {}", pool, query),
            Self::Delete {
                file,
                pool,
                hardware_free,
            } => write!(f, "delete {} from {} hardware_free={}", file, pool, hardware_free),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulation_backend_emits_probabilistic_steps() {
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
            ],
        };
        let plan = compile_simulation(program, TypeReport::default());
        assert_eq!(plan.steps.len(), 2);
        assert!(matches!(
            plan.steps[1],
            SimulationStep::ProbabilisticBinding { .. }
        ));
    }
}
