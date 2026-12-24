//! What a name of type `Void` stands for where a file or a pool is named.
//!
//! A `Void` carries nothing, but NucleScript 1.0 took any value for one and ran
//! on with the value. So in `fn f(x: Void) returns Void { delete x from hot
//! confirm physical_key }`, `x` is the file a call passes, if it passes one, and
//! otherwise the file called "x"; and in `store "a.txt" into x` it is the pool
//! that was passed, whatever pool the program calls `x`. A run still does that.
//! The checker of types knows where such a name stands for a file or a pool, and
//! the plan, which follows every call with what is passed to it, knows for which.
//! From the two comes a warning that names what the run touches.
//!
//! 1.0 also took a `Void` with the name of a pool for that pool where a pool is
//! wanted as a value: `g(hot)`, where `g` takes a `Pool<Illumina>`. There it is
//! what was passed that goes on. So the plan is asked what that is, and the
//! program is refused if it is ever something else than what is wanted.

use crate::ast::{Declaration, PoolState, Program, Span};
use crate::typeck::{DiagnosticLevel, TypeReport};
use crate::value::can_be;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    File,
    Pool,
    /// Not named by a statement, but passed on.
    Value,
}

/// A name of type `Void` that a statement takes for a file or a pool.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Use {
    pub(crate) span: Span,
    pub(crate) name: String,
    pub(crate) role: Role,
}

/// A `Void` that goes on as a pool.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Taken {
    /// Where, in the role of a value.
    pub(crate) of: Use,
    /// What for, up to the type: "argument for parameter 'p' expects".
    pub(crate) by: String,
    pub(crate) state: PoolState,
    /// Whether it has to have reads, which a declared pool has not.
    pub(crate) reads: bool,
}

/// What the checker of types found.
#[derive(Debug, Default)]
pub(crate) struct Noted {
    pub(crate) uses: Vec<Use>,
    pub(crate) taken: Vec<Taken>,
}

/// What a name stands for in one of the ways a run can come to it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum What {
    /// The file or the pool that was given for it.
    Given(String),
    /// Nothing was, so it is the file or the pool called that.
    Own,
    /// As a value: what it is when the statement on `line` runs, and in what
    /// state if it is a pool.
    Value { is: String, pool: Option<PoolState>, reads: bool, line: usize },
    /// As a value: nothing, which goes for a pool that holds nothing.
    Nothing,
    /// Something only the run knows.
    Unknown,
}

/// How many declarations, steps and calls all the `test`s of a program are
/// followed for, and how many files or pools one warning names.
const MOST_WORK: usize = 100_000;
const MOST_NAMED: usize = 10;

/// Warns of all that the checker of types `noted` in `program`, and refuses what
/// goes on as a pool that it is not.
pub(crate) fn check(program: &Program, noted: Noted, report: &mut TypeReport) {
    let Noted { uses, taken } = noted;
    if uses.is_empty() && taken.is_empty() {
        return;
    }
    let mut asked: Vec<Use> = Vec::new();
    for of in uses.iter().chain(taken.iter().map(|taken| &taken.of)) {
        if !asked.contains(of) {
            asked.push(of.clone());
        }
    }
    let mut found: Vec<(Use, What)> = Vec::new();
    let mut cut_short = false;
    // A failed `assert` is the one error a program runs with.
    if !report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error && d.code != "E-ASSERTION-FAILED") {
        found = crate::sim_backend::what_names_stand_for(program, &asked).0;
        // A `test` runs after the program, which has nothing of it.
        let mut work = 0;
        for decl in &program.declarations {
            let Declaration::Test(test) = decl else { continue };
            if work > MOST_WORK {
                cut_short = true;
                break;
            }
            let declarations = program.declarations.iter().filter(|d| !matches!(d, Declaration::Test(_))).chain(&test.body).cloned().collect();
            let (more, took) = crate::sim_backend::what_names_stand_for(&Program { declarations }, &asked);
            found.extend(more);
            work += took;
        }
    }
    let stands_for = |of: &Use| {
        let mut stands: Vec<&What> = Vec::new();
        for (_, what) in found.iter().filter(|(at, _)| at == of) {
            if !stands.contains(&what) {
                stands.push(what);
            }
        }
        if cut_short && !stands.is_empty() && !stands.contains(&&What::Unknown) {
            stands.push(&What::Unknown);
        }
        stands
    };
    for of in asked.iter().filter(|of| of.role != Role::Value) {
        let stands = stands_for(of);
        let (code, message) = match of.role {
            Role::File => ("E-FILE-NAME-UNDECLARED", of_a_file(&of.name, &stands)),
            _ => ("E-POOL-NAME-VOID", of_a_pool(&of.name, &stands, is_declared(program, &of.name))),
        };
        report.warning(of.span, code, message);
    }
    for (_, Taken { of, by, state, reads: wants_reads }) in taken.iter().enumerate().filter(|(at, one)| !taken[..*at].contains(one)) {
        let stands = stands_for(of);
        let wrong = stands.iter().find_map(|what| match what {
            What::Value { pool: Some(pool), reads, .. } if can_be(pool, state) && (*reads || !wants_reads) => None,
            What::Value { is, line, .. } => Some((is, line)),
            _ => None,
        });
        match wrong {
            Some((is, line)) => {
                let code = if *wants_reads { "E-CONSENSUS-INVALID-SOURCE" } else { "E-ARG-TYPE-MISMATCH" };
                report.error(of.span, code, format!("{by} Pool<{state}>, but '{}' is a Void here, and when line {line} runs it is {is}", of.name));
            }
            None => report.warning(of.span, "E-POOL-NAME-VOID", of_a_value(&of.name, state, &stands)),
        }
    }
}

