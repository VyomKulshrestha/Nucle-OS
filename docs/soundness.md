# Soundness of the Type and Effect Rules

The NucleScript checker makes four promises about any program it accepts.
This page states them, gives the rules they rest on, and describes how they
are checked: by running programs under a monitor that compares what each
one did with what the checker said it would do, and by a proof, checked by
Lean, that the rules keep all four promises for a core of the language.
The last section says where each stops.

## The promises

1. **Confirmation.** No `delete` runs unless its own source carries
   `confirm physical_key`, and no `synthesise`/`sequence` compiles without
   `confirm hardware` (or the narrower `confirm synthesis` /
   `confirm sequencing`).
2. **Effect reports.** No top-level declaration performs an operation with
   a worse effect than `nucle explain` reports for it, in the order
   `Pure < Sequencing < Synthesis < Destructive`.
3. **Effect ceilings.** A closure bound into a `Fn(...) -> T confirm
   hardware` slot never deletes while it runs, one bound into a
   `confirm synthesis` slot only synthesises (or stores), one bound into
   a `confirm sequencing` slot only sequences, and one bound into a
   `confirm physical_key` slot never stores, synthesises or sequences.
4. **Value shapes.** Every value bound to an annotated name, passed as an
   argument or returned from a function has a shape its declared type
   allows, and `?` and `match` only ever meet the values they are typed
   for. The one exception is a program with the warning
   `E-ENUM-NAME-CLASH`: a value of another enum of the same name can reach a
   `match` there, which then stops the run ([below](#two-enums-of-one-name)).

The rules that the checker applies are proved to keep these promises for the
language [the core below](#the-machine-checked-core) models, and the checker
itself, for the whole language, is tested against them with generated programs.
Whatever the checker has missed, the run enforces them: every operation is held
to its confirmation, to the report and to the ceilings of the closures that are
running before it does anything, and every value to the type its place says
([how](#what-the-run-enforces)).

## The effect rules

An expression or declaration may perform any of three effects: Synthesis,
Sequencing and Destructive (Pure is the empty set). `nucle explain` and the
confirmation check report the worst one. Ceilings need the whole set,
because a closure that stores and deletes needs both confirmations: its
worst effect, Destructive, fits `confirm physical_key`, but its store does
not.

Write `Γ ⊢ d : E` for "in scope Γ, `d` may perform the effects in `E`".
Γ holds the program's functions, the closures `let`-bound so far in the
enclosing blocks, and the ceilings of any annotated `Fn(...)` parameters.
A name means its innermost binding: a `let`, a parameter, a pattern or a
loop's file hides whatever else has the name. A call runs the closure that
binding holds; if it holds something else, or there is none, the call is to
the top-level function of that name. A closure's names mean what they mean
where it is written, wherever it is called.

The rules may go by a binding only if a run is certain to make it and what
it holds is certain to be a closure. Otherwise the call could reach the
function of that name, whatever the binding's type promises. So:

- The rules are applied to the program that runs. Before anything runs, an
  `if` is down to the branch it takes and a loop over a list is a copy of its
  body for each item. `effects::check` walks that program, once it is there
  in full, with the names in it that the interpreter will look up. (`nucle
  explain` walks the program as it is written, by the same rules.)
- An item of a list means what it means where the list is, however deep in
  the loop's body it is used. A copy of the body says the item's name, so if
  anything in the body takes that name, a `let`, a parameter, a pattern or
  another loop's variable, the item gets a second name first, one no program
  can write. A generic body checked for a call's profiles keeps the names of
  the place it is written in, and not those of the call.
- What the walk does not know does not pass. A closure on its way into a slot
  with a ceiling has to be one the walk can name the effects of, and the
  ceilings inside its type have to be the ones the slot's type has;
  otherwise the program is refused.
- An enum is its declaration and not its name. Two bodies may each declare
  an `enum L`, and a type `L` means the one in sight where it is written; in
  a signature, that may be none. Since the type rules compare names, a value
  of one `L` can still reach a `match` where the other is in sight. The walk
  follows values by their declarations, and where one of another may arrive,
  what a pattern takes out has only the ceilings that every `L` gives it:
  with none on one of them, a call through it has every effect. A closure
  that takes closures under another ceiling in each may not be passed on.
- An enum declared in a block is declared from there on: after an `if` or a
  loop too, however often the loop runs. `typeck::TypeChecker::back_to` names
  every table the checker has and says which of them a block leaves as they
  were, so a new kind of declaration does not compile until that is decided.
- What a call runs is decided in one place, `names::callee`, for the checker of
  effects, the plan and the run: the built-in function if it is written as
  one, then the closure of that name, then the function.
- What a scope starts with, what a pattern or a pass of a loop adds to it,
  and what a call through a name reaches are written once, in
  `nucle_lang/src/names.rs`. The interpreter, the effect walk and
  `operands::check` all use it, and differ only in what stands behind a
  name.
- An annotation does not make a value a closure. The walk goes by the
  expression, and where that gives none a `let` typed `Fn(...)` is an
  error.
- A `let` in one branch of an `if` may not have been made. In the program as
  written, where the walk cannot see which branch runs, a call through the
  name may reach the closure or the function, and has the effects of both.

| Form | Effects |
|---|---|
| `store f into p` | {Synthesis} |
| `simulate store f into p`, `retrieve`, `simulate p under P`, `assert`, pool, strand, sequence and enum declarations | ∅ |
| `delete f from p` | {Destructive} |
| `synthesise ...` | {Synthesis} |
| `sequence ...` | {Sequencing} |
| `pipeline` with a `store into` step | {Synthesis} |
| a closure literal `fn(...) -> T { ... }` | ∅: defining one runs nothing |
| `f(a₁, ..., aₙ)`, `f` a function or a closure in Γ | E(body of `f`) ∪ E(aᵢ) for every argument, ∪ what a call to aᵢ may do for each closure aᵢ passed to an unannotated `Fn` parameter |
| `p()`, `p` a parameter typed `Fn(...) -> T confirm k` | allowed(`k`), below: {Synthesis, Sequencing} for `hardware` |
| `p()`, `p` an unannotated `Fn` parameter | ∅; the call that passed the closure adds its effects (row above) |
| `g()`, `g` a closure the analysis cannot trace: returned by a function, taken out of an enum, or bound to either through an unannotated `Fn` type | every effect |
| `?`, `Ok`, `Err`, enum constructors, `!`, binary operators | the effects of their operands |
| `match` | the union over the scrutinee and every arm, taken or not |
| `if` | the union over both branches, taken or not, in `nucle explain`; the branch that is taken in the check, since the other is not in the program that runs |
| `for f in files of p` | the effects of its body |
| `for x in [a, b]` | the union over a copy of the body for each item, where `x` stands for the item |
| a block `d₁ ... dₙ` | the union of E(dᵢ), where `let x = fn ...` in dᵢ puts `x` in Γ for dᵢ₊₁ ... dₙ, `let x = y` puts `x` in Γ as whatever `y` is, and `let x: Fn(...) -> T confirm k = e` puts `x` in Γ with ceiling `k`, where `e` gives a closure whose type names it |

An `if` in a function is resolved once, where the function is declared. A
pool parameter in its condition has the error rate its type declares, or its
profile's if the type names a profile and no rate, and not the rate of the
pool a call passes: `if p > 1` with `p: Pool<Recovered, 0.1%>` takes the same
branch for every caller. One that passes a pool at 5% gets a warning
(`E-ARG-RATE-MISMATCH`). If neither gives a rate, the `if` takes the branch it
would at 0%, with a warning (`E-RATE-UNKNOWN`). So a function does one thing,
whoever calls it, and its effects are known without its callers.

A recursive call contributes ∅ to its own component, which gives the least
fixed point: a recursive function that deletes is still Destructive, and a
pure one stays Pure.

**Confirmation.** Each operation that needs confirmation carries it on its
own line: `confirm physical_key` on a `delete`, `confirm hardware` on
`synthesise` and `sequence` (or `confirm synthesis` on `synthesise` and
`confirm sequencing` on `sequence`). A call is confirmed when every operation its
effects come from is. `store` needs no confirmation; the checker warns
about real (not simulated) stores instead.

**Ceilings.** Binding a closure `c` into a slot with ceiling `k` (passing
it to an annotated parameter, `let`-binding it with an annotated type, or
putting it in an enum variant or an `Ok` whose payload is a `Fn` type with a
ceiling)
requires E(c) ⊆ allowed(k), where allowed(`hardware`) = {Synthesis,
Sequencing}, allowed(`synthesis`) = {Synthesis}, allowed(`sequencing`) =
{Sequencing} and allowed(`physical_key`) = {Destructive}, and requires every
operation in `c` to be confirmed. Here a call through an unannotated `Fn`
parameter counts as every effect, not ∅: whatever closure a caller passes
for it would run under `k`, so `c` fits only if it calls none. The checker
reports `E-FN-EFFECT-ARG-MISMATCH` otherwise. Calling the parameter can
then be trusted to stay within `k` without seeing the closure, because
every closure that can reach it was checked where it was bound. A value that is
put together in place is held to its slot piece by piece: what an `Ok` holds to
what the slot has there, each arm of a `match` to all of it, and an `Err`, which
has no closure, to nothing. `nucle_lang/tests/closures_in_values.rs` puts
closures with every effect through every ceiling, from 12 sources into 12 kinds
of slot, and compares the checker with what is known of the closure there.

The rules live in `nucle_lang/src/effects.rs` (`Walk`, which matches every
form of expression and declaration with no catch-all arm, `Scope` and
`EffectSet`) and in `nucle_lang/src/names.rs`. Each body is walked once, where
it is written, and a closure held to a ceiling inside its own body waits
until the walk is through it. An operation inside an expression is checked as its statement form is, for its pool, its
confirmation and its options, by `typeck::check_operations`, which has no
catch-all arm either.

## The value rules

Only some types have runtime values; the rest exist only while checking.

| Type | Runtime value |
|---|---|
| `Result<T, Str>` | `Ok(v)` with `v` a `T`, or `Err(message)` |
| `Void` | nothing (a `delete`'s `Ok` carries what it removed, which counts) |
| `Str` | a string |
| `File`, `DnaFile` | a file name, or a stored file |
| `Pool<...>` | a declared pool, or nothing for a pool that exists only at compile time |
| `Fn(T₁, ..., Tₙ) -> T` | a closure taking `n` arguments |
| `enum E` | an instance of an enum called `E` ([two of one name](#two-enums-of-one-name)) |
| `Strand`, `Sequence`, `Recovery` | compile time only |

`store` has type `Result<DnaFile, Str>`, `delete` `Result<Void, Str>`. `?`
applies only to a `Result`, and only inside a function returning one. A
`match` covers every variant of its scrutinee or has a wildcard. A function
declared `returns Void` returns nothing, whatever its last binding holds.

### Two enums of one name

The type rules compare enums by name, and a signature may name an enum that
only a body declares. So where two bodies declare different enums called `L`,
a value of one can be bound, passed or returned as one of the other, and
reach a `match` whose arms were checked against that one. The checker warns
of every `match` this can happen to (`E-ENUM-NAME-CLASH`). It does not refuse
the program, because NucleScript 1.0 accepted it and no operation passes its
confirmation or ceiling.

Promise 4 does not hold for the value such a `match` looks at. When the
program runs:

- a variant with an arm goes to it, and one without goes to the wildcard arm;
- if there is neither, the run stops;
- if the arm uses what the variant carries, and that is of another kind than
  in the enum in sight, the run stops. An arm uses it if the name its pattern
  gives it is used anywhere in the text of its body, closures included, as it
  is when the program runs. Two payloads are of one kind if their types are
  the same but for the ceilings on closures and the error rates of pools.
  File names (`Str`, `File`, `DnaFile`) and pools go by the value: it has to
  be one the type allows.

The error names both enums and the lines they are declared on. Nothing in the
program can catch it, not even a function that returns a `Result`. So what an
arm uses is of the kind its enum says, and the promise holds again from there. The monitor allows a run to stop like this only at a `match`
the checker warned of.

## How the promises are checked

`execute_program` records what a program does while it runs
(`codegen::RunTrace`, read with `take_run_trace`):

- every store and delete that reaches the VFS, with its effect, whether its
  source carried its confirmation, and which top-level declaration was
  running;
- a fault, if the run met something the checker should have refused, and
  stopped there.

### What the run enforces

`nucle run` and `nucle test` do not take the checker's word. The run stops,
with a fault,

- before a store, a delete, a `synthesise` or a `sequence` that lacks its
  confirmation, that `nucle explain` does not report for the top-level
  declaration or the `test` that is running, or that exceeds the ceiling of a
  closure call in progress. A closure takes on the ceiling of every slot its
  value comes through: a `let`, a parameter, a return type, an `Ok`, an enum's
  payload;
- where a value is not of the type its place says (`Value::conforms_to`): at a
  `let`, an argument, a return or an enum's payload, including a pool, declared
  or simulated, whose profile is not the one a `Pool<Profile>` names, and where
  `?` or `match` meets a value it cannot take, or a call a name that is nothing
  to call.

The confirmation is the one written with the operation, and a ceiling travels
with the closure, so neither depends on what the checker took a name to mean.
The message says what the run was about to do, that nothing of it was done, and
that the program is one to report. No `match` and no `?` can catch such a stop,
and a kept pool is left as it was before the run, as after any run that fails.

A value that can do nothing in the wrong place does not stop a run that 1.0
finished: what `retrieve` gives or a pool of another profile under a name of any
type, which then stands for nothing, and any value but a closure for a `Void`. A
`Void` that was given a file or a pool goes on naming it, so `store x into y`
means that one, as it did in 1.0; the checker says which. `tests/void_names.rs`
holds every place a `Void` can stand, everything it can be given and every use
of it to what v0.1.98 did. A `Void` with the name of a pool can go on as one,
`g(hot)`, if that is what it was given: the checker refuses a program in which
a call gives it another, and the run stops at one that the checker cannot know. An enum value whose payload has no value, such as
a name that nothing declares, is not made, and neither is what it was to go
into. The checker warns of each. `nucle_lang/tests/shapes/warnings.rs` has a
program for every code that can be a warning, with what v0.1.98 stored and
deleted in it, and a run has to do the same.

`nucle_lang/tests/held_to_its_promises.rs` runs programs that the checker
refuses, without the checker, and finds each stopped with its file still there.

[scripts/attacks](../scripts/attacks/README.md) holds 7,063 programs that were
written to get around the checker before v0.1.99, and a script that runs them on
any build of `nucle`. Of the 6,919 that were there when the guard was finished,
v0.1.98 runs 35 with a delete that it does not report, and v0.1.99 runs none.

`nucle_lang/tests/soundness.rs` runs programs and checks each trace against
the promises: no unconfirmed delete ran, no declaration exceeded its
reported effect, and no fault was recorded, so a run that had to stop is a
failed test. It runs two sets of programs:

- every shipped example in `docs/examples` that compiles: 30 of the 31,
  which ran 48 stores and deletes between them;
- 350 programs generated from seeds 0 to 349 in CI, from a generator
  (`Gen` in the same file) that writes:
  - functions, closures held in `let`s, and higher-order functions with
    and without ceilings, passed closures inline or by name that call other
    functions;
  - closures returned from functions, and closures passed on under a
    second name, both called directly and handed to higher-order
    functions;
  - functions generic over a pool's profile, functions taking a
    `Pool<Illumina>` that are also called with a Twist pool, and functions
    that recurse until the call-depth limit stops them;
  - `Result` functions using `?` and `match`, `if`, `for`, pipelines and
    stores with `retain` requirements;
  - an enum whose `match` picks which function runs, an enum that carries
    a closure (called from its arm, or handed to a higher-order function
    whose ceiling it cannot meet), a function imported from the
    `nuclescript/presets` package, and `test` blocks, one in ten of which
    asserts a bound that does not hold;
  - loops over the files a pool holds while the program runs, deleting
    each one or copying it into a pool;
  - stores and deletes written where their result is used: a call's
    argument, an enum's or an `Ok`'s payload, under `?`, and what a
    `match` looks at or gives;
  - `if`s and loops over a list inside closures' bodies, with names bound in
    them and used after them, functions declared in them, loops over
    closures, and closures written in a call that is itself an argument;
  - closures returned from closures, whose name may be that of a function
    returning something else;
  - loops over lists inside one another, up to three deep, whose variables
    are called what the items of the loops around them are, with a call to
    one of them at the bottom in a closure that may be under a ceiling. One
    program in five holds nothing else, so that nothing else gets it refused;
  - several enums called `L`, each declared in the body of a function that
    makes a value, passes one on or takes one apart, with different ceilings
    on what they carry, and now and then a string in place of the closure or
    a third variant. One program in five holds nothing else;
  - values bound from a `match`, a `?` or another name and then put to use by
    their type: an enum matched again, a `Result` unwrapped again, a closure
    called, a pool stored into or deleted from;
  - closures that a call gives, by itself or in an `Ok`, passed on from there,
    taken out by `?`, put into another `Ok`, an arm or an enum, with a ceiling
    or none on the type at each end, and an `Err` where such an `Ok` could be;
  - functions of any pool whose closures' types name its profile, one taking
    the pool, under a ceiling or none, and one giving it back;
  - a store and a delete in the arms of a `match` whose pool is a parameter,
    called with a declared pool, a simulated one, or one declared in the body
    of a function, where only the run finds that it holds no files;
  - `test` blocks that call things, run the way `nucle test` runs them, with
    the same names bound again further down;
  - names used again: a closure bound by `let`, a parameter, a pattern or
    a loop's file called what a function or another binding is, with calls
    through the name on both sides of the new binding;
  - things taken for others: an enum or a function declared in a loop over
    files and used after it, any value under the type of any other, and the
    program's own function or closure called `protect` or `consensus_vote`,
    each put to use under a ceiling beside a function that deletes. One program
    in six holds nothing else.

  To these come 50 programs, one in seven, that have a shape of the table
  below, with whatever chance puts around it.

  About one delete in twenty-five drops its confirmation, and about one
  closure in twenty is given a ceiling its body does not fit, so the
  checker's rejections are exercised too. Some functions take a closure
  without a ceiling and pass it on to one that has a ceiling, by name or
  inside a closure of their own. Of the 350, 178 were accepted; they ran
  1,043 stores and 168 deletes. Every other six of them run on a pool that has
  files from before, so that a loop over files has something to go over that the
  program did not store, and half of the shapes below that loop over files or
  delete do too. The batch that `nucle hardware export` makes of a program is held
  against its run as its plan is.

A longer run of 5,833 programs (`NSL_SOUNDNESS_PROGRAMS=5000`) on 24
December 2026 accepted 2,857, ran 18,555 stores and 2,896 deletes, and broke
no promise. The reports are also close to exact: of the 19,088 top-level
declarations that ran an operation, 601 were reported with a worse effect
than they performed. The rules allow that: a closure the analysis cannot
trace may do anything, every arm counts whether it runs or not, and a run
that stops early never reaches its later operations.

### Every shape in every place

More than once, a hole in the checker was a shape that no generated program had.
`nucle_lang/tests/shapes` holds a table of what can be written, 18 kinds of
declarations and statements and 20 of expressions, against where: the top level,
a function, a closure, a `match` arm, an `if`, a loop over a list, a loop over
files, a `test`, a declaration that an import brings in, and the last line of a
body. The kinds come from the AST by a `match` that names every variant, so a new
one does not compile until it has a row.

`every_shape_stands_in_every_place` writes programs for each of the 380 cells
until the checker takes some that have it, and runs each under the monitor. It
fails for a cell without a program, unless `cannot_be` says why there can be none:
an arm holds an expression and no declaration, a `?` needs a function to leave,
no package exports one. A reason that a program contradicts fails as well.
The last line of a body is written out in full: each kind after each of eight
others, with every type the body can return. Enums, pools and functions in a
block often have a namesake at the top level that is something else.
`NSL_SHAPES_ROUND=1` and up put other things around the same cells.

On a checker with seven of the holes below open again, this test alone finds
five: a closure under the name of a sequence, an enum from a loop
over files, a pool of a `test`, an `import` in an `if` and a pool in a body. The
older generators find the other two.

## What it found

The monitor's first run, before any of the fixes below, failed on five
shipped examples and 159 of the 300 generated programs. Each defect is now
fixed and pinned by a test in `nucle_lang/tests/soundness_regressions.rs`;
all five tests fail on the code before the fixes.

- **Pipelines were reported Pure.** A pipeline with a `store into` step
  writes for real, but `nucle explain` called it Pure. It is Synthesis now.
- **Closures bound inside a body were invisible.** The effect walk resolved
  a call to a `let`-bound closure only at the point where the checker was
  standing, not inside a function it called or later at top level, so a
  function that deleted through its own closure was reported Pure. The
  walk now carries the closures in scope through every block.
- **A delete could pass a `confirm hardware` ceiling** through such a
  function, since the ceiling check used the same walk.
- **A store could pass a `confirm physical_key` ceiling** when the same
  closure also deleted, because the check compared only the worst effect.
  Ceilings now compare the whole set.
- **A `Void` function returned its last binding.** A function declared
  `returns Void` whose body ended on a `Result` binding handed that
  `Result` to its caller at run time. It returns nothing now.

Three more turned up later, while writing down the core calculus for the
proof below. Two came from seeing that a closure can leave the scope the
analysis watches; the generator was then extended to make such programs,
and on the code before those fixes it flagged 70 of its 300. The third is
a case the calculus's ceiling rule has to settle: what a parameter without
a ceiling may do inside one.

- **A closure returned from a function could do anything unnoticed.** A
  call through a closure the analysis could not trace (one returned by a
  function, or bound through an unannotated `Fn` type to one) counted as
  Pure. `nucle explain` reported such calls as Pure, and the closure fit
  every ceiling, so a function could hand back a deleting closure that
  then ran inside a `confirm hardware` slot. Such a call now has every
  effect and fits no ceiling unless its `Fn` type names one. Another name
  for a known closure resolves to that closure, and calls to imported
  functions resolve to their bodies.
- **A closure under a second name was missing at run time.** At top
  level, `let again: Fn() -> Void = wipe` (or `let name: File =
  "a.txt"`) was never evaluated, so calling `again()` found nothing to
  call. It is evaluated now.
- **A parameter without a ceiling could be passed into one.** Inside `fn
  relay(action: Fn() -> Void)`, handing `action` to a `confirm hardware`
  parameter, or calling it inside a closure handed there, was accepted,
  because a call through `action` counted as ∅. A caller could then give
  `relay` a deleting closure, and it ran under the hardware ceiling. Where
  a ceiling is checked, such a parameter now counts as every effect; the
  generator, once it learned to write `relay`, found one program of its
  300 that broke the ceiling on the code before the fix.
- **A closure handed to a parameter was never counted.** Inside `fn
  apply(g: Fn(Fn() -> Void) -> Void)`, a call `g(wipe)` added nothing for
  `wipe`. The closure `g` holds counts its own parameter's calls as ∅ and
  leaves them to the call sites that pass it a closure, but `wipe` is built
  inside `apply`, so no call site saw it. `nucle explain` called
  `apply(fn(k: Fn() -> Void) -> Void { k() })` Pure while it deleted, and
  the delete ran inside a closure accepted under `confirm hardware`. A call
  through a parameter, or through a closure the checker cannot see into
  (one returned by a function, taken out of an enum, or bound to one),
  now counts every closure passed to it. This one was found by writing the
  Lean rules for closures with arguments of their own, which said the call
  must count them.
- **A closure bound by `let` that called its argument fit a ceiling.** Held
  to a ceiling, a closure literal's own parameters without one count as
  every effect, since whatever it is passed runs under the ceiling. Bound
  to a name first, `let relay: Fn(Fn() -> Void) -> Void = fn(k: Fn() ->
  Void) -> Void { k() }`, the same closure had them counted as ∅ and fit
  `confirm sequencing`, so a function holding it there could hand it a
  delete. Both paths now count them. The comparison with the Lean rules
  found this one (below).

Both generators had left two things out: every operation was a statement
or the whole of a `let`, and nearly every name was used once. Five defects
were behind them, each of which let a delete run that `nucle explain`
called Pure.

- **An operation written as an argument was not looked at.** Given `fn
  note(r: Result<Void, Str>)`, the program `let t: Void = note(delete
  "a.txt" from archive)` checked clean without the confirmation, was
  reported Pure, and deleted. A call's effects left its arguments' out, so
  the same delete, or a call to a function that deletes, also passed any
  ceiling, and a store into a pool nobody declared was found only when the
  program ran. Every operation in an expression now counts, needs its
  confirmation and is checked, wherever it is written.
- **A closure could be passed where no closure belongs.** A `Void`
  parameter took a closure literal, whose body nothing then checked, and a
  call in the function to another one with the parameter's name ran it. An
  enum variant carrying a `Str` took one too, and the binding was dropped
  without a word. Both are errors now.
- **A reused name answered for the wrong closure.** The effect walk looked
  a callee up among the functions, then the closures, then the parameters,
  while the type rules and the interpreter take the innermost binding. A
  harmless function or closure of the same name hid what a closure under
  it did: a closure bound by `let` with a function's name, one taken out of
  an enum or a `Result` by a pattern, or a closure's parameter, which got a
  delete past `confirm hardware` and `confirm sequencing` as well. The
  walk goes by the innermost binding now. The type rules had a smaller
  version: a pattern, a parameter or a loop's file that is no closure left
  a closure of the same name callable, where a run called the function.
- **A closure ran under the name it was called through.** A run put a
  closure into its own scope, so that it can call itself, under the name
  the call used. Passed to a parameter called `act`, a closure whose body
  calls the function `act` called itself instead, with arguments the
  function would have ignored. It is there under its own name now, which
  also lets a closure that calls itself be passed on; before, that stopped
  with an undeclared function.
- **A loop over a pool's files kept its names.** A closure bound in one
  pass was still there in the next, and after the loop, where the checker
  had gone back to the function of that name. Each pass now has a scope of
  its own.

Extended to write such programs, the generators find them on the code
before the fixes. 227 of 1,000 programs broke a promise under the monitor:
224 did more than was reported, 6 ran an unconfirmed delete and 5 ran one
past a ceiling. Against the Lean rules (below) 331 of 20,000 came out
differently, about three quarters of them because of a reused name. With
the checker fixed and the interpreter not, the monitor still found one in
1,000.

Going by the innermost binding is right only if the run made it, and in some
places it had not. With the walk fixed and nothing else, a call that the
released checker had reported Destructive because a function had the name was
reported Pure, and still deleted. That is why the rule above asks for a
binding a run is certain to make. Checking every form of binding against it
found these:

- **A run passed over some `let`s.** An `if` or a loop over a list in a
  closure's body was checked and then skipped, so a closure that bound
  `wipe` in one and called `wipe()` after it ran the function `wipe`. At top
  level, `let wipe: Fn() -> Void confirm hardware = make()` was not
  evaluated if a function called `make` returned a `File`, whatever closure
  had the name since. Both are run now.
- **A type vouched for a value it did not have.** `let wipe: Fn() -> Void
  confirm hardware = archive`, with a pool on the right, was accepted. It
  bound nothing that could be called, so `wipe()` ran the function of that
  name, and the ceiling on the type said it could not delete.
- **An argument for a `Void` parameter was checked at its surface.** In
  `note(apply(fn() -> Void { delete "a.txt" from archive }))` nothing looked
  into the closure. The delete needed no confirmation and ran.
- **A function in a block could replace one of the program's.** Once an `if`
  or a loop at top level was written out, a function declared in it took the
  place of the one with its name, and had not been checked. Nothing can call
  one now, as inside a function. Its body is checked, for warnings only.
- **A test saw what came after it.** `nucle test` ran the whole program and
  then the test in the scope that left, so a closure bound further down
  answered for the function the test called. A test runs with the names it
  has where it is written.
- **A loop's item could change its meaning.** The checker writes a loop over
  a list out as copies of its body that name the item, so in `for keep in
  [note]` a closure in the body with a parameter `note` that stores `keep`
  stored its argument. The item gets a second name there. A `let` in a loop
  over a pool's files made the checker forget what the name stood for
  outside, and a call through the variable of a loop over closures went to
  the function of its name.
- **One loop's variable took another loop's item.** Once a call through a
  loop's variable ran the item, `for g in [del] { for del in [nop] { ... } }`
  let a delete past a ceiling. A closure in there that called `g()` was held
  to `confirm hardware` while its body still said `g`, in a scope where the
  item's name was the inner loop's variable, so the call passed for one to
  `nop`. The run called `del`. Now effects and ceilings are worked out last,
  on the program that runs, and a copy of a loop's body never uses an item's
  name that anything in the body takes. A generic function's body had a
  milder case: checked again for a call's profiles, it read the caller's
  names for its own, which could add or lose a warning.
- **Two enums of one name were taken for one.** Two functions can each
  declare an `enum L`, and a value made in one can be passed to the other,
  since both signatures say `L`. The walk read what a pattern takes out from
  the `L` in sight of the `match`. If that one says `Run(Fn() -> Void confirm
  hardware)` and the value's own says `Run(Fn() -> Void)`, a closure that
  deletes passed for one held to `confirm hardware`. The monitor had the same
  fault the other way round: it held a closure to the ceiling in the
  program's enum of that name, whichever one it was made with.
- **An enum went out of scope for one checker and not for the other.** After
  `for f in files of a { enum L { Run(Fn() -> Void) } }` the type checker still
  meant that `L`, and the walk of effects the program's own. If that one says
  `Run(Str)`, a pattern took out a string to the walk and a closure that deletes
  to the run, so a call through it passed under `confirm hardware`. Where the
  program had no other `L`, the run ended in an internal error, which 1.0 did
  not. Both mean the one in the loop now, and so does the run.
- **A name could hold something else than its type says.** `let k: E = a`, with
  a pool `a` and an enum `E`, was bound as if it fitted, and could be returned.
  A `match` on it ran no arm, so what its arms would have given a name was not
  there, and a call through that name ran the function called the same, past the
  ceiling on its type. Strands, sequences and what `retrieve` gives went under
  other types too. A `let` whose value is of another type is refused, a body
  gives back only what was bound, and
  `a_value_under_the_type_of_another_is_refused_or_does_no_harm` tries every
  value under every type in eight places, 24,640 programs.
- **`protect` was two functions.** A program can declare its own `fn protect`.
  The checker then took `protect d for r` for a call to that, with its type and
  its effects, and the run for the built-in one, which gives back the file. What
  is written that way is the built-in function to both now, as it was to every
  run, and a program is warned that nothing calls its own.
- **A variant called `Err` was a failure to the plan.** Given back out of a
  function that returns a `Result`, `E::Err("no")` in an `Ok` was taken for the
  `Result`'s own `Err`, and `nucle plan` showed the wrong arm of a `match` on
  it, without a delete that ran. The checker had it right.
- **A closure went on under the name of a sequence.** In a body that binds a
  closure and then declares a sequence, the checker of types took the sequence
  for what the function gives back and the run the closure. A call by the name of
  a parameter of type `Sequence`, which the checker took for a call of a
  function, ran the closure: a delete past a ceiling, in no report. One function
  decides what a body gives back now (`names::given_back`).
- **A test's pool stood for the program's.** While a `test` ran, a pool it
  declares took the place of the program's own of the same name, for the
  program's statements as well, and a value of another profile went where a
  `Pool<Illumina>` was asked for. The checker of effects, the plan and the run
  build their tables in one place now (`tables.rs`), and look a name up where the
  code that uses it is written.
- **An `import` in an `if` hid a delete from the plan.** It brings nothing in,
  and the plan and the effects of the checked program took the package's function
  for the program's own of that name.
- **A pool in a body was the program's.** With a pool of the same name at the top
  level, the run passed that one on. The table of shapes found it.

A ceiling also used to be passed over in silence if the checker could not
resolve the closure under it. No program was found to get there. What the
checker cannot resolve is refused now.

`nucle_lang/tests/name_rules.rs` goes through all of it: 31 ways to bind a
name or fail to, and three more at top level, in 14 places (a function, a
closure, one passed inside another argument, either branch of an `if`, both
kinds of loop, a `test` block and so on), used before the binding, in it and
after it, with the function, a closure outside or the binding itself the one
that deletes. Of its 28,080 programs 15,139 are accepted, and every delete
that runs in one of them was reported.

The generators write such programs too now. With the walk fixed and nothing
else of the above, 1,506 of the 21,024 programs `name_rules.rs` then had did
not do what was reported. The monitor found 74 of 1,000 that broke a promise,
39 of them by running something `nucle explain` did not report and 9 by
running it past a ceiling, and 751 of 20,000 came out differently against the
Lean rules. With all of it fixed but the last, and loops nested in the
programs, the counts were 78 of 28,080, 22 of 1,000 and 30 of 20,000. Before
the fixes for enums, 1,263 of the 22,449 programs with two enums that
`name_rules.rs` writes ran a delete that was not reported or ran an operation
past a ceiling, and the monitor reported 58 of its 1,000.

Each is pinned in `soundness_regressions.rs` too, and those tests also
fail on the code before the fixes.

## The machine-checked core

[proofs/NucleScriptCore.lean](../proofs/NucleScriptCore.lean) writes the
effect rules above down in Lean 4 for a core of the language and proves
that a program they accept keeps all four promises there. The core has:

- operations, each with its effect and whether its confirmation was
  written;
- sequencing, and branches of which either side may run (`if`, `match`);
- loops over a pool's files, which run their body zero or more times;
- named functions and closures, which take values of any of the types below
  and return one, recursion included: a closure can call itself;
- closures under a ceiling or not, bound by `let` or written where they are
  passed, other names for them, and closures that take closures, each with or
  without a ceiling of its own, to any depth;
- declared pools, passed to functions that take a pool of one profile or
  are generic over it (`fn keep<P>(source: Pool<P>)`);
- `Result`s: what a `store` or `delete` gives back, what a function returns,
  and `Ok(...)` and `Err(...)` written out, taken apart by `?` and `match`;
- enum values, whose variants carry nothing or a value of any of these types,
  a closure under a ceiling among them;
- `match` on an enum or a `Result`, with an arm for each variant or a
  wildcard arm;
- files and strings, which are values with nothing inside;
- early ends. A `?` that meets an `Err` ends the function or closure it is
  in, so nothing after it there runs, and so does anything that fails.

Running a statement gives the list of operations it performed, each with
its effect, whether it carried its confirmation, and the ceilings of the
closure calls in progress: what the monitor's trace records.

A run need not go through. In the implementation a function fails when a
statement in it does (a `delete` of a file that is not there), when a call is
refused for being 64 deep, or when a function it called fails and returns no
`Result` to say so in. Nothing in it can catch that. A function that returns a
`Result` gives its caller an `Err`, with whatever it had done by then done, and
the caller goes on. The core does not say when any of this happens. It lets a
function fail at any statement it comes to (`Eval.fail`), and an operation go
by without doing anything, so what is proved holds wherever the
implementation does either.

Nor does a run have to end. A function `wipe` that deletes a file and then
calls itself goes on for as long as nothing fails. The core therefore has two
relations. `Eval` is a run that ended. `Run` follows the same rules and may
also be cut before any statement it comes to, inside a call, a loop, a `match`
arm or the statements after a `?`, and it counts the statements begun.
`eval_iff_run` proves that the `Run`s that ended are exactly the `Eval`s, and
`Run.of_prefix` that a run can be cut just before any of the operations it
performed. The theorems for the first three promises are about `Run`, so they
hold of what a program has done at any point, whether it goes on to end, fail
or run for ever. `wipe` itself is worked through at the end of
`proofs/Checker.lean`: the checker accepts it and reports that it deletes
(`endless_accepted`), if nothing fails it is still running after any number of
statements (`endless_never_ends`), and for every n it has a `Run` that has
deleted n times and goes on, each delete confirmed and within the reported
effect (`endless_deletes`).

The rules give each statement two things: R, the effects it may have
itself, and U, the parameters without a ceiling whose closures it may call.
R is what `nucle explain` reports. A call adds the effects of the closures it passes for U,
and a closure fits a ceiling only when its U is empty and its R is allowed,
the rule the parameter defect above broke. A closure's own parameters are
in its U when it calls them, so one that calls its arguments fits no
ceiling. A call to a closure adds what the closures it passes do when the
closure may call them: one with parameters of its own, or a parameter's
closure, may; a closure held to a ceiling may not. A closure's own
parameter with a ceiling works like a function's: what it is passed must
fit, a call through it may do what the ceiling allows, and a closure that
calls it can still fit a ceiling that allows as much. A call to a closure
the rules can see counts only what it passes to parameters without a
ceiling; a call through a parameter counts everything it passes, as the
Rust checker does. Parameters are told apart by a number, as in the Rust
checker: a closure's parameters get one that nothing in sight of it has. So a
closure that runs an outer parameter still does where an inner parameter has
taken its name, and the call that passed the outer one in counts it. The R and
U of a closure that calls itself are ones its body's fit in if that call has
the same. A function's effect may be any set its body's R fits in; the least
fixed point the checker computes is one.

A value that is not a closure runs nothing. For each name that holds one the
rules keep what its type says about closures: that there are none in it, or
that it is a `Result` holding this and that, or a value of a certain enum. What
`?` or a pattern takes out, and what a call returns, is then a closure known by
its ceiling, one that may do anything if its type names no ceiling, or a value
that is none. The rules hold a closure to the ceiling where it goes into the
value or is returned, so the ceiling can be believed where it comes out. In a
run it takes the ceiling on at the same places, as it does in a `let`, and
keeps it, so `program_ceilings_sound` covers what it does after it came out.

| Theorem | Promise |
|---|---|
| `program_confirmed` | 1: every operation a run has performed so far carried its confirmation |
| `program_effects_sound` | 2: the effect of every operation a run has performed so far is in R |
| `program_ceilings_sound` | 3: every operation a run has performed so far is allowed by the ceiling of each closure call it ran inside |
| `program_shapes_sound` | 4: no run reaches a call it cannot make, a value that breaks its declared type, or a `?` or `match` that meets a value it cannot take |
| `program_returns_sound` | 4: what a function gives its caller is of the type it is declared to return, whether it got to its end or failed |
| `program_progress` | 4: whatever choices a run makes, after any number of statements it has ended or is still running |
| `interp_means`, `interp_more_fuel`, `interp_stuck_iff` | behind 4: the ways a run can fail are all listed |

A value's shape is its type: for a closure, the types of what it takes and
what it returns; for a pool, its profile; for a `Result` or an enum value, the
variants it may be. A program is shaped when every call passes values of
the types its parameters want, every `let` gives its name the type of its
value, every function and closure that returns something ends on a value of
that type, `?` meets only a `Result`, and `match` meets only an enum or a
`Result`, with an arm for each variant it may be (an arm that did not
match rules its variant out for the arms after it). In the core a run
checks values at a call's arguments, at what the call returns and at the name
`?` binds, and there a generic `Pool<P>` takes any pool, since a running
program no longer knows `P`. `program_shapes_sound` proves that a shaped
program never reaches a call to a name with no value or to something that is
not a closure, arguments that do not conform to their parameters' types, an
unknown function, a returned value that does not conform to the type that is
returned, an enum's variant nobody declared, a value that does not conform to
the type `?` binds it to, a `?` on something other than a `Result`, or a
`match` none of whose arms fits. A generic function's body is checked once,
with `P` abstract, and the proof covers it for every profile a call gives
`P`: the call carries the profiles the checker inferred.

`program_shapes_sound` says a run reaches none of the failures on a list,
`Stuck`, and a list can miss one. `proofs/Interpreter.lean` proves that this
one misses none that the core's own rules allow. Its `interp` runs a
statement on a given amount of fuel, one unit for each statement it begins,
and reads from a list the choices a run may make: which side of a branch it
takes, whether a loop goes round again, whether a store or delete works, and
at each statement whether the function it is in fails there.
Whatever the statement, it has to answer: the run ended, it is stuck, or it
was still running when the fuel ran out.
`interp_means` proves the answers right. A run that ended is an `Eval`, one
that is stuck is a `Stuck`, and one still running has begun exactly as many
statements as it had fuel, so a statement that can do nothing cannot pass
for one that is taking its time. There is one delay: if a function gives back
a value of the wrong type with the last of the fuel, the call still counts as
running, and one more unit shows that it is stuck. In each case the operations
performed so far are a `Run`'s. `interp_more_fuel` proves that, with the choices fixed,
more fuel carries the same run further: what it had performed stays
performed, and once it has ended or got stuck the answer does not change.
So each list of choices is one run, and fuel is how far along it `interp`
goes. The converse holds as well: some choices reach every `Eval`, every cut
`Run` and every `Stuck` (`interp_ended_iff`, `interp_running_iff`,
`interp_stuck_iff`), so `interp` leaves no run out. For a shaped program
that gives `program_progress`: for any fuel and any choices it ends or is
still running.

Complete here means measured against the core's own rules, and stuck means
what no program should come to. A failure the program is given to handle, an
`Err` or a function that fails on the way, is not on the list: a run goes on
from it, or ends.

The proof needs two invariants the rules do not state. A closure value
does at most what the binding holding it says, given what the enclosing
function's parameters hold and, when it is called, what it is passed, and
calls none of its arguments if its binding says so; any other value holds only
closures that keep what its type says (`ValOk` and `EnvOk`).
And every name holds a value of its type, with each type parameter
standing for the profile the call gave it (`Has` and `EnvShaped`).
Lean checks the files in under a minute, and the theorems rest on Lean's
standard axioms `propext` and `Quot.sound` (function extensionality). CI
rebuilds the proofs and runs `proofs/Axioms.lean`, which prints the axioms
each main theorem rests on and then checks every declaration in the folder:
none may be an axiom, used or not, and none may rest on any but those two,
apart from `nsl-check`'s `partial` parsing functions, which no theorem can
use. CI compares the output with `proofs/axioms.expected`, so a step left
unproved with `sorry`, an axiom added in any of the files or a theorem
dropped from the list fails the build.
[proofs/README.md](../proofs/README.md) says how to check it.

### Checking the Rust checker against the rules

The Lean rules were written by hand from the Rust code, so the two could
part without anyone noticing. `proofs/Checker.lean` makes the rules
something Lean can run: `check` computes a statement's R and U, or rejects
it, and `check_sound` proves that its answer is a derivation of the rules,
so the theorems hold for every program it accepts
(`accept_effects_sound`, `accept_ceilings_sound`, `accept_confirmed`, and
for shapes `accept_shapes_sound` and `accept_progress`). Each of these asks
for the list of functions that was checked to be complete, since a function
missing from it would go unchecked. `nsl-check` makes its program out of the
list it read, and `programOf_covers` proves that such a program has no
other functions.
`nsl-check`, built from `proofs/Main.lean`, runs it on programs written one
per line.

`nucle_lang/tests/lean_differential.rs` generates programs in the core
(functions and closures taking closures with and without each ceiling, pools
of one profile or, for a function, of any, `Result`s, files, strings and
enums, and returning them; closures that call themselves, that are returned,
and that go into a `Result` or an enum under one ceiling or none and come out
in a `match`; second names for values of every type; branches, and loops over
a pool's files; the `Result`s of stores, deletes and calls, unwrapped by `?`
in functions and closures that return a `Result`; `match`es with an arm for
each variant or a wildcard; and every operation with and without its
confirmation; now and then a call passes one closure too many or a pool of
the wrong profile, a `?` declares the wrong type, or a `match` leaves an arm
out), writes each as NucleScript and for `nsl-check`, which also checks shapes,
and fails if the two checkers differ on whether a program is accepted or on its
worst effect. CI runs 1,000 on every push.

An operation, a call or a value may be written as an argument, under `?` or as
what a `match` looks at; a closure or a `?` as an argument; a closure in an
`Ok(...)` or a variant; and a `match` as an arm of another. The core has no
such form, so for `nsl-check` it is lowered: the operation or call runs first
and its value gets a name, which the call then takes. What a `match` looks at
always gets one, since in the core the arms after the first know which variant
it is not, and in the language a closure in one of them may match on the same
value from the start.

An `if` and a loop over a list are resolved before a program runs, and the
core has neither. The generator puts statements in them, closures' bodies
included, and names that are bound in them and used after them. `nsl-check`
gets the branch that is taken, or one copy of the body for each item. A
function declared in one is an operation in a body, where the Rust checker
counts what it would do, confirmed or not, and nothing at top level, where it
is gone from the program that runs. Loops over closures are nested up to three deep, with
variables called what the items of the loops around them are and a call to
one of them at the bottom, under a ceiling.

Names are used again wherever the language lets them be: for a closure
bound by `let`, a closure's or a function's parameter, a pattern and a
loop's file. (A `let` may take the name of a function, but not of a
closure, a pool or a `Result` in scope, which the Rust checker refuses with
`E-BINDING-DUPLICATE` and the core has no rule for.) The generator knows
which binding each use means and gives `nsl-check` the program with every
binding named apart, so the two agree only if the Rust checker finds the
binding that was meant. It also gives it the program with the names as
written, and the verdict has to be the same.

A run of 100,000 on 24 December 2026 found no disagreement, with either set of
names. It accepted 31,933; 88,362 of the programs reuse a name, 81,309 write
an operation in place and 91,838 have an `if` or a loop over a list. Some
forms are much rarer than others. Of the first 10,000, 3,577 write a closure
in an `Ok(...)`, 1,055 pass on the closure a call gives, 285 have a `?` that
binds a closure and 75 pass one on from a `?`; the last two are accepted in 52
and 5. With the ceiling left unchecked where such a value goes into its slot,
10,000 programs showed the mistake in 390 for an `Ok(...)`, in 115 for a call
and in 8 for a `?`.

Three kinds of program are left out because the Rust checker refuses them where
the rules have no reason to: a closure's own name, in its body, bound to a slot
with a ceiling if the closure has a parameter without one; a closure that
takes a `Pool<Illumina>` passed for one that takes a `Pool<P>`; and a body that
returns a `Result` and ends in a plain value that no `?` or `match` gave
(`E-RETURN-TYPE-NOT-RESULT`), which the core puts into an `Ok`. Neither checker
is unsound there.

Against the Rust checker as it was at v0.1.85, before the first two closure
fixes above, the generator as it was then gave 3 disagreements in 20,000,
each a program that checker accepted and the rules reject. Before it wrote
what functions return, it gave 4,165 in 20,000 against v0.1.97, whose defects
are the ones listed above.

Its first run found 40 disagreements, all programs the Lean rules accept
and the Rust checker rejected. Beyond mistakes in how the test wrote
programs, they came down to two places where `typeck.rs` had drifted from
the rules and from `effects.rs`, neither of them unsound:

- **A `Fn` parameter could not be given a second name.** `let again:
  Fn() -> Void = action` reported `action` as an undeclared variable,
  because only `let`s were looked up. It is accepted now, and the second
  name must repeat the parameter's type, ceiling included.
- **A second name declared with a ceiling lost what its closure does.**
  `let again: Fn() -> Void confirm hardware = keep` was held to the whole
  ceiling, so a store-only `keep` no longer fit `confirm synthesis` under
  its second name. It now stands for exactly the closure it names, as it
  always did in `effects.rs`.

Once the generator wrote closures that take arguments, it found two more,
one on each side:

- **A closure bound by `let` that called its argument fit a ceiling**, the
  unsound acceptance above.
- **The Lean rule counted too much.** It added the closures passed to a
  call through a slot with a ceiling, which cannot run them, since a
  closure that calls its arguments fits no ceiling. The Rust checker had
  this right, and the rule now matches it.

Writing the rules for pools, `Result`s and enums, and generating programs
that use them, found three more:

- **A `let` annotated with a type parameter broke every call.** A generic
  function's body is checked again with each call's profile, to report
  what only a concrete profile raises, and that check compared `let held:
  Pool<P> = source` with the annotation as written, so every call to the
  function was rejected. It now reads `P` as the call's profile.
- **An enum parameter could not be given a second name.** `let again: Job
  = job` reported `job` as undeclared when it was a parameter, as a `Fn`
  parameter once did. 151 of the 20,000 programs hit it before the fix.
- **The Lean rule took a pool parameter for a closure.** All of a
  function's parameters were bound as closure parameters, so passing a
  pool parameter on from inside a closure with a ceiling counted as
  calling a closure no one had seen, and the closure fit no ceiling. 3 of
  20,000 programs hit it. The Rust checker had this right; the rule now
  sees a parameter whose type is not a closure's as doing nothing.

## What this does not show

- **The proof covers a core, not the implementation.** Its rules were
  written by hand from `effects.rs` and `typeck.rs`. The two are tied by
  testing, not by proof: the differential test checks that the Rust
  checker gives the rules' verdict on generated core programs, which
  catches a slip only where the generator reaches. It compares verdicts, not
  runs. That the runs of the implementation are among the core's was found by
  reading `codegen.rs`, and is not proved. The core leaves out generic
  closures (`fn<P>(...)`), and `Strand`, `Sequence` and `Recovery` values,
  which exist only while checking. An operation in it has an effect and no
  file or pool. What the test lowers for it, an `if`, a loop over a list, an
  operation written in an expression, is lowered by the test and not by a
  proof.
- **The core has one enum of each name.** They are declared once, for the
  whole program, so the rule above for two enums that share a name is not in
  the Lean rules. In the Rust checker it follows every value of such an enum
  through the program to see which `match` it may reach. It rests on testing:
  the monitor's programs, and `nucle_lang/tests/name_rules.rs`, which writes
  every combination of 12 payload types, 21 ways for a value to get from one body
  to the other (for 7 of the types; one way for the rest) and up to 19 uses of
  what it carries.
- **The generator leaves pool expressions out** (`consensus_vote`,
  `synthesise`, `sequence`): they never run, existing only while
  checking, so the monitor has nothing to watch. Their rules are covered
  by the ordinary tests. `test` blocks are generated, but they never run
  either; the monitor only shows that the checker handles them alongside
  everything else.
- **Error-rate types come from measurement, and the monitor cannot check
  them.** A pool's type carries an error rate (`Pool<Illumina, 0.35%>`):
  the profile's published rate, and after `consensus_vote` that rate times
  the share of error the consensus decoder left on real reads at that
  coverage ([architecture.md](architecture.md#measured-consensus-curve)).
  How the checker carries a rate through functions is compared with a model of
  it on random programs (`nucle_lang/tests/error_rates.rs`).
  The runtime has no pool values to compare them with. The consensus curve
  is pinned by `nucle_lang/tests/consensus_curve.rs` instead, which reruns
  the decoder on the MinION sample in the repository.
- **The monitor checks shapes and pool profiles, not every type.** A
  declared pool is checked against a concrete `Pool<Profile>`, but a
  generic `Pool<P>` is erased by the time a program runs, and `Strand`,
  `Sequence` and `Recovery` have no values at all.
- **`store` needs no confirmation**, by design (see
  [effects.md](effects.md)); the checker warns about real stores
  instead.
- **The VFS only.** Hardware submission (`nucle hardware export`) has its
  own confirmation gates, tested separately; see
  [hardware-providers.md](hardware-providers.md).
- **The proof says what a program has done at any point, and nothing about
  whether it ends.** A `Run` is cut between statements, never inside an
  operation, so a delete interrupted halfway is outside it. Nor does it say
  when a function fails, only that the promises hold wherever one does.
