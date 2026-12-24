//! Runs the Rust checker and the Lean checker on the same programs and
//! fails if they disagree.
//!
//! The Lean rules in `proofs/NucleScriptCore.lean` were written by hand
//! from `effects.rs` and `typeck.rs`, and `proofs/Checker.lean` computes
//! them (with a proof that it agrees with the rules). This test generates
//! programs in the core those rules cover, writes each one twice, as
//! NucleScript and in the prefix code `proofs/Main.lean` reads, and
//! compares the verdicts: accepted or not, and the worst effect reported.
//!
//! Names are reused freely in the NucleScript: a closure bound by `let`, a
//! closure's or function's parameter, a pattern or a loop's file may be
//! called what a function or anything in scope already is. The generator
//! keeps track of which binding each use means, and writes the program for
//! Lean with a name of its own for every binding, so the two agree only if
//! the Rust checker resolves every name to the binding the generator meant.
//! The Lean checker gets the program a second time with the names as they
//! are written, and has to give the same verdict.
//!
//! An operation, or a call that returns a `Result`, may be written as an
//! argument, under `?` or as what a `match` looks at. The core has no such
//! form, so for Lean it runs first and its value gets a name. A closure, an
//! enum's variant, an `Ok(...)` or a `?` written as an argument gets one too,
//! and so does what a `match` looks at: the core narrows the type of the name it matches on, and
//! the language that of nothing.
//!
//! The core has no `if` and no loop over a list either: the checker resolves
//! them before a program runs. For Lean, what is written in one is the branch
//! that is taken, or a copy of the body for each item, in the block around
//! it, so a name bound inside is still bound after.
//!
//! It needs the Lean checker built (`lake build` in `proofs/`) and its path
//! in `NSL_LEAN_CHECKER`; without that it prints a note and passes. CI's
//! `proofs` job builds it and runs this test. `NSL_DIFFERENTIAL_PROGRAMS`
//! sets the number of programs (default 1,000).

use nucle_codec::stable_rng::StableRng;
use nucle_lang::effects::effect_summary;
use nucle_lang::typeck::DiagnosticLevel;
use nucle_lang::{check_source, compile, Effect};
use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq)]
enum Ceil {
    None,
    Hardware,
    Synthesis,
    Sequencing,
    Key,
}

impl Ceil {
    fn nsl(self) -> &'static str {
        match self {
            Ceil::None => "",
            Ceil::Hardware => " confirm hardware",
            Ceil::Synthesis => " confirm synthesis",
            Ceil::Sequencing => " confirm sequencing",
            Ceil::Key => " confirm physical_key",
        }
    }

    fn lean(self) -> &'static str {
        match self {
            Ceil::None => "none",
            Ceil::Hardware => "hw",
            Ceil::Synthesis => "syn",
            Ceil::Sequencing => "sqn",
            Ceil::Key => "key",
        }
    }
}

/// A name as the program writes it, and one no other binding has.
#[derive(Clone)]
struct Name {
    written: String,
    unique: String,
}

/// Which of a binding's two names the Lean program uses.
#[derive(Clone, Copy)]
enum Names {
    Unique,
    AsWritten,
}

impl Name {
    fn lean(&self, names: Names) -> String {
        match names {
            Names::Unique => self.unique.clone(),
            Names::AsWritten => self.written.clone(),
        }
    }
}

