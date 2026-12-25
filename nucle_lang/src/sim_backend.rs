//! Simulation backend for NucleScript programs.

use crate::ast::*;
use crate::effects::{closure_type, effect_summary, Bound, EffectSet, EffectSummary, FunctionTable, ProgramEffects, Scope};
use crate::middle::{lower_pipeline, lower_program, query_to_mir_search, redundancy_written, MirOp};
use crate::names::{self, first_name, BuiltIn, Callee, Names, MAX_CALL_DEPTH};
use crate::recovery::MOST_READS_SIMULATED;
use crate::stored_name::{meant_in_pool, of_a_pool_not_read, stored_name};
use crate::tables::Tables;
use crate::typeck::TypeReport;
use crate::voids::{Role, Use, What};
use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq)]
pub struct SimulationPlan {
    pub steps: Vec<SimulationStep>,
    pub optimiser_notes: Vec<String>,
    pub type_report: TypeReport,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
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
        /// Reads of each strand: as many as the program says, and for a
        /// simulated store as many as it has copies if it does not.
        coverage: Option<usize>,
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
    /// A step that only one side of a `match` takes, on something that only the
    /// run knows.
    When {
        when: When,
        then: Box<SimulationStep>,
    },
}

/// What a step hangs on.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Whether the store or delete at `step` of the plan works.
    Operation { step: usize, operation: String, succeeds: bool },
    /// Whether a call gives back an `Ok`.
    Call { name: String, succeeds: bool },
    /// That a value is of this variant.
    Variant { name: String },
}

impl SimulationStep {
    /// The step itself, without what it hangs on.
    pub fn operation(&self) -> &SimulationStep {
        match self {
            SimulationStep::When { then, .. } => then.operation(),
            step => step,
        }
    }

    /// Everything it hangs on, outermost first.
    pub fn conditions(&self) -> Vec<&When> {
        let (mut conditions, mut step) = (Vec::new(), self);
        while let SimulationStep::When { when, then } = step {
            conditions.push(when);
            step = then;
        }
        conditions
    }
}

/// What a run of `program` does, in the order it does it, without a file
/// system or hardware: every pool, simulated pool, store, retrieve and delete,
/// wherever in the program it is written.
pub fn compile_simulation(program: Program, type_report: TypeReport) -> SimulationPlan {
    compile_simulation_on(program, type_report, None)
}

/// The same for a run on a pool that was read and has the files `held`,
/// `<pool>/<file>`, before it starts. Without one the plan is of a run that
/// starts with empty pools, and a note names each loop over the files of one.
pub fn compile_simulation_on(program: Program, type_report: TypeReport, held: Option<&[String]>) -> SimulationPlan {
    let mir = lower_program(&program);
    let tables = Tables::of(&program);
    let mut planner = Planner::of(&program, &tables);
    planner.read = held.is_some();
    let in_pools = held.unwrap_or_default().iter().filter_map(|file| file.split_once('/'));
    planner.files = Some(in_pools.map(|(pool, name)| ((pool.to_string(), name.to_string()), InPool { real: true, simulated: false })).collect());
    let mut simulated = mir.ops.into_iter().filter(|op| matches!(op, MirOp::ProbabilisticBind { .. })).peekable();
    let mut scope = Names::new();
    for (at, declaration) in program.declarations.iter().enumerate() {
        planner.at = at;
        let had_ended = planner.ended;
        if let Declaration::Pool(pool) = declaration {
            planner.step(SimulationStep::Pool { name: pool.name.clone(), profile: pool.profile.to_string(), redundancy: pool.redundancy });
        } else if had_ended {
            continue;
        }
        planner.declaration(declaration, &mut scope);
        planner.look_at_left_out();
        if planner.ended && !had_ended {
            planner.notes.push(format!("the run stops there, on line {}, so nothing after it is done", declaration.span().line));
        }
        let Declaration::Let(binding) = declaration else { continue };
        if let Some(MirOp::ProbabilisticBind { name, state, error_rate_percent, effect }) =
            simulated.next_if(|op| matches!(op, MirOp::ProbabilisticBind { name, .. } if *name == binding.name))
        {
            planner.step(SimulationStep::ProbabilisticBinding { name, state: state.to_string(), error_rate_percent, effect: effect.to_string() });
        }
    }

    let left_out: Vec<String> = planner.left_out.iter().map(|(why, may)| format!("{why}; what it leaves out {}", in_words(*may))).collect();
    let mut optimiser_notes = planner.notes;
    optimiser_notes.extend(left_out);
    // Those about stores are the planner's, which finds them everywhere.
    optimiser_notes.extend(mir.notes.into_iter().filter(|note| !note.starts_with("optimiser raised")));
    SimulationPlan { steps: planner.steps, optimiser_notes, type_report }
}

/// What each of the names `asked` about stands for where `program` uses it, in
/// each of the ways that a run can come to it; and how many declarations, steps
/// and calls that took to follow.
pub(crate) fn what_names_stand_for(program: &Program, asked: &[Use]) -> (Vec<(Use, What)>, usize) {
    let tables = Tables::of(program);
    let mut planner = Planner { asked, ..Planner::of(program, &tables) };
    let mut scope = Names::new();
    for (at, declaration) in program.declarations.iter().enumerate() {
        planner.at = at;
        planner.declaration(declaration, &mut scope);
    }
    let work = program.declarations.len() + planner.steps.len() + planner.followed;
    let mut named = planner.named;
    // Where the plan stops following calls, more can come to any of them.
    if !planner.left_out.is_empty() {
        let mut all: Vec<Use> = Vec::new();
        named.iter().for_each(|(of, _)| if !all.contains(of) { all.push(of.clone()) });
        named.extend(all.into_iter().map(|of| (of, What::Unknown)));
    }
    (named, work)
}

/// How many calls a plan follows. A run makes no more than it can, but arms
/// that may or may not run can multiply the ways through a program.
const MAX_CALLS_FOLLOWED: usize = 20_000;

/// How many steps a plan has when it stops following calls: a function can have
/// as many as the loops of a program write out, and be called as often.
const MAX_STEPS: usize = 250_000;

/// How many calls left out of one declaration a plan asks about one by one.
/// Beyond that they are taken for all that the declaration may do.
const MAX_LEFT_OUT_APART: usize = 256;

/// How deep the expressions and loops around a call can be, one in another and
/// over all the functions on the way, for a plan to follow it. A run has the
/// stack for all the calls it allows (`codegen::RUN_STACK`); a plan is made on
/// the caller's, 1 MB in a browser. `tests/nesting.rs` has it do with less.
const MAX_DEPTH_FOLLOWED: usize = 300;

/// How many of those a loop over files counts for, which takes more of the stack
/// than an expression does.
const DEPTH_OF_A_LOOP: usize = 2;

