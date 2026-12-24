//! Runs random programs and compares what they did with what a second,
//! much smaller interpreter says their source means.
//!
//! The generator builds a program as a tree of [`Stmt`]s. [`render`] writes
//! that tree out as NucleScript, which goes through the real lexer, parser,
//! checker and interpreter; [`Model`] walks the same tree directly, with a
//! map for the variables and a map for the pools. The two must agree on
//! every store and delete, in order, on whether the run failed, and on what
//! the pools hold at the end: each file's bytes, version and parity, and
//! whether it went through the noise model.
//!
//! The programs use statements, functions returning nothing, a file, a pool
//! or a `Result`, closures (called, passed on, and written inline), `if`,
//! the three kinds of `for`, pipelines with and without a store, real and
//! simulated stores, `?`, files named in quotes and by variable, and
//! variables, parameters and loop variables that share their names with
//! files on disk and with declared pools. Closures, parameters, patterns and
//! loop variables also take the names of functions and of one another, with
//! calls through them before and after; closures are returned from closures,
//! by themselves or in an `Ok` that a `?` or a `match` takes them out of,
//! carried by an enum, looped over, and written inside a call that is itself
//! an argument, or that gives the closure to pass on; and functions are
//! declared where nothing can call them. All
//! of the programs are valid, so the checker must accept every one.
//!
//! `NSL_MODEL_PROGRAMS` runs more of them than CI's 150.

use nucle_codec::stable_rng::StableRng;
use nucle_lang::{compile, execute_program, take_run_trace, take_simulated_files, Effect};
use nucle_vfs::syscall::NucleOS;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

/// The files on disk, as programs write their paths, and the name a pool
/// keeps each under. Two of them are also used as variable names.
const FILES: [(&str, &str); 7] = [
    ("a.txt", "a.txt"),
    ("b.txt", "b.txt"),
    ("keep", "keep"),
    ("genome", "genome"),
    ("2025/report.txt", "2025/report.txt"),
    ("2026/report.txt", "2026/report.txt"),
    ("../shared/report.txt", "_up/shared/report.txt"),
];

/// Names for file variables. The last two are no file on disk, so using one
/// where no such variable is in scope reads a file that is not there.
const FILE_VARS: [&str; 4] = ["keep", "genome", "note", "draft"];

/// The declared pools and their `redundancy`.
const POOLS: [(&str, usize); 3] = [("hot", 4), ("cold", 2), ("warm", 6)];

// The program tree.