/// A pool's profile, or a generic function's type parameter.
#[derive(Clone, PartialEq)]
enum PTy {
    Prof(&'static str),
    Var(&'static str),
}

/// A type as it is written: with the ceiling, if it is a closure's.
type Slot = (Ty, Ceil);

/// A value's type. A closure's own ceiling is kept beside it.
#[derive(Clone, PartialEq)]
enum Ty {
    /// `Fn(...) -> ...`, with what it returns last.
    Fn(Vec<Slot>, Box<Slot>),
    Pool(PTy),
    /// `DnaFile`, `Void`, `Str` or `File`.
    Base(&'static str),
    Res(Box<Ty>, Box<Ty>),
    /// `Job { Keep, Wipe(Str) }`.
    Job,
    /// The enum whose variants hold closures (see [`kept`]).
    Kept,
    /// `Result<Fn() -> Void, Str>`, the closure with this ceiling.
    Held(Ceil),
    /// A closure's own name in its body, if it has a parameter without a
    /// ceiling. It is called there, and not passed on or given another name:
    /// under a ceiling the Rust checker takes such a closure to run what it is
    /// passed until it has seen the whole body, and refuses it.
    Itself(Vec<Slot>, Box<Slot>),
    /// A name that is taken but never used: one an earlier statement of the
    /// block bound, which the core has no longer in scope.
    Taken,
}

/// `Fn() -> Void`.
fn nullary() -> Ty {
    Ty::Fn(Vec::new(), Box::new(VOID))
}

const VOID: Slot = (Ty::Base("Void"), Ceil::None);

/// The variants of `Kept`, with what each carries.
fn kept() -> Vec<(&'static str, Option<Slot>)> {
    let takes = |ceil| Ty::Fn(vec![(nullary(), ceil)], Box::new(VOID));
    vec![
        ("Any", Some((nullary(), Ceil::None))),
        ("Hw", Some((nullary(), Ceil::Hardware))),
        ("Syn", Some((nullary(), Ceil::Synthesis))),
        ("Sqn", Some((nullary(), Ceil::Sequencing))),
        ("Key", Some((nullary(), Ceil::Key))),
        ("Takes", Some((takes(Ceil::None), Ceil::None))),
        ("TakesSyn", Some((takes(Ceil::Synthesis), Ceil::Hardware))),
        ("Gives", Some((Ty::Fn(Vec::new(), Box::new((Ty::result("DnaFile"), Ceil::None))), Ceil::None))),
        ("Text", Some((Ty::Base("Str"), Ceil::None))),
        ("Stored", Some((Ty::Base("DnaFile"), Ceil::None))),
        ("Todo", Some((Ty::Job, Ceil::None))),
        ("Pooled", Some((Ty::Pool(PTy::Prof("Illumina")), Ceil::None))),
        ("Made", Some((Ty::result("DnaFile"), Ceil::None))),
        ("Maybe", Some((Ty::Held(Ceil::Synthesis), Ceil::None))),
        ("Nothing", None),
    ]
}

impl Ty {
    /// What the `Ok` of a `Result` holds.
    fn ok(&self) -> Option<Slot> {
        match self {
            Ty::Res(ok, _) => Some(((**ok).clone(), Ceil::None)),
            Ty::Held(k) => Some((nullary(), *k)),
            _ => None,
        }
    }

    /// Whether a `match` takes it.
    fn comes_apart(&self) -> bool {
        matches!(self, Ty::Job | Ty::Res(..) | Ty::Kept | Ty::Held(_))
    }

    fn is_fn(&self) -> bool {
        matches!(self, Ty::Fn(..))
    }

    /// The type with a call's profiles for a generic function's parameters.
    fn with(&self, inst: &Inst) -> Ty {
        match self {
            Ty::Pool(PTy::Var(v)) => Ty::Pool(inst.iter().find(|(w, _)| w == v).map_or(PTy::Var(v), |(_, p)| p.clone())),
            _ => self.clone(),
        }
    }

    fn result(ok: &'static str) -> Ty {
        Ty::Res(Box::new(Ty::Base(ok)), Box::new(Ty::Base("Str")))
    }

    /// The NucleScript type, with `k` as the ceiling of a closure's.
    fn nsl(&self, k: Ceil) -> String {
        match self {
            // A ceiling at the end is that of what is returned, if that is a
            // closure.
            Ty::Fn(params, ret) => format!("Fn({}) -> {}{}", params.iter().map(|(t, c)| t.nsl(*c)).collect::<Vec<_>>().join(", "), ret.0.nsl(ret.1), k.nsl()),
            Ty::Pool(PTy::Prof(p)) | Ty::Pool(PTy::Var(p)) => format!("Pool<{p}>"),
            Ty::Base(b) => b.to_string(),
            Ty::Res(t, e) => format!("Result<{}, {}>", t.nsl(Ceil::None), e.nsl(Ceil::None)),
            Ty::Job => "Job".to_string(),
            Ty::Kept => "Kept".to_string(),
            Ty::Held(c) => format!("Result<{}, Str>", nullary().nsl(*c)),
            Ty::Itself(..) | Ty::Taken => unreachable!("never written down"),
        }
    }

    /// The Lean checker's, the same way.
    fn lean(&self, k: Ceil, out: &mut Vec<String>) {
        match self {
            Ty::Fn(params, ret) => {
                out.extend(["fn".to_string(), k.lean().to_string(), params.len().to_string()]);
                params.iter().for_each(|(t, c)| t.lean(*c, out));
                ret.0.lean(ret.1, out);
            }
            Ty::Pool(PTy::Prof(p)) => out.extend(["pool".to_string(), p.to_string()]),
            Ty::Pool(PTy::Var(v)) => out.extend(["poolv".to_string(), v.to_string()]),
            Ty::Base(b) => out.extend(["base".to_string(), b.to_string()]),
            Ty::Res(t, e) => {
                out.push("res".to_string());
                t.lean(Ceil::None, out);
                e.lean(Ceil::None, out);
            }
            Ty::Job => out.extend(["enum".to_string(), "Job".to_string()]),
            Ty::Kept => out.extend(["enum".to_string(), "Kept".to_string()]),
            Ty::Held(c) => {
                out.push("res".to_string());
                nullary().lean(*c, out);
                Ty::Base("Str").lean(Ceil::None, out);
            }
            Ty::Itself(..) | Ty::Taken => unreachable!("never written down"),
        }
    }
}

#[derive(Clone)]
enum Op {
    Store,
    SimulateStore,
    Retrieve,
    Delete(bool),
    Synthesise(bool),
    Sequence(bool),
}

impl Op {
    /// The type of its result, for the operations that have one.
    fn gives(&self) -> Ty {
        match self {
            Op::Store | Op::SimulateStore => Ty::result("DnaFile"),
            Op::Delete(_) => Ty::result("Void"),
            Op::Synthesise(_) => Ty::Pool(PTy::Prof("Twist")),
            Op::Sequence(_) => Ty::Pool(PTy::Prof("Illumina")),
            Op::Retrieve => unreachable!("`retrieve` has no value"),
        }
    }
}

/// The profiles a call gives a generic function's type parameters.
type Inst = Vec<(&'static str, PTy)>;

/// Where a value comes from: a name, or an expression written in place.
#[derive(Clone)]
enum Src {
    Name(Name),
    Op(Op),
    /// A call to a function.
    Call(String, Vec<Src>, Inst),
    /// A call to a closure, an `St::Call`.
    Run(Box<St>),
    /// A closure literal, with what it returns.
    Closure(Params, Box<Slot>, Box<St>),
    /// Anything else that has a value.
    Value(Box<Value>),
    /// `(...)?`, with the type it gives.
    Try(Box<Src>, Box<Slot>),
}

/// Parameters, each with its ceiling (a closure's) and its type.
type Params = Vec<(Name, Ceil, Ty)>;

/// A block the checker resolves.
#[derive(Clone, Copy, PartialEq)]
enum Block {
    /// The branch an `if` takes.
    Then,
    /// The other one, of an `if` that does not take the first.
    Else,
    /// A loop over a list of this many quoted names.
    For(usize),
}

/// An expression whose value is no closure.
#[derive(Clone)]
enum Value {
    /// What `store` (`Result<DnaFile, Str>`) or `delete` (`Result<Void,
    /// Str>`) gives back.
    Outcome(Op),
    /// `Job::Keep` or `Job::Wipe("why")`.
    Job(&'static str),
    /// `Kept::Tag(...)`.
    Kept(&'static str, Option<Src>),
    /// `Ok(...)`, for a `Result` of this type.
    Ok(Src, Ty),
    /// `Err("why")`.
    Err(Ty),
}

impl Value {
    fn ty(&self) -> Ty {
        match self {
            Value::Outcome(op) => op.gives(),
            Value::Job(_) => Ty::Job,
            Value::Kept(..) => Ty::Kept,
            Value::Ok(_, ty) | Value::Err(ty) => ty.clone(),
        }
    }
}

/// A statement of the core calculus.
#[derive(Clone)]
enum St {
    Op(Op),
    /// Nothing, written for Lean as an operation without an effect.
    Skip,
    Seq(Box<St>, Box<St>),
    /// Either side may run: written in NucleScript as a `match` whose arms
    /// call one helper function each.
    Alt(Box<St>, Box<St>),
    /// A closure with its own parameters, and what it returns.
    Closure(Name, Ceil, Params, Box<Slot>, Box<St>, Box<St>),
    /// Another name for a value, whose type and ceiling it repeats.
    Alias(Name, Name, Ty, Ceil, Box<St>),
    /// A closure the checker cannot see into: written as a function that
    /// returns it, or as a closure of the name given last that does.
    Opaque(Name, Ceil, Params, Box<Slot>, Box<St>, Box<St>, Option<Name>),
    /// A call to a closure, with the types of its parameters and of what it
    /// returns as its own type gives them, and, if that is used, the name that
    /// holds it and what follows.
    Call(Name, Vec<Name>, Vec<Slot>, Box<Slot>, Option<(Name, Box<St>)>),
    /// A call to a function, with the profiles its type parameters take and
    /// what it returns, and the same.
    CallFn(String, Vec<Src>, Inst, Box<Slot>, Option<(Name, Box<St>)>),
    /// What a function or closure returns, of this type: the name its last
    /// `let` gave it.
    Ret(Name, Box<Slot>),
    /// Runs zero or more times: written as a loop over a pool's files.
    Loop(Name, Box<St>),
    /// The statement in a block, with what the block's other branch holds,
    /// which does not run.
    In(Block, Box<St>, Option<Box<St>>),
    /// Only the `let` this statement starts with is in the block. The rest
    /// comes after it, and still sees the name.
    LetIn(Block, Box<St>),
    /// A loop over closures: a copy of the statement for each, in which the
    /// name stands for it.
    ForEach(Name, Ceil, Vec<Name>, Box<St>),
    /// A call written as an argument to `note`, which takes a `Void` and does
    /// nothing, this many times over.
    Noted(usize, Box<St>),
    /// A function declared in a block, where nothing can call it. In a
    /// function's or closure's body, for which the last is true, the Rust
    /// checker reports what it would do as the body's; written out at the
    /// top level it is gone. A missing confirmation in it stops nothing.
    Nested(Block, String, Op, bool),
    Let(Name, Value, Box<St>),
    /// `let x: T = y?`.
    Try(Name, Box<Slot>, Src, Box<St>),
    /// A `match` on an enum or a `Result`; a wildcard arm may end it.
    Match(Src, Vec<(&'static str, Name, Arm)>, Option<Box<St>>),
}

/// What a `match` arm does.
#[derive(Clone)]
enum Arm {
    /// Calls a helper function holding the statement.
    Helper(St),
    /// Makes this call itself, or is this `match`, where the pattern's name is
    /// in scope.
    Here(St),
}

struct Function {
    name: String,
    params: Params,
    returns: Slot,
    body: St,
}

impl Function {
    fn generic(&self) -> bool {
        self.params.iter().any(|(_, _, t)| matches!(t, Ty::Pool(PTy::Var(_))))
    }
}

/// The pools the program declares, with their profiles.
const POOLS: [(&str, &str); 2] = [("p0", "Illumina"), ("p1", "Twist")];

/// The variants of `Job`, and of a `Result`.
const JOB_TAGS: [&str; 2] = ["Keep", "Wipe"];
const RESULT_TAGS: [&str; 2] = ["Ok", "Err"];

/// The names in scope, innermost last.
type Scope = Vec<(Name, Ty, Ceil)>;

/// The bindings a use can reach: the last one of each name.
fn visible(scope: &Scope) -> Scope {
    let mut seen = HashSet::new();
    let mut out: Scope = scope.iter().rev().filter(|(x, _, _)| seen.insert(x.written.clone())).cloned().collect();
    out.reverse();
    out
}

/// The names a statement leaves bound in the block it is written in.
fn leaves_bound(st: &St, out: &mut Scope) {
    let (x, rest) = match st {
        St::Seq(a, b) => {
            leaves_bound(a, out);
            return leaves_bound(b, out);
        }
        St::Closure(x, _, _, _, _, rest) | St::Alias(x, _, _, _, rest) | St::Opaque(x, _, _, _, _, rest, None) => (x, rest),
        St::Opaque(x, _, _, _, _, rest, Some(maker)) => {
            out.push((maker.clone(), Ty::Taken, Ceil::None));
            (x, rest)
        }
        St::In(_, body, _) | St::LetIn(_, body) | St::ForEach(_, _, _, body) => return leaves_bound(body, out),
        St::Let(x, _, rest) | St::Try(x, _, _, rest) | St::Call(.., Some((x, rest))) | St::CallFn(.., Some((x, rest))) => (x, rest),
        St::Op(_) | St::Skip | St::Alt(..) | St::Call(.., None) | St::CallFn(.., None) | St::Ret(..) | St::Loop(..) | St::Match(..) | St::Noted(..) | St::Nested(..) => {
            return;
        }
    };
    out.push((x.clone(), Ty::Taken, Ceil::None));
    leaves_bound(rest, out);
}

struct Gen {
    rng: StableRng,
    next: usize,
    functions: Vec<Function>,
    /// Whether an operation or a call is written where its value is used.
    in_place: bool,
    /// Whether an `if` or a loop over a list is written anywhere.
    in_block: bool,
    /// Writing the program's own statements, not a body.
    at_top: bool,
    /// Writing a body that returns a `Result`, where a `?` may stand.
    may_try: bool,
}

impl Gen {
    fn new(seed: u64) -> Self {
        Gen { rng: StableRng::seed_from_u64(seed), next: 0, functions: Vec::new(), in_place: false, in_block: false, at_top: false, may_try: false }
    }

    fn name(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn chance(&mut self, p: f64) -> bool {
        self.rng.gen_f64() < p
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.rng.gen_range(0..items.len())].clone()
    }

    /// A new binding's name, now and then written like one of `taken`.
    fn fresh(&mut self, prefix: &str, taken: &[String]) -> Name {
        let unique = self.name(prefix);
        let written = if !taken.is_empty() && self.chance(0.4) { self.pick(taken) } else { unique.clone() };
        Name { written, unique }
    }

    /// Every name a parameter, a pattern or a loop's file may reuse: all of
    /// them, whatever they stand for.
    fn any_name(&self, scope: &Scope) -> Vec<String> {
        visible(scope).into_iter().map(|(x, _, _)| x.written).chain(self.functions.iter().map(|f| f.name.clone())).collect()
    }

    /// Every name a `let` may reuse: the checker refuses one that names a
    /// closure, a pool or a `Result` in scope, or a declared pool even where
    /// something hides it (`E-BINDING-DUPLICATE`).
    fn let_name(&mut self, prefix: &str, scope: &Scope) -> Name {
        let visible = visible(scope);
        let refused = |ty: &Ty| !matches!(ty, Ty::Base(_) | Ty::Job | Ty::Kept);
        let declared = |n: &str| POOLS.iter().any(|(p, _)| *p == n);
        let free: Vec<String> =
            self.any_name(scope).into_iter().filter(|n| !declared(n) && !visible.iter().any(|(x, ty, _)| x.written == *n && refused(ty))).collect();
        self.fresh(prefix, &free)
    }

    fn ceiling(&mut self) -> Ceil {
        match self.rng.gen_range(0..8) {
            0 => Ceil::Hardware,
            1 => Ceil::Synthesis,
            2 => Ceil::Sequencing,
            3 => Ceil::Key,
            _ => Ceil::None,
        }
    }

    /// A ceiling for a closure of type `ty`: none where the text would give it
    /// to the closure this one returns.
    fn ceiling_for(&mut self, ty: &Ty) -> Ceil {
        match ty {
            Ty::Fn(_, ret) if !ret.0.is_fn() => self.ceiling(),
            _ => Ceil::None,
        }
    }

    /// What a closure returns: mostly nothing.
    fn returned(&mut self, scope: &Scope) -> Slot {
        if self.chance(0.7) {
            return VOID;
        }
        match self.rng.gen_range(0..6) {
            0 => (Ty::result("DnaFile"), Ceil::None),
            1 => (Ty::result("Void"), Ceil::None),
            2 => (Ty::Kept, Ceil::None),
            3 => (Ty::Job, Ceil::None),
            4 => (nullary(), self.ceiling()),
            // Something it can see, if that is a value it can give back.
            _ => {
                let seen: Vec<Slot> = visible(scope).into_iter().map(|(_, t, k)| (t, k)).filter(|(t, _)| matches!(t, Ty::Pool(_) | Ty::Held(_) | Ty::Base("DnaFile" | "Str"))).collect();
                if seen.is_empty() { (Ty::Job, Ceil::None) } else { self.pick(&seen) }
            }
        }
    }

    /// The end of a body that returns `ret`: its last `let`, of that type or
    /// of what the `Result` it returns holds. `None` if there is nothing of
    /// that type.
    fn last(&mut self, scope: &Scope, ret: &Slot, depth: u32) -> Option<St> {
        let (ty, k) = ret;
        let x = self.fresh("last", &[]);
        let done = || Box::new(St::Ret(x.clone(), Box::new(ret.clone())));
        let named: Vec<Name> = visible(scope).into_iter().filter(|(_, t, c)| t == ty && c == k).map(|(y, _, _)| y).collect();
        // Now and then a value of another type under this one, which both
        // checkers must refuse. (What a `Result` holds is one the core takes
        // for its `Ok`.)
        if self.chance(0.02) {
            let others: Vec<Name> = visible(scope).into_iter().filter(|(_, t, _)| *t != Ty::Taken && t != ty && ty.ok().is_none_or(|(ok, _)| ok != *t)).map(|(y, _, _)| y).collect();
            if !others.is_empty() {
                return Some(St::Alias(x.clone(), self.pick(&others), ty.clone(), *k, done()));
            }
        }
        if let (Some(ok), true) = (ty.ok(), self.chance(0.3)) {
            if let Some(src) = self.a_result(scope, ty, depth) {
                return Some(St::Try(x.clone(), Box::new(ok), src, done()));
            }
        }
        if !named.is_empty() && self.chance(0.6) {
            return Some(St::Alias(x.clone(), self.pick(&named), ty.clone(), *k, done()));
        }
        Some(match ty {
            Ty::Fn(types, gives) => {
                let (params, gives) = (self.params_for(scope, types), gives.clone());
                let body = self.body(scope, Some((&x, *k)), &params, &gives, depth);
                St::Closure(x.clone(), *k, params, gives, Box::new(body), done())
            }
            Ty::Res(ok, _) => St::Let(x.clone(), Value::Outcome(if **ok == Ty::Base("Void") { Op::Delete(self.confirmed()) } else { Op::Store }), done()),
            Ty::Kept => St::Let(x.clone(), self.keep(scope, depth), done()),
            Ty::Job => St::Let(x.clone(), Value::Job(self.pick(&JOB_TAGS)), done()),
            _ if !named.is_empty() => St::Alias(x.clone(), self.pick(&named), ty.clone(), *k, done()),
            Ty::Held(_) => {
                let Some(Src::Value(value)) = self.result_of_closure(scope, ty, depth) else { unreachable!("it is written out") };
                St::Let(x.clone(), *value, done())
            }
            _ => return None,
        })
    }

    /// `Ok(...)` or `Err(...)`, for a `Result` that holds a closure: any that
    /// takes nothing, whatever ceiling it has itself.
    fn result_of_closure(&mut self, scope: &Scope, ty: &Ty, depth: u32) -> Option<Src> {
        if self.chance(0.2) {
            return Some(Src::Value(Box::new(Value::Err(ty.clone()))));
        }
        let named = self.args(scope, &[nullary()]).map(|mut names| Src::Name(names.remove(0)));
        let held = match named {
            Some(name) if self.chance(0.5) => name,
            _ => self.in_place(scope, &nullary(), depth)?,
        };
        Some(Src::Value(Box::new(Value::Ok(held, ty.clone()))))
    }

    /// The types of the `Result`s a name in scope has or a call gives, all of
    /// them or those that hold a value of type `held`.
    fn results(&self, scope: &Scope, held: Option<&Ty>) -> Vec<Ty> {
        let given = |t: &Ty| if let Ty::Fn(_, ret) | Ty::Itself(_, ret) = t { vec![t.clone(), ret.0.clone()] } else { vec![t.clone()] };
        let named = visible(scope).into_iter().flat_map(|(_, t, _)| given(&t));
        let called = self.callable_functions(scope).into_iter().map(|i| self.functions[i].returns.0.clone());
        named.chain(called).filter(|t| t.ok().is_some_and(|(ok, _)| held.is_none_or(|held| ok == *held))).collect()
    }

    /// A `Result` of this type to take apart, if there is one. Written out it
    /// would not say its type.
    fn a_result(&mut self, scope: &Scope, ty: &Ty, depth: u32) -> Option<Src> {
        let named = self.args(scope, std::slice::from_ref(ty)).map(|mut names| Src::Name(names.remove(0)));
        if named.is_some() && self.chance(0.5) {
            return named;
        }
        match self.in_place(scope, ty, depth) {
            Some(Src::Value(_)) | None => named,
            made => made,
        }
    }

    /// Names for the parameters of a closure of a type that takes these.
    fn params_for(&mut self, scope: &Scope, types: &[Slot]) -> Params {
        let names = self.any_name(scope);
        let mut params: Params = Vec::new();
        for (t, c) in types {
            let free: Vec<String> = names.iter().filter(|n| !params.iter().any(|(p, _, _)| p.written == **n)).cloned().collect();
            params.push((self.fresh("k", &free), *c, t.clone()));
        }
        params
    }

    fn confirmed(&mut self) -> bool {
        // Now and then a confirmation is missing, which both checkers must refuse.
        !self.chance(0.05)
    }

    fn op(&mut self) -> Op {
        let confirmed = self.confirmed();
        match self.rng.gen_range(0..9) {
            0 | 1 => Op::Store,
            2 => Op::SimulateStore,
            3 => Op::Retrieve,
            4 | 5 => Op::Delete(confirmed),
            6 | 7 => Op::Synthesise(confirmed),
            _ => Op::Sequence(confirmed),
        }
    }

    /// The functions a call can reach by name: not one whose name stands
    /// for a closure in scope. One hidden by anything else is still called.
    fn callable_functions(&self, scope: &Scope) -> Vec<usize> {
        let visible = visible(scope);
        let hidden = |name: &str| visible.iter().any(|(x, ty, _)| x.written == name && matches!(ty, Ty::Fn(..) | Ty::Itself(..) | Ty::Taken));
        (0..self.functions.len()).filter(|&i| !hidden(&self.functions[i].name)).collect()
    }

    /// A statement that names nothing local: the body of a branch, a match
    /// arm or a closure returned by a function, all written as functions
    /// of their own.
    fn closed(&mut self, depth: u32) -> St {
        let may_try = std::mem::replace(&mut self.may_try, false);
        let closed = self.closed_here(depth);
        self.may_try = may_try;
        closed
    }

    fn closed_here(&mut self, depth: u32) -> St {
        if depth > 0 && self.chance(0.3) {
            return St::Seq(Box::new(self.closed(depth - 1)), Box::new(self.closed(depth - 1)));
        }
        if self.chance(0.25) {
            if let Some(call) = self.call_function(&Vec::new(), 1, false) {
                return call;
            }
        }
        St::Op(self.op())
    }

    /// A closure's own parameters, sometimes none.
    fn own_params(&mut self, scope: &Scope) -> Params {
        if !self.chance(0.4) {
            return Vec::new();
        }
        let names = self.any_name(scope);
        // In a generic function, its type parameter's pools too.
        let generic = scope.iter().any(|(_, t, _)| matches!(t, Ty::Pool(PTy::Var(_))));
        let mut params: Params = Vec::new();
        for _ in 0..self.rng.gen_range(1..3) {
            let ty = if self.chance(0.7) { nullary() } else { self.param_type(generic) };
            let ceiling = if self.chance(0.5) { self.ceiling_for(&ty) } else { Ceil::None };
            let free: Vec<String> = names.iter().filter(|n| !params.iter().any(|(p, _, _)| p.written == **n)).cloned().collect();
            params.push((self.fresh("k", &free), ceiling, ty));
        }
        params
    }

    /// The scope of a closure's body: its own name, which it may call itself
    /// by, then its parameters.
    fn body_scope(scope: &Scope, own: Option<(&Name, Ceil)>, params: &Params, returns: &Slot) -> Scope {
        let mut inner = scope.clone();
        inner.extend(own.map(|(x, k)| {
            let free = params.iter().any(|(_, c, t)| t.is_fn() && *c == Ceil::None);
            match own_type(params, returns) {
                Ty::Fn(types, ret) if free => (x.clone(), Ty::Itself(types, ret), k),
                ty => (x.clone(), ty, k),
            }
        }));
        inner.extend(params.iter().map(|(p, c, t)| (p.clone(), t.clone(), *c)));
        inner
    }

    /// A closure's body, written in `scope`.
    fn body(&mut self, scope: &Scope, own: Option<(&Name, Ceil)>, params: &Params, returns: &Slot, depth: u32) -> St {
        let (at_top, may_try) = (std::mem::replace(&mut self.at_top, false), self.may_try);
        let body = self.returning(&Self::body_scope(scope, own, params, returns), returns, depth);
        (self.at_top, self.may_try) = (at_top, may_try);
        body
    }

    /// A body in `scope`, and what it returns. There has to be something of
    /// that type.
    fn returning(&mut self, scope: &Scope, returns: &Slot, depth: u32) -> St {
        let in_result = returns.0.ok().is_some();
        let body = self.stmt(scope, depth, in_result);
        self.may_try = in_result;
        if *returns == VOID {
            return body;
        }
        let mut after = scope.clone();
        leaves_bound(&body, &mut after);
        // What the body took the name of cannot be given back: then there is
        // no more to the body than that.
        match self.last(&after, returns, depth.min(1)) {
            Some(last) => St::Seq(Box::new(body), Box::new(last)),
            None => self.last(scope, returns, depth.min(1)).expect("only what is in scope is returned"),
        }
    }

    /// A block, and for one with a second branch, what that branch holds.
    fn block(&mut self, scope: &Scope, most_items: usize) -> (Block, Option<Box<St>>) {
        self.in_block = true;
        let block = match self.rng.gen_range(0..3) {
            0 => Block::Then,
            1 => Block::Else,
            _ => Block::For(self.rng.gen_range(1..most_items + 1)),
        };
        let other = if !matches!(block, Block::For(_)) && self.chance(0.7) { Some(Box::new(self.idle(scope))) } else { None };
        (block, other)
    }

    /// What a branch that is not taken holds: anything at all, since it does
    /// not run, but written without functions of its own, which would be
    /// checked like any other.
    fn idle(&mut self, scope: &Scope) -> St {
        let op = St::Op(self.op());
        if self.chance(0.4) {
            return self.call_closure(scope, None, false).unwrap_or(op);
        }
        if self.chance(0.6) {
            let x = self.let_name("c", scope);
            let body = St::Op(self.op());
            return St::Closure(x, self.ceiling(), vec![], Box::new(VOID), Box::new(body), Box::new(op));
        }
        op
    }

    /// Whether a loop can go round `body` twice: what the first copy binds
    /// is still bound in the second, which matters if it takes a name
    /// something else has.
    fn repeats(body: &St) -> bool {
        let mut bound = Vec::new();
        leaves_bound(body, &mut bound);
        bound.iter().all(|(x, _, _)| x.written == x.unique)
    }

    /// One name from `scope` of each type in `types`, to pass to a call, or
    /// `None` if the scope has none of some type.
    fn args(&mut self, scope: &Scope, types: &[Ty]) -> Option<Vec<Name>> {
        let visible = visible(scope);
        types
            .iter()
            .map(|ty| {
                let fitting: Vec<Name> = visible.iter().filter(|(_, t, _)| t == ty).map(|(x, _, _)| x.clone()).collect();
                if fitting.is_empty() {
                    None
                } else {
                    Some(self.pick(&fitting))
                }
            })
            .collect()
    }

    /// An expression of type `ty` that is not a name: an operation, or a
    /// call whose arguments may be such expressions again.
    fn in_place(&mut self, scope: &Scope, ty: &Ty, depth: u32) -> Option<Src> {
        let confirmed = self.confirmed();
        self.in_place = true;
        if depth > 0 && self.may_try && self.chance(0.3) {
            // What a `?` takes out of a `Result` that holds one.
            let results = self.results(scope, Some(ty));
            if !results.is_empty() {
                let result = self.pick(&results);
                if let (Some(src), Some(ok)) = (self.a_result(scope, &result, depth - 1), result.ok()) {
                    return Some(Src::Try(Box::new(src), Box::new(ok)));
                }
            }
        }
        let makers: Vec<Name> = visible(scope).into_iter().filter(|(_, t, _)| matches!(t, Ty::Fn(_, ret) | Ty::Itself(_, ret) if ret.0 == *ty)).map(|(x, _, _)| x).collect();
        if !makers.is_empty() && self.chance(0.4) {
            let maker = self.pick(&makers);
            if let Some(call) = self.call_closure(scope, Some(&maker), false) {
                return Some(Src::Run(Box::new(call)));
            }
        }
        let calls: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| self.functions[i].returns.0 == *ty).collect();
        if depth > 0 && !calls.is_empty() && self.chance(0.5) {
            let f = self.pick(&calls);
            let (name, params) = (self.functions[f].name.clone(), self.functions[f].params.clone());
            if let Some((args, inst)) = self.fn_args(scope, &params, depth - 1) {
                // A pool of the profile the call gives is not always the one
                // that was asked for.
                if self.functions[f].returns.0.with(&inst) == *ty {
                    return Some(Src::Call(name, args, inst));
                }
            }
        }
        match ty {
            _ if *ty == Ty::result("DnaFile") => {
                Some(Src::Op(if self.chance(0.8) { Op::Store } else { Op::SimulateStore }))
            }
            _ if *ty == Ty::result("Void") => Some(Src::Op(Op::Delete(confirmed))),
            Ty::Pool(PTy::Prof("Twist")) => Some(Src::Op(Op::Synthesise(confirmed))),
            Ty::Pool(PTy::Prof("Illumina")) => Some(Src::Op(Op::Sequence(confirmed))),
            Ty::Fn(types, ret) => {
                let params = self.params_for(scope, types);
                let body = self.body(scope, None, &params, ret, depth);
                Some(Src::Closure(params, ret.clone(), Box::new(body)))
            }
            Ty::Kept => Some(Src::Value(Box::new(self.keep(scope, depth)))),
            Ty::Held(_) => self.result_of_closure(scope, ty, depth.saturating_sub(1)),
            Ty::Job => Some(Src::Value(Box::new(Value::Job(self.pick(&JOB_TAGS))))),
            _ => None,
        }
    }

    /// `Kept::Tag(...)`, with a name from `scope` in it or a closure written
    /// in place.
    fn keep(&mut self, scope: &Scope, depth: u32) -> Value {
        loop {
            let (tag, carried) = self.pick(&kept());
            let Some((ty, _)) = carried else { return Value::Kept(tag, None) };
            let named = self.args(scope, std::slice::from_ref(&ty)).map(|mut names| Src::Name(names.remove(0)));
            let payload = match named {
                Some(name) if self.chance(0.5) => Some(name),
                _ if ty.is_fn() || ty.comes_apart() => self.in_place(scope, &ty, depth),
                named => named,
            };
            if payload.is_some() {
                return Value::Kept(tag, payload);
            }
        }
    }

    /// Arguments for a call to a function with `params` from `scope`, and
    /// the profiles its type parameters take: the first pool passed for a
    /// `Pool<P>` fixes `P`, as the Rust checker infers it. Now and then a
    /// pool of another profile is passed, which both checkers must refuse.
    fn fn_args(&mut self, scope: &Scope, params: &[(Name, Ceil, Ty)], depth: u32) -> Option<(Vec<Src>, Inst)> {
        let mut inst: Inst = Vec::new();
        let mut args = Vec::new();
        let pools: Vec<(Name, PTy)> = visible(scope).into_iter().filter_map(|(x, t, _)| if let Ty::Pool(p) = t { Some((x, p)) } else { None }).collect();
        for (_, _, want) in params {
            let bound = match want {
                Ty::Pool(PTy::Var(v)) => inst.iter().find(|(w, _)| w == v).map(|(_, p)| p.clone()),
                Ty::Pool(p) => Some(p.clone()),
                _ => None,
            };
            if self.chance(0.4) {
                let exact = match (want, &bound) {
                    (Ty::Pool(_), Some(p)) => Ty::Pool(p.clone()),
                    (Ty::Pool(_), None) => Ty::Pool(PTy::Prof(self.pick(&POOLS).1)),
                    _ => want.clone(),
                };
                if let Some(src) = self.in_place(scope, &exact, depth) {
                    if let (Ty::Pool(PTy::Var(v)), None, Ty::Pool(p)) = (want, &bound, exact) {
                        inst.push((v, p));
                    }
                    args.push(src);
                    continue;
                }
            }
            let arg = match want {
                Ty::Pool(PTy::Var(v)) => match bound {
                    Some(bound) => {
                        let fitting: Vec<Name> = pools.iter().filter(|(_, p)| *p == bound || self.chance(0.03)).map(|(x, _)| x.clone()).collect();
                        if fitting.is_empty() {
                            return None;
                        }
                        self.pick(&fitting)
                    }
                    None => {
                        if pools.is_empty() {
                            return None;
                        }
                        let (x, p) = self.pick(&pools);
                        inst.push((v, p));
                        x
                    }
                },
                Ty::Pool(PTy::Prof(_)) if self.chance(0.03) && !pools.is_empty() => self.pick(&pools).0,
                _ => self.args(scope, std::slice::from_ref(want))?.remove(0),
            };
            args.push(Src::Name(arg));
        }
        Some((args, inst))
    }

    /// A call to a function, if the scope has what one takes; `only` one that
    /// returns nothing.
    fn call_function(&mut self, scope: &Scope, depth: u32, only: bool) -> Option<St> {
        let calls: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| !only || self.functions[i].returns == VOID).collect();
        if calls.is_empty() {
            return None;
        }
        let f = self.pick(&calls);
        let (name, params, (ty, k)) = (self.functions[f].name.clone(), self.functions[f].params.clone(), self.functions[f].returns.clone());
        let (args, inst) = self.fn_args(scope, &params, depth)?;
        let returns = Box::new((ty.with(&inst), k));
        Some(St::CallFn(name, args, inst, returns, None))
    }

    /// A call to a closure in scope, `only` if it is given; `void` if it has to
    /// return nothing.
    fn call_closure(&mut self, scope: &Scope, only: Option<&Name>, void: bool) -> Option<St> {
        let callable: Vec<(Name, Vec<Slot>, Box<Slot>)> = visible(scope)
            .into_iter()
            .filter(|(x, _, _)| only.is_none_or(|only| only.unique == x.unique))
            .filter_map(|(x, t, _)| if let Ty::Fn(params, ret) | Ty::Itself(params, ret) = t { Some((x, params, ret)) } else { None })
            .filter(|(_, _, ret)| !void || **ret == VOID)
            .collect();
        if callable.is_empty() {
            return None;
        }
        let (x, ty, ret) = self.pick(&callable);
        let mut args = self.args(scope, &ty.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>())?;
        // Now and then a call passes one closure too many, which both
        // checkers must refuse.
        if self.chance(0.02) {
            if let Some(extra) = self.args(scope, &[nullary()]) {
                args.extend(extra);
            }
        }
        Some(St::Call(x, args, ty, ret, None))
    }

    /// The call, and what follows it with a name for what it returned.
    fn followed(&mut self, call: St, scope: &Scope, depth: u32, in_result: bool) -> St {
        let (St::Call(.., ret, _) | St::CallFn(.., ret, _)) = &call else { unreachable!("not a call") };
        if **ret == VOID || depth == 0 {
            return call;
        }
        let v = self.let_name("got", scope);
        let mut inner = scope.clone();
        inner.push((v.clone(), ret.0.clone(), ret.1));
        let rest = Some((v, Box::new(self.stmt(&inner, depth - 1, in_result))));
        match call {
            St::Call(x, args, types, ret, _) => St::Call(x, args, types, ret, rest),
            St::CallFn(f, args, inst, ret, _) => St::CallFn(f, args, inst, ret, rest),
            _ => unreachable!("not a call"),
        }
    }

    /// A `match` on a value of type `ty`.
    fn match_on(&mut self, scope: &Scope, src: Src, ty: Ty) -> St {
        let kept_enum = ty == Ty::Kept;
        let plain = |ty: Ty| Some((ty, Ceil::None));
        let carried: Vec<(&'static str, Option<Slot>)> = match ty {
            Ty::Job => vec![(JOB_TAGS[0], None), (JOB_TAGS[1], plain(Ty::Base("Str")))],
            Ty::Res(ok, err) => vec![(RESULT_TAGS[0], plain(*ok)), (RESULT_TAGS[1], plain(*err))],
            Ty::Held(k) => vec![(RESULT_TAGS[0], Some((nullary(), k))), (RESULT_TAGS[1], plain(Ty::Base("Str")))],
            Ty::Kept => {
                // Mostly a few of them and a wildcard.
                let all = kept();
                if self.chance(0.1) { all } else { all.into_iter().filter(|_| self.chance(0.4)).collect() }
            }
            _ => unreachable!(),
        };
        let whole = !kept_enum || carried.len() == kept().len();
        let mut arms: Vec<(&'static str, Name, Arm)> = Vec::new();
        for (tag, slot) in carried {
            let (z, arm) = self.arm(scope, slot);
            arms.push((tag, z, arm));
        }
        let mut wildcard = None;
        if !whole {
            wildcard = Some(Box::new(self.closed(1)));
        } else if self.chance(0.25) {
            // A wildcard arm for the last variant.
            arms.pop();
            wildcard = Some(Box::new(self.closed(1)));
        } else if self.chance(0.05) {
            // An arm left out, which both checkers must refuse.
            let i = self.rng.gen_range(0..arms.len());
            arms.remove(i);
        }
        St::Match(src, arms, wildcard)
    }

    /// The arm for a variant carrying a value of this type.
    fn arm(&mut self, scope: &Scope, carried: Option<Slot>) -> (Name, Arm) {
        let mut inner = scope.clone();
        let z = if carried.is_some() {
            let names = self.any_name(scope);
            self.fresh("z", &names)
        } else {
            self.fresh("z", &[])
        };
        if let Some((ty, ceiling)) = &carried {
            inner.push((z.clone(), ty.clone(), *ceiling));
        }
        if matches!(carried, Some((Ty::Fn(..), _))) && self.chance(0.6) {
            if let Some(call) = self.call_closure(&inner, Some(&z), true) {
                return (z, Arm::Here(call));
            }
        }
        if let Some((ty, _)) = carried.filter(|(ty, _)| ty.comes_apart()) {
            if self.chance(0.4) {
                let matched = self.match_on(&inner, Src::Name(z.clone()), ty);
                return (z, Arm::Here(matched));
            }
        }
        if self.chance(0.5) {
            let call = if self.chance(0.5) { self.call_closure(&inner, None, true) } else { self.call_function(&inner, 1, true) };
            if let Some(call) = call {
                return (z, Arm::Here(call));
            }
        }
        (z, Arm::Helper(self.closed(1)))
    }

    /// Two closures, and loops over them inside one another, two or three
    /// deep.
    fn nested_loops(&mut self, scope: &Scope) -> St {
        self.in_block = true;
        let mut inner = scope.clone();
        let mut bound = Vec::new();
        for _ in 0..2 {
            let x = self.let_name("c", &inner);
            inner.push((x.clone(), nullary(), Ceil::None));
            bound.push((x, self.op()));
        }
        let levels = self.rng.gen_range(2..4);
        let loops = self.loops(&inner, levels);
        bound.into_iter().rev().fold(loops, |rest, (x, op)| St::Closure(x, Ceil::None, vec![], Box::new(VOID), Box::new(St::Op(op)), Box::new(rest)))
    }

    /// `levels` loops, each variable often called what an item of a loop
    /// around it is, and at the bottom a call to one of the closures in
    /// scope, inside another that has a ceiling or is passed to a function.
    fn loops(&mut self, scope: &Scope, levels: usize) -> St {
        let closures: Scope = visible(scope).into_iter().filter(|(_, t, _)| *t == nullary()).collect();
        if levels == 0 {
            let call = Box::new(St::Call(self.pick(&closures).0, vec![], vec![], Box::new(VOID), None));
            let takes_one = |f: &Function| f.returns == VOID && matches!(&f.params[..], [(_, _, ty)] if *ty == nullary());
            let takers: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| takes_one(&self.functions[i])).collect();
            if !takers.is_empty() && self.chance(0.7) {
                let f = self.pick(&takers);
                return St::CallFn(self.functions[f].name.clone(), vec![Src::Closure(vec![], Box::new(VOID), call)], Vec::new(), Box::new(VOID), None);
            }
            let (c, ceiling) = (self.fresh("c", &[]), self.ceiling());
            return St::Closure(c.clone(), ceiling, vec![], Box::new(VOID), call, Box::new(St::Call(c, vec![], vec![], Box::new(VOID), None)));
        }
        let (item, ty, ceiling) = self.pick(&closures);
        let mut names: Vec<String> = closures.iter().map(|(x, _, _)| x.written.clone()).collect();
        names.extend(self.functions.iter().map(|f| f.name.clone()));
        let hides = |gen: &mut Self, prefix: &str| {
            let unique = gen.name(prefix);
            Name { written: if gen.chance(0.7) { gen.pick(&names) } else { unique.clone() }, unique }
        };
        let each = hides(self, "each");
        let mut inner = scope.clone();
        inner.push((each.clone(), ty, ceiling));
        let body = match self.rng.gen_range(0..6) {
            0 => St::In(self.pick(&[Block::Then, Block::Else]), Box::new(self.loops(&inner, levels - 1)), None),
            1 => {
                // Inside a closure, whose parameter hides one of them too.
                let (c, k) = (self.fresh("c", &[]), hides(self, "k"));
                let params = vec![(k, Ceil::None, nullary())];
                let body = self.loops(&Self::body_scope(&inner, None, &params, &VOID), levels - 1);
                let passed = self.args(&inner, &[nullary()]).expect("the variable is one");
                St::Closure(c.clone(), Ceil::None, params, Box::new(VOID), Box::new(body), Box::new(St::Call(c, passed, vec![(nullary(), Ceil::None)], Box::new(VOID), None)))
            }
            _ => self.loops(&inner, levels - 1),
        };
        St::ForEach(each, ceiling, vec![item], Box::new(body))
    }

    /// A statement in a scope holding the names `scope`, each with its
    /// type; `in_result` when a `?` may end the function it is in.
    fn stmt(&mut self, scope: &Scope, depth: u32, in_result: bool) -> St {
        self.may_try = in_result;
        let with = |x: &Name, ty: Ty, ceil: Ceil| {
            let mut inner = scope.clone();
            inner.push((x.clone(), ty, ceil));
            inner
        };
        loop {
            // A `?` can only stand in a body that returns a `Result`, so there it
            // is written more often.
            let form = if in_result && depth > 0 && self.chance(0.2) { 13 } else { self.rng.gen_range(0..31) };
            match form {
                29 | 30 if depth > 0 => return self.nested_loops(scope),
                10 if depth > 0 => {
                    let names = self.any_name(scope);
                    let file = self.fresh("file", &names);
                    let body = self.stmt(&with(&file, Ty::Base("File"), Ceil::None), depth - 1, false);
                    return St::Loop(file, Box::new(body));
                }
                0 | 1 => return St::Op(self.op()),
                2 if depth > 0 => {
                    let first = self.stmt(scope, depth - 1, in_result);
                    // What the first one bound is still bound in the block.
                    let mut after = scope.clone();
                    leaves_bound(&first, &mut after);
                    return St::Seq(Box::new(first), Box::new(self.stmt(&after, depth - 1, in_result)));
                }
                3 if depth > 0 => return St::Alt(Box::new(self.closed(1)), Box::new(self.closed(1))),
                4 | 5 if depth > 0 => {
                    let x = self.let_name("c", scope);
                    let params = self.own_params(scope);
                    let returns = self.returned(&Self::body_scope(scope, Some((&x, Ceil::None)), &params, &VOID));
                    let ty = own_type(&params, &returns);
                    let ceiling = self.ceiling_for(&ty);
                    let body = self.body(scope, Some((&x, ceiling)), &params, &returns, depth - 1);
                    let rest = self.stmt(&with(&x, ty, ceiling), depth - 1, in_result);
                    return St::Closure(x, ceiling, params, Box::new(returns), Box::new(body), Box::new(rest));
                }
                6 if depth > 0 => {
                    // Another name for any value.
                    let named: Scope = visible(scope).into_iter().filter(|(_, t, _)| !matches!(t, Ty::Itself(..) | Ty::Taken)).collect();
                    if named.is_empty() {
                        continue;
                    }
                    let (y, ty, ceil) = self.pick(&named);
                    let x = self.let_name("a", scope);
                    let rest = self.stmt(&with(&x, ty.clone(), ceil), depth - 1, in_result);
                    return St::Alias(x, y, ty, ceil, Box::new(rest));
                }
                7 if depth > 0 => {
                    let x = self.let_name("o", scope);
                    if self.chance(0.5) {
                        // Returned by a closure, whose name may be that of a
                        // function returning something else.
                        let maker = self.let_name("m", &with(&x, Ty::Taken, Ceil::None));
                        let around = with(&maker, Ty::Taken, Ceil::None);
                        let params = self.own_params(&around);
                        let returns = self.returned(&Self::body_scope(&around, None, &params, &VOID));
                        let ty = own_type(&params, &returns);
                        let ceiling = self.ceiling_for(&ty);
                        let body = self.body(&around, None, &params, &returns, depth - 1);
                        let mut after = around;
                        after.push((x.clone(), ty, ceiling));
                        let rest = self.stmt(&after, depth - 1, in_result);
                        return St::Opaque(x, ceiling, params, Box::new(returns), Box::new(body), Box::new(rest), Some(maker));
                    }
                    // Written inside a function of its own, the body sees
                    // only its own parameters.
                    let params = self.own_params(&Vec::new());
                    let own = Self::body_scope(&Vec::new(), None, &params, &VOID);
                    let returns = if own.is_empty() { VOID } else { self.returned(&own) };
                    let ty = own_type(&params, &returns);
                    let ceiling = self.ceiling_for(&ty);
                    let body = if own.is_empty() { self.closed(1) } else { self.body(&Vec::new(), None, &params, &returns, 1) };
                    let rest = self.stmt(&with(&x, ty, ceiling), depth - 1, in_result);
                    return St::Opaque(x, ceiling, params, Box::new(returns), Box::new(body), Box::new(rest), None);
                }
                17 | 18 if depth > 0 => {
                    let x = self.let_name("t", scope);
                    let value = self.keep(scope, depth - 1);
                    let rest = self.stmt(&with(&x, Ty::Kept, Ceil::None), depth - 1, in_result);
                    return St::Let(x, value, Box::new(rest));
                }
                19 if depth > 0 => {
                    // `Ok` or `Err` written out.
                    let files = self.args(scope, &[Ty::Base("DnaFile")]);
                    let value = match files {
                        Some(mut files) if self.chance(0.5) => Value::Ok(Src::Name(files.remove(0)), Ty::result("DnaFile")),
                        _ if self.chance(0.2) => Value::Err(Ty::result(self.pick(&["DnaFile", "Void"]))),
                        _ => {
                            let ty = Ty::Held(self.ceiling());
                            let Some(Src::Value(value)) = self.result_of_closure(scope, &ty, depth - 1) else { unreachable!("it is written out") };
                            *value
                        }
                    };
                    let x = self.let_name("h", scope);
                    let rest = self.stmt(&with(&x, value.ty(), Ceil::None), depth - 1, in_result);
                    return St::Let(x, value, Box::new(rest));
                }
                20 if depth > 0 => {
                    // A closure that runs a parameter in scope, called from
                    // inside one whose own parameter has that name. It still
                    // runs the outer one.
                    let params: Vec<Name> = visible(scope)
                        .into_iter()
                        .filter(|(x, t, k)| *t == nullary() && *k == Ceil::None && x.unique.starts_with(['q', 'k']))
                        .map(|(x, _, _)| x)
                        .collect();
                    if params.is_empty() {
                        continue;
                    }
                    let p = self.pick(&params);
                    let (runs, hides) = (self.fresh("c", &[]), self.fresh("c", &[]));
                    let own = Name { written: p.written.clone(), unique: self.name("k") };
                    let inner = with(&runs, nullary(), Ceil::None);
                    let passed = self.args(&inner, &[nullary()]).expect("`runs` is one");
                    return St::Closure(
                        runs.clone(),
                        Ceil::None,
                        vec![],
                        Box::new(VOID),
                        Box::new(St::Call(p, vec![], vec![], Box::new(VOID), None)),
                        Box::new(St::Closure(
                            hides.clone(),
                            Ceil::None,
                            vec![(own, Ceil::None, nullary())],
                            Box::new(VOID),
                            Box::new(St::Call(runs, vec![], vec![], Box::new(VOID), None)),
                            Box::new(St::Call(hides, passed, vec![(nullary(), Ceil::None)], Box::new(VOID), None)),
                        )),
                    );
                }
                21 | 22 if depth > 0 => {
                    let body = self.stmt(scope, depth - 1, in_result);
                    let (block, other) = self.block(scope, if Self::repeats(&body) { 2 } else { 1 });
                    return St::In(block, Box::new(body), other);
                }
                23 | 24 if depth > 0 => {
                    let bound = self.stmt(scope, depth, in_result);
                    let binds = match &bound {
                        St::Closure(x, ..) | St::Alias(x, ..) | St::Opaque(x, ..) | St::Let(x, ..) => Some(x),
                        _ => None,
                    };
                    if binds.is_none() {
                        return bound;
                    }
                    let (block, _) = self.block(scope, 1);
                    return St::LetIn(block, Box::new(bound));
                }
                25 if depth > 0 => {
                    let closures: Scope = visible(scope).into_iter().filter(|(_, t, _)| *t == nullary()).collect();
                    if closures.is_empty() {
                        continue;
                    }
                    self.in_block = true;
                    // All of one type, ceiling included, which another name
                    // for the variable repeats.
                    let (_, _, ceiling) = self.pick(&closures);
                    let closures: Vec<Name> = closures.into_iter().filter(|(_, _, k)| *k == ceiling).map(|(x, _, _)| x).collect();
                    // Named like a pool, it would stand for the item in every
                    // operation on that pool.
                    let names: Vec<String> = self.any_name(scope).into_iter().filter(|n| !POOLS.iter().any(|(p, _)| p == n)).collect();
                    let each = self.fresh("each", &names);
                    let body = self.stmt(&with(&each, nullary(), ceiling), depth - 1, in_result);
                    let items = (0..if Self::repeats(&body) { self.rng.gen_range(1..3) } else { 1 }).map(|_| self.pick(&closures)).collect();
                    return St::ForEach(each, ceiling, items, Box::new(body));
                }
                26 | 27 => {
                    let Some(call) = self.call_function(scope, 1, true) else { continue };
                    return St::Noted(self.rng.gen_range(1..3), Box::new(call));
                }
                28 => {
                    self.in_block = true;
                    // The program's own statements may reuse a function's
                    // name for it; a body may not.
                    let functions: Vec<String> = if self.at_top { self.functions.iter().map(|f| f.name.clone()).collect() } else { Vec::new() };
                    let name = if functions.is_empty() { self.name("n") } else { self.pick(&functions) };
                    let block = self.pick(&[Block::Then, Block::Else, Block::For(1)]);
                    return St::Nested(block, name, self.pick(&[Op::Store, Op::Delete(true), Op::Delete(false), Op::Retrieve]), !self.at_top);
                }
                8 => {
                    let Some(call) = self.call_closure(scope, None, false) else { continue };
                    return self.followed(call, scope, depth, in_result);
                }
                9 if !self.functions.is_empty() => {
                    let Some(call) = self.call_function(scope, 2, false) else { continue };
                    return self.followed(call, scope, depth, in_result);
                }
                11 if depth > 0 => {
                    // What a store or a delete gives back.
                    let x = self.let_name("r", scope);
                    let op = if self.chance(0.5) { Op::Store } else { Op::Delete(self.confirmed()) };
                    let rest = self.stmt(&with(&x, op.gives(), Ceil::None), depth - 1, in_result);
                    return St::Let(x, Value::Outcome(op), Box::new(rest));
                }
                12 if depth > 0 => {
                    let x = self.let_name("j", scope);
                    let tag = self.pick(&JOB_TAGS);
                    let rest = self.stmt(&with(&x, Ty::Job, Ceil::None), depth - 1, in_result);
                    return St::Let(x, Value::Job(tag), Box::new(rest));
                }
                13 | 16 if depth > 0 && in_result => {
                    let results = self.results(scope, None);
                    let ty = if results.is_empty() || self.chance(0.3) {
                        if self.chance(0.5) { Ty::result("DnaFile") } else { Ty::result("Void") }
                    } else {
                        self.pick(&results)
                    };
                    let Some(src) = self.a_result(scope, &ty, 2) else { continue };
                    let ok = ty.ok().unwrap();
                    let takes: Vec<usize> = self.callable_functions(scope).into_iter()
                        .filter(|&i| self.functions[i].returns == VOID && matches!(&self.functions[i].params[..], [(_, _, t)] if *t == ok.0))
                        .collect();
                    if !takes.is_empty() && self.chance(0.4) {
                        // Passed on without a name of its own.
                        let f = self.pick(&takes);
                        let taken = Src::Try(Box::new(src), Box::new(ok));
                        let call = St::CallFn(self.functions[f].name.clone(), vec![taken], Vec::new(), Box::new(VOID), None);
                        return St::Seq(Box::new(call), Box::new(self.stmt(scope, depth - 1, in_result)));
                    }
                    // Now and then the declared type is not what `?` gives,
                    // which both checkers must refuse.
                    let declared = if self.chance(0.03) { (Ty::Base(if ok.0 == Ty::Base("Void") { "DnaFile" } else { "Void" }), Ceil::None) } else { ok };
                    let x = self.let_name("u", scope);
                    let mut rest = self.stmt(&with(&x, declared.0.clone(), declared.1), depth - 1, in_result);
                    if declared.0 == nullary() && self.chance(0.5) {
                        // Called before anything can take its name.
                        rest = St::Seq(Box::new(St::Call(x.clone(), vec![], vec![], Box::new(VOID), None)), Box::new(rest));
                    }
                    return St::Try(x, Box::new(declared), src, Box::new(rest));
                }
                14 | 15 if depth > 0 => {
                    let matchable: Vec<(Name, Ty)> = visible(scope).into_iter().filter(|(_, t, _)| t.comes_apart()).map(|(x, t, _)| (x, t)).collect();
                    let (src, ty) = if self.chance(0.3) {
                        let ty = if self.chance(0.5) { Ty::result("DnaFile") } else { Ty::result("Void") };
                        (self.in_place(scope, &ty, 1).unwrap(), ty)
                    } else if matchable.is_empty() {
                        continue;
                    } else {
                        let (y, ty) = self.pick(&matchable);
                        (Src::Name(y), ty)
                    };
                    return self.match_on(scope, src, ty);
                }
                _ => continue,
            }
        }
    }

    /// A parameter's type; `generic` if it may be a pool of any profile.
    fn param_type(&mut self, generic: bool) -> Ty {
        match self.rng.gen_range(0..15) {
            // A closure that is sometimes passed something itself, with or
            // without a ceiling: `Fn(Fn() -> Void confirm synthesis) -> Void`.
            0..=5 => {
                if !self.chance(0.4) {
                    return nullary();
                }
                // Not a pool of any profile: the Rust checker does not pass a
                // closure taking a `Pool<Illumina>` for one taking a `Pool<P>`.
                let inner = if self.chance(0.7) { nullary() } else { self.param_type(false) };
                let ceiling = if self.chance(0.5) { self.ceiling_for(&inner) } else { Ceil::None };
                let returns = self.returned(&Vec::new());
                Ty::Fn(if self.chance(0.7) { vec![(inner, ceiling)] } else { Vec::new() }, Box::new(returns))
            }
            6 => Ty::Pool(PTy::Prof(self.pick(&POOLS).1)),
            7 | 8 if generic => Ty::Pool(PTy::Var("P")),
            7 | 8 => Ty::Pool(PTy::Prof(self.pick(&POOLS).1)),
            9 => Ty::result("DnaFile"),
            10 => Ty::result("Void"),
            // What a pattern or `?` takes out.
            11 => Ty::Base(self.pick(&["Str", "DnaFile"])),
            12 => Ty::Kept,
            13 => Ty::Held(self.ceiling()),
            _ => Ty::Job,
        }
    }

    fn program(&mut self) -> St {
        if self.chance(0.4) {
            // A function that holds what it is passed to a ceiling, which a
            // random one rarely does on its own.
            let q = Name { written: "q0".to_string(), unique: "q0".to_string() };
            let ceiling = self.pick(&[Ceil::Hardware, Ceil::Synthesis, Ceil::Sequencing, Ceil::Key]);
            let name = self.name("f");
            let body = St::Call(q.clone(), vec![], vec![], Box::new(VOID), None);
            self.functions.push(Function { name, params: vec![(q, ceiling, nullary())], returns: VOID, body });
        }
        // One that makes a closure and one that may, for calls and `?` to give.
        for held in [false, true] {
            if self.chance(0.3) {
                let (name, ceiling) = (self.name("f"), self.ceiling());
                let returns = if held { (Ty::Held(ceiling), Ceil::None) } else { (nullary(), ceiling) };
                let body = self.returning(&Vec::new(), &returns, 1);
                self.functions.push(Function { name, params: Vec::new(), returns, body });
            }
        }
        for _ in 0..self.rng.gen_range(0..4) {
            let name = self.name("f");
            let mut params: Params = Vec::new();
            for i in 0..self.rng.gen_range(0..3) {
                let ty = self.param_type(true);
                let ceiling = self.ceiling_for(&ty);
                // Now and then named like a function, the one it belongs to
                // included.
                let functions: Vec<String> =
                    self.functions.iter().map(|f| f.name.clone()).chain([name.clone()]).filter(|n| !params.iter().any(|(p, _, _)| p.written == *n)).collect();
                let written = if !functions.is_empty() && self.chance(0.25) { self.pick(&functions) } else { format!("q{i}") };
                params.push((Name { written, unique: format!("q{i}") }, ceiling, ty));
            }
            let scope: Scope = params.iter().map(|(p, k, t)| (p.clone(), t.clone(), *k)).collect();
            let generic = scope.iter().find(|(_, t, _)| matches!(t, Ty::Pool(PTy::Var(_)))).map(|(_, t, _)| (t.clone(), Ceil::None));
            let returns = match generic {
                Some(pool) if self.chance(0.3) => pool,
                _ if self.chance(0.25) => (Ty::result("DnaFile"), Ceil::None),
                _ => self.returned(&scope),
            };
            let body = self.returning(&scope, &returns, 2);
            self.functions.push(Function { name, params, returns, body });
        }
        let pool = |p: &str| Name { written: p.to_string(), unique: p.to_string() };
        let scope: Scope = POOLS.iter().map(|(p, prof)| (pool(p), Ty::Pool(PTy::Prof(prof)), Ceil::None)).collect();
        self.at_top = true;
        self.stmt(&scope, 4, false)
    }
}

/// Writes a statement as NucleScript, collecting the helper functions that
/// branches, match arms and returned closures need.
struct Writer {
    helpers: Vec<String>,
    next: usize,
}

/// A closure literal's parameter list.
fn param_list(params: &Params) -> String {
    params.iter().map(|(p, c, t)| format!("{}: {}", p.written, t.nsl(*c))).collect::<Vec<_>>().join(", ")
}

/// A closure's type, from its own parameters.
fn own_type(params: &Params, returns: &Slot) -> Ty {
    Ty::Fn(params.iter().map(|(_, c, t)| (t.clone(), *c)).collect(), Box::new(returns.clone()))
}

impl Writer {
    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}_{}", self.next)
    }

    /// An operation as an expression.
    fn op_expr(&mut self, op: &Op) -> String {
        self.next += 1;
        let broad = self.next.is_multiple_of(2);
        match op {
            Op::Store => "store \"f.txt\" into p0".to_string(),
            Op::SimulateStore => "simulate store \"f.txt\" into p0".to_string(),
            Op::Retrieve => "retrieve from p0".to_string(),
            Op::Delete(c) => format!("delete \"f.txt\" from p0{}", if *c { " confirm physical_key" } else { "" }),
            Op::Synthesise(c) => {
                let confirm = if *c { if broad { " confirm hardware" } else { " confirm synthesis" } } else { "" };
                format!("synthesise p0 via Twist{confirm}")
            }
            Op::Sequence(c) => {
                let confirm = if *c { if broad { " confirm hardware" } else { " confirm sequencing" } } else { "" };
                format!("sequence noisy via Illumina{confirm}")
            }
        }
    }

    /// An operation as a statement.
    fn op_text(&mut self, op: &Op) -> String {
        let expr = self.op_expr(op);
        match op {
            Op::Synthesise(_) => format!("let {}: Pool<Twist, 0.03%> = {expr}", self.fresh("made")),
            Op::Sequence(_) => format!("let {}: Pool<Illumina, 0.35%> = {expr}", self.fresh("read")),
            _ => expr,
        }
    }

    fn src(&mut self, src: &Src) -> String {
        match src {
            Src::Name(x) => x.written.clone(),
            Src::Op(op) => self.op_expr(op),
            Src::Call(f, args, _) => self.call(f, args),
            Src::Run(call) => self.call_expr(call),
            Src::Closure(params, ret, body) => format!("fn({}) -> {} {{\n{}    }}", param_list(params), ret.0.nsl(ret.1), self.stmt(body, "        ")),
            Src::Value(value) => self.value(value),
            Src::Try(inner, _) => format!("({})?", self.src(inner)),
        }
    }

    fn value(&mut self, value: &Value) -> String {
        match value {
            Value::Outcome(op) => self.op_expr(op),
            Value::Job("Wipe") => "Job::Wipe(\"why\")".to_string(),
            Value::Job(tag) => format!("Job::{tag}"),
            Value::Kept(tag, None) => format!("Kept::{tag}"),
            Value::Kept(tag, Some(payload)) => format!("Kept::{tag}({})", self.src(payload)),
            Value::Ok(held, _) => format!("Ok({})", self.src(held)),
            Value::Err(_) => "Err(\"why\")".to_string(),
        }
    }

    /// `body`, already written with one more indent, in a block.
    fn block(&mut self, block: Block, body: &str, other: Option<&St>, indent: &str) -> String {
        let deeper = format!("{indent}    ");
        let idle = other.map(|other| self.stmt(other, &deeper));
        match block {
            Block::Then => match idle {
                Some(idle) => format!("{indent}if 2 > 1 {{\n{body}{indent}}} else {{\n{idle}{indent}}}\n"),
                None => format!("{indent}if 2 > 1 {{\n{body}{indent}}}\n"),
            },
            Block::Else => format!("{indent}if 1 > 2 {{\n{}{indent}}} else {{\n{body}{indent}}}\n", idle.unwrap_or_else(|| format!("{deeper}retrieve from p0\n"))),
            Block::For(items) => {
                let var = self.fresh("item");
                format!("{indent}for {var} in [{}] {{\n{body}{indent}}}\n", vec!["\"f.txt\""; items].join(", "))
            }
        }
    }

    fn call(&mut self, f: &str, args: &[Src]) -> String {
        let args: Vec<String> = args.iter().map(|arg| self.src(arg)).collect();
        format!("{f}({})", args.join(", "))
    }

    /// A call or a `match`, as an expression: an arm, or a `let`'s value.
    fn call_expr(&mut self, st: &St) -> String {
        match st {
            St::Call(x, args, ..) => format!("{}({})", x.written, args.iter().map(|a| a.written.clone()).collect::<Vec<_>>().join(", ")),
            St::CallFn(f, args, ..) => self.call(f, args),
            St::Match(y, arms, wildcard) => {
                let y = self.src(y);
                let mut text = Vec::new();
                for (tag, z, arm) in arms {
                    let pattern = if ["Keep", "Nothing"].contains(tag) { tag.to_string() } else { format!("{tag}({})", z.written) };
                    text.push(format!("{pattern} => {}", self.arm(arm)));
                }
                text.extend(wildcard.as_ref().map(|body| format!("_ => {}()", self.helper(body))));
                format!("match ({y}) {{ {} }}", text.join(", "))
            }
            _ => unreachable!("not an expression"),
        }
    }

    /// A helper function holding a closed statement, called from a branch
    /// or a match arm.
    fn helper(&mut self, body: &St) -> String {
        let f = self.fresh("arm");
        let b = self.stmt(body, "    ");
        self.helpers.push(format!("fn {f}() returns Void {{\n{b}}}\n"));
        f
    }

    fn arm(&mut self, arm: &Arm) -> String {
        match arm {
            Arm::Helper(body) => format!("{}()", self.helper(body)),
            Arm::Here(call) => self.call_expr(call),
        }
    }

    /// The `let` a statement starts with.
    fn bind(&mut self, st: &St, indent: &str) -> String {
        let deeper = format!("{indent}    ");
        match st {
            St::Closure(x, k, params, ret, body, _) => {
                let b = self.stmt(body, &deeper);
                format!("{indent}let {}: {} = fn({}) -> {} {{\n{b}{indent}}}\n", x.written, own_type(params, ret).nsl(*k), param_list(params), ret.0.nsl(ret.1))
            }
            St::Alias(x, y, ty, k, _) => format!("{indent}let {}: {} = {}\n", x.written, ty.nsl(*k), y.written),
            St::Opaque(x, k, params, ret, body, _, maker) => {
                let ty = own_type(params, ret).nsl(*k);
                let returned = |writer: &mut Self, indent: &str| {
                    let made = writer.fresh("made");
                    let b = writer.stmt(body, &format!("{indent}    "));
                    format!("{indent}let {made}: {ty} = fn({}) -> {} {{\n{b}{indent}}}\n", param_list(params), ret.0.nsl(ret.1))
                };
                match maker {
                    None => {
                        let maker = self.fresh("make");
                        let returned = returned(self, "    ");
                        self.helpers.push(format!("fn {maker}() returns {ty} {{\n{returned}}}\n"));
                        format!("{indent}let {}: {ty} = {maker}()\n", x.written)
                    }
                    Some(maker) => {
                        let returned = returned(self, &deeper);
                        let maker = &maker.written;
                        format!("{indent}let {maker}: Fn() -> {ty} = fn() -> {ty} {{\n{returned}{indent}}}\n{indent}let {}: {ty} = {maker}()\n", x.written)
                    }
                }
            }
            St::Let(x, value, _) => format!("{indent}let {}: {} = {}\n", x.written, value.ty().nsl(Ceil::None), self.value(value)),
            _ => unreachable!("only a `let`"),
        }
    }

    fn stmt(&mut self, st: &St, indent: &str) -> String {
        let deeper = format!("{indent}    ");
        match st {
            St::Op(op) => format!("{indent}{}\n", self.op_text(op)),
            St::Skip | St::Ret(..) => String::new(),
            St::Seq(a, b) => format!("{}{}", self.stmt(a, indent), self.stmt(b, indent)),
            St::Alt(a, b) => {
                let (side, v) = (self.fresh("side"), self.fresh("done"));
                let (fa, fb) = (self.helper(a), self.helper(b));
                format!("{indent}let {side}: Side = Side::L\n{indent}let {v}: Void = match {side} {{\n{indent}    L => {fa}(),\n{indent}    R => {fb}(),\n{indent}}}\n")
            }
            St::Closure(.., rest) | St::Alias(.., rest) | St::Opaque(.., rest, _) | St::Let(.., rest) => {
                format!("{}{}", self.bind(st, indent), self.stmt(rest, indent))
            }
            St::LetIn(block, bound) => {
                let line = self.bind(bound, &deeper);
                let (St::Closure(.., rest) | St::Alias(.., rest) | St::Opaque(.., rest, _) | St::Let(.., rest)) = &**bound else {
                    unreachable!("only a `let`")
                };
                format!("{}{}", self.block(*block, &line, None, indent), self.stmt(rest, indent))
            }
            St::In(block, body, other) => {
                let body = self.stmt(body, &deeper);
                self.block(*block, &body, other.as_deref(), indent)
            }
            St::ForEach(each, _, items, body) => {
                let body = self.stmt(body, &deeper);
                let items: Vec<&str> = items.iter().map(|x| x.written.as_str()).collect();
                format!("{indent}for {} in [{}] {{\n{body}{indent}}}\n", each.written, items.join(", "))
            }
            St::Noted(times, call) => {
                let v = self.fresh("done");
                let call = self.call_expr(call);
                format!("{indent}let {v}: Void = {}{call}{}\n", "note(".repeat(*times), ")".repeat(*times))
            }
            St::Nested(block, name, op, _) => {
                let op = self.op_text(op);
                self.block(*block, &format!("{deeper}fn {name}() returns Void {{\n{deeper}    {op}\n{deeper}}}\n"), None, indent)
            }
            St::Call(.., ret, bound) | St::CallFn(.., ret, bound) => {
                let v = bound.as_ref().map_or_else(|| self.fresh("done"), |(v, _)| v.written.clone());
                let rest = bound.as_ref().map(|(_, rest)| self.stmt(rest, indent));
                format!("{indent}let {v}: {} = {}\n{}", ret.0.nsl(ret.1), self.call_expr(st), rest.unwrap_or_default())
            }
            St::Loop(file, body) => {
                let b = self.stmt(body, &deeper);
                format!("{indent}for {} in files of p0 {{\n{b}{indent}}}\n", file.written)
            }
            St::Try(x, ty, y, rest) => {
                let y = self.src(y);
                format!("{indent}let {}: {} = ({y})?\n{}", x.written, ty.0.nsl(ty.1), self.stmt(rest, indent))
            }
            St::Match(..) => {
                let v = self.fresh("done");
                format!("{indent}let {v}: Void = {}\n", self.call_expr(st))
            }
        }
    }
}

fn lean_op(op: &Op) -> &'static str {
    match op {
        Op::Store => "store",
        Op::SimulateStore => "sim",
        Op::Retrieve => "get",
        Op::Delete(true) => "del1",
        Op::Delete(false) => "del0",
        Op::Synthesise(true) => "syn1",
        Op::Synthesise(false) => "syn0",
        Op::Sequence(true) => "sqn1",
        Op::Sequence(false) => "sqn0",
    }
}

/// Writes a program as the Lean checker's input.
struct LeanWriter {
    out: Vec<String>,
    names: Names,
    next: usize,
}

impl LeanWriter {
    fn put<const N: usize>(&mut self, tokens: [&str; N]) {
        self.out.extend(tokens.iter().map(|t| t.to_string()));
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}_{}", self.next)
    }

    /// `name`, or a new one if there is none.
    fn name_or(&mut self, name: Option<&Name>, prefix: &str) -> String {
        match name {
            Some(name) => name.lean(self.names),
            None => self.fresh(prefix),
        }
    }

    /// A name for `value`, written before the statement that uses it: for
    /// an expression written in place, the operation or call runs first and
    /// its value is bound to a name nothing else has.
    fn src(&mut self, value: &Src) -> String {
        match value {
            Src::Name(x) => x.lean(self.names),
            Src::Op(op) => {
                self.put(["seq", "op", lean_op(op)]);
                let x = self.fresh("t");
                self.given(&x, &op.gives());
                x
            }
            Src::Call(f, args, inst) => {
                let args = args.iter().map(|arg| self.src(arg)).collect::<Vec<_>>();
                let x = self.fresh("t");
                self.call_function(&x, f, &args, inst);
                x
            }
            Src::Run(call) => {
                let x = self.fresh("t");
                self.call_closure(&x, call);
                x
            }
            Src::Closure(params, ret, body) => {
                let x = self.fresh("t");
                self.put(["clo", &x, "none"]);
                self.params(params);
                ret.0.lean(ret.1, &mut self.out);
                self.stmt(body);
                x
            }
            Src::Try(inner, ty) => {
                let inner = self.src(inner);
                let x = self.fresh("t");
                self.put(["try", &x]);
                ty.0.lean(ty.1, &mut self.out);
                self.put([&inner]);
                x
            }
            Src::Value(value) => {
                let written = self.fresh("t");
                self.value(&written, value);
                written
            }
        }
    }

    /// `x` bound to the value an operation gave.
    fn given(&mut self, x: &str, ty: &Ty) {
        self.put(["val", x]);
        match ty {
            Ty::Res(ok, _) => {
                let Ty::Base(ok) = **ok else { unreachable!() };
                self.put(["out", ok]);
            }
            Ty::Pool(PTy::Prof(p)) => self.put(["pool", p]),
            _ => unreachable!("no operation gives this"),
        }
    }

    /// `x` bound to a value, after what is written in it.
    fn value(&mut self, x: &str, value: &Value) {
        let text = |writer: &mut Self| {
            let why = writer.fresh("t");
            writer.put(["val", &why, "lit", "Str"]);
            why
        };
        match value {
            Value::Outcome(op) => {
                self.put(["seq", "op", lean_op(op)]);
                self.given(x, &op.gives());
            }
            Value::Job("Wipe") => {
                let why = text(self);
                self.put(["val", x, "vara", "Job", "Wipe", &why]);
            }
            Value::Job(tag) => self.put(["val", x, "var", "Job", tag]),
            Value::Kept(tag, None) => self.put(["val", x, "var", "Kept", tag]),
            Value::Kept(tag, Some(payload)) => {
                let payload = self.src(payload);
                self.put(["val", x, "vara", "Kept", tag, &payload]);
            }
            Value::Ok(held, ty) => {
                let held = self.src(held);
                self.result(x, "ok", ty, &held);
            }
            Value::Err(ty) => {
                let why = text(self);
                self.result(x, "err", ty, &why);
            }
        }
    }

    /// `x` bound to `Ok(held)` or `Err(held)`, a `Result` of type `ty`.
    fn result(&mut self, x: &str, which: &str, ty: &Ty, held: &str) {
        self.put(["val", x, which]);
        let mut both = Vec::new();
        ty.lean(Ceil::None, &mut both);
        // Without the word that says it is a `Result`.
        self.out.extend(both.into_iter().skip(1));
        self.put([held]);
    }

    fn params(&mut self, params: &Params) {
        self.put([&params.len().to_string()]);
        for (p, c, t) in params {
            let p = p.lean(self.names);
            self.put([&p]);
            t.lean(*c, &mut self.out);
        }
    }

    /// The call `St::Call` is, with `got` bound to what it returns in what is
    /// written next.
    fn call_closure(&mut self, got: &str, call: &St) {
        let St::Call(x, args, types, ret, _) = call else { unreachable!("not a call to a closure") };
        let x = x.lean(self.names);
        self.put(["call", got, &x, &args.len().to_string()]);
        self.out.extend(args.iter().map(|a| a.lean(self.names)));
        self.put([&types.len().to_string()]);
        types.iter().for_each(|(t, c)| t.lean(*c, &mut self.out));
        ret.0.lean(ret.1, &mut self.out);
    }

    /// The same for a function.
    fn call_function(&mut self, x: &str, f: &str, args: &[String], inst: &Inst) {
        self.put(["callf", x, f, &args.len().to_string()]);
        self.out.extend(args.iter().cloned());
        self.put([&inst.len().to_string()]);
        for (v, p) in inst {
            match p {
                PTy::Prof(p) => self.put([v, "prof", p]),
                PTy::Var(q) => self.put([v, "var", q]),
            }
        }
    }

    fn stmt(&mut self, st: &St) {
        match st {
            St::Op(op) => self.put(["op", lean_op(op)]),
            St::Skip => self.put(["op", "get"]),
            St::Seq(a, b) | St::Alt(a, b) => {
                self.put([if matches!(st, St::Seq(..)) { "seq" } else { "alt" }]);
                self.stmt(a);
                self.stmt(b);
            }
            St::Closure(x, k, params, ret, body, rest) => {
                let x = x.lean(self.names);
                self.put(["clo", &x, k.lean()]);
                self.params(params);
                ret.0.lean(ret.1, &mut self.out);
                self.stmt(body);
                self.stmt(rest);
            }
            // Made by a closure that returns it, and called.
            St::Opaque(x, k, params, ret, body, rest, maker) => {
                let (maker, made) = (self.name_or(maker.as_ref(), "make"), self.fresh("made"));
                let ty = |out: &mut Vec<String>| own_type(params, ret).lean(*k, out);
                self.put(["clo", &maker, "none", "0"]);
                ty(&mut self.out);
                self.put(["clo", &made, k.lean()]);
                self.params(params);
                ret.0.lean(ret.1, &mut self.out);
                self.stmt(body);
                self.put(["ret"]);
                ty(&mut self.out);
                let x = x.lean(self.names);
                self.put([&made, "call", &x, &maker, "0", "0"]);
                ty(&mut self.out);
                self.stmt(rest);
            }
            St::Ret(x, ty) => {
                self.put(["ret"]);
                ty.0.lean(ty.1, &mut self.out);
                let x = x.lean(self.names);
                self.put([&x]);
            }
            St::In(_, body, _) | St::LetIn(_, body) | St::Noted(_, body) => self.stmt(body),
            St::Nested(_, _, Op::Delete(_), true) => self.put(["op", lean_op(&Op::Delete(true))]),
            St::Nested(_, _, op, counts) => self.put(["op", if *counts { lean_op(op) } else { "get" }]),
            St::ForEach(each, k, items, body) => {
                let each = each.lean(self.names);
                for (i, item) in items.iter().enumerate() {
                    if i + 1 < items.len() {
                        self.put(["seq"]);
                    }
                    let item = item.lean(self.names);
                    self.put(["alias", &each, k.lean(), &item]);
                    self.stmt(body);
                }
            }
            St::Alias(x, y, _, k, rest) => {
                let (x, y) = (x.lean(self.names), y.lean(self.names));
                self.put(["alias", &x, k.lean(), &y]);
                self.stmt(rest);
            }
            St::Call(.., bound) => {
                let got = self.name_or(bound.as_ref().map(|(v, _)| v), "t");
                self.call_closure(&got, st);
                self.stmt(bound.as_ref().map_or(&St::Skip, |(_, rest)| rest));
            }
            St::CallFn(f, args, inst, _, bound) => {
                let args = args.iter().map(|arg| self.src(arg)).collect::<Vec<_>>();
                let got = self.name_or(bound.as_ref().map(|(v, _)| v), "t");
                self.call_function(&got, f, &args, inst);
                self.stmt(bound.as_ref().map_or(&St::Skip, |(_, rest)| rest));
            }
            St::Loop(file, body) => {
                let file = file.lean(self.names);
                self.put(["loop", "val", &file, "lit", "File"]);
                self.stmt(body);
            }
            St::Let(x, value, rest) => {
                self.value(&x.lean(self.names), value);
                self.stmt(rest);
            }
            St::Try(x, ty, y, rest) => {
                let y = self.src(y);
                let x = x.lean(self.names);
                self.put(["try", &x]);
                ty.0.lean(ty.1, &mut self.out);
                self.put([&y]);
                self.stmt(rest);
            }
            St::Match(y, arms, wildcard) => {
                let scrutinee = self.src(y);
                let y = self.fresh("m");
                self.put(["alias", &y, "none", &scrutinee]);
                for (tag, z, arm) in arms {
                    let z = z.lean(self.names);
                    self.put(["mt", &y, tag, &z]);
                    match arm {
                        Arm::Helper(body) | Arm::Here(body) => self.stmt(body),
                    }
                }
                match wildcard {
                    Some(body) => self.stmt(body),
                    None => self.put(["nomatch", &y]),
                }
            }
        }
    }
}

/// The program as the Lean checker's input line.
fn render_lean(gen: &Gen, main: &St, names: Names) -> String {
    let mut w = LeanWriter { out: Vec::new(), names, next: 0 };
    let mut declare = |name: &str, variants: &[(&'static str, Option<Slot>)]| {
        w.put(["enum", name, &variants.len().to_string()]);
        for (tag, carried) in variants {
            w.put([tag]);
            let (ty, k) = carried.clone().unwrap_or((Ty::Base("Void"), Ceil::None));
            ty.lean(k, &mut w.out);
        }
    };
    declare("Job", &[(JOB_TAGS[0], None), (JOB_TAGS[1], Some((Ty::Base("Str"), Ceil::None)))]);
    declare("Kept", &kept());
    for f in &gen.functions {
        w.put(["fn", &f.name]);
        w.params(&f.params);
        f.returns.0.lean(f.returns.1, &mut w.out);
        w.stmt(&f.body);
    }
    w.put(["main"]);
    for (p, prof) in POOLS {
        w.put(["val", p, "pool", prof]);
    }
    w.stmt(main);
    w.out.join(" ")
}

/// The program as NucleScript.
fn render(gen: &Gen, main: &St) -> String {
    let mut w = Writer { helpers: Vec::new(), next: 0 };
    let mut functions = String::new();
    for f in &gen.functions {
        let params: Vec<String> = f.params.iter().map(|(p, k, t)| format!("{}: {}", p.written, t.nsl(*k))).collect();
        let body = w.stmt(&f.body, "    ");
        let generic = if f.generic() { "<P>" } else { "" };
        let returns = f.returns.0.nsl(f.returns.1);
        functions.push_str(&format!("fn {}{generic}({}) returns {returns} {{\n{body}}}\n", f.name, params.join(", ")));
    }
    let body = w.stmt(main, "");
    let kept: String = kept().iter().map(|(tag, carried)| match carried {
        Some((ty, k)) => format!("    {tag}({}),\n", ty.nsl(*k)),
        None => format!("    {tag},\n"),
    }).collect();
    format!(
        "enum Side {{\n    L,\n    R,\n}}\nenum Job {{\n    Keep,\n    Wipe(Str),\n}}\nenum Kept {{\n{kept}}}\n\
         pool p0: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Illumina }}\n\
         pool p1: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Twist }}\n\
         let noisy: Pool<Illumina, 0.35%> = simulate p0 under Illumina\nfn note(r: Void) returns Void {{ }}\n{functions}{}{body}",
        w.helpers.join("")
    )
}

/// The Rust checker's verdict, in the Lean checker's words.
fn rust_verdict(source: &str) -> String {
    let report = check_source(source);
    if report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error) {
        return "reject".to_string();
    }
    let plan = compile(source).expect("a program check_source accepts compiles");
    let summary = effect_summary(&plan.program);
    // Only what the program itself runs: a function declaration is not a
    // call, and the Lean program's effect leaves uncalled functions out.
    let worst = summary
        .declarations
        .iter()
        .filter(|d| d.kind != "function")
        .map(|d| d.effect)
        .max_by_key(|e| match e {
            Effect::Pure => 0,
            Effect::Sequencing => 1,
            Effect::Synthesis => 2,
            Effect::Destructive => 3,
        })
        .unwrap_or(Effect::Pure);
    format!("accept {worst:?}")
}

/// The Lean checker's verdict on each line.
fn lean_verdicts(checker: &str, lines: Vec<String>) -> Vec<String> {
    let asked = lines.len();
    let mut child = Command::new(checker).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("the Lean checker runs");
    // Feed the programs from another thread: the checker answers each line
    // as it reads it, so writing them all before reading any answers would
    // fill its output pipe and stall both sides.
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    let verdicts: Vec<String> = String::from_utf8(output.stdout).unwrap().lines().map(str::to_string).collect();
    assert_eq!(verdicts.len(), asked, "the Lean checker answered {} of {asked} programs", verdicts.len());
    verdicts
}

#[test]
fn the_rust_and_lean_checkers_agree_on_generated_programs() {
    let Ok(checker) = std::env::var("NSL_LEAN_CHECKER") else {
        eprintln!("NSL_LEAN_CHECKER is not set: build proofs/ with `lake build` and point it at .lake/build/bin/nsl-check to run this test");
        return;
    };
    let programs: u64 = std::env::var("NSL_DIFFERENTIAL_PROGRAMS").ok().and_then(|n| n.parse().ok()).unwrap_or(1000);
    let (mut sources, mut unique, mut written) = (Vec::new(), Vec::new(), Vec::new());
    let (mut in_place, mut in_block) = (0, 0);
    for seed in 0..programs {
        let mut gen = Gen::new(seed);
        let main = gen.program();
        sources.push(render(&gen, &main));
        unique.push(render_lean(&gen, &main, Names::Unique));
        written.push(render_lean(&gen, &main, Names::AsWritten));
        in_place += usize::from(gen.in_place);
        in_block += usize::from(gen.in_block);
    }
    let on_unique = lean_verdicts(&checker, unique.clone());
    let on_written = lean_verdicts(&checker, written.clone());

    let (mut accepted, mut reused) = (0, 0);
    let mut mismatches = Vec::new();
    for (seed, source) in sources.iter().enumerate() {
        let rust = rust_verdict(source);
        accepted += usize::from(rust.starts_with("accept"));
        reused += usize::from(unique[seed] != written[seed]);
        for (names, lean, core) in [("each binding named apart", &on_unique[seed], &unique[seed]), ("names as written", &on_written[seed], &written[seed])] {
            if rust != *lean {
                let errors: Vec<String> = check_source(source).diagnostics.into_iter().filter(|d| d.level == DiagnosticLevel::Error).map(|d| format!("{}: {}", d.code, d.message)).collect();
                mismatches.push(format!("seed {seed}, {names}: Rust says {rust}, Lean says {lean}\n  Rust errors: {errors:?}\n  core: {core}\n--- NucleScript ---\n{source}"));
            }
        }
    }
    eprintln!(
        "{programs} programs, {reused} of them reusing a name, {in_place} writing an operation in place and {in_block} with an `if` or a loop over a list: {accepted} accepted by the Rust checker, {} disagreements",
        mismatches.len()
    );
    assert!(accepted as u64 >= programs / 5, "only {accepted} of {programs} programs were accepted");
    assert!(mismatches.is_empty(), "{} disagreements:\n{}", mismatches.len(), mismatches.iter().take(4).cloned().collect::<Vec<_>>().join("\n\n"));
}
