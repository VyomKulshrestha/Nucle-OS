//! How much the loops over lists of a program write out.
//!
//! `typeck::TypeChecker::check_for` puts a copy of a loop's body in its place
//! for each item, and loops can be in one another. Three with 120 items each
//! are a program of 2 KB, and 1.7 million statements. So what the loops of a
//! program come to is worked out first, and refused past a limit that no
//! program anyone writes comes near.

use crate::ast::{Declaration, Expr, Operation};
use crate::typeck::TypeReport;

/// How many statements and expressions the loops over lists of one program can
/// write out: 100,000 statements and more, at two or three to a statement.
pub(crate) const MAX_WRITTEN_OUT: u64 = 250_000;

/// Complains of each loop that takes the program past the limit, and leaves it
/// and the loops in it their first item, so that the rest of the program is
/// checked as it is.
pub(crate) fn shorten(program: &mut [Declaration], report: &mut TypeReport) {
    shorten_in(program, &mut 0, Some(report));
}

/// Without a `report`, `body` is that of a loop that has been complained of.
fn shorten_in(body: &mut [Declaration], so_far: &mut u64, mut report: Option<&mut TypeReport>) {
    for decl in body {
        let loud = report.is_some();
        let mut within = report.as_deref_mut();
        if let Declaration::For(d) = decl {
            if d.files_of.is_none() {
                let comes_to = written_out(&mut d.body).saturating_mul(d.items.len() as u64);
                if loud && so_far.saturating_add(comes_to) <= MAX_WRITTEN_OUT {
                    *so_far += comes_to;
                    continue;
                }
                if let Some(report) = within.take() {
                    let before = if *so_far == 0 { String::new() } else { format!(", after {so_far} in the loops before it") };
                    let count = if comes_to > 1 << 53 { "more than 9 quadrillion".to_string() } else { comes_to.to_string() };
                    report.error(d.span, "E-FOR-TOO-LONG", format!(
                        "the loop over '{}' has {} items and comes to {count} statements and expressions with the loops in it{before}; the loops of a program can come to {MAX_WRITTEN_OUT} in all. Every item is a copy of the loop's body: split the list over several programs, or put files in a pool and go over them with `for f in files of pool`",
                        d.binding,
                        d.items.len(),
                    ));
                }
                d.items.truncate(1);
                d.literal_items.truncate(1);
            }
        }
        parts_of(decl, &mut |part| match part {
            Part::Body(body) => shorten_in(body, so_far, within.as_deref_mut()),
            Part::Expr => {}
        });
    }
}

/// How many statements and expressions a body is, once its loops are written
/// out.
fn written_out(body: &mut [Declaration]) -> u64 {
    body.iter_mut().fold(0u64, |sum, decl| {
        let times = match decl {
            Declaration::For(d) if d.files_of.is_none() => d.items.len() as u64,
            _ => 1,
        };
        let mut within = 0u64;
        parts_of(decl, &mut |part| {
            within = within.saturating_add(match part {
                Part::Body(body) => written_out(body),
                Part::Expr => 1,
            })
        });
        sum.saturating_add(1).saturating_add(within.saturating_mul(times))
    })
}

enum Part<'a> {
    /// The statements of a block, a function or a closure.
    Body(&'a mut Vec<Declaration>),
    Expr,
}

/// Gives `each` what `decl` is made of: every expression in it, and the bodies
/// one level down.
fn parts_of(decl: &mut Declaration, each: &mut dyn FnMut(Part)) {
    match decl {
        Declaration::Let(d) => parts_of_expr(&mut d.expr, each),
        Declaration::Operation(Operation::Assert(d)) => parts_of_expr(&mut d.condition, each),
        Declaration::If(d) => {
            parts_of_expr(&mut d.condition, each);
            each(Part::Body(&mut d.then_branch));
            if let Some(otherwise) = &mut d.else_branch {
                each(Part::Body(otherwise));
            }
        }
        Declaration::For(d) => each(Part::Body(&mut d.body)),
        Declaration::Test(d) => each(Part::Body(&mut d.body)),
        Declaration::Function(d) => each(Part::Body(&mut d.body)),
        Declaration::Operation(_)
        | Declaration::Pipeline(_)
        | Declaration::Import(_)
        | Declaration::Pool(_)
        | Declaration::Strand(_)
        | Declaration::Sequence(_)
        | Declaration::Enum(_) => {}
    }
}

fn parts_of_expr(expr: &mut Expr, each: &mut dyn FnMut(Part)) {
    each(Part::Expr);
    match expr {
        Expr::Closure { body, .. } => each(Part::Body(body)),
        Expr::FunctionCall { args, .. } => args.iter_mut().for_each(|arg| parts_of_expr(arg, each)),
        Expr::Chain { op: _, terms } => terms.iter_mut().for_each(|term| parts_of_expr(term, each)),
        Expr::BinaryOp { op: _, left, right } => {
            parts_of_expr(left, each);
            parts_of_expr(right, each);
        }
        Expr::Not(inner) | Expr::Try(inner) | Expr::Ok(inner) | Expr::Err(inner) => parts_of_expr(inner, each),
        Expr::EnumConstruct { payload, .. } => payload.iter_mut().for_each(|inner| parts_of_expr(inner, each)),
        Expr::Match { scrutinee, arms } => {
            parts_of_expr(scrutinee, each);
            arms.iter_mut().for_each(|arm| parts_of_expr(&mut arm.body, each));
        }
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