/// Follows the program from the top, the way the interpreter runs it, and
/// notes each operation it comes to instead of doing it.
///
/// It keeps what every name holds as far as that is known without a file
/// system: files, pools, closures and enum values are, and whether a store or
/// a delete worked is not. A `match` on something unknown shows every arm, with
/// what it hangs on, and what the arms give is kept for both sides. So a plan
/// has all that can run, in the order it would, and if every store and delete
/// works, the steps that hang on nothing else are exactly what runs.
/// Scopes and what a call reaches are the interpreter's own rules (`names`).
///
/// Where it does not follow a call, a note says so, and names what the checker
/// says that call may do (see [`Planner::leaves_out`]).
struct Planner<'p> {
    program: &'p Program,
    tables: &'p Tables,
    /// The number of the declaration at hand.
    at: usize,
    /// What the checker says each declaration may do, once that is asked for.
    explained: OnceCell<EffectSummary>,
    /// What it says of the functions, and of the closures asked about so far,
    /// which are kept so that no other takes the place of one.
    effects: OnceCell<ProgramEffects>,
    bound: HashMap<*const Literal<'p>, (Rc<Literal<'p>>, Rc<Bound>)>,
    /// Whether a body followed so far declares an enum. What its name means to
    /// a closure written there is not known here.
    own_enums: bool,
    /// Why the plan does not follow some calls, and what those may do.
    left_out: Vec<(String, EffectSet)>,
    /// Those of the declaration at hand, for which that is still to be asked.
    unseen: Vec<LeftOut<'p>>,
    functions: &'p FunctionTable,
    pools: HashMap<&'p str, &'p PoolDecl>,
    steps: Vec<SimulationStep>,
    notes: Vec<String>,
    /// Whether the pool the program is to run on was read, so that `files` has
    /// what it holds before.
    read: bool,
    /// Whether the run is known to have failed by here: what comes next in the
    /// function, or in the program, is not done (see [`Self::fails`]).
    ended: bool,
    /// The calls being followed, outermost first.
    calls: Vec<Call<'p>>,
    followed: usize,
    /// The expressions around the one at hand, across calls.
    depth: usize,
    /// Inside an arm that may not be the one that runs.
    unsure: bool,
    /// What the steps at hand hang on, outermost first.
    within: Vec<Side>,
    /// The calls of functions that can fail so far, to tell them apart.
    attempts: usize,
    /// The files stored so far, as `(pool, name)`, for loops over them. `None`
    /// once that hangs on something unknown.
    files: Option<BTreeMap<(String, String), InPool>>,
    /// The names that the program has used for files of its own.
    used: HashSet<(String, String)>,
    /// The names that are asked about, and what each stood for.
    asked: &'p [Use],
    named: Vec<(Use, What)>,
    /// The `let` whose value is being followed.
    binding: Span,
}

/// Whether a file is really in its pool, and whether it is there as a simulated
/// one (see `simulated`).
#[derive(Default, Clone, Copy)]
struct InPool {
    real: bool,
    simulated: bool,
}

/// Something that works or fails: the store or delete at a step of the plan, or
/// the call with this number of a function that returns a `Result`.
#[derive(Clone, PartialEq)]
enum Cause {
    Step(usize),
    Call(usize, String),
}

/// One side of what only the run knows.
#[derive(Clone, PartialEq)]
enum Side {
    Of(Cause, bool),
    Variant(String),
}

/// A value that is one thing if something worked, and another if not.
struct Choice<'p> {
    cause: Cause,
    worked: Held<'p>,
    failed: Held<'p>,
    size: usize,
}

/// How many values a choice can be between, choices in it included. What one
/// between more comes to is not kept.
const MAX_CHOICES: usize = 64;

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
    /// A `Result`, `Ok` or `Err`.
    Variant(&'p str, Option<Rc<Held<'p>>>),
    /// A value of an enum of the program's, which can call its variants `Ok`
    /// and `Err` too.
    Enum(&'p str, Option<Rc<Held<'p>>>),
    /// The `Result` of an operation: this if it works.
    Attempt(Cause, Rc<Held<'p>>),
    Either(Rc<Choice<'p>>),
    /// A pool that exists only while checking, or one in a body, by its profile:
    /// it holds no files.
    Simulated(PoolState),
    /// What a `Void` was given, or a value that has no use but as itself, where
    /// that names neither a file nor a pool of the program's: what it is, and of
    /// what profile if it is a simulated pool (see `Value::Idle`).
    Idle(&'static str, Option<PoolState>),
    /// Nothing a plan goes by, and no closure: what an `Err` says, or nothing at
    /// all.
    Other,
    /// Something the plan did not keep. If it is a closure, or has one in it,
    /// it is one of these.
    Lost(Rc<Vec<Held<'p>>>),
    /// Anything, a closure too.
    Unknown,
}

impl<'p> Held<'p> {
    fn either(cause: Cause, worked: Held<'p>, failed: Held<'p>) -> Held<'p> {
        let size = worked.size() + failed.size();
        if size > MAX_CHOICES {
            return Held::lost(&[worked, failed]);
        }
        if same(&worked, &failed) {
            return worked;
        }
        Held::Either(Rc::new(Choice { cause, worked, failed, size }))
    }

    /// One of `values`, without which.
    fn lost(values: &[Held<'p>]) -> Held<'p> {
        let (mut closures, mut seen) = (Vec::new(), HashSet::new());
        if values.iter().all(|held| held.closures(&mut closures, &mut seen)) { Held::Lost(Rc::new(closures)) } else { Held::Unknown }
    }

    /// Adds the closures it can be, or can have in it, to `found`. `false` if
    /// it can be any.
    fn closures(&self, found: &mut Vec<Held<'p>>, seen: &mut HashSet<*const Literal<'p>>) -> bool {
        match self {
            Held::Closure(closure) => {
                if seen.insert(Rc::as_ptr(closure)) {
                    found.push(self.clone());
                }
                true
            }
            Held::Variant(_, Some(held)) | Held::Enum(_, Some(held)) | Held::Attempt(_, held) => held.closures(found, seen),
            Held::Either(choice) => choice.worked.closures(found, seen) && choice.failed.closures(found, seen),
            Held::Lost(closures) => closures.iter().all(|held| held.closures(found, seen)),
            Held::Unknown => false,
            Held::Text(_) | Held::Stored(..) | Held::Pool(_) | Held::Variant(_, None) | Held::Enum(_, None) | Held::Simulated(_) | Held::Idle(..) | Held::Other => true,
        }
    }

    /// How many values it can be.
    fn size(&self) -> usize {
        match self {
            Held::Either(choice) => choice.size,
            Held::Variant(_, Some(held)) | Held::Enum(_, Some(held)) | Held::Attempt(_, held) => held.size(),
            _ => 1,
        }
    }

    /// What a `?` leaves of it: nothing of an `Err`, which ends the function.
    fn unwrapped(&self) -> Option<Held<'p>> {
        match self {
            Held::Attempt(_, held) | Held::Variant("Ok", Some(held)) => Some((**held).clone()),
            Held::Variant("Err", _) => None,
            Held::Either(choice) => match (choice.worked.unwrapped(), choice.failed.unwrapped()) {
                (Some(worked), Some(failed)) => Some(Held::either(choice.cause.clone(), worked, failed)),
                (worked, failed) => worked.or(failed),
            },
            Held::Lost(_) => Some(self.clone()),
            _ => Some(Held::Unknown),
        }
    }
}

/// Whether two values are the same as far as the plan knows them. What the
/// `Result` of an operation hangs on does not count: a function that tries
/// again with a new one each time could go on for ever.
///
/// Two closures are the same if their code is and all they have captured is.
/// Neither the name one goes by nor the place it is written says that: a
/// function gives a new one, with what it was passed, each time it is called.
fn same(one: &Held, other: &Held) -> bool {
    let mut left = vec![(one, other)];
    // Closures that hold closures can share those among them.
    let mut looked_at = HashSet::new();
    while let Some(pair) = left.pop() {
        let alike = match pair {
            (Held::Text(a), Held::Text(b)) => a == b,
            (Held::Stored(a, simulated), Held::Stored(b, other)) => a == b && simulated == other,
            (Held::Pool(a), Held::Pool(b)) => a.name == b.name,
            (Held::Closure(a), Held::Closure(b)) => {
                Rc::ptr_eq(a, b)
                    || !looked_at.insert((Rc::as_ptr(a), Rc::as_ptr(b)))
                    || a.same_code(b)
                        && a.scope.unlike(&b.scope).into_iter().all(|name| match (a.scope.get(name), b.scope.get(name)) {
                            (Some(a), Some(b)) => {
                                left.push((a, b));
                                true
                            }
                            (a, b) => a.is_none() && b.is_none(),
                        })
            }
            (Held::Variant(a, None), Held::Variant(b, None)) | (Held::Enum(a, None), Held::Enum(b, None)) => a == b,
            (Held::Variant(a, Some(with)), Held::Variant(b, Some(other))) | (Held::Enum(a, Some(with)), Held::Enum(b, Some(other))) => {
                left.push((with, other));
                a == b
            }
            (Held::Attempt(_, a), Held::Attempt(_, b)) => {
                left.push((a, b));
                true
            }
            (Held::Either(a), Held::Either(b)) => {
                left.extend([(&a.worked, &b.worked), (&a.failed, &b.failed)]);
                true
            }
            (Held::Lost(a), Held::Lost(b)) => {
                left.extend(a.iter().zip(b.iter()));
                a.len() == b.len()
            }
            (Held::Simulated(a), Held::Simulated(b)) => a == b,
            (Held::Idle(a, of), Held::Idle(b, other)) => a == b && of == other,
            (Held::Other, Held::Other) | (Held::Unknown, Held::Unknown) => true,
            _ => false,
        };
        if !alike {
            return false;
        }
    }
    true
}

/// The body that a call runs.
struct Called<'p> {
    body: &'p [Declaration],
    returns: &'p TypeExpr,
    /// What the names in it hold when it starts.
    inside: Names<Held<'p>>,
}

/// A call the plan is following: of what, and with which arguments.
struct Call<'p> {
    of: Body<'p>,
    passed: Vec<Held<'p>>,
}

enum Body<'p> {
    /// The program has one function of a name.
    Function(&'p str),
    Closure(Rc<Literal<'p>>),
}

/// What a call the plan does not follow is of.
enum Callable<'p> {
    Function(&'p str),
    OneOf(Rc<Vec<Held<'p>>>),
}

/// A call the plan does not follow.
struct LeftOut<'p> {
    /// Where `Planner::left_out` says why.
    why: usize,
    /// Of what, and with which closures: `None` where that is not known, and
    /// `None` in the place of an argument that is no closure.
    call: Option<(Callable<'p>, Vec<Option<Held<'p>>>)>,
}

impl LeftOut<'_> {
    /// Whether `other` does nothing that this may not do.
    fn covers(&self, other: &Self) -> bool {
        let all = |one: &[Held], other: &[Held]| one.len() == other.len() && one.iter().zip(other).all(|(one, other)| same(one, other));
        let closure = |(one, other): (&Option<Held>, &Option<Held>)| match (one, other) {
            (Some(one), Some(other)) => same(one, other),
            (None, None) => true,
            _ => false,
        };
        self.why == other.why
            && match (&self.call, &other.call) {
                (None, _) => true,
                (Some(_), None) => false,
                (Some((of, passed)), Some((other_of, other_passed))) => {
                    let same_body = match (of, other_of) {
                        (Callable::Function(one), Callable::Function(other)) => one == other,
                        (Callable::OneOf(one), Callable::OneOf(other)) => all(one, other),
                        _ => false,
                    };
                    same_body && passed.len() == other_passed.len() && passed.iter().zip(other_passed).all(closure)
                }
            }
    }
}

impl Call<'_> {
    fn is(&self, other: &Self) -> bool {
        let same_body = match (&self.of, &other.of) {
            (Body::Function(one), Body::Function(other)) => one == other,
            (Body::Closure(one), Body::Closure(other)) => same(&Held::Closure(one.clone()), &Held::Closure(other.clone())),
            (Body::Function(_), Body::Closure(_)) | (Body::Closure(_), Body::Function(_)) => false,
        };
        same_body && self.passed.len() == other.passed.len() && self.passed.iter().zip(&other.passed).all(|(one, other)| same(one, other))
    }
}

