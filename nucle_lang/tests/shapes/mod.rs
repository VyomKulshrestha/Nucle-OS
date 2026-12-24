//! Every kind of declaration and expression in every place one can stand.
//!
//! A hole in the checker has more than once been a shape no generated program
//! had. So the kinds come from the AST itself, by a `match` without a catch-all:
//! a new one does not compile until it is given a [`Kind`], and with that a row
//! of the table. [`cells`] says which cells of the table a program has, [`program`]
//! writes one that is to have a given cell, and [`cannot_be`] says why there is
//! none for some.

pub mod warnings;

use nucle_codec::stable_rng::StableRng;
use nucle_lang::{Declaration, Expr, Operation, Program};
use std::collections::BTreeSet;

macro_rules! table_of {
    ($(#[$doc:meta])* $name:ident, $all:ident: $($entry:ident),* $(,)?) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        pub enum $name { $($entry),* }
        pub const $all: &[$name] = &[$($name::$entry),*];
    };
}

table_of! {
    /// What can be written: the declarations and statements, then the expressions.
    Kind, KINDS:
    Import, Pool, Strand, Sequence, Let, Store, SimulatedStore, Retrieve, Delete, Assert, Decode, Pipeline, Function, If, ListLoop, FilesLoop, Test, Enum,
    SimulatePool, SynthesizePool, SequencePool, Call, Variable, Text, Number, Comparison, Chain, Not, Try, StoreValue, SimulatedStoreValue, RetrieveValue,
    DeleteValue, Match, Closure, Ok, Err, EnumValue,
}

table_of! {
    /// Where: directly in one of these, or last in the body of a function or
    /// a closure, which is what it gives back or comes after that.
    Place, PLACES:
    TopLevel, Function, Closure, Arm, If, ListLoop, FilesLoop, Test, Import, Last,
}

fn kind_of(decl: &Declaration) -> Kind {
    match decl {
        Declaration::Import(_) => Kind::Import,
        Declaration::Pool(_) => Kind::Pool,
        Declaration::Strand(_) => Kind::Strand,
        Declaration::Sequence(_) => Kind::Sequence,
        Declaration::Let(_) => Kind::Let,
        Declaration::Operation(Operation::Store(op)) if op.simulate => Kind::SimulatedStore,
        Declaration::Operation(Operation::Store(_)) => Kind::Store,
        Declaration::Operation(Operation::Retrieve(_)) => Kind::Retrieve,
        Declaration::Operation(Operation::Delete(_)) => Kind::Delete,
        Declaration::Operation(Operation::Assert(_)) => Kind::Assert,
        Declaration::Operation(Operation::Decode(_)) => Kind::Decode,
        Declaration::Pipeline(_) => Kind::Pipeline,
        Declaration::Function(_) => Kind::Function,
        Declaration::If(_) => Kind::If,
        Declaration::For(d) if d.files_of.is_some() => Kind::FilesLoop,
        Declaration::For(_) => Kind::ListLoop,
        Declaration::Test(_) => Kind::Test,
        Declaration::Enum(_) => Kind::Enum,
    }
}

fn kind_of_value(expr: &Expr) -> Kind {
    match expr {
        Expr::SimulatePool { .. } => Kind::SimulatePool,
        Expr::SynthesizePool { .. } => Kind::SynthesizePool,
        Expr::SequencePool { .. } => Kind::SequencePool,
        Expr::FunctionCall { .. } => Kind::Call,
        Expr::Variable(_) => Kind::Variable,
        Expr::StringLiteral(_) => Kind::Text,
        Expr::Number(_) => Kind::Number,
        Expr::BinaryOp { .. } => Kind::Comparison,
        Expr::Chain { .. } => Kind::Chain,
        Expr::Not(_) => Kind::Not,
        Expr::Try(_) => Kind::Try,
        Expr::StoreExpr(op) if op.simulate => Kind::SimulatedStoreValue,
        Expr::StoreExpr(_) => Kind::StoreValue,
        Expr::RetrieveExpr(_) => Kind::RetrieveValue,
        Expr::DeleteExpr(_) => Kind::DeleteValue,
        Expr::Match { .. } => Kind::Match,
        Expr::Closure { .. } => Kind::Closure,
        Expr::Ok(_) => Kind::Ok,
        Expr::Err(_) => Kind::Err,
        Expr::EnumConstruct { .. } => Kind::EnumValue,
    }
}

/// The cells of the table that `program`, as it is written, has.
pub fn cells(program: &Program) -> BTreeSet<(Kind, Place)> {
    let mut seen = Seen { cells: BTreeSet::new(), imported: false };
    seen.block(&program.declarations, Place::TopLevel, false);
    // What the imports bring in follows each of them.
    seen.imported = true;
    let mut written = program.declarations.iter().peekable();
    for decl in &nucle_lang::imports::expand_imports(program).declarations {
        if written.next_if(|next| *next == decl).is_none() {
            seen.declaration(decl, Place::Import, false);
        }
    }
    seen.cells
}

struct Seen {
    cells: BTreeSet<(Kind, Place)>,
    /// In a declaration of a package, whatever block of it.
    imported: bool,
}

impl Seen {
    fn at(&mut self, kind: Kind, place: Place, last: bool) {
        self.cells.insert((kind, if self.imported { Place::Import } else { place }));
        if last && !self.imported {
            self.cells.insert((kind, Place::Last));
        }
    }

    /// `body` if the last declaration here is the last of a body.
    fn block(&mut self, block: &[Declaration], place: Place, body: bool) {
        for (i, decl) in block.iter().enumerate() {
            self.declaration(decl, place, body && i + 1 == block.len());
        }
    }

    fn declaration(&mut self, decl: &Declaration, place: Place, last: bool) {
        self.at(kind_of(decl), place, last);
        match decl {
            Declaration::Let(d) => self.value(&d.expr, place, last),
            Declaration::Operation(Operation::Assert(op)) => self.value(&op.condition, place, last),
            Declaration::Function(d) => self.block(&d.body, Place::Function, true),
            Declaration::If(d) => {
                self.value(&d.condition, place, last);
                self.block(&d.then_branch, Place::If, last);
                self.block(d.else_branch.as_deref().unwrap_or_default(), Place::If, last);
            }
            Declaration::For(d) => self.block(&d.body, if d.files_of.is_some() { Place::FilesLoop } else { Place::ListLoop }, last && d.files_of.is_none()),
            Declaration::Test(d) => self.block(&d.body, Place::Test, false),
            Declaration::Import(_)
            | Declaration::Pool(_)
            | Declaration::Strand(_)
            | Declaration::Sequence(_)
            | Declaration::Pipeline(_)
            | Declaration::Enum(_)
            | Declaration::Operation(Operation::Store(_) | Operation::Retrieve(_) | Operation::Delete(_) | Operation::Decode(_)) => {}
        }
    }

    fn value(&mut self, expr: &Expr, place: Place, last: bool) {
        self.at(kind_of_value(expr), place, last);
        match expr {
            Expr::FunctionCall { args, .. } => args.iter().for_each(|arg| self.value(arg, place, last)),
            Expr::BinaryOp { left, right, .. } => {
                self.value(left, place, last);
                self.value(right, place, last);
            }
            Expr::Chain { terms, .. } => terms.iter().for_each(|term| self.value(term, place, last)),
            Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => self.value(inner, place, last),
            Expr::EnumConstruct { payload, .. } => payload.iter().for_each(|inner| self.value(inner, place, last)),
            Expr::Match { scrutinee, arms } => {
                self.value(scrutinee, place, last);
                arms.iter().for_each(|arm| self.value(&arm.body, Place::Arm, last));
            }
            Expr::Closure { body, .. } => self.block(body, Place::Closure, true),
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
}

const STRAND: &str = "TGATACATAGCATACGCAGCGTGCTCATACACATCAGCGACGATGTGTGCTCTATGCTGAGAGACATACGACATAGCGTCACACTCATACAGTGCGTCGCACTATCGTATGCTCAGATGCGTATGACGCTATGATGTGCGAGCAGTGCGTATGATACGCA";
const SEQUENCE: &str = "ATCGATCGGCTAGCTA";
const DELETES: &str = "delete \"f0.txt\" from p0 confirm physical_key";

/// The types whose values do nothing when they are called. Each has a function
/// that takes one under the name `quiet` and calls that: the function `quiet` is
/// what runs, unless the value is not what its type says.
const INERT: [(&str, &str); 9] = [
    ("Str", "as_str"), ("File", "as_file"), ("DnaFile", "as_dna"), ("Strand", "as_strand"), ("Sequence", "as_sequence"), ("Void", "as_void"),
    ("Pool<Illumina>", "as_pool"), ("Pool<Recovered>", "as_recovered"), ("Side", "as_side"),
];

/// A few declarations: the last of them of the kind asked for.
struct Shape {
    text: String,
    /// The names it binds, with their types.
    binds: Vec<(String, String)>,
    /// Whether there is a `?` in it, which only a body that returns a `Result`
    /// can have.
    tries: bool,
}

struct Writer {
    rng: StableRng,
    next: usize,
    /// At the top level, before the rest and after it, what is called the same
    /// as an enum or a pool in a block or a function that one imports, and is
    /// another. After it comes a use, if a run should come to one.
    namesakes: [String; 2],
}

/// What stands before the last declaration of a body.
const BEFORE: [Kind; 8] = [Kind::Closure, Kind::Text, Kind::Strand, Kind::Sequence, Kind::StoreValue, Kind::EnumValue, Kind::Ok, Kind::SimulatePool];

/// What a body can return: nothing, the type of what comes before its last
/// declaration, or the type of that one.
const RETURNS: usize = 3;

/// How many programs a cell gets, at least and at most, so that the checker
/// takes enough of them. The last line of a body gets one for every other thing
/// before it and every type it can return: which of them the body gives back is
/// what the checker and the run have to agree on.
pub fn programs_for(kind: Kind, place: Place) -> (usize, usize) {
    match (kind, place) {
        (_, Place::Last) => (BEFORE.len() * RETURNS, 60),
        (Kind::Enum | Kind::Pool | Kind::Import, _) => (24, 60),
        _ => (1, 60),
    }
}

/// The `n`th program that is to have `kind` in `place`, if the checker takes it.
/// What is around that comes from `seed`.
pub fn program(kind: Kind, place: Place, n: usize, seed: u64) -> String {
    let mut writer = Writer { rng: StableRng::seed_from_u64(seed), next: 0, namesakes: [String::new(), String::new()] };
    let written = match place {
        Place::Last => writer.body(kind, BEFORE[n % BEFORE.len()], n / BEFORE.len() % RETURNS, false),
        _ => writer.placed(kind, place),
    };
    let [before, after] = writer.namesakes;
    format!("{}{before}{written}{after}", prelude())
}

/// A program with a cell of the table, and what is around it, from `seed`.
pub fn any_program(seed: u64) -> String {
    let mut writer = Writer { rng: StableRng::seed_from_u64(seed ^ 0x5ad), next: 0, namesakes: [String::new(), String::new()] };
    let mut out = String::new();
    for _ in 0..1 + writer.rng.gen_range(0..2) {
        let (kind, place) = (writer.pick(KINDS), writer.pick(PLACES));
        out.push_str(&writer.placed(kind, place));
    }
    let [before, after] = writer.namesakes;
    format!("{}{before}{out}{after}", prelude())
}

fn prelude() -> String {
    let mut out = format!(
        "pool p0: DnaPool {{ codec: Ternary, redundancy: 2x, profile: Illumina }}\npool p1: DnaPool {{ codec: Ternary, redundancy: 2x, profile: Illumina }}\n\
         strand st: Strand = \"{STRAND}\"\nseq sq: Sequence = \"{SEQUENCE}\"\n\
         enum Side {{ Left, Right }}\nenum Holds {{ It(Pool<Illumina>), Not }}\nenum Task {{ Runs(Fn() -> Void), Says(Str), Idle }}\n\
         let noisy: Pool<Nanopore> = simulate p0 under Nanopore\nlet good: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)\n\
         store \"f0.txt\" into p0\nstore \"f1.txt\" into p1\n\
         fn quiet() returns Void {{ }}\nfn says(s: Str) returns Void {{ }}\nfn wipe() returns Void {{ {DELETES} }}\nfn puts() returns Void {{ store \"f2.txt\" into p1 }}\n\
         fn pooled() returns Result<Pool<Illumina>, Str> {{ let r: Result<Pool<Illumina>, Str> = Ok(p0) }}\n\
         fn kept() returns Result<DnaFile, Str> {{ let r: Result<DnaFile, Str> = store \"f3.txt\" into p1 }}\n\
         fn gone() returns Result<Void, Str> {{ let r: Result<Void, Str> = {DELETES} }}\n\
         fn makes() returns Fn() -> Void {{ let k: Fn() -> Void = fn() -> Void {{ {DELETES} }} }}\n\
         fn given() returns Result<Fn() -> Void, Str> {{ let k: Result<Fn() -> Void, Str> = Ok(fn() -> Void {{ {DELETES} }}) }}\n\
         fn held(k: Fn() -> Void confirm hardware) returns Void {{ let t: Void = k() }}\nfn keyed(k: Fn() -> Void confirm physical_key) returns Void {{ let t: Void = k() }}\nfn free(k: Fn() -> Void) returns Void {{ let t: Void = k() }}\n"
    );
    for (ty, name) in INERT {
        out.push_str(&format!("fn {name}(quiet: {ty}) returns Void {{ let t: Void = quiet() }}\n"));
    }
    out
}

impl Writer {
    fn chance(&mut self, p: f64) -> bool {
        self.rng.gen_f64() < p
    }

    fn namesake(&mut self, declares: &str, uses: &str) {
        let side = self.rng.gen_range(0..2);
        self.namesakes[side].push_str(declares);
        self.namesakes[1].push_str(uses);
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.rng.gen_range(0..of.len())]
    }

    /// Mostly a new one; now and then that of a function.
    fn name(&mut self) -> String {
        if self.chance(0.08) {
            return self.pick(&["quiet", "wipe", "puts"]).to_string();
        }
        self.next += 1;
        format!("v{}", self.next)
    }

    fn delete(&mut self) -> String {
        if self.chance(0.03) { "delete \"f0.txt\" from p0".to_string() } else { DELETES.to_string() }
    }

    /// A closure with a type it fits, mostly.
    fn closure(&mut self) -> (String, String) {
        let deletes = self.delete();
        let (ceiling, does) = match self.rng.gen_range(0..6) {
            0 => ("", String::new()),
            1 => ("hardware", "store \"f1.txt\" into p0".to_string()),
            2 => ("hardware", "let u: Void = puts()".to_string()),
            3 | 4 => ("physical_key", deletes),
            _ => ("physical_key", "let u: Void = wipe()".to_string()),
        };
        let ceiling = if self.chance(0.05) { "hardware" } else { ceiling };
        let ty = if ceiling.is_empty() || self.chance(0.6) { "Fn() -> Void".to_string() } else { format!("Fn() -> Void confirm {ceiling}") };
        (ty, format!("fn() -> Void {{ {does} }}"))
    }

    /// Something that decides an `if` or an `assert`.
    fn condition(&mut self, kind: Kind) -> String {
        match kind {
            Kind::Chain => self.pick(&["3 > 2 && 1 < 2", "3 < 2 || 1 < 2"]).to_string(),
            Kind::Not => "!(3 < 2)".to_string(),
            _ => self.pick(&["3 > 2", "1 != 2", "2 <= 2"]).to_string(),
        }
    }

    /// A value of `kind`: what has to come before it, its type and itself.
    /// `None` for a condition, which is no value.
    fn value(&mut self, kind: Kind) -> Option<(String, String, String)> {
        let (ty, closure) = self.closure();
        let plain = |ty: &str, value: &str| Some((String::new(), ty.to_string(), value.to_string()));
        match kind {
            Kind::SimulatePool => plain("Pool<Illumina>", "simulate p0 under Illumina"),
            Kind::SynthesizePool => plain("Pool<Illumina>", "synthesise p0 via Illumina confirm hardware"),
            Kind::SequencePool => plain("Pool<Illumina>", "sequence p0 via Illumina confirm hardware"),
            Kind::Call => {
                let (ty, value) = self.pick(&[
                    ("Void", "quiet()"), ("Void", "wipe()"), ("Void", "puts()"), ("Void", "says(\"x\")"), ("Result<DnaFile, Str>", "kept()"), ("Result<Void, Str>", "gone()"),
                    ("Fn() -> Void", "makes()"), ("Pool<Recovered>", "consensus_vote(noisy, coverage: 10x)"),
                ]);
                plain(ty, value)
            }
            Kind::Variable => {
                let of = self.pick(&[Kind::Text, Kind::Closure, Kind::Call, Kind::Ok, Kind::EnumValue, Kind::StoreValue]);
                let (needs, ty, value) = self.value(of)?;
                let name = self.name();
                match self.rng.gen_range(0..6) {
                    0 => plain("Strand", "st"),
                    1 => plain("Pool<Illumina>", "p1"),
                    _ => Some((format!("{needs}let {name}: {ty} = {value}\n"), ty, name)),
                }
            }
            Kind::Text => {
                let ty = self.pick(&["Str", "File"]);
                plain(ty, "\"f0.txt\"")
            }
            Kind::Try => {
                let (ty, value) = self.pick(&[("DnaFile", "kept()?"), ("Void", "gone()?"), ("Fn() -> Void", "given()?")]);
                plain(ty, value)
            }
            Kind::StoreValue => plain("Result<DnaFile, Str>", "store \"f2.txt\" into p0"),
            Kind::SimulatedStoreValue => plain("Result<DnaFile, Str>", "simulate store \"f2.txt\" into p0"),
            Kind::RetrieveValue => plain("Void", "retrieve from p0 where { type = \"txt\" }"),
            Kind::DeleteValue => {
                let value = self.delete();
                plain("Result<Void, Str>", &value)
            }
            Kind::Match => {
                let of = self.pick(&[Kind::Text, Kind::Closure, Kind::Call, Kind::Ok, Kind::EnumValue, Kind::Variable]);
                self.in_arms(of)
            }
            Kind::Closure => plain(&ty, &closure),
            Kind::Ok => match self.rng.gen_range(0..3) {
                0 => plain("Result<Str, Str>", "Ok(\"f0.txt\")"),
                _ => plain(&format!("Result<{ty}, Str>"), &format!("Ok({closure})")),
            },
            Kind::Err => {
                let ty = self.pick(&["Result<Void, Str>", "Result<Fn() -> Void, Str>", "Result<DnaFile, Str>"]);
                plain(ty, "Err(\"why\")")
            }
            Kind::EnumValue => match self.rng.gen_range(0..5) {
                // Nothing is made of these.
                4 => {
                    let (ty, value) = self.pick(&[("Task", "Task::Says(nowhere)"), ("Task", "Task::Runs(p0)"), ("Str", "Task::Says(3 > 2)"), ("Task", "Task::Says(retrieve from p0)")]);
                    plain(ty, value)
                }
                0 => plain("Side", "Side::Right"),
                1 => plain("Task", "Task::Says(\"x\")"),
                _ => plain("Task", &format!("Task::Runs({closure})")),
            },
            Kind::Number | Kind::Comparison | Kind::Chain | Kind::Not => None,
            Kind::Import | Kind::Pool | Kind::Strand | Kind::Sequence | Kind::Let | Kind::Store | Kind::SimulatedStore | Kind::Retrieve | Kind::Delete | Kind::Assert
            | Kind::Decode | Kind::Pipeline | Kind::Function | Kind::If | Kind::ListLoop | Kind::FilesLoop | Kind::Test | Kind::Enum => None,
        }
    }

    /// A `match` that gives values of `kind` in its arms. An arm holds no closure
    /// by itself, so one is in something there.
    fn in_arms(&mut self, kind: Kind) -> Option<(String, String, String)> {
        if kind == Kind::Closure {
            let (_, closure) = self.closure();
            let within = |ty: &str, value: String| Some((String::new(), ty.to_string(), format!("match Side::Left {{ Left => {value}, Right => {value} }}")));
            return match self.rng.gen_range(0..3) {
                0 => within("Void", format!("free({closure})")),
                1 => within("Task", format!("Task::Runs({closure})")),
                _ => within("Result<Fn() -> Void, Str>", format!("Ok({closure})")),
            };
        }
        if matches!(kind, Kind::Number | Kind::Comparison | Kind::Chain | Kind::Not) {
            // No value by itself, and none in an enum, which the checker lets go
            // with a warning.
            let condition = if kind == Kind::Number { "7".to_string() } else { self.condition(kind) };
            return Some((String::new(), "Task".to_string(), format!("match Side::Left {{ Left => Task::Says({condition}), Right => Task::Idle }}")));
        }
        let (needs, ty, value) = self.value(kind)?;
        // An operation in an arm can be on the pool that the pattern binds, and
        // under the name of another.
        if matches!(kind, Kind::StoreValue | Kind::SimulatedStoreValue | Kind::DeleteValue | Kind::RetrieveValue | Kind::SimulatePool | Kind::SynthesizePool | Kind::SequencePool) && self.chance(0.4) {
            let name = self.pick(&["held", "p1"]);
            let (of, binds, other) = self.pick(&[("Holds::It(p0)", "It", "Not"), ("pooled()", "Ok", "Err(why)")]);
            return Some((needs, ty, format!("match {of} {{ {binds}({name}) => {}, {other} => {value} }}", value.replace("p0", name))));
        }
        let (_, other_ty, other) = self.value(kind)?;
        // The arms have to agree on the type.
        let other = if other_ty == ty && kind != Kind::Variable { other } else { value.clone() };
        let side = self.pick(&["Side::Left", "Side::Right"]);
        Some((needs, ty, format!("match {side} {{ Left => {value}, Right => {other} }}")))
    }

    /// Declarations that end in one of `kind`, or in a `let` of such a value,
    /// in an arm if `arm`.
    fn shape(&mut self, kind: Kind, arm: bool) -> Shape {
        let name = self.name();
        let nothing = |text: String| Shape { text, binds: Vec::new(), tries: false };
        if let Some((needs, ty, value)) = if arm { self.in_arms(kind) } else { self.value(kind) } {
            return Shape { text: format!("{needs}let {name}: {ty} = {value}\n"), tries: value.contains(")?"), binds: vec![(name, ty)] };
        }
        match kind {
            Kind::Import => {
                if self.chance(0.5) {
                    self.namesake(&format!("fn clear(target: Pool<Illumina>) returns Void {{\n    store \"f1.txt\" into target\n    {DELETES}\n}}\n"), "let cleared: Void = clear(p0)\n");
                }
                nothing(format!("import {{ {} }} from \"nuclescript/std\"\n", self.pick(&["clear", "clear", "prune"])))
            }
            Kind::Pool => {
                let profile = self.pick(&["Illumina", "Illumina", "Twist"]);
                if self.chance(0.5) {
                    let (other, sink) = if profile == "Illumina" { ("Twist", "Pool<Twist>") } else { ("Illumina", "Pool<Illumina>") };
                    self.namesake(
                        &format!("pool {name}: DnaPool {{ codec: Ternary, redundancy: 2x, profile: {other}, storage: silica at 4C }}\n"),
                        &format!("fn keeps(target: {sink}) returns Void {{ store \"f1.txt\" into target {{ retain: 1y }} }}\nlet stays: Void = keeps({name})\n"),
                    );
                }
                Shape { binds: if profile == "Illumina" { vec![(name.clone(), "Pool<Illumina>".to_string())] } else { Vec::new() }, text: format!("pool {name}: DnaPool {{ codec: Ternary, redundancy: 2x, profile: {profile} }}\n"), tries: false }
            }
            Kind::Strand => Shape { text: format!("strand {name}: Strand = \"{STRAND}\"\n"), binds: vec![(name, "Strand".to_string())], tries: false },
            Kind::Sequence => {
                let text = if self.chance(0.5) { format!("seq {name}: Sequence = \"{SEQUENCE}\"\n") } else { format!("let {name}: Sequence = seq \"{SEQUENCE}\"\n") };
                Shape { text, binds: vec![(name, "Sequence".to_string())], tries: false }
            }
            Kind::Let => {
                let of = self.pick(&[Kind::Text, Kind::Closure, Kind::Closure, Kind::Call, Kind::Ok, Kind::EnumValue, Kind::DeleteValue]);
                self.shape(of, arm)
            }
            Kind::Store => nothing(format!("store \"f{}.txt\" into {}\n", self.rng.gen_range(0..4), self.pick(&["p0", "p1"]))),
            Kind::SimulatedStore => nothing("simulate store \"f1.txt\" into p0\n".to_string()),
            Kind::Retrieve => nothing("retrieve from p0 where { type = \"txt\" }\n".to_string()),
            Kind::Delete => nothing(format!("{}\n", self.delete())),
            Kind::Assert | Kind::Number | Kind::Comparison | Kind::Chain | Kind::Not => {
                let condition = self.condition(kind);
                nothing(if kind == Kind::Assert || self.chance(0.3) { format!("assert {condition}\n") } else { format!("if {condition} {{ let {name}: Void = quiet() }}\n") })
            }
            Kind::Decode => nothing("decode reads \"reads.txt\" against \"strands.txt\" { limit: 2 }\n".to_string()),
            Kind::Pipeline => nothing(format!("pipeline {name} {{\n    encode \"f1.txt\" using Ternary,\n    store into p1\n}}\n")),
            Kind::Function => {
                let body = self.shape_of_any();
                Shape { text: format!("fn {name}() returns Void {{\n{}}}\n", body.text), binds: vec![(name, "fn".to_string())], tries: false }
            }
            Kind::If => {
                let inner = self.shape_of_any();
                let text = if self.chance(0.7) { format!("if 3 > 2 {{\n{}}}\n", inner.text) } else { format!("if 3 < 2 {{ }} else {{\n{}}}\n", inner.text) };
                Shape { text, ..inner }
            }
            Kind::ListLoop => {
                let inner = self.shape_of_any();
                Shape { text: format!("for {name} in [\"f0.txt\", \"f1.txt\"] {{\n{}}}\n", inner.text), ..inner }
            }
            Kind::FilesLoop => {
                let inner = self.shape_of_any();
                Shape { text: format!("for {name} in files of p0 {{\n{}}}\n", inner.text), binds: Vec::new(), tries: inner.tries }
            }
            Kind::Test => {
                let inner = self.shape_of_any();
                nothing(format!("test \"{name}\" {{\n{}}}\n", inner.text))
            }
            Kind::Enum => {
                let (payload, value) = self.closure();
                let of = self.name();
                if self.chance(0.5) {
                    self.namesake(&format!("enum {name} {{ Has(Str), Not }}\n"), "");
                }
                Shape { text: format!("enum {name} {{ Has({payload}), Not }}\n"), binds: vec![(of, format!("{name}::Has({value})"))], tries: false }
            }
            _ => unreachable!("{kind:?} is a value"),
        }
    }

    /// A shape that can stand in any block.
    fn shape_of_any(&mut self) -> Shape {
        let kind = self.pick(&[Kind::Let, Kind::Let, Kind::Closure, Kind::Store, Kind::Delete, Kind::Strand, Kind::Sequence, Kind::Call, Kind::StoreValue, Kind::Enum]);
        self.shape(kind, false)
    }

    /// Puts what `shape` binds to use, by its type, often under a ceiling.
    fn uses(&mut self, shape: &Shape) -> String {
        let mut out = String::new();
        for (name, ty) in &shape.binds {
            if self.chance(0.2) {
                continue;
            }
            let used = format!("u{}", self.rng.gen_range(0..1_000_000));
            let arm = |inner: &str| format!("match {name} {{ Ok(g) => {inner}, Err(why) => says(why) }}");
            let call = match ty.as_str() {
                "fn" => format!("{name}()"),
                ty if ty.starts_with("Fn() -> Void") => match self.rng.gen_range(0..5) {
                    0 => format!("free({name})"),
                    1 => format!("held({name})"),
                    2 => format!("keyed({name})"),
                    _ => format!("{name}()"),
                },
                ty if ty.starts_with("Result<Fn") => arm("g()"),
                "Result<Str, Str>" => arm("says(g)"),
                ty if ty.starts_with("Result<") => arm("quiet()"),
                "Task" => format!("match {name} {{ Runs(g) => g(), Says(s) => says(s), Idle => quiet() }}"),
                // The value of an enum declared here, and its own type.
                ty if ty.contains("::Has(") => {
                    let of = ty.split("::").next().unwrap();
                    out.push_str(&format!("let {name}: {of} = {ty}\n"));
                    format!("match {name} {{ Has(g) => g(), Not => quiet() }}")
                }
                ty => match INERT.iter().find(|(inert, _)| *inert == ty) {
                    Some((_, takes)) => format!("{takes}({name})"),
                    None => continue,
                },
            };
            match (ty.as_str(), self.rng.gen_range(0..6)) {
                ("Pool<Illumina>", 0 | 1) => out.push_str(&format!("store \"f1.txt\" into {name}\n")),
                ("Str" | "File" | "DnaFile", 0) => out.push_str(&format!("store {name} into p1\n")),
                ("Str" | "File" | "DnaFile", 1) => out.push_str(&format!("delete {name} from p0 confirm physical_key\n")),
                (_, 0..=2) => out.push_str(&format!("let {used}: Void = {}(fn() -> Void {{ let t: Void = {call} }})\n", ["held", "held", "free"][self.rng.gen_range(0..3)])),
                _ => out.push_str(&format!("let {used}: Void = {call}\n")),
            }
        }
        out
    }

    /// `kind` in a block of `place`, that block in one that can hold it, and a
    /// call of whatever has to be called for it to run.
    fn placed(&mut self, kind: Kind, place: Place) -> String {
        match place {
            Place::Import => self.imported(),
            Place::Last => {
                let (before, returns) = (self.pick(&BEFORE), self.rng.gen_range(0..RETURNS));
                let uses = self.chance(0.5);
                self.body(kind, before, returns, uses)
            }
            _ => {
                let shape = self.shape(kind, place == Place::Arm);
                let before = if self.chance(0.4) { self.shape_of_any() } else { Shape { text: String::new(), binds: Vec::new(), tries: false } };
                let block = format!("{}{}{}{}", before.text, shape.text, self.uses(&before), self.uses(&shape));
                let tries = shape.tries || before.tries;
                // What a block declares can be used after it, or cannot.
                let after = if self.chance(0.4) { self.uses(&shape) } else { String::new() };
                match place {
                    Place::TopLevel => block,
                    Place::Test => format!("test \"t\" {{\n{block}}}\n"),
                    Place::If => {
                        let block = if self.chance(0.7) { format!("if 3 > 2 {{\n{block}}}\n{after}") } else { format!("if 3 < 2 {{ }} else {{\n{block}}}\n{after}") };
                        self.hosted(&block, tries, None)
                    }
                    Place::ListLoop => {
                        // Two passes cannot declare a pool, say, of one name.
                        let items = self.pick(&["\"f0.txt\", \"f1.txt\"", "\"f0.txt\""]);
                        self.hosted(&format!("for x in [{items}] {{\n{block}}}\n{after}"), tries, None)
                    }
                    Place::FilesLoop => self.hosted(&format!("for x in files of p0 {{\n{block}}}\n{after}"), tries, None),
                    Place::Arm => self.hosted(&block, tries, None),
                    Place::Function => self.hosted(&block, tries, Some(true)),
                    Place::Closure => self.hosted(&block, tries, Some(false)),
                    Place::Import | Place::Last => unreachable!(),
                }
            }
        }
    }

    /// `block` at the top level, or in a function or a closure that is called:
    /// in the one `function` says, or any that takes a `?` if it `tries`.
    fn hosted(&mut self, block: &str, tries: bool, function: Option<bool>) -> String {
        if function.is_none() && !tries && self.chance(0.4) {
            return block.to_string();
        }
        let function = function.unwrap_or_else(|| self.chance(0.5));
        let (returns, end, result) = if tries { ("Result<Void, Str>", "let end: Result<Void, Str> = Ok(quiet())\n", "match host() { Ok(v) => quiet(), Err(why) => says(why) }") } else { ("Void", "", "host()") };
        let host = self.called(function, returns, &format!("{block}{end}"));
        let result = result.replace("host()", &format!("{}()", host.1));
        let done = self.name();
        format!("{}let {done}: Void = {result}\n", host.0)
    }

    /// A function or a closure with this body, and its name.
    fn called(&mut self, function: bool, returns: &str, body: &str) -> (String, String) {
        self.next += 1;
        let name = format!("host{}", self.next);
        let text = if function { format!("fn {name}() returns {returns} {{\n{body}}}\n") } else { format!("let {name}: Fn() -> {returns} = fn() -> {returns} {{\n{body}}}\n") };
        (text, name)
    }

    /// A body with `before` and then `kind` in its last declaration, that returns
    /// one of [`RETURNS`]. What puts the first to `use` ends in a `let` too, so
    /// that it is not the last one.
    fn body(&mut self, kind: Kind, before: Kind, returns: usize, uses: bool) -> String {
        let before = self.shape(before, false);
        let last = self.shape(kind, false);
        let of = |shape: &Shape| shape.binds.iter().map(|(_, ty)| ty.clone()).rfind(|ty| ty != "fn" && !ty.contains("::Has("));
        let ty = match returns {
            0 => None,
            1 => of(&before),
            _ => of(&last),
        };
        let ty = ty.unwrap_or("Void".to_string());
        let returns = if (last.tries || before.tries) && !ty.starts_with("Result<") { format!("Result<{ty}, Str>") } else { ty };
        let function = self.chance(0.5);
        let uses = if uses { self.uses(&before) } else { String::new() };
        let (host, name) = self.called(function, &returns, &format!("{}{uses}{}", before.text, last.text));
        let given = self.name();
        let shape = match returns.as_str() {
            // A `let` takes a sequence only as a literal.
            "Sequence" => return format!("{host}let {given}: Void = held(fn() -> Void {{ let t: Void = as_sequence({name}()) }})\n"),
            _ => Shape { text: format!("let {given}: {returns} = {name}()\n"), binds: vec![(given, returns)], tries: false },
        };
        format!("{host}{}{}", shape.text, self.uses(&shape))
    }

    /// Something a package has, put to use.
    fn imported(&mut self) -> String {
        let (_, closure) = self.closure();
        let action = closure.replacen("fn()", "fn(f: File)", 1);
        let z = self.name();
        match self.rng.gen_range(0..5) {
            0 => format!("import {{ clear }} from \"nuclescript/std\"\nlet {z}: Void = clear(p0)\n"),
            1 => format!("import {{ each_file }} from \"nuclescript/std\"\nlet {z}: Void = each_file(p0, {action})\n"),
            2 => format!("import {{ prune }} from \"nuclescript/std\"\nlet {z}: Void = prune(p0, {action})\n"),
            3 => format!("import {{ archive_with_guarantee, illumina_recovery }} from \"nuclescript/presets\"\nlet {z}: DnaFile = archive_with_guarantee(\"f1.txt\", p1, good)\n"),
            _ => format!("import {{ recommended_pool_for_illumina, illumina_standard }} from \"nuclescript/profiles\"\nlet {z}: Pool<Illumina, 0.35%> = recommended_pool_for_illumina(p0)\n"),
        }
    }
}

/// The kinds that something a package exports has in it, itself included.
pub fn in_packages() -> BTreeSet<Kind> {
    let sources = nucle_lang::package::list_packages().into_iter().map(|package| package.name.trim_start_matches('@').to_string());
    let imports: String = sources
        .flat_map(|source| nucle_lang::package::exported_names(&source).into_iter().map(move |name| format!("import {{ {name} }} from \"{source}\"\n")))
        .collect();
    let program = nucle_lang::Parser::new(nucle_lang::Lexer::new(&imports).tokenize().unwrap()).parse_program().unwrap();
    cells(&program).into_iter().filter(|(_, place)| *place == Place::Import).map(|(kind, _)| kind).collect()
}

/// Why no program that the checker takes has `kind` in `place`. `exported` are
/// the kinds [`in_packages`].
pub fn cannot_be(kind: Kind, place: Place, exported: &BTreeSet<Kind>) -> Option<&'static str> {
    let declares = matches!(
        kind,
        Kind::Import
            | Kind::Pool
            | Kind::Strand
            | Kind::Sequence
            | Kind::Let
            | Kind::Store
            | Kind::SimulatedStore
            | Kind::Retrieve
            | Kind::Delete
            | Kind::Assert
            | Kind::Decode
            | Kind::Pipeline
            | Kind::Function
            | Kind::If
            | Kind::ListLoop
            | Kind::FilesLoop
            | Kind::Test
            | Kind::Enum
    );
    match (kind, place) {
        (_, Place::Arm) if declares => Some("an arm is an expression, and declarations stand in it only in a closure"),
        (Kind::Try, Place::TopLevel | Place::Test) => Some("a `?` leaves the function around it, and there is none (E-TRY-OUTSIDE-RESULT-FN)"),
        (_, Place::Import) if !exported.contains(&kind) => Some("nothing that a package exports has one"),
        _ => None,
    }
}
