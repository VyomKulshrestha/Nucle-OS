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
//! form, so for Lean it runs first and its value gets a name. A closure or an
//! enum's variant written as an argument gets one too, and so does what a
//! `match` looks at: the core narrows the type of the name it matches on, and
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
    /// `Fn(...) -> Void`.
    Fn(Vec<Slot>),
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
    Itself(Vec<Slot>),
    /// A name that is taken but never used: one an earlier statement of the
    /// block bound, which the core has no longer in scope.
    Taken,
}

/// `Fn() -> Void`.
fn nullary() -> Ty {
    Ty::Fn(Vec::new())
}

/// The variants of `Kept`, with what each carries.
fn kept() -> Vec<(&'static str, Option<Slot>)> {
    let takes = |ceil| Ty::Fn(vec![(nullary(), ceil)]);
    vec![
        ("Any", Some((nullary(), Ceil::None))),
        ("Hw", Some((nullary(), Ceil::Hardware))),
        ("Syn", Some((nullary(), Ceil::Synthesis))),
        ("Sqn", Some((nullary(), Ceil::Sequencing))),
        ("Key", Some((nullary(), Ceil::Key))),
        ("Takes", Some((takes(Ceil::None), Ceil::None))),
        ("TakesSyn", Some((takes(Ceil::Synthesis), Ceil::Hardware))),
        ("Text", Some((Ty::Base("Str"), Ceil::None))),
        ("Stored", Some((Ty::Base("DnaFile"), Ceil::None))),
        ("Todo", Some((Ty::Job, Ceil::None))),
        ("Nothing", None),
    ]
}

impl Ty {
    fn result(ok: &'static str) -> Ty {
        Ty::Res(Box::new(Ty::Base(ok)), Box::new(Ty::Base("Str")))
    }

    /// The NucleScript type, with `k` as the ceiling of a closure's.
    fn nsl(&self, k: Ceil) -> String {
        match self {
            Ty::Fn(params) => format!("Fn({}) -> Void{}", params.iter().map(|(t, c)| t.nsl(*c)).collect::<Vec<_>>().join(", "), k.nsl()),
            Ty::Pool(PTy::Prof(p)) | Ty::Pool(PTy::Var(p)) => format!("Pool<{p}>"),
            Ty::Base(b) => b.to_string(),
            Ty::Res(t, e) => format!("Result<{}, {}>", t.nsl(Ceil::None), e.nsl(Ceil::None)),
            Ty::Job => "Job".to_string(),
            Ty::Kept => "Kept".to_string(),
            Ty::Held(c) => format!("Result<{}, Str>", nullary().nsl(*c)),
            Ty::Itself(_) | Ty::Taken => unreachable!("never written down"),
        }
    }