struct Literal<'p> {
    own: Option<&'p str>,
    params: &'p [FnParam],
    return_type: &'p TypeExpr,
    body: &'p [Declaration],
    scope: Names<Held<'p>>,
}

impl Literal<'_> {
    fn same_code(&self, other: &Self) -> bool {
        let one = std::ptr::eq(self.body, other.body) || self.body == other.body;
        one && self.own == other.own && self.params == other.params && self.return_type == other.return_type
    }
}

impl<'p> Planner<'p> {
    fn of(program: &'p Program, tables: &'p Tables) -> Self {
        Planner {
            program,
            at: 0,
            explained: OnceCell::new(),
            effects: OnceCell::new(),
            bound: HashMap::new(),
            own_enums: false,
            left_out: Vec::new(),
            unseen: Vec::new(),
            tables,
            functions: &tables.functions,
            pools: tables.pools.iter().map(|(name, pool)| (name.as_str(), &**pool)).collect(),
            steps: Vec::new(),
            notes: Vec::new(),
            read: false,
            ended: false,
            calls: Vec::new(),
            followed: 0,
            depth: 0,
            unsure: false,
            within: Vec::new(),
            attempts: 0,
            files: Some(BTreeMap::new()),
            used: HashSet::new(),
            asked: &[],
            named: Vec::new(),
            binding: Span::default(),
        }
    }

    /// Keeps what `name` stands for in the statement at `span`.
    fn name(&mut self, span: Span, name: &str, role: Role, scope: &Names<Held<'p>>) {
        let of = Use { span, name: first_name(name).to_string(), role };
        if !self.asked.contains(&of) {
            return;
        }
        let line = self.program.declarations.get(self.at).map_or(0, |decl| decl.span().line);
        let value = |is: String, pool: Option<PoolState>, reads: bool| What::Value { is, pool, reads, line };
        let mut held: Vec<Option<&Held>> = vec![scope.get(name)];
        while let Some(held_here) = held.pop() {
            let what = match (role, held_here) {
                (Role::File, Some(Held::Text(path))) => What::Given(format!("\"{path}\"")),
                (Role::File, Some(Held::Stored(file, _))) => What::Given(named_file(file)),
                (Role::Pool, Some(Held::Pool(pool))) => What::Given(format!("'{}'", pool.name)),
                (_, Some(Held::Either(choice))) => {
                    held.extend([Some(&choice.failed), Some(&choice.worked)]);
                    continue;
                }
                (_, Some(Held::Unknown | Held::Lost(_))) => What::Unknown,
                (Role::File | Role::Pool, _) => What::Own,
                (Role::Value, Some(Held::Pool(pool))) => value(format!("the pool '{}', a Pool<{}>", pool.name, pool.profile), Some(PoolState::Profile(pool.profile)), false),
                (Role::Value, Some(Held::Simulated(state) | Held::Idle(_, Some(state)))) => value(format!("a simulated Pool<{state}>"), Some(state.clone()), true),
                (Role::Value, Some(Held::Idle(was, None))) => value(was.to_string(), None, false),
                (Role::Value, Some(Held::Text(text))) => value(format!("the text \"{text}\""), None, false),
                (Role::Value, Some(Held::Stored(file, _))) => value(format!("the file {}", named_file(file)), None, false),
                (Role::Value, _) => What::Nothing,
            };
            let found = (of.clone(), what);
            if !self.named.contains(&found) {
                self.named.push(found);
            }
        }
    }

    /// The same for the names of a store or a delete.
    fn names(&mut self, span: Span, file: &FileArg, pool: &str, scope: &Names<Held<'p>>) {
        if let FileArg::Name(name) = file {
            self.name(span, name, Role::File, scope);
        }
        self.name(span, pool, Role::Pool, scope);
    }

