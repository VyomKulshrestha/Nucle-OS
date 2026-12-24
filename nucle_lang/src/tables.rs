//! What a program declares, by name: the functions, pools and enums that a name
//! can mean apart from what is bound where it is used. The checker of effects,
//! the plan, a run and a `test` look them up in tables from the one constructor
//! here, so that a name is the same thing to each of them.

use crate::ast::{Declaration, EnumDecl, PoolDecl, PoolState, Program, TypeExpr};
use crate::effects::FunctionTable;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Debug, Default)]
pub(crate) struct Tables {
    /// The built-in ones too.
    pub(crate) functions: FunctionTable,
    pub(crate) pools: HashMap<String, Rc<PoolDecl>>,
    pub(crate) enums: HashMap<String, Rc<EnumDecl>>,
    /// The simulated and recovered pools that a `let` binds, by what their types
    /// say of them. A function sees those, and none of the other values.
    pub(crate) simulated: HashMap<String, PoolState>,
    /// The strands and sequences, which are values of the checker's alone.
    pub(crate) strands: HashSet<String>,
}

impl Tables {
    /// What `program` declares at its top level, and what its imports bring in.
    /// Its own come before those.
    pub(crate) fn of(program: &Program) -> Tables {
        let expanded = crate::imports::expand_imports(program);
        Tables::declared(expanded.declarations.iter().chain(&program.declarations))
    }

    /// The same for the declarations of a program that has no imports left to
    /// bring in.
    pub(crate) fn of_declarations(declarations: &[Declaration]) -> Tables {
        Tables::declared(declarations.iter())
    }

    /// What a `test` declares in itself.
    pub(crate) fn of_test(body: &[Declaration]) -> Tables {
        let mut tables = Tables::default();
        body.iter().for_each(|decl| tables.declare(decl));
        tables
    }

    fn declared<'a>(declarations: impl Iterator<Item = &'a Declaration>) -> Tables {
        let mut tables = Tables { functions: crate::stdlib::builtin_functions(), ..Tables::default() };
        declarations.for_each(|decl| tables.declare(decl));
        tables
    }

    fn declare(&mut self, decl: &Declaration) {
        match decl {
            Declaration::Function(func) => {
                self.functions.insert(func.name.clone(), func.clone());
            }
            Declaration::Pool(pool) => {
                self.pools.insert(pool.name.clone(), Rc::new(pool.clone()));
            }
            Declaration::Enum(decl) => {
                self.enums.insert(decl.name.clone(), Rc::new(decl.clone()));
            }
            Declaration::Let(binding) => {
                if let TypeExpr::Pool(pool) = &binding.annotation {
                    self.simulated.insert(binding.name.clone(), pool.state.clone());
                }
            }
            Declaration::Strand(strand) => {
                self.strands.insert(strand.name.clone());
            }
            Declaration::Sequence(sequence) => {
                self.strands.insert(sequence.name.clone());
            }
            Declaration::Import(_)
            | Declaration::Pipeline(_)
            | Declaration::Operation(_)
            | Declaration::If(_)
            | Declaration::For(_)
            | Declaration::Test(_) => {}
        }
    }
}

/// The tables as a piece of code sees them that is running. The code of a
/// `test`, its functions and its closures see what the `test` declares before
/// what the program does. The program's own code does not, wherever it is called
/// from.
#[derive(Clone, Copy)]
pub(crate) struct Sight<'a> {
    pub(crate) program: &'a Tables,
    pub(crate) test: Option<&'a Tables>,
    /// Whether the code is written in the `test`.
    pub(crate) in_test: bool,
}

impl<'a> Sight<'a> {
    fn of_test(self) -> Option<&'a Tables> {
        self.test.filter(|_| self.in_test)
    }

    /// The table that has the function `name`, if any does, and the sight of
    /// its body.
    pub(crate) fn function(self, name: &str) -> (&'a FunctionTable, Sight<'a>) {
        match self.of_test().filter(|test| test.functions.contains_key(name)) {
            Some(test) => (&test.functions, self),
            None => (&self.program.functions, Sight { in_test: false, ..self }),
        }
    }

    pub(crate) fn pool(self, name: &str) -> Option<&'a Rc<PoolDecl>> {
        self.of_test().and_then(|test| test.pools.get(name)).or_else(|| self.program.pools.get(name))
    }

    /// What the simulated pool `name` of the program is, or of the `test`.
    pub(crate) fn simulated(self, name: &str) -> Option<&'a PoolState> {
        self.of_test().and_then(|test| test.simulated.get(name)).or_else(|| self.program.simulated.get(name))
    }

    pub(crate) fn enumeration(self, name: &str) -> Option<&'a Rc<EnumDecl>> {
        self.of_test().and_then(|test| test.enums.get(name)).or_else(|| self.program.enums.get(name))
    }
}