    /// The Lean checker's, the same way.
    fn lean(&self, k: Ceil, out: &mut Vec<String>) {
        match self {
            Ty::Fn(params) => {
                out.extend(["fn".to_string(), k.lean().to_string(), params.len().to_string()]);
                params.iter().for_each(|(t, c)| t.lean(*c, out));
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
            Ty::Itself(_) | Ty::Taken => unreachable!("never written down"),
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
    /// A call to a function returning `Result<DnaFile, Str>`.
    Call(String, Vec<Src>, Inst),
    /// A closure literal.
    Closure(Params, Box<St>),
    /// Anything else that has a value.
    Value(Box<Value>),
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
    /// `Ok(name)`, for a `Result` of this type.
    Ok(Name, Ty),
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
    /// A closure with its own parameters.
    Closure(Name, Ceil, Params, Box<St>, Box<St>),
    /// Another name for a value, whose type and ceiling it repeats.
    Alias(Name, Name, Ty, Ceil, Box<St>),
    /// A closure the checker cannot see into: written as a function that
    /// returns it, or as a closure of the name given last that does.
    Opaque(Name, Ceil, Params, Box<St>, Box<St>, Option<Name>),
    /// A call to a closure, with the types of its parameters as its own type
    /// gives them.
    Call(Name, Vec<Name>, Vec<Slot>),
    /// A call to a function, with the profiles its type parameters take,
    /// and, for a function returning a `Result`, the name that holds it
    /// and what follows.
    CallFn(String, Vec<Src>, Inst, Option<(Name, Box<St>)>),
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
    Try(Name, Ty, Src, Box<St>),
    /// A `match` on an enum or a `Result`; a wildcard arm may end it.
    Match(Src, Vec<(&'static str, Name, Arm)>, Option<Box<St>>),
}

/// What a `match` arm does.
#[derive(Clone)]
enum Arm {
    /// Calls a helper function holding the statement.
    Helper(St),
    /// Makes this call itself, where the pattern's name is in scope.
    Call(St),
}

struct Function {
    name: String,
    params: Params,
    /// Whether it returns `Result<DnaFile, Str>` rather than `Void`.
    returns_result: bool,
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
        St::Closure(x, _, _, _, rest) | St::Alias(x, _, _, _, rest) | St::Opaque(x, _, _, _, rest, None) => (x, rest),
        St::Opaque(x, _, _, _, rest, Some(maker)) => {
            out.push((maker.clone(), Ty::Taken, Ceil::None));
            (x, rest)
        }
        St::In(_, body, _) | St::LetIn(_, body) | St::ForEach(_, _, _, body) => return leaves_bound(body, out),
        St::Let(x, _, rest) | St::Try(x, _, _, rest) | St::CallFn(_, _, _, Some((x, rest))) => (x, rest),
        St::Op(_) | St::Skip | St::Alt(..) | St::Call(..) | St::CallFn(_, _, _, None) | St::Loop(..) | St::Match(..) | St::Noted(..) | St::Nested(..) => {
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
}

impl Gen {
    fn new(seed: u64) -> Self {
        Gen { rng: StableRng::seed_from_u64(seed), next: 0, functions: Vec::new(), in_place: false, in_block: false, at_top: false }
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
        let hidden = |name: &str| visible.iter().any(|(x, ty, _)| x.written == name && matches!(ty, Ty::Fn(_) | Ty::Itself(_) | Ty::Taken));
        (0..self.functions.len()).filter(|&i| !hidden(&self.functions[i].name)).collect()
    }

    /// A statement that names nothing local: the body of a branch, a match
    /// arm or a closure returned by a function, all written as functions
    /// of their own.
    fn closed(&mut self, depth: u32) -> St {
        if depth > 0 && self.chance(0.3) {
            return St::Seq(Box::new(self.closed(depth - 1)), Box::new(self.closed(depth - 1)));
        }
        if self.chance(0.25) {
            if let Some(call) = self.call_function(&Vec::new(), 1) {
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
            let ceiling = if matches!(ty, Ty::Fn(_)) && self.chance(0.5) { self.ceiling() } else { Ceil::None };
            let free: Vec<String> = names.iter().filter(|n| !params.iter().any(|(p, _, _)| p.written == **n)).cloned().collect();
            params.push((self.fresh("k", &free), ceiling, ty));
        }
        params
    }

    /// The scope of a closure's body: its own name, which it may call itself
    /// by, then its parameters.
    fn body_scope(scope: &Scope, own: Option<(&Name, Ceil)>, params: &Params) -> Scope {
        let mut inner = scope.clone();
        inner.extend(own.map(|(x, k)| {
            let free = params.iter().any(|(_, c, t)| matches!(t, Ty::Fn(_)) && *c == Ceil::None);
            match own_type(params) {
                Ty::Fn(types) if free => (x.clone(), Ty::Itself(types), k),
                ty => (x.clone(), ty, k),
            }
        }));
        inner.extend(params.iter().map(|(p, c, t)| (p.clone(), t.clone(), *c)));
        inner
    }

    /// A closure's body, written in `scope`.
    fn body(&mut self, scope: &Scope, own: Option<(&Name, Ceil)>, params: &Params, depth: u32) -> St {
        let at_top = std::mem::replace(&mut self.at_top, false);
        let body = self.stmt(&Self::body_scope(scope, own, params), depth, false);
        self.at_top = at_top;
        body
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
            return self.call_closure(scope, None).unwrap_or(op);
        }
        if self.chance(0.6) {
            let x = self.let_name("c", scope);
            let body = St::Op(self.op());
            return St::Closure(x, self.ceiling(), vec![], Box::new(body), Box::new(op));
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
        match ty {
            _ if *ty == Ty::result("DnaFile") => {
                let calls: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| self.functions[i].returns_result).collect();
                if depth > 0 && !calls.is_empty() && self.chance(0.5) {
                    let f = self.pick(&calls);
                    let (name, params) = (self.functions[f].name.clone(), self.functions[f].params.clone());
                    if let Some((args, inst)) = self.fn_args(scope, &params, depth - 1) {
                        return Some(Src::Call(name, args, inst));
                    }
                }
                Some(Src::Op(if self.chance(0.8) { Op::Store } else { Op::SimulateStore }))
            }
            _ if *ty == Ty::result("Void") => Some(Src::Op(Op::Delete(confirmed))),
            Ty::Pool(PTy::Prof("Twist")) => Some(Src::Op(Op::Synthesise(confirmed))),
            Ty::Pool(PTy::Prof("Illumina")) => Some(Src::Op(Op::Sequence(confirmed))),
            Ty::Fn(types) => {
                let names = self.any_name(scope);
                let mut params: Params = Vec::new();
                for (t, c) in types {
                    let free: Vec<String> = names.iter().filter(|n| !params.iter().any(|(p, _, _)| p.written == **n)).cloned().collect();
                    params.push((self.fresh("k", &free), *c, t.clone()));
                }
                let body = self.body(scope, None, &params, depth);
                Some(Src::Closure(params, Box::new(body)))
            }
            Ty::Kept => Some(Src::Value(Box::new(self.keep(scope, depth)))),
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
                _ if matches!(ty, Ty::Fn(_) | Ty::Job) => self.in_place(scope, &ty, depth),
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

    /// A call to a function that returns nothing, if the scope has what one
    /// takes.
    fn call_function(&mut self, scope: &Scope, depth: u32) -> Option<St> {
        let calls: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| !self.functions[i].returns_result).collect();
        if calls.is_empty() {
            return None;
        }
        let f = self.pick(&calls);
        let (name, params) = (self.functions[f].name.clone(), self.functions[f].params.clone());
        let (args, inst) = self.fn_args(scope, &params, depth)?;
        Some(St::CallFn(name, args, inst, None))
    }

    /// A call to a closure in scope, `only` if it is given.
    fn call_closure(&mut self, scope: &Scope, only: Option<&Name>) -> Option<St> {
        let callable: Vec<(Name, Vec<Slot>)> = visible(scope)
            .into_iter()
            .filter(|(x, _, _)| only.is_none_or(|only| only.unique == x.unique))
            .filter_map(|(x, t, _)| if let Ty::Fn(params) | Ty::Itself(params) = t { Some((x, params)) } else { None })
            .collect();
        if callable.is_empty() {
            return None;
        }
        let (x, ty) = self.pick(&callable);
        let mut args = self.args(scope, &ty.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>())?;
        // Now and then a call passes one closure too many, which both
        // checkers must refuse.
        if self.chance(0.02) {
            if let Some(extra) = self.args(scope, &[nullary()]) {
                args.extend(extra);
            }
        }
        Some(St::Call(x, args, ty))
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
        if matches!(carried, Some((Ty::Fn(_), _))) && self.chance(0.6) {
            if let Some(call) = self.call_closure(&inner, Some(&z)) {
                return (z, Arm::Call(call));
            }
        }
        if self.chance(0.5) {
            let call = if self.chance(0.5) { self.call_closure(&inner, None) } else { self.call_function(&inner, 1) };
            if let Some(call) = call {
                return (z, Arm::Call(call));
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
        bound.into_iter().rev().fold(loops, |rest, (x, op)| St::Closure(x, Ceil::None, vec![], Box::new(St::Op(op)), Box::new(rest)))
    }

    /// `levels` loops, each variable often called what an item of a loop
    /// around it is, and at the bottom a call to one of the closures in
    /// scope, inside another that has a ceiling or is passed to a function.
    fn loops(&mut self, scope: &Scope, levels: usize) -> St {
        let closures: Scope = visible(scope).into_iter().filter(|(_, t, _)| *t == nullary()).collect();
        if levels == 0 {
            let call = Box::new(St::Call(self.pick(&closures).0, vec![], vec![]));
            let takes_one = |f: &Function| !f.returns_result && matches!(&f.params[..], [(_, _, Ty::Fn(params))] if params.is_empty());
            let takers: Vec<usize> = self.callable_functions(scope).into_iter().filter(|&i| takes_one(&self.functions[i])).collect();
            if !takers.is_empty() && self.chance(0.7) {
                let f = self.pick(&takers);
                return St::CallFn(self.functions[f].name.clone(), vec![Src::Closure(vec![], call)], Vec::new(), None);
            }
            let (c, ceiling) = (self.fresh("c", &[]), self.ceiling());
            return St::Closure(c.clone(), ceiling, vec![], call, Box::new(St::Call(c, vec![], vec![])));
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
                let body = self.loops(&Self::body_scope(&inner, None, &params), levels - 1);
                let passed = self.args(&inner, &[nullary()]).expect("the variable is one");
                St::Closure(c.clone(), Ceil::None, params, Box::new(body), Box::new(St::Call(c, passed, vec![(nullary(), Ceil::None)])))
            }
            _ => self.loops(&inner, levels - 1),
        };
        St::ForEach(each, ceiling, vec![item], Box::new(body))
    }

    /// A statement in a scope holding the names `scope`, each with its
    /// type; `in_result` when a `?` may end the function it is in.
    fn stmt(&mut self, scope: &Scope, depth: u32, in_result: bool) -> St {
        let with = |x: &Name, ty: Ty, ceil: Ceil| {
            let mut inner = scope.clone();
            inner.push((x.clone(), ty, ceil));
            inner
        };
        loop {
            match self.rng.gen_range(0..31) {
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
                    let ceiling = self.ceiling();
                    let params = self.own_params(scope);
                    let body = self.body(scope, Some((&x, ceiling)), &params, depth - 1);
                    let rest = self.stmt(&with(&x, own_type(&params), ceiling), depth - 1, in_result);
                    return St::Closure(x, ceiling, params, Box::new(body), Box::new(rest));
                }
                6 if depth > 0 => {
                    // Another name for any value.
                    let named: Scope = visible(scope).into_iter().filter(|(_, t, _)| !matches!(t, Ty::Itself(_) | Ty::Taken)).collect();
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
                    let ceiling = self.ceiling();
                    if self.chance(0.5) {
                        // Returned by a closure, whose name may be that of a
                        // function returning something else.
                        let maker = self.let_name("m", &with(&x, Ty::Taken, Ceil::None));
                        let around = with(&maker, Ty::Taken, Ceil::None);
                        let params = self.own_params(&around);
                        let body = self.body(&around, None, &params, depth - 1);
                        let mut after = around;
                        after.push((x.clone(), own_type(&params), ceiling));
                        let rest = self.stmt(&after, depth - 1, in_result);
                        return St::Opaque(x, ceiling, params, Box::new(body), Box::new(rest), Some(maker));
                    }
                    // Written inside a function of its own, the body sees
                    // only its own parameters.
                    let params = self.own_params(&Vec::new());
                    let own = Self::body_scope(&Vec::new(), None, &params);
                    let body = if own.is_empty() { self.closed(1) } else { self.body(&Vec::new(), None, &params, 1) };
                    let rest = self.stmt(&with(&x, own_type(&params), ceiling), depth - 1, in_result);
                    return St::Opaque(x, ceiling, params, Box::new(body), Box::new(rest), None);
                }
                17 | 18 if depth > 0 => {
                    let x = self.let_name("t", scope);
                    let value = self.keep(scope, depth - 1);
                    let rest = self.stmt(&with(&x, Ty::Kept, Ceil::None), depth - 1, in_result);
                    return St::Let(x, value, Box::new(rest));
                }
                19 if depth > 0 => {
                    // `Ok` or `Err` written out.
                    let holds = |t: &Ty, k: Ceil| match t {
                        Ty::Fn(params) if params.is_empty() => Some(Ty::Held(k)),
                        Ty::Base("DnaFile") => Some(Ty::result("DnaFile")),
                        _ => None,
                    };
                    let held: Vec<(Name, Ty)> = visible(scope).into_iter().filter_map(|(x, t, k)| holds(&t, k).map(|ty| (x, ty))).collect();
                    let value = if held.is_empty() || self.chance(0.2) {
                        // (Not for a closure with a ceiling: the Rust checker cannot
                        // tell that there is none in it, and refuses it.)
                        Value::Err(if self.chance(0.5) { Ty::Held(Ceil::None) } else { Ty::result(self.pick(&["DnaFile", "Void"])) })
                    } else {
                        let (y, ty) = self.pick(&held);
                        Value::Ok(y, ty)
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
                        Box::new(St::Call(p, vec![], vec![])),
                        Box::new(St::Closure(
                            hides.clone(),
                            Ceil::None,
                            vec![(own, Ceil::None, nullary())],
                            Box::new(St::Call(runs, vec![], vec![])),
                            Box::new(St::Call(hides, passed, vec![(nullary(), Ceil::None)])),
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
                    let Some(call) = self.call_function(scope, 1) else { continue };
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
                    let Some(call) = self.call_closure(scope, None) else { continue };
                    return call;
                }
                9 if !self.functions.is_empty() => {
                    let callable = self.callable_functions(scope);
                    if callable.is_empty() {
                        continue;
                    }
                    let f = self.pick(&callable);
                    let (name, params, returns_result) = (self.functions[f].name.clone(), self.functions[f].params.clone(), self.functions[f].returns_result);
                    let Some((args, inst)) = self.fn_args(scope, &params, 2) else { continue };
                    let bound = if returns_result && depth > 0 {
                        let v = self.let_name("got", scope);
                        let rest = self.stmt(&with(&v, Ty::result("DnaFile"), Ceil::None), depth - 1, in_result);
                        Some((v, Box::new(rest)))
                    } else if returns_result {
                        continue;
                    } else {
                        None
                    };
                    return St::CallFn(name, args, inst, bound);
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
                    let results: Vec<(Name, Ty)> = visible(scope).into_iter().filter(|(_, t, _)| matches!(t, Ty::Res(..))).map(|(x, t, _)| (x, t)).collect();
                    let (src, ty) = if results.is_empty() || self.chance(0.4) {
                        let ty = if self.chance(0.5) { Ty::result("DnaFile") } else { Ty::result("Void") };
                        (self.in_place(scope, &ty, 1).unwrap(), ty)
                    } else {
                        let (y, ty) = self.pick(&results);
                        (Src::Name(y), ty)
                    };
                    let Ty::Res(ok, _) = ty else { unreachable!() };
                    // Now and then the declared type is not what `?` gives,
                    // which both checkers must refuse.
                    let declared = if self.chance(0.03) { Ty::Base(if *ok == Ty::Base("Void") { "DnaFile" } else { "Void" }) } else { *ok };
                    let x = self.let_name("u", scope);
                    let rest = self.stmt(&with(&x, declared.clone(), Ceil::None), depth - 1, in_result);
                    return St::Try(x, declared, src, Box::new(rest));
                }
                14 | 15 if depth > 0 => {
                    let matchable: Vec<(Name, Ty)> = visible(scope)
                        .into_iter()
                        // The type rules do not know what a pattern's name
                        // holds well enough to take it apart again.
                        .filter(|(x, t, _)| matches!(t, Ty::Job | Ty::Res(..) | Ty::Kept | Ty::Held(_)) && !x.unique.starts_with('z'))
                        .map(|(x, t, _)| (x, t))
                        .collect();
                    let (src, ty) = if self.chance(0.3) {
                        let ty = if self.chance(0.5) { Ty::result("DnaFile") } else { Ty::result("Void") };
                        (self.in_place(scope, &ty, 1).unwrap(), ty)
                    } else if matchable.is_empty() {
                        continue;
                    } else {
                        let (y, ty) = self.pick(&matchable);
                        (Src::Name(y), ty)
                    };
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
                    let whole = carried.len() == if matches!(src, Src::Name(_)) && carried.iter().all(|(tag, _)| kept().iter().any(|(k, _)| k == tag)) { kept().len() } else { 2 };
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
                    return St::Match(src, arms, wildcard);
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
                let ceiling = if matches!(inner, Ty::Fn(_)) && self.chance(0.5) { self.ceiling() } else { Ceil::None };
                Ty::Fn(vec![(inner, ceiling)])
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
            let body = St::Call(q.clone(), vec![], vec![]);
            self.functions.push(Function { name, params: vec![(q, ceiling, nullary())], returns_result: false, body });
        }
        for _ in 0..self.rng.gen_range(0..4) {
            let name = self.name("f");
            let mut params: Params = Vec::new();
            for i in 0..self.rng.gen_range(0..3) {
                let ty = self.param_type(true);
                let ceiling = if matches!(ty, Ty::Fn(_)) { self.ceiling() } else { Ceil::None };
                // Now and then named like a function, the one it belongs to
                // included.
                let functions: Vec<String> =
                    self.functions.iter().map(|f| f.name.clone()).chain([name.clone()]).filter(|n| !params.iter().any(|(p, _, _)| p.written == *n)).collect();
                let written = if !functions.is_empty() && self.chance(0.25) { self.pick(&functions) } else { format!("q{i}") };
                params.push((Name { written, unique: format!("q{i}") }, ceiling, ty));
            }
            let returns_result = self.chance(0.25);
            let scope: Scope = params.iter().map(|(p, k, t)| (p.clone(), t.clone(), *k)).collect();
            let mut body = self.stmt(&scope, 2, returns_result);
            if returns_result {
                // The value the function returns: its last binding.
                let last = St::Let(self.fresh("last", &[]), Value::Outcome(Op::Store), Box::new(St::Skip));
                body = St::Seq(Box::new(body), Box::new(last));
            }
            self.functions.push(Function { name, params, returns_result, body });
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
fn own_type(params: &Params) -> Ty {
    Ty::Fn(params.iter().map(|(_, c, t)| (t.clone(), *c)).collect())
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
            Src::Closure(params, body) => format!("fn({}) -> Void {{\n{}    }}", param_list(params), self.stmt(body, "        ")),
            Src::Value(value) => self.value(value),
        }
    }

    fn value(&mut self, value: &Value) -> String {
        match value {
            Value::Outcome(op) => self.op_expr(op),
            Value::Job("Wipe") => "Job::Wipe(\"why\")".to_string(),
            Value::Job(tag) => format!("Job::{tag}"),
            Value::Kept(tag, None) => format!("Kept::{tag}"),
            Value::Kept(tag, Some(payload)) => format!("Kept::{tag}({})", self.src(payload)),
            Value::Ok(x, _) => format!("Ok({})", x.written),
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

    /// A call that is a whole expression: a match arm, or a `let`'s value.
    fn call_expr(&mut self, st: &St) -> String {
        match st {
            St::Call(x, args, _) => format!("{}({})", x.written, args.iter().map(|a| a.written.clone()).collect::<Vec<_>>().join(", ")),
            St::CallFn(f, args, _, None) => self.call(f, args),
            _ => unreachable!("not a call"),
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
            Arm::Call(call) => self.call_expr(call),
        }
    }

    /// The `let` a statement starts with.
    fn bind(&mut self, st: &St, indent: &str) -> String {
        let deeper = format!("{indent}    ");
        match st {
            St::Closure(x, k, params, body, _) => {
                let b = self.stmt(body, &deeper);
                format!("{indent}let {}: {} = fn({}) -> Void {{\n{b}{indent}}}\n", x.written, own_type(params).nsl(*k), param_list(params))
            }
            St::Alias(x, y, ty, k, _) => format!("{indent}let {}: {} = {}\n", x.written, ty.nsl(*k), y.written),
            St::Opaque(x, k, params, body, _, maker) => {
                let ty = own_type(params).nsl(*k);
                let returned = |writer: &mut Self, indent: &str| {
                    let made = writer.fresh("made");
                    let b = writer.stmt(body, &format!("{indent}    "));
                    format!("{indent}let {made}: {ty} = fn({}) -> Void {{\n{b}{indent}}}\n", param_list(params))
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
            St::Skip => String::new(),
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
            St::Call(..) | St::CallFn(_, _, _, None) => {
                let v = self.fresh("done");
                format!("{indent}let {v}: Void = {}\n", self.call_expr(st))
            }
            St::CallFn(f, args, _, Some((v, rest))) => {
                let call = self.call(f, args);
                format!("{indent}let {}: Result<DnaFile, Str> = {call}\n{}", v.written, self.stmt(rest, indent))
            }
            St::Loop(file, body) => {
                let b = self.stmt(body, &deeper);
                format!("{indent}for {} in files of p0 {{\n{b}{indent}}}\n", file.written)
            }
            St::Try(x, ty, y, rest) => {
                let y = self.src(y);
                format!("{indent}let {}: {} = ({y})?\n{}", x.written, ty.nsl(Ceil::None), self.stmt(rest, indent))
            }
            St::Match(y, arms, wildcard) => {
                let v = self.fresh("done");
                let y = self.src(y);
                let mut lines = String::new();
                for (tag, z, arm) in arms {
                    let pattern = if ["Keep", "Nothing"].contains(tag) { tag.to_string() } else { format!("{tag}({})", z.written) };
                    lines.push_str(&format!("{indent}    {pattern} => {},\n", self.arm(arm)));
                }
                if let Some(body) = wildcard {
                    let f = self.helper(body);
                    lines.push_str(&format!("{indent}    _ => {f}(),\n"));
                }
                format!("{indent}let {v}: Void = match ({y}) {{\n{lines}{indent}}}\n")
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
                self.put(["seq"]);
                self.call_function(f, &args, inst);
                let x = self.fresh("t");
                self.given(&x, &Ty::result("DnaFile"));
                x
            }
            Src::Closure(params, body) => {
                let x = self.fresh("t");
                self.put(["clo", &x, "none"]);
                self.params(params);
                self.stmt(body);
                x
            }
            Src::Value(value) => {
                let written = self.fresh("t");
                self.value(&written, value);
                written
            }
        }
    }

    /// `x` bound to the value an operation or a call gave.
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
            Value::Ok(held, ty) => self.result(x, "ok", ty, &held.lean(self.names)),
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

    fn call_function(&mut self, f: &str, args: &[String], inst: &Inst) {
        self.put(["callf", f, &args.len().to_string()]);
        self.out.extend(args.iter().cloned());
        self.put([&inst.len().to_string()]);
        for (v, p) in inst {
            match p {
                PTy::Prof(p) => self.put([v, "prof", p]),
                PTy::Var(q) => self.put([v, "var", q]),
            }
        }
    }

    fn closure(&mut self, kind: &str, x: &Name, k: Ceil, params: &Params, body: &St, rest: &St) {
        let x = x.lean(self.names);
        self.put([kind, &x, k.lean()]);
        self.params(params);
        self.stmt(body);
        self.stmt(rest);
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
            St::Closure(x, k, params, body, rest) => self.closure("clo", x, *k, params, body, rest),
            St::Opaque(x, k, params, body, rest, _) => self.closure("opq", x, *k, params, body, rest),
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
            St::Call(x, args, ty) => {
                let x = x.lean(self.names);
                self.put(["call", &x, &args.len().to_string()]);
                self.out.extend(args.iter().map(|a| a.lean(self.names)));
                self.put([&ty.len().to_string()]);
                ty.iter().for_each(|(t, c)| t.lean(*c, &mut self.out));
            }
            St::CallFn(f, args, inst, bound) => {
                let args = args.iter().map(|arg| self.src(arg)).collect::<Vec<_>>();
                match bound {
                    None => self.call_function(f, &args, inst),
                    Some((v, rest)) => {
                        // The value the function returns is a `Result` of its
                        // declared type, which the core does not follow.
                        self.put(["seq"]);
                        self.call_function(f, &args, inst);
                        self.given(&v.lean(self.names), &Ty::result("DnaFile"));
                        self.stmt(rest);
                    }
                }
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
                ty.lean(Ceil::None, &mut self.out);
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
                        Arm::Helper(body) | Arm::Call(body) => self.stmt(body),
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
        let returns = if f.returns_result { "Result<DnaFile, Str>" } else { "Void" };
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