    /// Notes that the plan does not follow a call. What the part it leaves out
    /// may do is asked when the declaration at hand is done
    /// ([`Planner::look_at_left_out`]): the checker takes stack for every level
    /// of a closure's body, and this may be as deep in a program as a plan goes.
    fn leaves_out(&mut self, why: String, call: Option<(Callable<'p>, &[Held<'p>])>) {
        let known = self.left_out.iter().position(|(before, _)| *before == why);
        let why = known.unwrap_or_else(|| {
            self.left_out.push((why, EffectSet::default()));
            self.left_out.len() - 1
        });
        let call = call.filter(|_| !self.own_enums && self.unseen.len() < MAX_LEFT_OUT_APART).map(|(callable, passed)| {
            // A closure counts where one is taken. What is in another value is
            // known to the callee by its type.
            let takes_a_closure = |params: &[FnParam], i: usize| params.get(i).is_some_and(|param| matches!(param.ty, TypeExpr::Fn(..)));
            let taken = |i: usize| match &callable {
                Callable::Function(name) => self.functions.get(*name).is_none_or(|func| takes_a_closure(&func.params, i)),
                Callable::OneOf(closures) => closures.iter().any(|held| !matches!(held, Held::Closure(literal) if !takes_a_closure(literal.params, i))),
            };
            let closures = passed.iter().enumerate().map(|(i, held)| taken(i).then(|| held.clone())).collect();
            (callable, closures)
        });
        let left_out = LeftOut { why, call };
        if !self.unseen.iter().any(|before| before.covers(&left_out)) {
            self.unseen.push(left_out);
        }
    }

    /// Asks what the calls left out of the declaration at hand may do: what the
    /// checker says of a call, with the closures the names in it held there, or
    /// of the whole declaration if it is not known what is called.
    fn look_at_left_out(&mut self) {
        for LeftOut { why, call } in std::mem::take(&mut self.unseen) {
            let summary = self.explained.get_or_init(|| effect_summary(self.program));
            let at_most = summary.declarations.get(self.at).map_or(EffectSet::all(), |decl| decl.effects);
            // A call does no more than the declaration it is in.
            if self.left_out[why].1.union(at_most) == self.left_out[why].1 {
                continue;
            }
            let may = call.map_or(at_most, |(callable, passed)| self.may_do(&callable, &passed).in_both(at_most));
            self.left_out[why].1 = self.left_out[why].1.union(may);
        }
    }

    /// What the checker says a call may do.
    fn may_do(&mut self, callable: &Callable<'p>, passed: &[Option<Held<'p>>]) -> EffectSet {
        // No name in a program has a space in it.
        let mut scope = Scope::default();
        let name = match callable {
            Callable::Function(name) => name,
            Callable::OneOf(closures) => {
                let closures: Vec<Rc<Bound>> = closures.iter().filter_map(|held| self.bound(held)).collect();
                scope.set("the closure", Bound::one_of(closures, true));
                "the closure"
            }
        };
        let args = passed.iter().enumerate().map(|(i, held)| {
            let name = format!("argument {i}");
            scope.set(&name, held.as_ref().and_then(|held| self.bound(held)));
            Expr::Variable(name)
        });
        let call = Expr::FunctionCall { name: name.to_string(), args: args.collect(), explicit_type_args: Vec::new() };
        self.effects().expr(&call, &scope).effects
    }

    fn effects(&self) -> &ProgramEffects {
        self.effects.get_or_init(|| ProgramEffects::of(self.program))
    }

    /// What the checker makes of a name that holds `held`: `None` if a call
    /// through it is not of a closure. What a `match` takes out of a value it
    /// has no type for may do anything.
    fn bound(&mut self, held: &Held<'p>) -> Option<Rc<Bound>> {
        let mut closures = Vec::new();
        let certain = match held {
            Held::Closure(_) => true,
            Held::Either(choice) => matches!((&choice.worked, &choice.failed), (Held::Closure(_), Held::Closure(_))),
            Held::Lost(_) => false,
            Held::Unknown => return Some(Bound::unknown()),
            _ => return None,
        };
        if !held.closures(&mut closures, &mut HashSet::new()) {
            return Some(Bound::unknown());
        }
        let bounds: Vec<Rc<Bound>> = closures.iter().filter_map(|held| if let Held::Closure(literal) = held { Some(self.bound_literal(literal)) } else { None }).collect();
        Bound::one_of(bounds, certain)
    }

    /// The same for a closure, by what its body does with what it captured.
    /// Those among that come first, however long the chain of them is.
    fn bound_literal(&mut self, literal: &Rc<Literal<'p>>) -> Rc<Bound> {
        let mut waiting = vec![literal.clone()];
        while let Some(literal) = waiting.last().cloned() {
            if self.bound.contains_key(&Rc::as_ptr(&literal)) {
                waiting.pop();
                continue;
            }
            let mut captured = Vec::new();
            literal.scope.iter().for_each(|(_, held)| {
                held.closures(&mut captured, &mut HashSet::new());
            });
            let before = waiting.len();
            waiting.extend(captured.into_iter().filter_map(|held| match held {
                Held::Closure(inner) if !self.bound.contains_key(&Rc::as_ptr(&inner)) => Some(inner),
                _ => None,
            }));
            if waiting.len() > before {
                continue;
            }
            let mut scope = Scope::default();
            for (name, held) in literal.scope.iter() {
                scope.set(name, self.bound(held));
            }
            let binding = LetDecl {
                name: literal.own.unwrap_or("the closure").to_string(),
                annotation: closure_type(literal.params, literal.return_type),
                expr: Expr::Closure { type_params: Vec::new(), params: literal.params.to_vec(), return_type: literal.return_type.clone(), body: literal.body.to_vec(), span: Span::default() },
                span: Span::default(),
            };
            let (_, bound) = self.effects().let_binding(&binding, &scope);
            self.bound.insert(Rc::as_ptr(&literal), (literal.clone(), bound));
            waiting.pop();
        }
        self.bound[&Rc::as_ptr(literal)].1.clone()
    }

    /// What `body` gives back (`names::given_back`).
    fn block(&mut self, body: &'p [Declaration], scope: &mut Names<Held<'p>>) -> Held<'p> {
        let given = names::given_back(body);
        let mut gives = Held::Other;
        for decl in body {
            match self.declaration(decl, scope) {
                Some(held) if names::gives_back(&given, decl) => gives = held,
                _ => {}
            }
            if self.ended {
                break;
            }
        }
        gives
    }

    /// Goes past what is sure to fail as a run does: up to a function that gives
    /// back a `Result`. The checker asks what else could be done, and goes on.
    fn fails(&mut self) {
        self.ended = self.asked.is_empty();
    }

    fn declaration(&mut self, decl: &'p Declaration, scope: &mut Names<Held<'p>>) -> Option<Held<'p>> {
        match decl {
            Declaration::Let(binding) => Some(self.let_binding(binding, scope)),
            Declaration::For(for_decl) => {
                self.files_loops(for_decl, scope);
                None
            }
            _ => {
                self.statement(decl, scope);
                None
            }
        }
    }

    #[inline(never)]
    fn let_binding(&mut self, binding: &'p LetDecl, scope: &mut Names<Held<'p>>) -> Held<'p> {
        let held = match &binding.expr {
            Expr::Closure { params, return_type, body, .. } => literal(Some(binding.name.as_str()), params, return_type, body, scope),
            expr => {
                let around = std::mem::replace(&mut self.binding, binding.span);
                let held = self.expr(expr, scope);
                self.binding = around;
                held
            }
        };
        let held = bound(&binding.annotation, held);
        scope.insert(&binding.name, held.clone());
        held
    }

    #[inline(never)]
    fn files_loops(&mut self, for_decl: &'p ForDecl, scope: &Names<Held<'p>>) {
        self.depth += DEPTH_OF_A_LOOP;
        let pool = for_decl.files_of.as_deref().unwrap_or_default();
        if matches!(scope.get(pool), Some(Held::Either(_))) {
            self.sides_of(&[pool], scope, &mut |planner, scope| {
                planner.files_loop(for_decl, scope);
                Held::Unknown
            });
        } else {
            self.files_loop(for_decl, scope);
        }
        self.depth -= DEPTH_OF_A_LOOP;
    }

    /// A declaration that has no others in it, nor a value.
    #[inline(never)]
    fn statement(&mut self, decl: &'p Declaration, scope: &mut Names<Held<'p>>) {
        match decl {
            Declaration::Operation(Operation::Store(op)) => {
                if matches!(self.store(op, scope), Held::Variant("Err", _)) {
                    self.fails();
                }
            }
            Declaration::Operation(Operation::Delete(op)) => {
                if matches!(self.delete(op, scope), Held::Variant("Err", _)) {
                    self.fails();
                }
            }
            Declaration::Operation(Operation::Retrieve(op)) => self.retrieve(op, scope),
            Declaration::Pipeline(pipeline) => {
                let pools: Vec<&str> = pipeline.steps.iter().filter_map(|step| if let PipelineStep::Store { pool } = step { Some(pool.as_str()) } else { None }).collect();
                self.sides_of(&pools, scope, &mut |planner, scope| {
                    pools.iter().for_each(|pool| planner.name(pipeline.span, pool, Role::Pool, scope));
                    let ops = lower_pipeline(pipeline, |name| planner.pool(name, scope).cloned());
                    for op in ops {
                        // Reading back what it just stored is no step of its own.
                        if let MirOp::Store { file, pool, redundancy, profile, .. } = op {
                            planner.stored(&Held::Text(file), &pool, profile, redundancy, None, false);
                        }
                    }
                    Held::Unknown
                });
            }
            // An `if` is down to the branch it takes. The rest declare
            // something, or are worked out by the checker.
            Declaration::If(_)
            | Declaration::Let(_)
            | Declaration::For(_)
            | Declaration::Operation(Operation::Assert(_) | Operation::Decode(_))
            | Declaration::Import(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Function(_)
            | Declaration::Test(_) => {}
            Declaration::Enum(_) => self.own_enums |= !self.calls.is_empty(),
            // One declared in a body holds no files, and hides the program's
            // own of its name.
            Declaration::Pool(pool) => {
                if self.pools.get(pool.name.as_str()).is_none_or(|declared| **declared != *pool) {
                    scope.insert(&pool.name, Held::Simulated(PoolState::Profile(pool.profile)));
                }
            }
        }
    }

    /// `for f in files of pool`.
    fn files_loop(&mut self, for_decl: &'p ForDecl, scope: &Names<Held<'p>>) {
        self.name(for_decl.span, for_decl.files_of.as_deref().unwrap_or_default(), Role::Pool, scope);
        let of = for_decl.files_of.as_deref().unwrap_or_default();
        let pool = self.pool(of, scope).map(|pool| pool.name.clone());
        // What is known to be no pool of the program's has no files.
        if pool.is_none() && scope.get(of).is_some_and(|held| !matches!(held, Held::Unknown | Held::Lost(_) | Held::Either(_))) {
            return;
        }
        let names = pool.as_ref().zip(self.files.as_ref()).map(|(pool, files)| files.keys().filter(|(of, _)| of == pool).map(|(_, name)| name.clone()).collect::<Vec<String>>());
        // The checker asks for every pool that a run can be given, and that can
        // hold files from before.
        let names = names.filter(|names| self.asked.is_empty() || !names.is_empty());
        if let (Some(pool), Some(names)) = (&pool, names) {
            let note = of_a_pool_not_read(&for_decl.binding, pool, for_decl.span.line);
            if !self.read && !self.notes.contains(&note) {
                self.notes.push(note);
            }
            for name in names {
                self.block(&for_decl.body, &mut names::in_pass(scope, &for_decl.binding, Held::Stored(name, false)));
                if self.ended {
                    break;
                }
            }
        } else {
            // Once, for files that only the run knows.
            let around = std::mem::replace(&mut self.unsure, true);
            let each = Held::Stored(format!("{EACH_FILE_IN}{})", pool.unwrap_or_else(|| "the pool".to_string())), false);
            self.block(&for_decl.body, &mut names::in_pass(scope, &for_decl.binding, each));
            self.unsure = around;
            self.ended = false;
        }
    }

    /// Notes a step, with what it hangs on, and gives back its number.
    fn step(&mut self, step: SimulationStep) -> usize {
        let step = self.within.iter().rev().fold(step, |then, side| SimulationStep::When { when: self.when(side), then: Box::new(then) });
        self.steps.push(step);
        self.steps.len() - 1
    }

    fn when(&self, side: &Side) -> When {
        match side {
            Side::Of(Cause::Step(step), succeeds) => {
                let operation = match self.steps[*step].operation() {
                    SimulationStep::Store { file, pool, .. } => format!("store {file} into {pool}"),
                    SimulationStep::Delete { file, pool, .. } => format!("delete {file} from {pool}"),
                    other => other.to_string(),
                };
                When::Operation { step: *step, operation, succeeds: *succeeds }
            }
            Side::Of(Cause::Call(_, name), succeeds) => When::Call { name: first_name(name).to_string(), succeeds: *succeeds },
            Side::Variant(name) => When::Variant { name: name.clone() },
        }
    }

    /// Goes on with `then` on one side of something unknown.
    fn on<T>(&mut self, side: Side, then: impl FnOnce(&mut Self) -> T) -> T {
        let around = std::mem::replace(&mut self.unsure, true);
        self.within.push(side);
        let given = then(self);
        self.within.pop();
        self.unsure = around;
        // The run goes on, on the other side.
        self.ended = false;
        given
    }

    /// `held` as it is on the sides that the steps at hand are on.
    fn settled(&self, held: &Held<'p>) -> Held<'p> {
        let side = |cause: &Cause| {
            self.within.iter().find_map(|side| match side {
                Side::Of(of, succeeds) if of == cause => Some(*succeeds),
                _ => None,
            })
        };
        let mut held = held.clone();
        loop {
            held = match &held {
                Held::Either(choice) => match side(&choice.cause) {
                    Some(true) => choice.worked.clone(),
                    Some(false) => choice.failed.clone(),
                    None => return held,
                },
                Held::Attempt(cause, inner) => match side(cause) {
                    Some(true) => Held::Variant("Ok", Some(inner.clone())),
                    Some(false) => Held::Variant("Err", Some(Rc::new(Held::Other))),
                    None => return held,
                },
                _ => return held,
            };
        }
    }

    /// Runs `then` with every one of `names` standing for one thing: once, or
    /// for each side of what they hang on.
    fn sides_of(&mut self, names: &[&str], scope: &Names<Held<'p>>, then: &mut dyn FnMut(&mut Self, &Names<Held<'p>>) -> Held<'p>) -> Held<'p> {
        let mut scope = scope.clone();
        for name in names {
            let Some(held) = scope.get(name).map(|held| self.settled(held)) else { continue };
            if let Held::Either(choice) = &held {
                let mut of = |planner: &mut Self, succeeds: bool, held: &Held<'p>| {
                    let mut scope = scope.clone();
                    scope.insert(name, held.clone());
                    planner.on(Side::Of(choice.cause.clone(), succeeds), |planner| planner.sides_of(names, &scope, then))
                };
                let (worked, failed) = (of(self, true, &choice.worked), of(self, false, &choice.failed));
                return Held::either(choice.cause.clone(), worked, failed);
            }
            scope.insert(name, held);
        }
        then(self, &scope)
    }

    fn expr(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        self.depth += 1;
        let held = self.expr_here(expr, scope);
        self.depth -= 1;
        held
    }

    /// Each form that has others in it has a function of its own, as the arms of
    /// a `match` have.
    fn expr_here(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        match expr {
            Expr::Match { scrutinee, arms } => self.matched(scrutinee, arms, scope),
            Expr::FunctionCall { name, args, .. } => self.called(name, args, scope),
            Expr::Try(_) | Expr::Ok(_) | Expr::Err(_) | Expr::EnumConstruct { .. } => self.wrapped(expr, scope),
            Expr::Chain { .. } | Expr::BinaryOp { .. } | Expr::Not(_) => self.condition(expr, scope),
            _ => self.innermost(expr, scope),
        }
    }

    #[inline(never)]
    fn matched(&mut self, scrutinee: &'p Expr, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        let looked_at = self.expr(scrutinee, scope);
        if self.ended {
            return Held::Other;
        }
        self.arms(&looked_at, arms, scope)
    }

    #[inline(never)]
    fn called(&mut self, name: &'p str, args: &'p [Expr], scope: &Names<Held<'p>>) -> Held<'p> {
        for arg in args {
            if let Expr::Variable(arg) = arg {
                self.name(self.binding, arg, Role::Value, scope);
            }
        }
        let mut passed: Vec<Held> = Vec::with_capacity(args.len());
        for arg in args {
            passed.push(self.expr(arg, scope));
            if self.ended {
                return Held::Other;
            }
        }
        self.call(name, passed, scope)
    }

    #[inline(never)]
    fn wrapped(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        match expr {
            Expr::Try(inner) => {
                let held = self.expr(inner, scope);
                self.settled(&held).unwrapped().unwrap_or_else(|| {
                    self.fails();
                    Held::Other
                })
            }
            Expr::Ok(inner) => Held::Variant("Ok", Some(Rc::new(self.expr(inner, scope)))),
            Expr::Err(inner) => Held::Variant("Err", Some(Rc::new(self.expr(inner, scope)))),
            Expr::EnumConstruct { variant, payload, .. } => {
                let payload = payload.as_deref().map(|inner| Rc::new(self.expr(inner, scope)));
                Held::Enum(variant, payload)
            }
            _ => Held::Unknown,
        }
    }

    #[inline(never)]
    fn condition(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        match expr {
            Expr::Chain { terms, .. } => terms.iter().for_each(|term| {
                self.expr(term, scope);
            }),
            Expr::BinaryOp { left, right, .. } => {
                self.expr(left, scope);
                self.expr(right, scope);
            }
            Expr::Not(inner) => {
                self.expr(inner, scope);
            }
            _ => {}
        }
        Held::Idle("a condition", None)
    }

    #[inline(never)]
    fn innermost(&mut self, expr: &'p Expr, scope: &Names<Held<'p>>) -> Held<'p> {
        match expr {
            Expr::StringLiteral(text) => Held::Text(text.clone()),
            Expr::Variable(name) => match scope.get(name) {
                Some(held) => held.clone(),
                None => match (self.pools.get(name.as_str()), self.tables.simulated.get(name)) {
                    (Some(pool), _) => Held::Pool(pool),
                    (None, Some(state)) => Held::Simulated(state.clone()),
                    (None, None) if self.tables.strands.contains(name) => Held::Idle("a strand", None),
                    (None, None) => Held::Other,
                },
            },
            Expr::StoreExpr(op) => self.store(op, scope),
            Expr::DeleteExpr(op) => self.delete(op, scope),
            Expr::RetrieveExpr(op) => {
                self.retrieve(op, scope);
                Held::Other
            }
            Expr::Closure { params, return_type, body, .. } => literal(None, params, return_type, body, scope),
            // These have others in them, and so a function of their own.
            Expr::Try(_) | Expr::Ok(_) | Expr::Err(_) | Expr::EnumConstruct { .. } | Expr::Match { .. } | Expr::FunctionCall { .. } | Expr::Chain { .. } | Expr::BinaryOp { .. } | Expr::Not(_) => Held::Unknown,
            Expr::SimulatePool { pool, profile } | Expr::SynthesizePool { source: pool, profile, .. } | Expr::SequencePool { source: pool, profile, .. } => {
                self.name(self.binding, pool, Role::Pool, scope);
                Held::Simulated(PoolState::Profile(*profile))
            }
            Expr::Number(_) => Held::Idle("a number", None),
        }
    }

    /// The arm for a variant that is known, and otherwise every one, each with
    /// what it hangs on. Each way has a function of its own: a plan goes from
    /// deep in one function into the next (see `MAX_DEPTH_FOLLOWED`).
    fn arms(&mut self, looked_at: &Held<'p>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        match self.settled(looked_at) {
            Held::Variant(variant, payload) | Held::Enum(variant, payload) => self.arm_for(variant, payload, arms, scope),
            Held::Attempt(cause, held) => self.arms_of_attempt(cause, &held, arms, scope),
            Held::Either(choice) => self.arms_of_choice(&choice, arms, scope),
            unknown => self.every_arm(unknown, arms, scope),
        }
    }

    #[inline(never)]
    fn arm_for(&mut self, variant: &str, payload: Option<Rc<Held<'p>>>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        let Some(arm) = arm_of(arms, variant) else { return Held::Other };
        let inside = names::in_arm(scope, arm, payload.map(|held| (*held).clone()));
        self.expr(&arm.body, &inside)
    }

    #[inline(never)]
    fn arms_of_attempt(&mut self, cause: Cause, held: &Held<'p>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        let (Some(ok), Some(err)) = (arm_of(arms, "Ok"), arm_of(arms, "Err")) else { return Held::Other };
        if std::ptr::eq(ok, err) {
            return self.expr(&ok.body, &names::in_arm(scope, ok, Some(Held::Other)));
        }
        let (mut worked, mut failed) = (Held::Other, Held::Other);
        // In the order they are written.
        for arm in arms {
            if std::ptr::eq(arm, ok) {
                worked = self.on(Side::Of(cause.clone(), true), |planner| planner.expr(&arm.body, &names::in_arm(scope, arm, Some(held.clone()))));
            } else if std::ptr::eq(arm, err) {
                failed = self.on(Side::Of(cause.clone(), false), |planner| planner.expr(&arm.body, &names::in_arm(scope, arm, Some(Held::Other))));
            }
        }
        Held::either(cause, worked, failed)
    }

    #[inline(never)]
    fn arms_of_choice(&mut self, choice: &Choice<'p>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        let worked = self.on(Side::Of(choice.cause.clone(), true), |planner| planner.arms(&choice.worked, arms, scope));
        let failed = self.on(Side::Of(choice.cause.clone(), false), |planner| planner.arms(&choice.failed, arms, scope));
        Held::either(choice.cause.clone(), worked, failed)
    }

    #[inline(never)]
    fn every_arm(&mut self, unknown: Held<'p>, arms: &'p [MatchArm], scope: &Names<Held<'p>>) -> Held<'p> {
        let payload = if matches!(unknown, Held::Lost(_)) { unknown } else { Held::Unknown };
        let mut gives: Vec<Held> = Vec::new();
        for arm in arms {
            let side = Side::Variant(arm.variant.clone().unwrap_or_else(|| "_".to_string()));
            let inside = names::in_arm(scope, arm, Some(payload.clone()));
            gives.push(self.on(side, |planner| planner.expr(&arm.body, &inside)));
        }
        Held::lost(&gives)
    }

    fn call(&mut self, name: &'p str, passed: Vec<Held<'p>>, scope: &Names<Held<'p>>) -> Held<'p> {
        match BuiltIn::named(name) {
            // What it protects, a file, is what it gives back.
            Some(BuiltIn::Protect) => return passed.into_iter().next().unwrap_or(Held::Unknown),
            Some(BuiltIn::ConsensusVote) => return Held::Simulated(PoolState::Recovered),
            None => {}
        }
        if !matches!(scope.get(name), Some(Held::Either(_))) {
            return self.call_here(name, &passed, scope);
        }
        self.sides_of(&[name], scope, &mut |planner, scope| planner.call_here(name, &passed, scope))
    }

    /// This is on the stack for every call around the one that is followed, and
    /// leaves what comes before the body to a function that has then returned.
    fn call_here(&mut self, name: &'p str, passed: &[Held<'p>], scope: &Names<Held<'p>>) -> Held<'p> {
        let mut called = match self.what_it_calls(name, passed, scope) {
            Ok(called) => called,
            Err(gives) => return gives,
        };
        let last = self.block(called.body, &mut called.inside);
        self.calls.pop();
        if self.ended {
            if !matches!(called.returns, TypeExpr::Result(..)) {
                return Held::Other;
            }
            self.ended = false;
            return Held::Variant("Err", Some(Rc::new(Held::Other)));
        }
        match called.returns {
            TypeExpr::Result(..) => self.as_result(last, name),
            // Whatever the body ends on is lost.
            TypeExpr::Void => Held::Other,
            _ => last,
        }
    }

    /// The body that a call of `name` runs, now the last of `calls`, or what the
    /// call gives if it is not followed.
    #[inline(never)]
    fn what_it_calls(&mut self, name: &'p str, passed: &[Held<'p>], scope: &Names<Held<'p>>) -> Result<Box<Called<'p>>, Held<'p>> {
        let held = match scope.get(name) {
            Some(Held::Closure(closure)) => names::Held::Closure(closure),
            Some(Held::Lost(closures)) if !closures.is_empty() => {
                let closures = closures.clone();
                self.leaves_out(cannot_tell(name), Some((Callable::OneOf(closures), passed)));
                return Err(Held::Unknown);
            }
            // The function of that name, if this is no closure.
            Some(Held::Unknown) => {
                self.leaves_out(cannot_tell(name), None);
                names::Held::NoClosure
            }
            _ => names::Held::NoClosure,
        };
        let (of, body, returns, inside) = match names::callee(name, held, self.functions) {
            Callee::Closure(closure) | Callee::Either(closure, _) => {
                let itself = closure.own.map(|own| (own, Held::Closure(closure.clone())));
                (Body::Closure(closure.clone()), closure.body, closure.return_type, names::in_closure(&closure.scope, itself, closure.params, as_passed(closure.params, passed)))
            }
            Callee::Function(func) => (Body::Function(name), &func.body[..], &func.return_type, names::in_function(&func.params, as_passed(&func.params, passed))),
            Callee::BuiltIn(_) => return Err(Held::Other),
            Callee::Nothing => return Err(Held::Unknown),
        };
        // One that comes to itself again, with the same arguments, from an arm
        // that may not run could do so for ever, and has been shown. One that
        // is sure to ends where a run does.
        let call = Call { of, passed: passed.to_vec() };
        let limit = if self.unsure && self.calls.iter().any(|before| before.is(&call)) {
            Some(format!("the plan shows a call of '{}' that can repeat itself only once", first_name(name)))
        } else if self.calls.len() >= MAX_CALL_DEPTH {
            Some(format!("the plan stops at {MAX_CALL_DEPTH} calls in one another, as a run does"))
        } else if self.followed >= MAX_CALLS_FOLLOWED {
            Some(format!("the plan follows no more than {MAX_CALLS_FOLLOWED} calls"))
        } else if self.steps.len() >= MAX_STEPS {
            Some(format!("the plan follows no calls after {MAX_STEPS} steps"))
        } else if self.depth > MAX_DEPTH_FOLLOWED {
            Some(format!("the plan follows no calls from more than {MAX_DEPTH_FOLLOWED} loops and expressions deep"))
        } else {
            None
        };
        if let Some(why) = limit {
            match &call.of {
                Body::Function(name) => self.leaves_out(why, Some((Callable::Function(name), passed))),
                Body::Closure(closure) => self.leaves_out(why, Some((Callable::OneOf(Rc::new(vec![Held::Closure(closure.clone())])), passed))),
            }
            return Err(Held::Unknown);
        }
        self.followed += 1;
        self.calls.push(call);
        Ok(Box::new(Called { body, returns, inside }))
    }

    /// A function that returns a `Result` wraps what it ends on. Whether the
    /// call gives that hangs on every `?` in it.
    fn as_result(&mut self, last: Held<'p>, name: &str) -> Held<'p> {
        match last {
            Held::Attempt(..) | Held::Variant("Ok" | "Err", _) => last,
            Held::Either(choice) if [&choice.worked, &choice.failed].iter().any(|side| matches!(side, Held::Attempt(..) | Held::Variant("Ok" | "Err", _) | Held::Either(_))) => {
                let (worked, failed) = (self.as_result(choice.worked.clone(), name), self.as_result(choice.failed.clone(), name));
                Held::either(choice.cause.clone(), worked, failed)
            }
            last => {
                self.attempts += 1;
                Held::Attempt(Cause::Call(self.attempts, name.to_string()), Rc::new(last))
            }
        }
    }

    fn pool(&self, name: &str, scope: &Names<Held<'p>>) -> Option<&'p PoolDecl> {
        match scope.get(name) {
            Some(Held::Pool(pool)) => Some(pool),
            // Not known, or simulated and holding no files.
            Some(Held::Simulated(_) | Held::Unknown | Held::Lost(_) | Held::Either(_)) => None,
            // What is no pool does not stand for one, and the name does.
            _ => self.pools.get(first_name(name)).copied(),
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

    fn store(&mut self, op: &'p StoreOp, scope: &Names<Held<'p>>) -> Held<'p> {
        self.sides_of(&operands(&op.file, &op.pool), scope, &mut |planner, scope| planner.store_here(op, scope))
    }

    fn store_here(&mut self, op: &'p StoreOp, scope: &Names<Held<'p>>) -> Held<'p> {
        self.names(op.span, &op.file, &op.pool, scope);
        let file = self.file(&op.file, scope);
        let Some(pool) = self.pool(&op.pool, scope) else {
            // One the plan cannot tell goes by the name it has there.
            let asked = op.options.redundancy.unwrap_or(1);
            self.files = None;
            let step = self.step(SimulationStep::Store {
                file: file_name(&file),
                pool: first_name(&op.pool).to_string(),
                redundancy: asked,
                coverage: op.options.coverage.or(op.simulate.then_some(asked)),
                profile: "unknown".to_string(),
                hardware_free: op.simulate,
            });
            return Held::Attempt(Cause::Step(step), Rc::new(Held::Other));
        };
        // `codegen::exec_store` looks at this first.
        if let (Some(years), None) = (op.options.retain_years, pool.storage) {
            self.notes.push(format!(
                "`store {} into {}` on line {} fails and is not listed: it asks for `retain: {years}y`, and '{}' declares no storage conditions",
                file_name(&file),
                pool.name,
                op.span.line,
                pool.name
            ));
            return Held::Variant("Err", Some(Rc::new(Held::Other)));
        }
        let asked = op.options.redundancy.unwrap_or(pool.redundancy);
        self.stored(&file, &pool.name, pool.profile, asked, op.options.coverage, op.simulate)
    }

    fn stored(&mut self, file: &Held<'p>, pool: &str, profile: Profile, asked: usize, coverage: Option<usize>, simulate: bool) -> Held<'p> {
        let redundancy = redundancy_written(profile, coverage.unwrap_or(asked), asked);
        let coverage = coverage.or(simulate.then_some(asked)).map(|reads| if simulate { reads.min(MOST_READS_SIMULATED) } else { reads });
        if redundancy > asked {
            let note = format!("optimiser raised redundancy for '{}' from {asked}x to {redundancy}x under {profile}", file_name(file));
            if !self.notes.contains(&note) {
                self.notes.push(note);
            }
        }
        let step = self.step(SimulationStep::Store { file: file_name(file), pool: pool.to_string(), redundancy, coverage, profile: profile.to_string(), hardware_free: simulate });
        let name = kept_as(file);
        self.used.insert((pool.to_string(), name.clone()));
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
        Held::Attempt(Cause::Step(step), Rc::new(Held::Stored(name, simulate)))
    }

    fn delete(&mut self, op: &'p DeleteOp, scope: &Names<Held<'p>>) -> Held<'p> {
        self.sides_of(&operands(&op.file, &op.pool), scope, &mut |planner, scope| planner.delete_here(op, scope))
    }

    fn delete_here(&mut self, op: &'p DeleteOp, scope: &Names<Held<'p>>) -> Held<'p> {
        self.names(op.span, &op.file, &op.pool, scope);
        let file = self.file(&op.file, scope);
        let pool = self.pool(&op.pool, scope).map_or_else(|| first_name(&op.pool).to_string(), |pool| pool.name.clone());
        let mut key = (pool, kept_as(&file));
        let mut shown = file_name(&file);
        // A name can be the end of a longer one, if it is known what is there.
        let mut one_of_many = false;
        if let (Held::Text(_), Some(files)) = (&file, &self.files) {
            let is_there = |_: &str| files.contains_key(&key) || self.used.contains(&key);
            let held = || files.keys().filter(|(pool, _)| *pool == key.0).map(|(_, name)| name.clone()).collect();
            match meant_in_pool(&key.1, is_there, held) {
                Ok(meant) if meant != key.1 => {
                    shown = meant.clone();
                    key.1 = meant;
                }
                Ok(_) => {}
                Err(_) => one_of_many = true,
            }
        }
        // A lab destroys it, as `explain` says, even one that this program stored.
        let step = self.step(SimulationStep::Delete { file: shown, pool: key.0.clone(), hardware_free: false });
        self.used.insert(key.clone());
        let tried = Held::Attempt(Cause::Step(step), Rc::new(Held::Other));
        let found = self.files.as_mut().and_then(|files| files.remove(&key));
        let Some(found) = found.filter(|_| !self.unsure) else {
            if self.unsure || self.files.is_none() || !(self.read || one_of_many) {
                self.files = None;
                return tried;
            }
            let why = if one_of_many { format!("more than one file in '{}' ends in that name", key.0) } else { format!("'{}' has no such file", key.0) };
            self.notes.push(format!("`delete {} from {}` on line {} fails: {why}", key.1, key.0, op.span.line));
            return Held::Variant("Err", Some(Rc::new(Held::Other)));
        };
        // The file a simulated store gave leaves a real one where it is.
        if matches!(file, Held::Stored(_, true)) && found.simulated && found.real {
            if let Some(files) = &mut self.files {
                files.insert(key, InPool { real: true, simulated: false });
            }
        }
        tried
    }

    fn retrieve(&mut self, op: &'p RetrieveOp, scope: &Names<Held<'p>>) {
        self.sides_of(&[&op.pool], scope, &mut |planner, scope| {
            planner.name(op.span, &op.pool, Role::Pool, scope);
            let pool = planner.pool(&op.pool, scope).map_or_else(|| first_name(&op.pool).to_string(), |pool| pool.name.clone());
            planner.step(SimulationStep::Retrieve { pool, query: query_to_mir_search(&op.query) });
            Held::Unknown
        });
    }
}

/// `held` under a name or a parameter of type `ty`, as `codegen::bound_into` has
/// it for a run.
fn bound<'p>(ty: &TypeExpr, held: Held<'p>) -> Held<'p> {
    match (ty, held) {
        (TypeExpr::Void | TypeExpr::Pool(_), Held::Either(choice)) => Held::either(choice.cause.clone(), bound(ty, choice.worked.clone()), bound(ty, choice.failed.clone())),
        (TypeExpr::Void, held @ (Held::Text(_) | Held::Stored(..) | Held::Pool(_) | Held::Idle(..) | Held::Lost(_) | Held::Unknown)) => held,
        (TypeExpr::Void, Held::Simulated(state)) => Held::Idle("a simulated pool", Some(state)),
        (TypeExpr::Void, Held::Variant(..) | Held::Attempt(..)) => Held::Idle("a Result", None),
        (TypeExpr::Void, Held::Enum(..)) => Held::Idle("the value of an enum", None),
        (TypeExpr::Void, _) => Held::Other,
        (TypeExpr::Pool(_), Held::Idle(_, Some(state))) => Held::Simulated(state),
        (TypeExpr::Pool(ty), Held::Other) => Held::Simulated(ty.state.clone()),
        (_, held) => held,
    }
}