/// Whether the program, or a `test` in it, declares a pool called that.
fn is_declared(program: &Program, name: &str) -> bool {
    program.declarations.iter().any(|decl| match decl {
        Declaration::Pool(pool) => pool.name == name,
        Declaration::Test(test) => test.body.iter().any(|decl| matches!(decl, Declaration::Pool(pool) if pool.name == name)),
        _ => false,
    })
}

fn of_a_file(name: &str, stands: &[&What]) -> String {
    let own = format!("the file called \"{name}\"");
    match stands {
        [What::Own] => format!("'{name}' is a Void that no file is passed for, so this means {own}; quote the name if that is the one you mean"),
        _ => format!("'{name}' is a Void, {}; give it the type File", passed("file", &own, stands)),
    }
}

fn of_a_pool(name: &str, stands: &[&What], declared: bool) -> String {
    let own = if declared { format!("the pool '{name}' that the program declares") } else { format!("the simulated pool '{name}', which holds no files") };
    match stands {
        [What::Own] => format!("'{name}' is a Void here that no pool is passed for, so this means {own}; give the Void another name"),
        _ => format!("'{name}' is a Void here, {}; give it the type Pool<...>, or another name", passed("pool", &own, stands)),
    }
}

/// What a name means that `stands` for these, where a call may pass a `kind` for
/// it and it is `own` otherwise.
fn passed(kind: &str, own: &str, stands: &[&What]) -> String {
    let given = stands.iter().filter_map(|what| if let What::Given(given) = what { Some(given.as_str()) } else { None }).collect();
    let others = if stands.contains(&&What::Unknown) { ", and perhaps others, which only a run can tell" } else { "" };
    match &named(given, stands.contains(&&What::Own).then(|| format!("{own} where none is passed")))[..] {
        [] => format!("so this means the {kind} that is passed for it, and {own} if none is"),
        [one] if others.is_empty() => format!("and this means the {kind} that is passed for it, {one}"),
        [one] => format!("and this means the {kind} that is passed for it: {one}{others}"),
        [before @ .., last] => format!("and this means a different {kind} from call to call: {} and {last}{others}", before.join(", ")),
    }
}

/// What it means to pass on a `Void` that `stands` for these as a pool in this
/// `state`, which all that are known are.
fn of_a_value(name: &str, state: &PoolState, stands: &[&What]) -> String {
    let given = stands.iter().filter_map(|what| if let What::Value { is, .. } = what { Some(is.as_str()) } else { None }).collect();
    let nothing = stands.contains(&&What::Nothing).then(|| "a pool that holds nothing where none is passed".to_string());
    let others = if stands.is_empty() || stands.contains(&&What::Unknown) { format!(", and a run stops where that is no Pool<{state}>") } else { String::new() };
    let what = match &named(given, nothing)[..] {
        [] if stands.contains(&&What::Nothing) => return format!("'{name}' is a Void here that no pool is passed for, so this passes on a pool that holds nothing; give it the type Pool<{state}>"),
        [] => String::new(),
        [one] => format!(", {one}"),
        [before @ .., last] => format!(", from call to call {} and {last}", before.join(", ")),
    };
    format!("'{name}' is a Void here, and this passes on what is passed for it{what}{others}; give it the type Pool<{state}>")
}

/// The first of those `given`, how many more there are, and then, if there are
/// any, what it is `otherwise`.
fn named(given: Vec<&str>, otherwise: Option<String>) -> Vec<String> {
    let mut all: Vec<String> = given.iter().take(MOST_NAMED).map(|given| given.to_string()).collect();
    if given.len() > MOST_NAMED {
        all.push(format!("{} more", given.len() - MOST_NAMED));
    }
    if !given.is_empty() {
        all.extend(otherwise);
    }
    all
}
