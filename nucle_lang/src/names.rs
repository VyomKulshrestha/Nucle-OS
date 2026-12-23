//! What names mean while a program runs, in one place.
//!
//! The interpreter (`codegen`) keeps a value behind each name, and the
//! effect walk (`effects`) keeps what calling that value may do. The walk's
//! answers are only worth something if a name leads both to the same
//! binding, so neither has rules of its own: both open the scope of a body,
//! an arm or a loop's pass with the functions here, and both ask
//! [`callee`] what a call reaches.
//!
//! The rules, for whatever stands behind the names:
//!
//! - A binding hides every other of its name until its scope ends. Scopes
//!   are maps, so the innermost binding is the only one there is.
//! - A function's body sees its parameters and nothing around it.
//! - A closure's body sees what was in scope where it is written, then its
//!   own name if a `let` bound it, then its parameters.
//! - An arm of a `match` sees its pattern's name only when the variant
//!   carries something.
//! - A pass of a loop over a pool's files starts from what the loop started
//!   from, so what one pass binds is gone in the next and after the loop.
//! - A `let` anywhere else adds to the scope it is in, and an `if` or a loop
//!   over a list has no scope of its own.
//! - A call runs the closure its name holds. If the name holds something
//!   else, or nothing, the call is to the program's function of that name.

use crate::ast::{FnParam, MatchArm};
use std::collections::HashMap;

/// The names in scope and what stands behind each.
pub(crate) type Names<V> = HashMap<String, V>;

/// The scope a function's body starts in, given what the call passes.
pub(crate) fn in_function<V>(params: &[FnParam], passed: impl IntoIterator<Item = V>) -> Names<V> {
    params.iter().map(|param| param.name.clone()).zip(passed).collect()
}

/// The scope a closure's body starts in: `written_in` is the one the literal
/// is written in, and `own` the name its `let` gave it, with the closure
/// itself.
pub(crate) fn in_closure<V: Clone>(written_in: &Names<V>, own: Option<(&str, V)>, params: &[FnParam], passed: impl IntoIterator<Item = V>) -> Names<V> {
    let mut names = written_in.clone();
    names.extend(own.map(|(name, itself)| (name.to_string(), itself)));
    names.extend(params.iter().map(|param| param.name.clone()).zip(passed));
    names
}

/// The scope of a `match` arm that ran because of a variant carrying
/// `payload`. `None` for a variant that carries nothing: a pattern's name is
/// then not bound, and still means whatever it meant outside.
pub(crate) fn in_arm<V: Clone>(around: &Names<V>, arm: &MatchArm, payload: Option<V>) -> Names<V> {
    let mut names = around.clone();
    if let (Some(name), Some(payload)) = (&arm.binding, payload) {
        names.insert(name.clone(), payload);
    }
    names
}

/// The scope of one pass of `for file in files of ...`.
pub(crate) fn in_pass<V: Clone>(around: &Names<V>, file: &str, value: V) -> Names<V> {
    let mut names = around.clone();
    names.insert(file.to_string(), value);
    names
}

/// What the binding of a name holds, as far as a call through it goes.
pub(crate) enum Held<C> {
    Closure(C),
    /// Nothing that can be called, or no binding at all.
    NoClosure,
    /// One or the other. Only the effect walk is ever unsure.
    PerhapsClosure(C),
}

/// What a call runs.
#[derive(Debug, PartialEq)]
pub(crate) enum Callee<C, F> {
    Closure(C),
    Function(F),
    Either(C, F),
    /// No closure and no function: the checker refuses such a call
    /// (`E-FUNCTION-UNDECLARED`).
    Nothing,
}

/// What a call through `name` runs, given what its binding holds and the
/// program's functions.
pub(crate) fn callee<'f, C, F>(name: &str, held: Held<C>, functions: &'f HashMap<String, F>) -> Callee<C, &'f F> {
    match (held, functions.get(name)) {
        (Held::Closure(closure), _) | (Held::PerhapsClosure(closure), None) => Callee::Closure(closure),
        (Held::PerhapsClosure(closure), Some(function)) => Callee::Either(closure, function),
        (Held::NoClosure, Some(function)) => Callee::Function(function),
        (Held::NoClosure, None) => Callee::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Expr, Span, TypeExpr};

    fn params(names: &[&str]) -> Vec<FnParam> {
        names.iter().map(|name| FnParam { name: name.to_string(), ty: TypeExpr::Void }).collect()
    }

    fn arm(binding: Option<&str>) -> MatchArm {
        MatchArm { variant: Some("Ok".into()), binding: binding.map(str::to_string), body: Box::new(Expr::Number(0.0)), span: Span::default() }
    }

    #[test]
    fn a_functions_body_sees_only_its_parameters() {
        assert_eq!(in_function(&params(&["a", "b"]), [1, 2]), Names::from([("a".into(), 1), ("b".into(), 2)]));
    }

    #[test]
    fn a_closures_parameters_hide_its_own_name_which_hides_what_it_captured() {
        let around = Names::from([("a".into(), 0), ("own".into(), 0), ("kept".into(), 0)]);
        let inside = in_closure(&around, Some(("own", 1)), &params(&["a"]), [2]);
        assert_eq!(inside, Names::from([("a".into(), 2), ("own".into(), 1), ("kept".into(), 0)]));
        assert_eq!(in_closure(&around, Some(("own", 1)), &params(&["own"]), [2])["own"], 2);
    }

    #[test]
    fn a_pattern_binds_only_what_the_variant_carries() {
        let around = Names::from([("x".into(), 0)]);
        assert_eq!(in_arm(&around, &arm(Some("x")), Some(1))["x"], 1);
        assert_eq!(in_arm(&around, &arm(Some("x")), None)["x"], 0);
        assert_eq!(in_arm(&around, &arm(None), Some(1)), around);
    }

    #[test]
    fn a_call_goes_to_the_closure_a_name_holds_and_else_to_the_function() {
        let functions = HashMap::from([("f".to_string(), 1)]);
        assert_eq!(callee("f", Held::Closure('c'), &functions), Callee::Closure('c'));
        assert_eq!(callee("f", Held::<char>::NoClosure, &functions), Callee::Function(&1));
        assert_eq!(callee("f", Held::PerhapsClosure('c'), &functions), Callee::Either('c', &1));
        assert_eq!(callee("g", Held::PerhapsClosure('c'), &functions), Callee::Closure('c'));
        assert_eq!(callee("g", Held::<char>::NoClosure, &functions), Callee::Nothing);
    }
}