fn as_passed<'p>(params: &[FnParam], passed: &[Held<'p>]) -> Vec<Held<'p>> {
    params.iter().zip(passed).map(|(param, held)| bound(&param.ty, held.clone())).collect()
}

/// The arm that a `match` takes for `variant`.
fn arm_of<'p>(arms: &'p [MatchArm], variant: &str) -> Option<&'p MatchArm> {
    arms.iter().find(|arm| arm.variant.as_deref() == Some(variant)).or_else(|| arms.iter().find(|arm| arm.variant.is_none()))
}

fn cannot_tell(name: &str) -> String {
    format!("the plan cannot tell what a call of '{}' runs", first_name(name))
}

fn in_words(may: EffectSet) -> String {
    let kinds: Vec<&str> = may
        .kinds()
        .map(|effect| match effect {
            Effect::Destructive => "delete",
            Effect::Synthesis => "store",
            Effect::Sequencing => "sequence",
            Effect::Pure => "do nothing",
        })
        .collect();
    match &kinds[..] {
        [] => "has no effect".to_string(),
        [one] => format!("may {one}"),
        [first @ .., last] => format!("may {} and {last}", first.join(", ")),
    }
}

/// The names a store or a delete goes by.
fn operands<'p>(file: &'p FileArg, pool: &'p str) -> Vec<&'p str> {
    match file {
        FileArg::Name(name) => vec![name, pool],
        FileArg::Quoted(_) => vec![pool],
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

/// How a plan names the files of a loop that only the run knows.
const EACH_FILE_IN: &str = "(each file in ";

/// A stored file for a message.
fn named_file(file: &str) -> String {
    match file.strip_prefix(EACH_FILE_IN) {
        Some(pool) => format!("that a pool can hold, in '{}'", pool.trim_end_matches(')')),
        None => format!("'{file}'"),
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

impl std::fmt::Display for When {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let so = |succeeds: &bool| if *succeeds { "succeeds" } else { "fails" };
        match self {
            Self::Operation { operation, succeeds, .. } => write!(f, "if `{operation}` {}", so(succeeds)),
            Self::Call { name, succeeds } => write!(f, "if the call of `{name}` {}", so(succeeds)),
            Self::Variant { name } if name == "_" => write!(f, "in any other case"),
            Self::Variant { name } => write!(f, "in the case `{name}`"),
        }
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
                "store {} into {} redundancy={}x{} profile={} hardware_free={}",
                file, pool, redundancy, coverage.map_or(String::new(), |reads| format!(" coverage={reads}x")), profile, hardware_free
            ),
            Self::Retrieve { pool, query } => write!(f, "retrieve from {} where {}", pool, query),
            Self::Delete {
                file,
                pool,
                hardware_free,
            } => write!(f, "delete {} from {} hardware_free={}", file, pool, hardware_free),
            Self::When { when, then } => write!(f, "{when}: {then}"),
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
