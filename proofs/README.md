# Proofs

`NucleScriptCore.lean` writes NucleScript's effect and confirmation rules
down in Lean 4 for a core of the language, and proves that a program they
accept keeps the checker's four promises there.
[docs/soundness.md](../docs/soundness.md#the-machine-checked-core) says what
the core holds and what it leaves out.

| Theorem | Promise |
|---|---|
| `program_confirmed` | no operation runs without the confirmation it needs |
| `program_effects_sound` | no operation has an effect the rules did not report |
| `program_ceilings_sound` | no operation runs inside a closure call whose ceiling it exceeds |
| `program_shapes_sound` | a shaped program never reaches a call it cannot make, a value that breaks its declared type, or a `?` or `match` that meets a value it cannot take |
| `program_returns_sound` | what a shaped function gives its caller is of the type it returns |
| `program_progress` | a shaped program, whatever choices its run makes, has after any number of statements ended or is still running |

The first three are about `Run`, a run so far: ended, or cut at any point.
They hold of a program that never ends. `Eval` is a run that ended, and
`eval_iff_run` proves the `Eval`s are exactly the `Run`s that ended, so the
theorems hold of each `Eval` too. Any statement of either may fail, which
ends the function it is in; the caller goes on with an `Err` if the function
returns a `Result`.

`Interpreter.lean` runs a statement on a given amount of fuel, with the
choices a run may make read from a list, and answers ended, stuck or still
running. `interp_means` proves every answer right, so `Stuck`, the list of
ways to fail that `program_shapes_sound` is about, misses none that the
core's rules allow. `interp_more_fuel` proves that more fuel on the same
choices carries the same run further, so a list of choices is one run.
`interp_ended_iff`, `interp_running_iff` and `interp_stuck_iff` prove that
some choices reach every run.

`Checker.lean` turns the rules into a checker Lean can run. `check`
computes a statement's effects, or rejects it, and `check_sound` proves its
answer is a derivation of the rules, so `accept_effects_sound`,
`accept_ceilings_sound` and `accept_confirmed` hold for every program it
accepts; `shapedB` does the same for shapes (`accept_shapes_sound`,
`accept_progress`). These theorems need the list of functions that was
checked to be complete; `programOf_covers` proves it is for a program built
from a list, as `nsl-check` builds its own. The file ends with a program
that deletes for ever: the checker accepts it, it does not end if nothing
fails, and it has a `Run` with n deletes for every n (`endless_deletes`).
`Main.lean` builds the checker into `nsl-check`, which reads programs one per
line and prints `accept <effect>` or `reject` for each. It accepts a program
only if it is also shaped.

`nucle_lang/tests/lean_differential.rs` generates programs in the core,
writes each as NucleScript and for `nsl-check`, and fails if the Rust
checker and the Lean checker disagree about any of them.

To check the proofs and run the comparison, with
[elan](https://github.com/leanprover/elan) installed:

```bash
cd proofs
lake build --wfail
lake env lean Axioms.lean | diff -u axioms.expected -
cd ..
NSL_LEAN_CHECKER=proofs/.lake/build/bin/nsl-check cargo test -p nucle_lang --test lean_differential -- --nocapture
```

`lake build` fetches the toolchain named in `lean-toolchain` (Lean 4.35.0)
and needs no other package; `--wfail` makes a warning, such as the one for
`sorry`, an error. `Axioms.lean` prints the axioms each main theorem rests
on: `propext`, and for most of them `Quot.sound` (through function
extensionality). It then checks every declaration in this folder, and
reports any that is an axiom, whether or not a theorem uses it, any that
rests on an axiom other than those two (apart from the `partial` parsing
functions in `Main.lean`, which no theorem can use), and any file it does
not import.
`axioms.expected` holds the output, and CI, which runs these same commands,
fails if the two differ.
`NSL_DIFFERENTIAL_PROGRAMS` sets how many programs the comparison runs
(1,000 by default).
