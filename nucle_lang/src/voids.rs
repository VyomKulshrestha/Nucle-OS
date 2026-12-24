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

use crate::ast::{Declaration, Program, Span};
use crate::typeck::{DiagnosticLevel, TypeReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    File,
    Pool,
}

/// A name of type `Void` that a statement takes for a file or a pool.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Use {
    pub(crate) span: Span,
    pub(crate) name: String,
    pub(crate) role: Role,
}

/// What a name stands for in one of the ways a run can come to it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum What {
    /// The file or the pool that was given for it.
    Given(String),
    /// Nothing was, so it is the file or the pool called that.
    Own,
    /// Something only the run knows.
    Unknown,
}

/// How many declarations, steps and calls all the `test`s of a program are
/// followed for, and how many files or pools one warning names.
const MOST_WORK: usize = 100_000;
const MOST_NAMED: usize = 10;

/// Warns of every one of `uses`, which the checker of types found in `program`.
pub(crate) fn check(program: &Program, uses: &[Use], report: &mut TypeReport) {
    if uses.is_empty() {
        return;
    }
    let mut found: Vec<(Use, What)> = Vec::new();
    let mut cut_short = false;
    // A failed `assert` is the one error a program runs with.
    if !report.diagnostics.iter().any(|d| d.level == DiagnosticLevel::Error && d.code != "E-ASSERTION-FAILED") {
        found = crate::sim_backend::what_names_stand_for(program).0;
        // A `test` runs after the program, which has nothing of it.
        let mut work = 0;
        for decl in &program.declarations {
            let Declaration::Test(test) = decl else { continue };
            if work > MOST_WORK {
                cut_short = true;
                break;
            }
            let declarations = program.declarations.iter().filter(|d| !matches!(d, Declaration::Test(_))).chain(&test.body).cloned().collect();
            let (more, took) = crate::sim_backend::what_names_stand_for(&Program { declarations });
            found.extend(more);
            work += took;
        }
    }
    let mut said: Vec<&Use> = Vec::new();
    for of in uses {
        if said.contains(&of) {
            continue;
        }
        said.push(of);
        let mut stands: Vec<&What> = Vec::new();
        for (_, what) in found.iter().filter(|(at, _)| at == of) {
            if !stands.contains(&what) {
                stands.push(what);
            }
        }
        if cut_short && !stands.is_empty() && !stands.contains(&&What::Unknown) {
            stands.push(&What::Unknown);
        }
        let (code, message) = match of.role {
            Role::File => ("E-FILE-NAME-UNDECLARED", of_a_file(&of.name, &stands)),
            Role::Pool => ("E-POOL-NAME-VOID", of_a_pool(&of.name, &stands)),
        };
        report.warning(of.span, code, message);
    }
}

fn of_a_file(name: &str, stands: &[&What]) -> String {
    let own = format!("the file called \"{name}\"");
    match stands {
        [What::Own] => format!("'{name}' is a Void that no file is passed for, so this means {own}; quote the name if that is the one you mean"),
        _ => format!("'{name}' is a Void, {}; give it the type File", passed("file", &own, stands)),
    }
}

fn of_a_pool(name: &str, stands: &[&What]) -> String {
    let own = format!("the pool '{name}' that the program declares");
    match stands {
        [What::Own] => format!("'{name}' is a Void here that no pool is passed for, so this means {own}; give the Void another name"),
        _ => format!("'{name}' is a Void here, {}; give it the type Pool<...>, or another name", passed("pool", &own, stands)),
    }
}

/// What a name means that `stands` for these, where a call may pass a `kind` for
/// it and it is `own` otherwise.
fn passed(kind: &str, own: &str, stands: &[&What]) -> String {
    let mut all: Vec<&str> = stands.iter().filter_map(|what| if let What::Given(given) = what { Some(given.as_str()) } else { None }).collect();
    let others = if stands.contains(&&What::Unknown) { ", and perhaps others, which only a run can tell" } else { "" };
    let given = all.len();
    let more = format!("{} more", given.saturating_sub(MOST_NAMED));
    if given > MOST_NAMED {
        all.truncate(MOST_NAMED);
        all.push(&more);
    }
    let otherwise = format!("{own} where none is passed");
    if given > 0 && stands.contains(&&What::Own) {
        all.push(&otherwise);
    }
    match &all[..] {
        [] => format!("so this means the {kind} that is passed for it, and {own} if none is"),
        [one] if others.is_empty() => format!("and this means the {kind} that is passed for it, {one}"),
        [one] => format!("and this means the {kind} that is passed for it: {one}{others}"),
        [before @ .., last] => format!("and this means a different {kind} from call to call: {} and {last}{others}", before.join(", ")),
    }
}