#[derive(Clone, Debug)]
enum FileRef {
    Quoted(String),
    /// Unquoted: a variable, or a file of that name when there is none.
    Name(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParamTy {
    File,
    Pool,
    Closure,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ret {
    Void,
    File,
    Pool,
    Result,
}

type Params = Vec<(String, ParamTy)>;

#[derive(Clone, Debug)]
enum Arg {
    Quoted(String),
    Name(String),
    Closure(Vec<Stmt>),
}

#[derive(Clone, Debug)]
enum Step {
    Encode(String),
    Protect(usize),
    Store(String),
    Verify,
}

/// How an operation that can fail is written.
#[derive(Clone, Debug)]
enum As {
    /// A statement: failing stops whatever is running.
    Statement,
    /// `let r: Result<...> = ...`: failing changes nothing.
    Let(String),
    /// `let f: DnaFile = (...)?`: failing returns from the function.
    Try(String),
}

#[derive(Clone, Debug)]
enum Stmt {
    Store { file: FileRef, pool: String, simulate: bool, parity: Option<usize>, how: As },
    Delete { file: FileRef, pool: String, how: As },
    Retrieve(String),
    Pipeline(String, Vec<Step>),
    LetFile(String, FileRef),
    LetPool(String, String),
    LetClosure(String, Params, Vec<Stmt>),
    If { condition: &'static str, holds: bool, then: Vec<Stmt>, otherwise: Vec<Stmt> },
    ForFilesNamed { var: String, items: Vec<FileRef>, body: Vec<Stmt> },
    ForPools { var: String, pools: Vec<String>, body: Vec<Stmt> },
    ForFilesOf { var: String, pool: String, body: Vec<Stmt> },
    Call { to: String, args: Vec<Arg>, returns: Ret, how: As },
    /// `note(note(apply(fn() -> Void { ... })))`: runs the closure once,
    /// however it gets there.
    CallNoted(String, Passed, Vec<Stmt>),
    /// A closure that returns another, and what it returned under a name:
    /// the two names, then the body.
    LetReturned(String, String, Returned, Vec<Stmt>),
    /// A loop over closures.
    ForClosures { var: String, items: Vec<String>, body: Vec<Stmt> },
    /// A `match` on an enum carrying something or nothing, whose pattern has
    /// this name, and whose arm calls what this one means there.
    TakeOut { task: String, carries: Carried, pattern: String, call: String },
    /// A function declared in a block, where nothing can call it.
    Uncallable { name: String, looped: bool },
}

/// How a closure is handed to the function that runs it.
#[derive(Clone, Copy, Debug)]
enum Passed {
    Written,
    /// `apply(given(...))`, where `given` returns what it is passed.
    ByACall,
    /// `opens(Ok(...))`.
    InAnOk,
}

/// How a closure returns another.
#[derive(Clone, Copy, Debug)]
enum Returned {
    ByItself,
    /// In an `Ok`, which a `?` takes it out of.
    Tried,
    /// In an `Ok`, which a `match` does.
    Matched,
}

/// What an enum value holds.
#[derive(Clone, Debug)]
enum Carried {
    Closure(Vec<Stmt>),
    File(FileRef),
    Nothing,
}

#[derive(Clone)]
struct Function {
    name: String,
    params: Params,
    returns: Ret,
    body: Vec<Stmt>,
}

#[derive(Clone)]
struct Program {
    functions: Vec<Function>,
    body: Vec<Stmt>,
}

// Writing it out as NucleScript.

fn file_text(file: &FileRef) -> String {
    match file {
        FileRef::Quoted(path) => format!("\"{path}\""),
        FileRef::Name(name) => name.clone(),
    }
}

fn params_text(params: &Params) -> String {
    let one = |(name, ty): &(String, ParamTy)| match ty {
        ParamTy::File => format!("{name}: File"),
        ParamTy::Pool => format!("{name}: Pool<Illumina>"),
        ParamTy::Closure => format!("{name}: Fn() -> Void"),
    };
    params.iter().map(one).collect::<Vec<_>>().join(", ")
}

fn closure_type(params: &Params) -> String {
    let types: Vec<&str> = params.iter().map(|(_, ty)| if *ty == ParamTy::File { "File" } else { "Pool<Illumina>" }).collect();
    format!("Fn({}) -> Void", types.join(", "))
}

fn block(body: &[Stmt], indent: usize) -> String {
    let pad = "    ".repeat(indent);
    let mut out = String::from("{\n");
    for stmt in body {
        render(stmt, indent + 1, &mut out);
    }
    out.push_str(&format!("{pad}}}"));
    out
}

fn render(stmt: &Stmt, indent: usize, out: &mut String) {
    let pad = "    ".repeat(indent);
    let fallible = |how: &As, op: String, ok: &str| match how {
        As::Statement => op,
        As::Let(name) => format!("let {name}: Result<{ok}, Str> = {op}"),
        As::Try(name) => format!("let {name}: {ok} = ({op})?"),
    };
    let text = match stmt {
        Stmt::Store { file, pool, simulate, parity, how } => {
            let mut options = Vec::new();
            if let Some(n) = parity {
                options.push(format!("redundancy: {n}x"));
            }
            if *simulate {
                options.push(format!("coverage: {SIMULATED_COVERAGE}x"));
            }
            let options = if options.is_empty() { String::new() } else { format!(" {{ {} }}", options.join(", ")) };
            fallible(how, format!("{}store {} into {pool}{options}", if *simulate { "simulate " } else { "" }, file_text(file)), "DnaFile")
        }
        Stmt::Delete { file, pool, how } => fallible(how, format!("delete {} from {pool} confirm physical_key", file_text(file)), "Void"),
        Stmt::Retrieve(pool) => format!("retrieve from {pool}"),
        Stmt::Pipeline(name, steps) => {
            let steps: Vec<String> = steps
                .iter()
                .map(|step| match step {
                    Step::Encode(path) => format!("encode \"{path}\" using Ternary"),
                    Step::Protect(n) => format!("protect with redundancy {n}x"),
                    Step::Store(pool) => format!("store into {pool}"),
                    Step::Verify => "verify roundtrip".to_string(),
                })
                .collect();
            format!("pipeline {name} {{ {} }}", steps.join(", "))
        }
        Stmt::LetFile(name, value) => format!("let {name}: File = {}", file_text(value)),
        Stmt::LetPool(name, value) => format!("let {name}: Pool<Illumina> = {value}"),
        Stmt::LetClosure(name, params, body) => {
            format!("let {name}: {} = fn({}) -> Void {}", closure_type(params), params_text(params), block(body, indent))
        }
        Stmt::If { condition, then, otherwise, .. } => {
            let mut text = format!("if {condition} {}", block(then, indent));
            if !otherwise.is_empty() {
                text.push_str(&format!(" else {}", block(otherwise, indent)));
            }
            text
        }
        Stmt::ForFilesNamed { var, items, body } => {
            format!("for {var} in [{}] {}", items.iter().map(file_text).collect::<Vec<_>>().join(", "), block(body, indent))
        }
        Stmt::ForPools { var, pools, body } => format!("for {var} in [{}] {}", pools.join(", "), block(body, indent)),
        Stmt::ForFilesOf { var, pool, body } => format!("for {var} in files of {pool} {}", block(body, indent)),
        Stmt::Call { to, args, returns, how } => {
            let args: Vec<String> = args
                .iter()
                .map(|arg| match arg {
                    Arg::Quoted(path) => format!("\"{path}\""),
                    Arg::Name(name) => name.clone(),
                    Arg::Closure(body) => format!("fn() -> Void {}", block(body, indent)),
                })
                .collect();
            let call = format!("{to}({})", args.join(", "));
            match (returns, how) {
                (Ret::Result, As::Try(name)) => format!("let {name}: DnaFile = {call}?"),
                (Ret::Result, As::Let(name)) => format!("let {name}: Result<DnaFile, Str> = {call}"),
                (Ret::Void, As::Let(name)) => format!("let {name}: Void = {call}"),
                (Ret::File, As::Let(name)) => format!("let {name}: File = {call}"),
                (Ret::Pool, As::Let(name)) => format!("let {name}: Pool<Illumina> = {call}"),
                _ => unreachable!("a call is always a let"),
            }
        }
        Stmt::CallNoted(name, passed, body) => {
            let (before, after) = match passed {
                Passed::Written => ("apply(", ")"),
                Passed::ByACall => ("apply(given(", "))"),
                Passed::InAnOk => ("opens(Ok(", "))"),
            };
            format!("let {name}: Void = note(note({before}fn() -> Void {}{after}))", block(body, indent))
        }
        Stmt::LetReturned(maker, name, returned, body) => {
            let (ty, before, after, taken) = match returned {
                Returned::ByItself => ("Fn() -> Void", "", "", format!("{maker}()")),
                Returned::Tried => ("Result<Fn() -> Void, Str>", "Ok(", ")", format!("{maker}()?")),
                Returned::Matched => ("Result<Fn() -> Void, Str>", "Ok(", ")", format!("match {maker}() {{ Ok(held) => held, Err(why) => idle() }}")),
            };
            format!(
                "let {maker}: Fn() -> {ty} = fn() -> {ty} {{\n{pad}    let {maker}_{name}: {ty} = {before}fn() -> Void {}{after}\n{pad}}}\n{pad}let {name}: Fn() -> Void = {taken}",
                block(body, indent + 1)
            )
        }
        Stmt::ForClosures { var, items, body } => format!("for {var} in [{}] {}", items.join(", "), block(body, indent)),
        Stmt::TakeOut { task, carries, pattern, call } => {
            let (value, arm) = match carries {
                Carried::Closure(body) => (format!("Task::Run(fn() -> Void {})", block(body, indent)), 0),
                Carried::File(file) => (format!("Task::Take({})", file_text(file)), 1),
                Carried::Nothing => ("Task::Idle".to_string(), 2),
            };
            let arms: Vec<String> = ["Run", "Take", "Idle"]
                .iter()
                .enumerate()
                .map(|(i, variant)| {
                    let pattern = if i == arm { pattern.clone() } else { "other".to_string() };
                    let bound = if *variant == "Idle" { variant.to_string() } else { format!("{variant}({pattern})") };
                    format!("{pad}    {bound} => {},\n", if i == arm { format!("{call}()") } else { "quiet()".to_string() })
                })
                .collect();
            format!("let {task}: Task = {value}\n{pad}let {task}_done: Void = match {task} {{\n{}{pad}}}", arms.concat())
        }
        Stmt::Uncallable { name, looped } => {
            let opens = if *looped { "for once in [\"a.txt\"]" } else { "if 3 > 2" };
            format!("{opens} {{\n{pad}    fn {name}() returns Void {{\n{pad}        delete \"a.txt\" from hot confirm physical_key\n{pad}    }}\n{pad}}}")
        }
    };
    out.push_str(&format!("{pad}{text}\n"));
}

impl Program {
    fn source(&self) -> String {
        let mut out = String::new();
        for (pool, parity) in POOLS {
            out.push_str(&format!("pool {pool}: DnaPool {{ codec: Ternary, redundancy: {parity}x, profile: Illumina }}\n"));
        }
        out.push_str("let noisy: Pool<Illumina, 0.35%> = simulate hot under Illumina\n");
        out.push_str("enum Task {\n    Run(Fn() -> Void),\n    Take(Str),\n    Idle,\n}\n");
        out.push_str("fn quiet() returns Void { }\nfn note(r: Void) returns Void { }\nfn apply(k: Fn() -> Void) returns Void {\n    let done: Void = k()\n}\n");
        out.push_str("fn given(k: Fn() -> Void) returns Fn() -> Void {\n    let same: Fn() -> Void = k\n}\nfn idle() returns Fn() -> Void {\n    let nothing: Fn() -> Void = fn() -> Void { }\n}\n");
        out.push_str("fn opens(r: Result<Fn() -> Void, Str>) returns Void {\n    let done: Void = match r { Ok(k) => k(), Err(why) => quiet() }\n}\n");
        for f in &self.functions {
            let returns = match f.returns {
                Ret::Void => "Void",
                Ret::File => "File",
                Ret::Pool => "Pool<Illumina>",
                Ret::Result => "Result<DnaFile, Str>",
            };
            out.push_str(&format!("fn {}({}) returns {returns} {}\n", f.name, params_text(&f.params), block(&f.body, 0)));
        }
        for stmt in &self.body {
            render(stmt, 0, &mut out);
        }
        out
    }
}

// What the program means.

/// The reads each strand of a simulated store gets: enough, with these
/// files and the simulator's fixed seed, that the file can be read back, so
/// a program may copy it.
const SIMULATED_COVERAGE: usize = 3;

/// What a variable holds.
#[derive(Clone)]
enum Val {
    /// A path on disk.
    Path(String),
    /// A file in a pool, by the pool and its name there, and whether a
    /// simulated store gave it.
    Stored(String, String, bool),
    Pool(String),
    Closure(Rc<(Params, Vec<Stmt>, Env)>),
    /// Nothing a store or delete can use.
    Nothing,
    /// A `Result` whose operation failed.
    Err,
}

type Env = HashMap<String, Val>;

/// Binds `name`, which ends a loop variable's hold on it.
fn set(env: &mut Env, name: &str, val: Val) {
    env.remove(&held_by_loop(name));
    env.insert(name.to_string(), val);
}

/// The key that says `name` is a loop's variable at the moment.
fn held_by_loop(name: &str) -> String {
    format!("for {name}")
}

/// One stored version of a file.
struct Version {
    bytes: Vec<u8>,
    parity: usize,
}

/// The message does not matter, only that something failed.
struct Failed;

struct Model<'a> {
    disk: &'a HashMap<String, Vec<u8>>,
    functions: HashMap<&'a str, &'a Function>,
    /// The files in the pools, `<pool>/<name>`, each with its versions, and
    /// apart from them the simulated ones.
    pools: BTreeMap<String, Vec<Version>>,
    simulated: BTreeMap<String, Vec<Version>>,
    /// Every one the program has really stored, and not deleted since.
    stored: HashSet<String>,
    did: Vec<String>,
    /// Every `<pool>/<name>` the program has stored under or deleted.
    known: HashSet<String>,
    /// The program used a pool that does not exist, which only happens to
    /// one that has been cut down.
    nonsense: bool,
}

impl<'a> Model<'a> {
    fn file(&self, file: &FileRef, env: &Env) -> Val {
        match file {
            FileRef::Quoted(path) => Val::Path(path.clone()),
            FileRef::Name(name) => match env.get(name) {
                Some(val @ (Val::Path(_) | Val::Stored(..))) => val.clone(),
                _ => Val::Path(name.clone()),
            },
        }
    }

    fn pool(&self, name: &str, env: &Env) -> String {
        match env.get(name) {
            Some(Val::Pool(real)) => real.clone(),
            _ => name.to_string(),
        }
    }

    fn name_in_pool(path: &str) -> String {
        FILES.iter().find(|(written, _)| *written == path).map_or(path, |(_, kept)| kept).to_string()
    }

    fn store(&mut self, file: &Val, pool: &str, parity: Option<usize>, simulate: bool) -> Result<Val, Failed> {
        let (bytes, name) = match file {
            Val::Path(path) => (self.disk.get(path).ok_or(Failed)?.clone(), Self::name_in_pool(path)),
            Val::Stored(from, name, simulated) => {
                let path = format!("{from}/{name}");
                let files = if self.is_simulated(&path, Some(*simulated)) { &self.simulated } else { &self.pools };
                (files.get(&path).and_then(|v| v.last()).ok_or(Failed)?.bytes.clone(), name.clone())
            }
            _ => unreachable!("not a file"),
        };
        let Some((_, default)) = POOLS.iter().find(|(declared, _)| *declared == pool) else {
            self.nonsense = true;
            return Err(Failed);
        };
        let asked = parity.unwrap_or(*default);
        let coverage = if simulate { SIMULATED_COVERAGE } else { asked };
        let parity = asked.max(if coverage >= 10 { 3 } else { 4 });
        let target = format!("{pool}/{name}");
        self.did.push(format!("{} {target}", if simulate { "simulate" } else { "store" }));
        self.known.insert(target.clone());
        // A simulated store leaves a file that is really there as it is, and a
        // real one takes the place of a simulated one.
        if simulate {
            self.simulated.entry(target).or_default().push(Version { bytes, parity });
        } else {
            self.simulated.remove(&target);
            self.stored.insert(target.clone());
            self.pools.entry(target).or_default().push(Version { bytes, parity });
        }
        Ok(Val::Stored(pool.to_string(), name, simulate))
    }

    /// Whether a path stands for the simulated file of that name: always if a
    /// simulated store gave it, unless a real store has followed; a name does
    /// unless the program has really stored the file; and one from a loop over a
    /// pool's files only if there is no real one.
    fn is_simulated(&self, path: &str, given: Option<bool>) -> bool {
        match given {
            Some(true) => self.simulated.contains_key(path) || !self.stored.contains(path),
            Some(false) => self.simulated.contains_key(path) && !self.pools.contains_key(path),
            None => self.simulated.contains_key(path) && !self.stored.contains(path),
        }
    }

    /// Every file there is to find, by name.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.pools.keys().chain(self.simulated.keys()).cloned().collect();
        names.sort();
        names.dedup();
        names
    }

    fn delete(&mut self, file: &Val, pool: &str) -> Result<(), Failed> {
        let mut target = match file {
            Val::Path(path) => format!("{pool}/{}", Self::name_in_pool(path)),
            Val::Stored(_, name, _) => format!("{pool}/{name}"),
            _ => unreachable!("not a file"),
        };
        // A bare name the program never stored under may be the base name
        // of the one file that has it.
        if let Val::Path(path) = file {
            let names = self.names();
            if !path.contains('/') && !names.contains(&target) && !self.known.contains(&target) {
                let same: Vec<&String> = names.iter().filter(|k| k.starts_with(&format!("{pool}/")) && k.ends_with(&format!("/{path}"))).collect();
                match same[..] {
                    [] => {}
                    [only] => target = only.clone(),
                    _ => return Err(Failed),
                }
            }
        }
        self.did.push(format!("delete {target}"));
        let given = if let Val::Stored(from, _, simulated) = file { Some(*simulated && from == pool) } else { None };
        if self.is_simulated(&target, given) {
            self.simulated.remove(&target).ok_or(Failed)?;
        } else {
            self.simulated.remove(&target);
            self.stored.remove(&target);
            self.pools.remove(&target).ok_or(Failed)?;
        }
        self.known.insert(target);
        Ok(())
    }

    fn pipeline(&mut self, steps: &[Step], env: &Env) -> Result<(), Failed> {
        // What a store uses: the setting written last before it, or the
        // first one after it when none is.
        fn in_force<T: Clone>(steps: &[Step], at: usize, pick: impl Fn(&Step) -> Option<T>) -> Option<T> {
            steps[..at].iter().rev().find_map(&pick).or_else(|| steps[at..].iter().find_map(&pick))
        }
        for (i, step) in steps.iter().enumerate() {
            let Step::Store(pool) = step else { continue };
            let path = in_force(steps, i, |s| if let Step::Encode(path) = s { Some(path.clone()) } else { None }).unwrap();
            let parity = in_force(steps, i, |s| if let Step::Protect(n) = s { Some(*n) } else { None });
            let pool = self.pool(pool, env);
            self.store(&Val::Path(path), &pool, parity, false)?;
        }
        Ok(())
    }

    /// Runs `body`, and gives back what its last `let` bound.
    fn run(&mut self, body: &[Stmt], env: &mut Env) -> Result<Val, Failed> {
        let mut last = Val::Nothing;
        for stmt in body {
            match stmt {
                Stmt::Store { file, pool, simulate, parity, how } => {
                    let (file, pool) = (self.file(file, env), self.pool(pool, env));
                    let stored = self.store(&file, &pool, *parity, *simulate);
                    self.bind(how, stored, env, &mut last)?;
                }
                Stmt::Delete { file, pool, how } => {
                    let (file, pool) = (self.file(file, env), self.pool(pool, env));
                    let deleted = self.delete(&file, &pool).map(|()| Val::Nothing);
                    self.bind(how, deleted, env, &mut last)?;
                }
                Stmt::Retrieve(_) => {}
                Stmt::Pipeline(_, steps) => self.pipeline(steps, env)?,
                Stmt::LetFile(name, value) => {
                    last = self.file(value, env);
                    set(env, name, last.clone());
                }
                Stmt::LetPool(name, value) => {
                    last = Val::Pool(self.pool(value, env));
                    set(env, name, last.clone());
                }
                Stmt::LetClosure(name, params, body) => {
                    let captured = env.clone();
                    set(env, name, Val::Closure(Rc::new((params.clone(), body.clone(), captured))));
                }
                Stmt::If { holds, then, otherwise, .. } => {
                    self.run(if *holds { then } else { otherwise }, env)?;
                }
                Stmt::ForFilesNamed { var, items, body } => {
                    let items: Vec<Val> = items.iter().map(|item| self.file(item, env)).collect();
                    self.run_list(var, items, body, env)?;
                }
                Stmt::ForPools { var, pools, body } => {
                    let items: Vec<Val> = pools.iter().map(|pool| Val::Pool(self.pool(pool, env))).collect();
                    self.run_list(var, items, body, env)?;
                }
                Stmt::ForFilesOf { var, pool, body } => {
                    let pool = self.pool(pool, env);
                    let names: Vec<String> = self.names().iter().filter_map(|k| k.strip_prefix(&format!("{pool}/")).map(str::to_string)).collect();
                    for name in names {
                        // Names the body binds end with the loop.
                        let mut inner = env.clone();
                        set(&mut inner, var, Val::Stored(pool.clone(), name, false));
                        self.run(body, &mut inner)?;
                    }
                }
                Stmt::CallNoted(name, _, body) => {
                    self.run(body, &mut env.clone())?;
                    last = Val::Nothing;
                    set(env, name, Val::Nothing);
                }
                Stmt::LetReturned(maker, name, _, body) => {
                    let captured = env.clone();
                    set(env, maker, Val::Nothing);
                    set(env, name, Val::Closure(Rc::new((Vec::new(), body.clone(), captured))));
                }
                Stmt::ForClosures { var, items, body } => {
                    let items: Vec<Val> = items.iter().map(|item| env[item].clone()).collect();
                    self.run_list(var, items, body, env)?;
                }
                Stmt::TakeOut { task, carries, pattern, call } => {
                    let mut arm = env.clone();
                    match carries {
                        Carried::Closure(body) => set(&mut arm, pattern, Val::Closure(Rc::new((Vec::new(), body.clone(), env.clone())))),
                        Carried::File(file) => set(&mut arm, pattern, self.file(file, env)),
                        Carried::Nothing => {}
                    }
                    if call != "quiet" {
                        let (body, mut inner) = match arm.get(call) {
                            Some(Val::Closure(closure)) => (closure.1.clone(), closure.2.clone()),
                            _ => (self.functions[call.as_str()].body.clone(), Env::new()),
                        };
                        self.run(&body, &mut inner)?;
                    }
                    last = Val::Nothing;
                    set(env, task, Val::Nothing);
                    set(env, &format!("{task}_done"), Val::Nothing);
                }
                Stmt::Uncallable { .. } => {}
                Stmt::Call { to, args, returns, how } => {
                    let args: Vec<Val> = args
                        .iter()
                        .map(|arg| match arg {
                            Arg::Quoted(path) => Val::Path(path.clone()),
                            Arg::Closure(body) => Val::Closure(Rc::new((Vec::new(), body.clone(), env.clone()))),
                            Arg::Name(name) => env.get(name).cloned().unwrap_or_else(|| Val::Pool(name.clone())),
                        })
                        .collect();
                    let (params, body, mut inner) = match env.get(to) {
                        Some(Val::Closure(closure)) => (closure.0.clone(), closure.1.clone(), closure.2.clone()),
                        _ => {
                            let f = self.functions[to.as_str()];
                            (f.params.clone(), f.body.clone(), Env::new())
                        }
                    };
                    for ((name, _), arg) in params.into_iter().zip(args) {
                        set(&mut inner, &name, arg);
                    }
                    let returned = self.run(&body, &mut inner);
                    if *returns == Ret::Result {
                        let returned = returned.and_then(|val| if matches!(val, Val::Err) { Err(Failed) } else { Ok(val) });
                        self.bind(how, returned, env, &mut last)?;
                    } else {
                        // Only a `Result` stops a failure.
                        let As::Let(name) = how else { unreachable!() };
                        last = if *returns == Ret::Void { returned.map(|_| Val::Nothing)? } else { returned? };
                        set(env, name, last.clone());
                    }
                }
            }
        }
        Ok(last)
    }

    fn bind(&self, how: &As, outcome: Result<Val, Failed>, env: &mut Env, last: &mut Val) -> Result<(), Failed> {
        match how {
            As::Statement => outcome.map(|_| ()),
            As::Let(name) => {
                *last = outcome.unwrap_or(Val::Err);
                set(env, name, Val::Nothing);
                Ok(())
            }
            As::Try(name) => {
                *last = outcome?;
                set(env, name, last.clone());
                Ok(())
            }
        }
    }

    /// A loop over a list is its body written out once per item: what the
    /// body binds stays bound, and the loop variable does not, unless a
    /// `let` in the body took its name.
    fn run_list(&mut self, var: &str, items: Vec<Val>, body: &[Stmt], env: &mut Env) -> Result<(), Failed> {
        let mark = held_by_loop(var);
        for item in items {
            let without = (env.get(var).cloned(), env.get(&mark).cloned());
            env.insert(var.to_string(), item);
            env.insert(mark.clone(), Val::Nothing);
            self.run(body, env)?;
            if env.contains_key(&mark) {
                for (key, value) in [(var, without.0), (mark.as_str(), without.1)] {
                    match value {
                        Some(value) => env.insert(key.to_string(), value),
                        None => env.remove(key),
                    };
                }
            }
        }
        Ok(())
    }
}

// Making programs up.

/// The names a statement may use, and what it may contain.
#[derive(Clone, Default)]
struct Scope {
    /// `File` variables, which can also be passed on.
    files: Vec<String>,
    /// `DnaFile` variables.
    stored: Vec<String>,
    pools: Vec<String>,
    closures: Vec<(String, Params)>,
    /// Names that hold a closure no call is made to: a closure's own in its
    /// body, where it would not stop calling itself, and one that returns
    /// closures.
    uncalled: Vec<String>,
    /// Names bound by a `let` since the block around began.
    lets: Vec<String>,
    /// `?` is allowed.
    in_result: bool,
    /// Inside a loop over more than one item. What the body binds is still
    /// bound when it starts over, so a name must not change its type.
    repeats: bool,
    /// One of the program's own statements, or a block of them.
    at_top: bool,
}

impl Scope {
    /// The scope of a block inside this one.
    fn block(&self) -> Scope {
        self.clone()
    }

    /// This scope with the names a block that has run leaves behind.
    fn after(&self, block: Scope) -> Scope {
        Scope { repeats: self.repeats, ..block }
    }

    /// The scope of the body of a closure that `own` names, if anything.
    fn closure(&self, own: Option<&str>) -> Scope {
        let mut inner = Scope { in_result: false, repeats: false, at_top: false, ..self.clone() };
        if let Some(own) = own {
            inner.take(own);
            inner.uncalled.push(own.to_string());
        }
        inner
    }

    /// `name` is about to mean something else.
    fn take(&mut self, name: &str) {
        self.files.retain(|n| n != name);
        self.stored.retain(|n| n != name);
        self.pools.retain(|n| n != name);
        self.closures.retain(|(n, _)| n != name);
        self.uncalled.retain(|n| n != name);
    }

    /// A call through `name` is to a closure.
    fn holds_closure(&self, name: &str) -> bool {
        self.closures.iter().any(|(n, _)| n == name) || self.uncalled.iter().any(|n| n == name)
    }

    /// The scope after a loop over a list whose body ended in `inner`: what
    /// the body bound stays, and the loop variable goes, unless a `let` took
    /// its name.
    fn after_list(&self, var: &str, inner: Scope) -> Scope {
        let kept = inner.lets.iter().any(|n| n == var);
        let mut after = Scope { lets: [self.lets.clone(), inner.lets.clone()].concat(), ..self.after(inner) };
        if !kept {
            after.take(var);
            after.files.extend(self.files.iter().filter(|n| *n == var).cloned());
            after.stored.extend(self.stored.iter().filter(|n| *n == var).cloned());
            after.pools.extend(self.pools.iter().filter(|n| *n == var).cloned());
            after.closures.extend(self.closures.iter().filter(|(n, _)| n == var).cloned());
            after.uncalled.extend(self.uncalled.iter().filter(|n| *n == var).cloned());
        }
        after
    }
}

struct Gen {
    rng: StableRng,
    next: usize,
    functions: Vec<Function>,
}

impl Gen {
    fn chance(&mut self, p: f64) -> bool {
        self.rng.gen_f64() < p
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> T {
        items[self.rng.gen_range(0..items.len())].clone()
    }

    fn name(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn path(&mut self) -> String {
        self.pick(&FILES).0.to_string()
    }

    fn file(&mut self, scope: &Scope) -> FileRef {
        let named: Vec<String> = scope.files.iter().chain(&scope.stored).cloned().collect();
        match self.rng.gen_range(0..20) {
            0..=7 if !named.is_empty() => FileRef::Name(self.pick(&named)),
            // Perhaps a variable, perhaps not.
            8 => FileRef::Name(self.pick(&FILE_VARS).to_string()),
            9 => FileRef::Quoted(self.pick(&["missing.txt", "report.txt"]).to_string()),
            _ => FileRef::Quoted(self.path()),
        }
    }

    /// A name for a new file variable.
    fn file_var(&mut self) -> String {
        self.pick(&FILE_VARS).to_string()
    }

    /// A name for a variable holding a stored file, which is of another type
    /// than one naming a file on disk.
    fn stored_var(&mut self, scope: &Scope) -> String {
        if scope.repeats {
            self.name("file")
        } else {
            self.file_var()
        }
    }

    /// A name for a parameter, a pattern or a loop variable, hiding whatever
    /// had it: one of `usual`, or now and then a function's or a closure's.
    fn hiding(&mut self, usual: &[&str], scope: &Scope) -> String {
        let calls: Vec<String> = self.functions.iter().map(|f| f.name.clone()).chain(scope.closures.iter().map(|(n, _)| n.clone())).collect();
        if !calls.is_empty() && self.chance(0.3) {
            self.pick(&calls)
        } else {
            self.pick(usual).to_string()
        }
    }

    /// A name for a `let` that holds a closure. It may be a function's: calls
    /// before it are then to the function and calls after it to the closure.
    /// The checker refuses the name of a closure or a pool in scope.
    fn closure_name(&mut self, prefix: &str, scope: &Scope) -> String {
        let free: Vec<String> = self.functions.iter().map(|f| f.name.clone()).filter(|n| !scope.holds_closure(n) && !scope.pools.contains(n)).collect();
        if !scope.repeats && !free.is_empty() && self.chance(0.5) {
            self.pick(&free)
        } else {
            self.name(prefix)
        }
    }

    /// What can be called with nothing and gives nothing.
    fn callable(&mut self, scope: &Scope) -> String {
        let mut names: Vec<String> = scope.closures.iter().filter(|(_, p)| p.is_empty()).map(|(n, _)| n.clone()).collect();
        names.extend(self.functions.iter().filter(|f| f.params.is_empty() && f.returns == Ret::Void && !scope.holds_closure(&f.name)).map(|f| f.name.clone()));
        if names.is_empty() {
            "quiet".to_string()
        } else {
            self.pick(&names)
        }
    }

    fn pool(&mut self, scope: &Scope) -> String {
        if !scope.pools.is_empty() && self.chance(0.6) {
            return self.pick(&scope.pools);
        }
        self.pick(&POOLS).0.to_string()
    }

    fn how(&mut self, scope: &Scope) -> As {
        if self.chance(0.4) {
            As::Statement
        } else if scope.in_result && self.chance(0.6) {
            As::Try(if self.chance(0.5) { self.stored_var(scope) } else { self.name("saved") })
        } else {
            As::Let(self.name("r"))
        }
    }

    fn pipeline(&mut self, scope: &Scope) -> Stmt {
        let mut steps = Vec::new();
        for _ in 0..1 + self.rng.gen_range(0..2) {
            steps.push(Step::Encode(self.path()));
            if self.chance(0.7) {
                steps.push(Step::Protect(1 + self.rng.gen_range(0..12)));
            }
            for _ in 0..self.rng.gen_range(0..3) {
                steps.push(Step::Store(self.pool(scope)));
            }
            if self.chance(0.5) {
                steps.push(Step::Verify);
            }
        }
        if self.chance(0.15) {
            let (i, j) = (self.rng.gen_range(0..steps.len()), self.rng.gen_range(0..steps.len()));
            steps.swap(i, j);
        }
        Stmt::Pipeline(self.name("pipe"), steps)
    }

    fn args(&mut self, params: &Params, scope: &Scope, depth: usize) -> Vec<Arg> {
        let args = params.iter().map(|(_, ty)| match ty {
            ParamTy::File if !scope.files.is_empty() && self.chance(0.6) => Arg::Name(self.pick(&scope.files)),
            ParamTy::File => Arg::Quoted(self.path()),
            ParamTy::Pool => Arg::Name(self.pool(scope)),
            ParamTy::Closure => {
                let ready: Vec<String> = scope.closures.iter().filter(|(_, p)| p.is_empty()).map(|(n, _)| n.clone()).collect();
                if !ready.is_empty() && self.chance(0.5) {
                    Arg::Name(self.pick(&ready))
                } else {
                    Arg::Closure(self.block(&mut scope.closure(None), depth + 1))
                }
            }
        });
        args.collect()
    }

    fn block(&mut self, scope: &mut Scope, depth: usize) -> Vec<Stmt> {
        let count = 1 + self.rng.gen_range(0..3);
        (0..count).map(|_| self.statement(scope, depth)).collect()
    }

    /// Up to two parameters, whose names may hide a variable, a file or a
    /// declared pool.
    fn params(&mut self, scope: &Scope) -> Params {
        let mut params: Params = Vec::new();
        if self.chance(0.6) {
            params.push((self.hiding(&FILE_VARS, scope), ParamTy::File));
        }
        if self.chance(0.4) {
            let name = self.hiding(&["target", "cold"], scope);
            if params.iter().all(|(n, _)| *n != name) {
                params.push((name, ParamTy::Pool));
            }
        }
        params
    }

    fn enter(params: &Params, scope: &mut Scope) {
        for (name, ty) in params {
            scope.take(name);
            match ty {
                ParamTy::File => scope.files.push(name.clone()),
                ParamTy::Pool => scope.pools.push(name.clone()),
                ParamTy::Closure => scope.closures.push((name.clone(), Vec::new())),
            }
        }
    }

    fn bind_file(scope: &mut Scope, name: &str) {
        scope.take(name);
        scope.files.push(name.to_string());
        scope.lets.push(name.to_string());
    }

    fn bind_stored(scope: &mut Scope, name: &str) {
        scope.take(name);
        scope.stored.push(name.to_string());
        scope.lets.push(name.to_string());
    }

    fn bind_closure(scope: &mut Scope, name: &str, params: Params) {
        scope.take(name);
        scope.closures.push((name.to_string(), params));
        scope.lets.push(name.to_string());
    }

    fn passed(&mut self) -> Passed {
        self.pick(&[Passed::Written, Passed::ByACall, Passed::InAnOk])
    }

    /// Loops over lists inside one another, each variable often called what
    /// an item of a loop around it is, and at the bottom a closure that uses
    /// them. An item means what it means where its list is.
    fn nested_loops(&mut self, scope: &mut Scope, levels: usize) -> Stmt {
        if levels == 0 {
            let mut inner = scope.closure(None);
            let body = (0..2).map(|_| self.statement(&mut inner, 3)).collect();
            return Stmt::CallNoted(self.name("done"), self.passed(), body);
        }
        let ready: Vec<String> = scope.closures.iter().filter(|(_, p)| p.is_empty()).map(|(n, _)| n.clone()).collect();
        let mut inner = Scope { lets: Vec::new(), ..scope.block() };
        let fresh = self.chance(0.3);
        match self.rng.gen_range(0..3) {
            0 if !ready.is_empty() => {
                let item = self.pick(&ready);
                let var = if fresh { self.name("each") } else { self.pick(&ready) };
                inner.take(&var);
                inner.closures.push((var.clone(), Vec::new()));
                let body = vec![self.nested_loops(&mut inner, levels - 1)];
                *scope = scope.after_list(&var, inner);
                Stmt::ForClosures { var, items: vec![item], body }
            }
            1 => {
                let item = self.pool(scope);
                let var = if fresh { self.name("each") } else { self.pool(scope) };
                inner.take(&var);
                inner.pools.push(var.clone());
                let body = vec![self.nested_loops(&mut inner, levels - 1)];
                *scope = scope.after_list(&var, inner);
                Stmt::ForPools { var, pools: vec![item], body }
            }
            _ => {
                let item = self.file_value(scope);
                let var = match &item {
                    FileRef::Name(name) if !fresh => name.clone(),
                    _ => self.file_var(),
                };
                inner.take(&var);
                inner.files.push(var.clone());
                let body = vec![self.nested_loops(&mut inner, levels - 1)];
                *scope = scope.after_list(&var, inner);
                Stmt::ForFilesNamed { var, items: vec![item], body }
            }
        }
    }

    fn statement(&mut self, scope: &mut Scope, depth: usize) -> Stmt {
        loop {
            match self.rng.gen_range(0..38) {
                35..=37 if depth < 2 => {
                    let levels = 2 + self.rng.gen_range(0..2);
                    return self.nested_loops(scope, levels);
                }
                0..=6 => {
                    let how = self.how(scope);
                    let stmt = Stmt::Store {
                        file: self.file(scope),
                        pool: self.pool(scope),
                        simulate: self.chance(0.2),
                        parity: if self.chance(0.3) { Some(1 + self.rng.gen_range(0..12)) } else { None },
                        how: how.clone(),
                    };
                    if let As::Try(name) = how {
                        Self::bind_stored(scope, &name);
                    }
                    return stmt;
                }
                7..=10 => {
                    let how = match self.how(scope) {
                        // What a delete gives back is no file.
                        As::Try(_) => As::Try(self.name("gone")),
                        how => how,
                    };
                    return Stmt::Delete { file: self.file(scope), pool: self.pool(scope), how };
                }
                11 => return Stmt::Retrieve(self.pool(scope)),
                12 | 13 => return self.pipeline(scope),
                14 => {
                    let value = self.file_value(scope);
                    let name = self.file_var();
                    Self::bind_file(scope, &name);
                    return Stmt::LetFile(name, value);
                }
                15 | 16 if depth < 3 => {
                    let params = self.params(scope);
                    let name = self.closure_name("step", scope);
                    let mut inner = scope.closure(Some(&name));
                    Self::enter(&params, &mut inner);
                    let body = self.block(&mut inner, depth + 1);
                    Self::bind_closure(scope, &name, params.clone());
                    return Stmt::LetClosure(name, params, body);
                }
                17 | 18 if depth < 3 => {
                    let (condition, holds) = self.pick(&[("noisy > 0.1", true), ("3 > 2", true), ("noisy > 5", false), ("1 > 2", false)]);
                    // Only the branch that runs leaves its names behind.
                    let (mut taken, mut skipped) = (scope.block(), scope.block());
                    let runs = self.block(&mut taken, depth + 1);
                    let idle = if self.chance(0.6) { self.block(&mut skipped, depth + 1) } else { Vec::new() };
                    *scope = scope.after(taken);
                    let (then, otherwise) = if holds { (runs, idle) } else if idle.is_empty() { (vec![Stmt::Retrieve("hot".into())], runs) } else { (idle, runs) };
                    return Stmt::If { condition, holds, then, otherwise };
                }
                19 | 20 if depth < 3 => {
                    let count = 1 + self.rng.gen_range(0..3);
                    let mut inner = Scope { lets: Vec::new(), ..scope.block() };
                    inner.repeats |= count > 1;
                    if self.chance(0.6) {
                        let var = self.pick(&FILE_VARS).to_string();
                        let items: Vec<FileRef> = (0..count).map(|_| self.file_value(scope)).collect();
                        Self::bind_file(&mut inner, &var);
                        inner.lets.clear();
                        let body = self.block(&mut inner, depth + 1);
                        *scope = scope.after_list(&var, inner);
                        return Stmt::ForFilesNamed { var, items, body };
                    }
                    let var = self.pick(&["each", "cold"]).to_string();
                    let pools: Vec<String> = (0..count).map(|_| self.pool(scope)).collect();
                    inner.take(&var);
                    inner.pools.push(var.clone());
                    let body = self.block(&mut inner, depth + 1);
                    *scope = scope.after_list(&var, inner);
                    return Stmt::ForPools { var, pools, body };
                }
                21 if depth < 3 => {
                    let var = self.hiding(&FILE_VARS, scope);
                    let pool = self.pool(scope);
                    let mut inner = Scope { repeats: true, ..scope.block() };
                    Self::bind_file(&mut inner, &var);
                    return Stmt::ForFilesOf { var, pool, body: self.block(&mut inner, depth + 1) };
                }
                26 | 27 if depth < 3 => {
                    return Stmt::CallNoted(self.name("done"), self.passed(), self.block(&mut scope.closure(None), depth + 1));
                }
                28 | 29 if depth < 3 => {
                    let maker = self.closure_name("maker", scope);
                    let mut around = scope.closure(Some(&maker));
                    let body = self.block(&mut around, depth + 1);
                    scope.take(&maker);
                    scope.uncalled.push(maker.clone());
                    scope.lets.push(maker.clone());
                    let name = self.closure_name("step", scope);
                    Self::bind_closure(scope, &name, Vec::new());
                    let returned = match self.rng.gen_range(0..3) {
                        0 => Returned::ByItself,
                        1 if scope.in_result => Returned::Tried,
                        _ => Returned::Matched,
                    };
                    return Stmt::LetReturned(maker, name, returned, body);
                }
                30 | 31 if depth < 3 => {
                    let ready: Vec<String> = scope.closures.iter().filter(|(_, p)| p.is_empty()).map(|(n, _)| n.clone()).collect();
                    if ready.is_empty() {
                        continue;
                    }
                    let var = self.hiding(&["each"], scope);
                    let items: Vec<String> = (0..1 + self.rng.gen_range(0..2)).map(|_| self.pick(&ready)).collect();
                    let mut inner = Scope { lets: Vec::new(), ..scope.block() };
                    inner.repeats |= items.len() > 1;
                    inner.take(&var);
                    inner.closures.push((var.clone(), Vec::new()));
                    let mut body = self.block(&mut inner, depth + 1);
                    if inner.closures.iter().any(|(n, p)| *n == var && p.is_empty()) {
                        body.push(Stmt::Call { to: var.clone(), args: Vec::new(), returns: Ret::Void, how: As::Let(self.name("done")) });
                    }
                    *scope = scope.after_list(&var, inner);
                    return Stmt::ForClosures { var, items, body };
                }
                32 | 33 if depth < 3 => {
                    let pattern = self.hiding(&["held", "keep"], scope);
                    let mut arm = scope.clone();
                    let carries = match self.rng.gen_range(0..3) {
                        0 => {
                            let body = self.block(&mut scope.closure(None), depth + 1);
                            arm.take(&pattern);
                            arm.closures.push((pattern.clone(), Vec::new()));
                            Carried::Closure(body)
                        }
                        1 => {
                            arm.take(&pattern);
                            Carried::File(self.file_value(&Scope { files: Vec::new(), ..scope.clone() }))
                        }
                        _ => Carried::Nothing,
                    };
                    let call = self.callable(&arm);
                    return Stmt::TakeOut { task: self.name("task"), carries, pattern, call };
                }
                34 => {
                    // Only the program's own statements may reuse a
                    // function's name for one that nothing can call.
                    let functions: Vec<String> = self.functions.iter().map(|f| f.name.clone()).collect();
                    let name = if scope.at_top && !functions.is_empty() { self.pick(&functions) } else { self.name("unused") };
                    return Stmt::Uncallable { name, looped: self.chance(0.4) };
                }
                22 | 23 if !self.functions.is_empty() => {
                    let f = self.pick(&self.functions.clone());
                    if scope.holds_closure(&f.name) {
                        continue;
                    }
                    let args = self.args(&f.params, scope, depth);
                    let how = match f.returns {
                        Ret::Void => As::Let(self.name("done")),
                        Ret::File => {
                            let name = self.file_var();
                            Self::bind_file(scope, &name);
                            As::Let(name)
                        }
                        Ret::Pool => {
                            let name = self.name("place");
                            scope.pools.push(name.clone());
                            As::Let(name)
                        }
                        Ret::Result if scope.in_result && self.chance(0.6) => {
                            let name = self.name("saved");
                            Self::bind_stored(scope, &name);
                            As::Try(name)
                        }
                        Ret::Result => As::Let(self.name("r")),
                    };
                    return Stmt::Call { to: f.name, args, returns: f.returns, how };
                }
                24 | 25 if !scope.closures.is_empty() => {
                    let (to, params) = self.pick(&scope.closures);
                    return Stmt::Call { to, args: self.args(&params, scope, depth), returns: Ret::Void, how: As::Let(self.name("done")) };
                }
                _ => {}
            }
        }
    }

    fn function(&mut self) -> Function {
        let returns = self.pick(&[Ret::Void, Ret::Void, Ret::Result, Ret::Result, Ret::File, Ret::Pool]);
        let mut params = if self.chance(0.3) { Vec::new() } else { self.params(&Scope::default()) };
        if self.chance(0.3) {
            let name = self.hiding(&["action"], &Scope::default());
            if params.iter().all(|(n, _)| *n != name) {
                params.push((name, ParamTy::Closure));
            }
        }
        if returns == Ret::Pool && !params.iter().any(|(_, ty)| *ty == ParamTy::Pool) {
            params.retain(|(n, _)| n != "target");
            params.push(("target".into(), ParamTy::Pool));
        }
        let mut scope = Scope { in_result: returns == Ret::Result, ..Scope::default() };
        Self::enter(&params, &mut scope);
        let mut body = self.block(&mut scope, 1);
        match returns {
            Ret::Void => {}
            Ret::File => body.push(Stmt::LetFile("chosen".into(), self.file_value(&scope))),
            Ret::Pool => {
                let pool = params.iter().find(|(_, ty)| *ty == ParamTy::Pool).unwrap().0.clone();
                body.push(Stmt::LetPool("same".into(), pool));
            }
            Ret::Result => {
                let how = if self.chance(0.5) { As::Let(self.name("last")) } else { As::Try(self.name("last")) };
                body.push(Stmt::Store { file: self.file(&scope), pool: self.pool(&scope), simulate: false, parity: None, how });
            }
        }
        Function { name: self.name("f"), params, returns, body }
    }

    /// A `File` value: a quoted path, or a variable that has one.
    fn file_value(&mut self, scope: &Scope) -> FileRef {
        if !scope.files.is_empty() && self.chance(0.5) {
            FileRef::Name(self.pick(&scope.files))
        } else {
            FileRef::Quoted(self.path())
        }
    }

    fn program(seed: u64) -> Program {
        let mut gen = Gen { rng: StableRng::seed_from_u64(seed), next: 0, functions: Vec::new() };
        for _ in 0..1 + gen.rng.gen_range(0..4) {
            let f = gen.function();
            gen.functions.push(f);
        }
        // Something to delete, copy and loop over.
        let mut body: Vec<Stmt> = (0..3)
            .map(|_| Stmt::Store { file: FileRef::Quoted(gen.path()), pool: gen.pick(&POOLS).0.into(), simulate: false, parity: None, how: As::Statement })
            .collect();
        let mut scope = Scope { at_top: true, ..Scope::default() };
        for _ in 0..4 + gen.rng.gen_range(0..6) {
            body.push(gen.statement(&mut scope, 0));
        }
        Program { functions: gen.functions, body }
    }
}

// Comparing the two.

fn bench() -> Bench {
    let root = std::env::temp_dir().join(format!("nsl-reference-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let base = root.join("prog");
    let mut disk = HashMap::new();
    for (i, (path, _)) in FILES.iter().enumerate() {
        let bytes: Vec<u8> = (0..32u8).map(|b| b.wrapping_mul(37).wrapping_add(i as u8 * 11)).collect();
        let on_disk = base.join(path);
        std::fs::create_dir_all(on_disk.parent().unwrap()).unwrap();
        std::fs::write(&on_disk, &bytes).unwrap();
        disk.insert(path.to_string(), bytes);
    }
    Bench { base, disk, spare: NucleOS::new(400) }
}

/// Where programs run: a folder, what is in it, and a file system to take
/// primers from, which take longer to make than most programs do to run.
struct Bench {
    base: PathBuf,
    disk: HashMap<String, Vec<u8>>,
    spare: NucleOS,
}

const REFUSED: &str = "the checker refused it";

/// What `program` did, or the first way that differs from the model.
fn compare(program: &Program, bench: &Bench) -> Result<Vec<String>, String> {
    let mut plan = compile(&program.source()).map_err(|e| format!("{REFUSED}: {e}"))?;
    let mut model = Model {
        disk: &bench.disk,
        functions: program.functions.iter().map(|f| (f.name.as_str(), f)).collect(),
        pools: BTreeMap::new(),
        simulated: BTreeMap::new(),
        stored: HashSet::new(),
        did: Vec::new(),
        known: HashSet::new(),
        nonsense: false,
    };
    let failed = model.run(&program.body, &mut Env::new()).is_err();
    if model.nonsense {
        return Err(format!("{REFUSED}: or should have"));
    }
    let mut os = NucleOS::new(1);
    os.primers = bench.spare.primers.clone();
    let outcome = execute_program(&mut os, &mut plan, &bench.base);
    let trace = take_run_trace();
    let did: Vec<String> = trace
        .effects
        .iter()
        .map(|e| {
            let verb = match e.effect {
                Effect::Destructive => "delete",
                Effect::Pure => "simulate",
                _ => "store",
            };
            format!("{verb} {}", e.target)
        })
        .collect();
    if did != model.did {
        let at = did.iter().zip(&model.did).position(|(a, b)| a != b).unwrap_or(did.len().min(model.did.len()));
        return Err(format!("operation {}: the source says {:?}, the run did {:?}", at + 1, model.did.get(at), did.get(at)));
    }
    if outcome.is_err() != failed {
        return Err(format!("the source says it {}, the run gave {:?}", if failed { "fails" } else { "finishes" }, outcome.map(|r| r.steps)));
    }
    if !trace.faults.is_empty() {
        return Err(format!("type faults: {:?}", trace.faults));
    }
    let aside = take_simulated_files();
    let names_of = |files: Option<&NucleOS>| {
        let mut names: Vec<String> = files.map(|files| files.dna_list("")).unwrap_or_default().into_iter().map(|f| f.filename).collect();
        names.sort();
        names
    };
    for (files, expected, simulated) in [(Some(&os), &model.pools, false), (aside.as_ref(), &model.simulated, true)] {
        let (held, expected) = (names_of(files), expected.keys().cloned().collect::<Vec<_>>());
        if held != expected {
            return Err(format!("the {} files are {held:?}, not {expected:?}", if simulated { "simulated" } else { "real" }));
        }
    }
    let every = model.pools.iter().map(|(name, versions)| (name, versions, false)).chain(model.simulated.iter().map(|(name, versions)| (name, versions, true)));
    for (name, versions, simulated) in every {
        let file = if simulated { aside.as_ref().unwrap() } else { &os }.catalog.get_by_name(name).unwrap().clone();
        let last = versions.last().unwrap();
        if file.version as usize != versions.len() {
            return Err(format!("{name} is version {}, not {}", file.version, versions.len()));
        }
        if file.rs_parity_per_stripe != last.parity {
            return Err(format!("{name} has parity {}, not {}", file.rs_parity_per_stripe, last.parity));
        }
        let noisy = file.manifest.as_ref().is_some_and(|m| m.simulation_assumptions.is_some());
        if noisy != simulated {
            return Err(format!("{name} {} through the noise model, and its store {} simulated", if noisy { "went" } else { "did not go" }, if simulated { "was" } else { "was not" }));
        }
        // Reading the file back would check this too, and take most of the
        // test's time.
        if file.content_hash != Sha256::digest(&last.bytes)[..8] {
            return Err(format!("{name} does not hold the bytes it should"));
        }
    }
    Ok(did)
}

/// `body` with one statement left out, or with one of its blocks smaller.
fn smaller_bodies(body: &[Stmt]) -> Vec<Vec<Stmt>> {
    let mut out = Vec::new();
    for i in 0..body.len() {
        let mut put = |with: Vec<Stmt>| out.push([&body[..i], &with[..], &body[i + 1..]].concat());
        put(Vec::new());
        match &body[i] {
            Stmt::If { condition, holds, then, otherwise } => {
                put(if *holds { then.clone() } else { otherwise.clone() });
                for then in smaller_bodies(then).into_iter().filter(|b| !b.is_empty()) {
                    put(vec![Stmt::If { condition, holds: *holds, then, otherwise: otherwise.clone() }]);
                }
                for otherwise in smaller_bodies(otherwise) {
                    put(vec![Stmt::If { condition, holds: *holds, then: then.clone(), otherwise }]);
                }
            }
            Stmt::CallNoted(name, passed, inner) => smaller_bodies(inner).into_iter().for_each(|b| put(vec![Stmt::CallNoted(name.clone(), *passed, b)])),
            Stmt::LetReturned(maker, name, returned, inner) => {
                smaller_bodies(inner).into_iter().for_each(|b| put(vec![Stmt::LetReturned(maker.clone(), name.clone(), *returned, b)]));
            }
            Stmt::ForClosures { var, items, body } => {
                smaller_bodies(body).into_iter().for_each(|body| put(vec![Stmt::ForClosures { var: var.clone(), items: items.clone(), body }]));
            }
            Stmt::LetClosure(name, params, inner) => {
                smaller_bodies(inner).into_iter().for_each(|b| put(vec![Stmt::LetClosure(name.clone(), params.clone(), b)]));
            }
            Stmt::ForFilesNamed { var, items, body } => {
                smaller_bodies(body).into_iter().for_each(|body| put(vec![Stmt::ForFilesNamed { var: var.clone(), items: items.clone(), body }]));
            }
            Stmt::ForPools { var, pools, body } => {
                smaller_bodies(body).into_iter().for_each(|body| put(vec![Stmt::ForPools { var: var.clone(), pools: pools.clone(), body }]));
            }
            Stmt::ForFilesOf { var, pool, body } => {
                smaller_bodies(body).into_iter().for_each(|body| put(vec![Stmt::ForFilesOf { var: var.clone(), pool: pool.clone(), body }]));
            }
            Stmt::Pipeline(name, steps) => {
                for j in 0..steps.len() {
                    put(vec![Stmt::Pipeline(name.clone(), [&steps[..j], &steps[j + 1..]].concat())]);
                }
            }
            _ => {}
        }
    }
    out
}

/// The smallest program found by leaving parts of `program` out that still
/// differs from the model, and how.
fn shrink(mut program: Program, mut why: String, bench: &Bench) -> (Program, String) {
    let differs = |p: &Program| compare(p, bench).err().filter(|why| !why.starts_with(REFUSED));
    'smaller: loop {
        let mut tries: Vec<Program> = smaller_bodies(&program.body).into_iter().map(|body| Program { body, ..program.clone() }).collect();
        for i in 0..program.functions.len() {
            let mut without = program.clone();
            let f = without.functions.remove(i);
            if !program.source().contains(&format!("= {}(", f.name)) {
                tries.push(without.clone());
            }
            for body in smaller_bodies(&f.body) {
                let mut functions = program.functions.clone();
                functions[i].body = body;
                tries.push(Program { functions, body: program.body.clone() });
            }
        }
        for smaller in tries {
            if let Some(still) = differs(&smaller) {
                (program, why) = (smaller, still);
                continue 'smaller;
            }
        }
        return (program, why);
    }
}

#[test]
fn programs_do_what_a_reference_model_says_their_source_means() {
    let bench = bench();
    let programs: u64 = std::env::var("NSL_MODEL_PROGRAMS").ok().and_then(|n| n.parse().ok()).unwrap_or(150);
    let (mut operations, mut deletes, mut differences) = (0, 0, Vec::new());
    for seed in 0..programs {
        let program = Gen::program(seed);
        match compare(&program, &bench) {
            Ok(did) => {
                operations += did.len();
                deletes += did.iter().filter(|d| d.starts_with("delete")).count();
            }
            Err(why) => differences.push((seed, program, why)),
        }
    }
    eprintln!("{programs} programs ran {operations} stores and deletes ({deletes} deletes); {} differed from the model", differences.len());
    let count = differences.len();
    let shown: Vec<String> = differences
        .into_iter()
        .take(3)
        .map(|(seed, program, why)| {
            let (program, why) = if why.starts_with(REFUSED) { (program, why) } else { shrink(program, why, &bench) };
            format!("seed {seed}: {why}\n--- the program, cut down ---\n{}", program.source())
        })
        .collect();
    let _ = std::fs::remove_dir_all(bench.base.parent().unwrap());
    assert!(shown.is_empty(), "{count} of {programs} programs did something else:\n\n{}", shown.join("\n"));
    assert!(operations as u64 >= programs * 8 && deletes as u64 >= programs, "too little ran to compare: {operations} operations, {deletes} deletes");
}
