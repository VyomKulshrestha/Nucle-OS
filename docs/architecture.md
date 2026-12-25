# Nucle-OS Architecture

## Design Philosophy

Nucle-OS follows the same bottom-up layered architecture as [FerrumOS](https://github.com/VyomKulshrestha/Ferrum-OS). Each layer is a separate Rust crate with well-defined responsibilities and clean interfaces to adjacent layers. Dependencies flow toward foundational crates — lower layers never depend on higher application layers.

## Layer Dependency Graph

```text
nucle-cli
├── nucle_agent ───────────────→ nucle_vfs
├── nucle_blockdev ────────────→ nucle_codec, nucle_ecc, nucle_synth,
│                                nucle_durable
├── nucle_hardware ────────────→ nucle_lang, nucle_durable
├── nucle_lang ────────────────→ nucle_vfs, nucle_codec, nucle_synth
└── direct core dependencies ──→ nucle_codec, nucle_ecc, nucle_index,
                                 nucle_synth, nucle_vfs, nucle_durable

nucle_lsp ─────────────────────→ nucle_lang
nucle_playground ──────────────→ nucle_demo_core, nucle_lang
nucle_wasm ────────────────────→ nucle_demo_core, nucle_lang
nucle_demo_core ───────────────→ nucle_codec, nucle_ecc, nucle_synth

nucle_vfs ─────────────────────→ nucle_index, nucle_ecc, nucle_codec, nucle_synth,
                                 nucle_durable
nucle_index ───────────────────→ nucle_ecc, nucle_codec, nucle_synth
nucle_ecc ─────────────────────→ nucle_codec, nucle_synth
nucle_synth ───────────────────→ nucle_codec
nucle_codec                     (foundation)
nucle_durable                   (foundation: files, no DNA)
```

This graph reflects normal (non-dev) dependencies from `cargo metadata`.
Dependencies flow toward lower-level crates; no core layer imports a higher
application layer.

`nucle_lang`'s desktop execution backend is a default `runtime` feature. The
browser build disables that feature, retaining lexer/parser/type checking,
simulation, formatting, and playground analysis without pulling the desktop
VFS, file locks, or encryption stack into `wasm32-unknown-unknown`. CLI/LSP and
native library users keep the runtime feature by default.

## NucleScript Language Layer

`nucle_lang` is the NucleScript compiler crate. It sits above the VFS and turns
`.nsl` source files into NucleOS operations:

```text
NucleScript source (.nsl)
    → lexer
    → parser / AST
    → semantic + biological constraint checks, including
      compile-time if/for desugaring (typeck::check_and_desugar)
    → interpreter (codegen::execute_program) → NucleOS syscalls
    → bio-aware MIR → redundancy/profile optimizer
                    → no-hardware plan or hardware requests
```

`nucle run` interprets the checked program itself, one declaration at a
time, top level and function bodies through the same
`codegen::exec_declaration`. The MIR is a summary of the top-level
operations for `nucle explain` and for the hardware requests; the run does
not go through it, and `nucle plan` takes only its simulated pools from
there. It used to: the
interpreter walked the program and took the next operation off a list
lowered from the MIR at every statement, so a declaration that lowered to
nothing, such as a pipeline without a store, left every later statement
doing the operation of the one after it. The two still have to agree on what
a store writes, so they share the two rules that decide it:
`middle::redundancy_written`, the parity for a profile and coverage, and
`middle::lower_pipeline`, what a pipeline's steps come to.

The compiler currently supports declarative pool definitions, store/retrieve
operations, simulation options, pipeline programs, DNA-native `Sequence`
literals such as `seq"ATCGATCG-GCTAGCTA"`, probabilistic pool annotations
such as `Pool<Illumina, 0.35%>`, compile-time `if`/`for` control flow
with comparison/boolean operators (`==`, `!=`, `<`, `>`, `<=`, `>=`, `&&`,
`||`, `!`), and `Result<T, E>`/`?` for genuinely catchable VFS failures
(see below). Sequence literals are validated at compile time for DNA
alphabet, GC balance, homopolymer length, and hairpin-prone palindromes.
Probabilistic pool bindings are checked for profile/state compatibility and
propagate an error budget through consensus recovery. Effect checking
classifies operations as `Pure`, `Synthesis`, `Sequencing`, or
`Destructive`; hardware effects require `confirm hardware`, and destructive
effects require `confirm physical_key`. Redundancy that is too low for the
pool's profile and the store's coverage is raised, by the same rule for a
statement, a `let`, a function's body and a pipeline, when the program runs
and in the no-hardware plan.

All three grammar-level codecs execute through the VFS backend. A pool-level
`codec: Fountain` controls ordinary `store` operations, while a pipeline's
`encode "..." using Fountain` controls its lowered store call; both map to
`CodecKind::Fountain`, persist `dna-fountain` plus the representation's exact
`FountainConfig`, and decode through the recorded metadata. The runnable
[`fountain_roundtrip.nsl`](examples/fountain_roundtrip.nsl) example exercises
both paths, and its pipeline performs a real byte comparison after VFS
readback. This intact-set roundtrip is narrower than an arbitrary-loss
guarantee: a stored Fountain file survives any two lost droplets, outer
Reed–Solomon always corrects `2*errors + erasures <= parity_count` strands of
a stripe, and any recovery beyond both depends on what the damage is (see
[Reed-Solomon over strand bases](#reed-solomon-over-strand-bases)) and on the
surviving Fountain equations having full rank.

`if` and a `for` over a list are resolved entirely inside
`typeck::check_and_desugar`, before any of that MIR/optimizer/backend
machinery runs — before `Result<T, E>`/`?` (below) existed, NucleScript's
execution model was "compile a static plan, then run it," with no runtime
branch or loop anywhere in a compiled program. `for f in files of pool` is
the exception: the checker keeps it, and `codegen::run_files_loop` walks
the pool's files when the program reaches it, running the body like a
function body once per file. A closure's body is resolved like any other,
when the `let` holding the literal is checked, and the literal in the
returned `Program` carries the resolved body.
`check_and_desugar` evaluates each `if` condition once and keeps only the
taken branch (closer to `#[cfg(...)]` than a real conditional; the untaken
branch is checked on a copy of the checker and its errors become
`E-IF-UNTAKEN-BRANCH` warnings), and unrolls each `for` into one copy of its
body per item (`TypeChecker::check_for`). The loop variable becomes the item
in each declaration as it is checked, and not in the whole body beforehand,
because only then is it known which names something in between has taken. If
something in the body takes the item's own name, the item is bound to a
second one before the loop (`names::second_name`, which has a character in it
that no identifier has), and the copies say that one. Plans, hardware
requests and messages show the first. The
result is a plain, control-flow-free `Program` — `middle` never sees an
`if`/`for` node at all. See
[docs/grammar.md](grammar.md#control-flow-if--for) for the full semantics
and a worked example.

### Whole-program name and value soundness

Top-level function signatures are collected before any body is checked,
so forward calls and mutually recursive signatures resolve independently
of declaration order. Effect analysis uses a least fixed point for call
cycles: a recursive back-edge contributes no new effect, while any real
hardware/destructive operation in the cycle still propagates normally.

Value checking covers every expression context, not only probabilistic
`Pool` bindings. Ordinary `let` annotations, function and closure
arguments, nested calls, and every non-`Void` implicit return are checked
against their declared types. Result- and enum-producing calls reuse the
same authoritative arity/generic/argument validator as Pool/scalar calls.
`protect` is a strict `protect(File, Recovery) -> DnaFile` intrinsic and
preserves its input file value at runtime. Scalars likewise compose across
`Ok`, computed `Err`, enum payloads, and match arms.

### Structured error handling (`Result<T, E>` / `?`)

The one place NucleScript actually has a runtime, as opposed to a
compile-time-resolved plan. Before this, `store`/`retrieve`/`delete`
either succeeded or aborted the entire program via a bare `?` inside
`codegen::execute_program` — there was no way for a NucleScript program to
observe, inspect, or recover from an operation failure, and a function
call was purely a compile-time signature lookup (`typeck::TypeChecker::
infer_expr`'s `FunctionCall` arm), never something that actually ran.

`store`/`delete` can now also appear in *expression* position
(`Expr::StoreExpr`/`DeleteExpr`, reusing the exact `StoreOp`/`DeleteOp`
structs the statement form already carries — one grammar, two surface
positions), producing a `Result<T, Str>` a postfix `?` (`Expr::Try`) can
unwrap or propagate to the enclosing function's own `Result` return type.
`middle`/`MirOp` is deliberately untouched by this and stays that way —
it still has zero notion of control flow or function bodies. Instead,
`codegen.rs` gained a small, real interpreter (`eval_expr`/
`exec_function_body`/`call_user_function`, sharing a minimal `value::
{Value, EvalOutcome}` runtime representation with a lighter-weight
narrating counterpart in `sim_backend.rs`) that runs directly off the
already-desugared `Program`, executing a called function's body for the
first time in this compiler's history — Rust's own call stack serves as
NucleScript's; no bytecode VM was introduced. A function's own internal
`?` short-circuit resolves entirely within that function's call: the
caller always sees an ordinary, already-wrapped `Result` value at the
call site, never an automatic propagation of its own.

Backward compatibility here is a build-time guarantee, not a review-time
one: every `Expr`/`Declaration` match this touches has no wildcard arm,
so the new AST variants were a compile error in each of `effects.rs`,
`typeck.rs`, `middle.rs`, `docgen.rs`, and `nucle_lsp/src/backend.rs`
until explicitly handled. A golden-file regression test
(`nucle_lang/tests/result_backward_compat.rs`) additionally pins every
pre-existing example's execution output to what it was on the commit
before this feature landed. See the "Result / Error Propagation" section
of [docs/grammar.md](grammar.md) for the full semantics, plus "Pattern
Matching" below for `match`/`Ok`/`Err`.

**A real, pre-existing gap in this interpreter, closed only later**:
`exec_function_body` originally only ever processed
`Declaration::Let` — a bare statement-form `store`/`retrieve`/`delete`
inside *any* function body (present in the source, type-checked, never
producing the function's own return value) was silently skipped, never
reaching the real VFS, regardless of whether closures existed yet. Fixed
by adding a `Declaration::Operation` arm that reuses the same
VFS-executing helpers the top-level path already had; a statement-form
failure inside a function aborts that function unconditionally (the same
all-or-nothing contract the top-level form always had), which a caller
catches through the ordinary `?`/`match` machinery. Paired with making
`Expr::StringLiteral` a real, unconditional `Value::Str` (previously an
inert placeholder) — what makes a `File`/`Str`-
typed *parameter*'s argument become a real, bound value inside the
callee's own `env`, which `store <ident> into <pool>`'s existing "file
variable" syntax (accepted since it was written, never actually resolved)
now resolves through (`codegen::Source::resolve`). The AST keeps whether
the name was quoted (`ast::FileArg`), since only an unquoted one can be a
variable.

### What a store's names hold

What a name means is decided in one place, `nucle_lang/src/names.rs`: which
names a function's, a closure's, a `match` arm's or a loop pass's scope
starts with, and whether a call through a name reaches a closure or a
function. The interpreter, the effect walk and `operands::check` each keep
something else behind a name (a value, a type and what a call does, a pool),
and pass it to the same functions.

Checking has two parts. `TypeChecker` works out types and resolves every `if`
and loop over a list on the way, in each closure's body too
(`check_closures`, the one place that looks into them). `effects::check` then
walks the result for confirmations and ceilings. It runs on the program the
interpreter gets, except that the branch an `if` does not take is still in it
(`typeck::untaken_branch`), to be complained about and then dropped. `nucle
explain` uses the same walk on the program as written.

`names::Names` is a search tree whose copies share everything with the
original, because a scope is copied for every closure, arm and branch. A
closure 200 deep in others is checked in a few milliseconds, and the time
grows with the number of closures; it used to grow with its cube.

Types do not say everything a `store` needs to know about its two names, so
`operands::check` walks the desugared program after type checking with the
scope the interpreter will have at each point. It warns about an unquoted
file name that is no variable there, and rejects a store into a pool that
exists only while checking. The second follows calls: for each function or
closure passed such a pool it works out, once per combination of pools
passed, whether the body is certain to store into it and which pool it gives
back.

### Checking what a run does against a reference model

`nucle_lang/tests/reference_model.rs` generates random programs as trees,
writes each out as NucleScript, and runs it through the real lexer, parser,
checker and interpreter. A second interpreter in the test, about 300 lines
over the same trees with a map for the variables and a map for the pools,
says what the source means. The two must agree on every store and delete in
order, on whether the run fails, and on each stored file's bytes, version,
parity and noise. The programs mix statements, functions of every return
type, closures, also out of an `Ok` or a call, `if`, the three `for`s,
pipelines, simulated stores and `?`,
and reuse names on purpose: variables, parameters and loop variables are
called what files on disk and declared pools are called, and closures,
parameters, patterns and loop variables what functions and other closures
are. A program that
disagrees is cut down before it is printed. CI runs 150;
`NSL_MODEL_PROGRAMS` runs more.

The language layer now exposes ecosystem-facing integration points:

- `import { ... } from "nuclescript/presets"` validates built-in presets with
  the same resolver shape a package registry can extend.
- `analyze_source` returns serializable diagnostics, optimizer notes, simulation
  steps, and VFS call counts for browser playgrounds.
- `collect_hardware_requests` extracts synthesis, sequencing, and destructive
  requests from effectful MIR so a hardware bridge can submit them without
  changing NucleScript source syntax.

Every declaration/operation in the AST (`PoolDecl`, `LetDecl`, `StoreOp`, and
so on) carries a `Span { line, column, end_line, end_column }`, threaded from
the lexer's token positions through the parser and into every diagnostic
`typeck::check_program` produces. Every diagnostic also carries a stable
`code` (see [docs/errors.md](errors.md)) and, for the most common
undeclared-name mistakes, a "did you mean X?" suggestion via edit-distance
matching against names actually in scope. `nucle check` renders this as a
rustc-style snippet — `file:line:column`, the offending source line, and a
`^^^` underline — and the playground API exposes the same structured data
as JSON, so both the CLI and current editor integration read from one
diagnostic shape, not two that can drift.

> See [docs/grammar.md](grammar.md) for the full formal syntax reference,
> [docs/effects.md](effects.md) for the effect model — including how effects
> propagate through function calls, not just literal operations — and
> [docs/stdlib.md](stdlib.md) for `consensus_vote`/`protect`, NucleScript's
> two built-in functions.

What is written `protect data for guarantee` or `consensus_vote(source,
coverage: N)` runs the built-in function whatever a program declares under that
name (`names::BuiltIn`): no other call can be written with it.

`consensus_vote` and `protect` are ordinary `FunctionTable` entries
(`stdlib::builtin_functions`), not separate AST nodes with their own
hardcoded type-checking/effect logic. The parser still accepts their
existing keyword-sugar surface syntax (`consensus_vote(source, coverage:
N)`, `protect data for guarantee`) but desugars both directly to
`Expr::FunctionCall` at parse time, so arity checking, effect propagation,
and "did you mean X?" suggestions all flow through the exact same path a
call to a user-defined `fn` does — `effects::function_table` seeds a
program's function table from the built-ins before overlaying its own `fn`
declarations, and `typeck::TypeChecker::lookup_function` does the same for
type-checking. `consensus_vote`'s actual return type still needs one
narrow, explicit intrinsic-recognition branch
(`TypeChecker::infer_consensus_vote`), because its result genuinely
depends on its *argument values* (the source binding's inferred error
rate, the requested coverage) — a real compiler-level computation no
fixed declared signature could express, not something the shared
function-call machinery skipped by accident.
`simulate`/`synthesize`/`sequence` stay as dedicated grammar forms rather
than joining the stdlib, since their `confirm hardware` effect-
confirmation semantics are load-bearing enough to want a real grammar
production of their own.

A TextMate grammar for `.nsl` files lives at
`editors/vscode/nuclescript/syntaxes/nuclescript.tmLanguage.json`, derived
from `docs/grammar.md`/the actual keyword sets in `lexer.rs`/`parser.rs`
(not invented independently), and is snapshot-tested against every file in
`docs/examples/` (`vscode-tmgrammar-snap`) so grammar/compiler drift shows
up as a diff. This is purely presentational; live diagnostics, hover, and
navigation come from the language server below.

### Generics (`fn name<T>(...)`)

Resolves entirely at type-check time, with no runtime representation —
neither classic monomorphization (generating a fresh copy of code per
concrete type) nor dynamic dispatch, because this codebase's actual
constraints make both unnecessary: `Profile` (`Illumina`/`Nanopore`/`Twist`/`IDT`) is a closed, flat
enum with no subtyping anywhere in the language, so variance never comes
up, and effect classification (`effects.rs`) never inspects a pool's
profile at all — every operation already behaves identically across all
three. Concretely: `PoolState` (the state slot inside `Pool<...>`) gains
a fourth variant, `Var(String)`, an unbound type parameter that a
generic function's body is type-checked against exactly once, opaquely —
the *existing* fallback typeck already uses when it needs a concrete
`Profile` but only has a non-`Profile` state (`Amplified`/`Recovered`)
absorbs `Var` for free, with zero new code, since it was already a
wildcard. At each call site, `infer_expr`'s `FunctionCall` arm unifies
every `Pool<T>`-typed argument against the parameter's `Var`, building a
substitution used only to (a) catch the same type parameter being bound
to two different profiles in one call (`E-TYPE-PARAM-CONFLICT`) and (b)
resolve a return type that mentions the type parameter to the concrete
type for that specific call. `codegen.rs`'s interpreter (the one added
for `Result<T,E>`/`?` above) needs zero changes — it resolves a function
call purely by name and executes whatever concrete `Value`s were passed,
with no notion of "generic" at any point.

Checking the body only against an abstract `P` left a gap: a diagnostic
that depends on a concrete profile (`E-SIMULATE-CLEANER` compares its
error rate) could never fire inside a generic body. So once
a call's substitution binds every type parameter to a concrete state,
`typeck::TypeChecker::check_instantiation` checks the body twice from the
same starting scope, once with the parameters as declared and once with
the substitution applied, and reports at the call each diagnostic the
concrete run raised that the generic run did not at the same code and
span. That is checking per instantiation, not code generation per
instantiation: nothing is emitted, and the interpreter still sees one
function. A call whose substitution is still abstract (from inside
another generic body) is skipped, since that body's own instantiation
reaches it with concrete profiles. The generic calls a body makes with a
call's profiles wait in a queue (`check_instances`), and each instance is
checked once for the call that leads to it, so a recursive generic
function stops after one and a chain of them costs one check per
function, not one per path through it. Both function and closure bodies go through the same parameter
binding (`bind_param`) and starting scopes (`function_body_checker`,
`closure_body_checker`) as their ordinary checks. See the "Generics"
section of [docs/grammar.md](grammar.md) for the full semantics.

**Explicit type-argument syntax, `name::<Illumina>(...)`**:
seeds the call's substitution map from the explicit arguments (zipped
against the function's own declared `<T, U>` list) *before* the
pre-existing per-argument unification loop runs, reusing the same
`E-TYPE-PARAM-CONFLICT` an ordinary disagreeing argument already reports,
plus a new `E-TYPE-PARAM-ARITY` for the wrong explicit-argument count.
This closes the one real gap the original design left: a type parameter
that appears *only* inside a `Fn(...)`-typed parameter's own signature,
never as a directly `Pool<P>`-shaped argument itself, has nothing for the
named-function argument loop to unify it from (that loop only inspects
`TypeExpr::Pool`-shaped arguments; a `Fn(...)`-typed argument is validated
by a separate helper, `check_fn_typed_arg`, that doesn't feed the outer
substitution map at all) — an explicit type argument is the only way to
call it.

### Enums (`enum` declarations) and general pattern matching

Two related gaps stood open from earlier in the language's development,
named explicitly at the time: a general pattern-matching/exhaustiveness
engine (needing user-defined enums, which didn't exist at all) and
accurate effect analysis through an arbitrary closure call (deferred
separately, and closed later: see "Closures passed to `Fn(...)`
parameters"). This closes the first.

`ast::EnumDecl { name, variants: Vec<EnumVariant>, span, doc }` is a new
top-level declaration, each variant at most one payload
(`Variant`/`Variant(Type)`, mirroring `Ok(T)`/`Err(E)`'s own shape — no
tuple/struct variants). `EnumName::Variant`/`EnumName::Variant(payload)`
(`Expr::EnumConstruct`) reuses the `::` token turbofish already uses,
disambiguated by one token of lookahead (turbofish's `::` is
always followed by `<`; a variant reference's is always followed by an
identifier). `TypeExpr::Enum(String)` is a new type-expression case;
concretely, `parse_type_expr`'s previously-hard-error fallback branch now
treats *any* unrecognized identifier as presumably naming a user enum,
deferring the real validation to typeck (`check_enum`/`enums` lookup)
rather than teaching the parser NucleScript's set of declared names.

**Result unification happens at exactly one layer: matching, not
construction or runtime storage.** The user-facing ask was for `Result<T,
E>`'s existing `match`/`Ok`/`Err` machinery to run through the same
general engine as a real user `enum` — not for `Result` to become
literally an instance of the `enum` mechanism. `Expr::Ok`/`Expr::Err`
stay their own dedicated, unprefixed `Expr` variants, untouched:
`Err`'s payload has a bespoke `Str`-typed restriction (literal, bound
value, or `Str`-returning call) that doesn't generalize to arbitrary enum
variants, and folding construction
into one path would mean either a magic `enum_name == "Result"` special
case or silently dropping that restriction. `Value::Result` similarly
stays a distinct runtime representation; a new `Value::EnumInstance {
enum_name, variant, payload }` is a *sibling*, not a replacement — the
dozens of existing `codegen.rs` sites pattern-matching `Value::Result(Ok
(_)/Err(_))` directly in the hottest, most safety-critical control-flow
path (`?`'s short-circuit, `call_user_function`'s auto-wrap) stay exactly
as they were, compiler-checked and exhaustive, rather than becoming
stringly-typed `variant == "Ok"` comparisons for zero behavioral gain.

The unification lives entirely in `typeck::check_match`/`codegen.rs`'s
`eval_expr` Match arm. `check_match` first resolves what's being matched
via a new `ScrutineeKind` (`Result { ok_ty, err_ty }`, whose two variants
are always exactly `Ok`/`Err`; or `UserEnum { decl }`, a real `EnumDecl`
looked up by name) — through a new `infer_scrutinee_kind`, which tries
the existing, completely unchanged `infer_result_expr` first, and only
falls back to resolving an enum name (from an `EnumConstruct`, an
enum-typed variable, a closure/function call's declared return type, or
a nested `match`) if that fails. Either way, the same four-pass check
runs: shape-check every arm against the scrutinee's own
`declared_variants: &[VariantSignature]` (unknown variant name, wildcard
not last, duplicate arm), exhaustiveness (one arm per declared variant,
or a trailing wildcard), per-arm type-check via
`check_match_arm_general`, then unify every arm's resolved type. `eval_
expr`'s runtime side is unified the same way: a new shared `run_match_
arm` helper extracts `(variant_name, payload)` uniformly from either a
`Value::Result` or a `Value::EnumInstance`, finds the arm whose `variant`
matches (falling back to a wildcard), and evaluates its body in a cloned
environment — bit-for-bit the same outcome for any existing 2-arm Result
match, the core of the zero-regression proof (`result_backward_compat.
rs` re-run completely unmodified, still green).

**Arm order is now free, checked by variant name rather than
position** — a deliberate, confirmed behavior change from the fixed
Ok-then-Err order originally required (`match r { Err(e) => ...,
Ok(v) => ... }` is now exactly as valid as the reverse). `Expr::Match`'s
shape changed accordingly, from four hardcoded fields
(`ok_pattern`/`ok_body`/`err_pattern`/`err_body`) to `{ scrutinee, arms:
Vec<MatchArm> }`, `MatchArm { variant: Option<String>, binding:
Option<String>, body, span }` (`variant: None` is the wildcard) — a real,
compiler-enforced breaking change that turned every existing `Expr::
Match` construction/destructuring site across the workspace into a
compile error until updated, the same forcing function every prior
feature relied on.

**The old cross-arm-context trick, correctly generalized.**
Re-reading the old "hand the `Err` arm the `Ok` arm's own resolved value
type" logic closely revealed it never actually needed a sibling arm's
*resolved* value at all — only the scrutinee's own *declared* Ok-side
type, already fully known statically before any arm is checked. So the
N-arm generalization turned out simpler than an accumulator-based
"resolved so far" threading: `check_match_arm_general` receives the full
`declared_variants` list as static context up front, and `Ok(pattern) =>
Ok(pattern)`/`Err(pattern) => Err(pattern)` resolve by looking up the
other of `Ok`/`Err` inside it directly. The general `EnumName::Variant
(pattern) => EnumName::Variant(pattern)` re-wrap needs no "other side" at
all — just its own variant's declared payload type.

**A real, user-flagged limitation fixed properly, not worked around.**
`check_match_arm_general`'s dispatch for "a nested `match` as an arm's
body" originally only accepted an inner match whose *own* resolved type
was Result-shaped — an inner match whose every arm already used `?`
(producing a bare, unwrapped value) was rejected with
`E-MATCH-ARM-UNTYPABLE`, even though the outer match's own dispatch
handles a bare bound name fine. Generalized to delegate directly to
`self.check_match(body, span)` and accept whatever it resolves to —
Result-shaped, enum-shaped, Pool-shaped, or already-bare — a strictly
more general and correct fix, verified not to break any existing test.

**Two real gaps surfaced by hands-on testing of the shipped example, now
both closed.** (1) Enum-typed
function/closure parameters were invisible to scope — no `LetDecl`
registers a parameter, so the existing `pool_bindings`/`result_bindings`
convention had no equivalent for an enum-typed parameter until a new
`enum_bindings: HashMap<String, String>` field was added, populated in
`check_let`'s new `Expr::EnumConstruct` branch and both param-seeding
loops (`check_function`/`check_closure_body`). (2) Scalar values are now
inferred uniformly across `Ok`, `Err`, enum payloads, and match arms:
string literals, bound `Str` values, and validated scalar-returning calls
all compose without special-case syntax, and codegen evaluates computed
`Err` messages into a real runtime `Result::Err`.

`effects.rs`/`middle.rs`/`sim_backend.rs` all generalized their `Expr::
Match` handling from two hardcoded arms to a fold over `arms` (effect =
join across scrutinee + every arm; confirmation = AND across all of them
— the same conservative "every declaration in this join counts" rule
`if`/`?` already follow); `sim_backend.rs`'s `narrate_result_expr` in
particular has a real, not-compiler-enforced wildcard `_` arm (same as
before this step), so its generalization was written and verified
explicitly rather than relying on the compiler to force it.
`formatter.rs` needed *zero* changes — its existing token-based rules for
braces/commas/keywords were confirmed, by direct testing, to already
generalize correctly to `enum` declarations, `EnumName::Variant`
construction, and N-arm `match` bodies. See the "Enums"/"Pattern
Matching" sections of [docs/grammar.md](grammar.md) for the full surface
semantics, and
[`docs/examples/recovery_plan.nsl`](examples/recovery_plan.nsl) for a
complete, runnable example exercising a user enum, a nested match, and
exhaustiveness via a trailing wildcard.

### Closures (`Fn(...)` / `fn(params) -> T { body }`)

The capture-semantics question this was originally deferred over ("by
value or by reference? what does capturing a mutated-in-place pool even
mean?") turned out to have a structural, not chosen, answer: every `let`
binding in NucleScript is single-assignment, so there is no "later
mutation" a by-value/by-reference distinction could ever observe --
capture-by-snapshot is simply correct here, not a design compromise.
Separately, pools are never mutated *as bindings* -- `store`/`delete`
reference a `pool` *declaration* by name (always globally visible),
never a captured probabilistic binding -- and have no runtime `Value`
representation at all, so "capturing a pool" was never a coherent
runtime operation to begin with. Capture in `codegen.rs`'s `eval_expr`
is therefore just one `env.clone()` at the point a closure literal is
evaluated (`Value::Closure`'s `captured_env` field) -- nothing to
filter, since `env` already only ever holds `Value`-representable
things (a captured `Pool`/`Strand`/`Sequence` binding, if present at
all, is an inert `Value::Unit` placeholder, exactly as harmless to
capture as it already is to pass around anywhere else).

Calling a closure reuses the *existing* `name(args)` surface syntax
(`Expr::FunctionCall` is completely unchanged) -- typeck's `self.closures`
map and the runtime's `env`-before-`funcs` lookup both resolve a
closure-bound name *before* falling back to the global function table,
so a call site looks identical whether `name` is a top-level `fn` or a
local closure.

**Self-recursion — the one genuine runtime bug found in this
whole language's development, not a design gap.** `codegen.rs`'s
`call_closure` always started a call's own `env` fresh from
`captured_env`, the snapshot `Expr::Closure` takes at evaluation time --
*before* its enclosing `let` finishes binding, so `captured_env` never
contains the closure's own name. A self-recursive call therefore actually
resolved to "internal error: undeclared function," silently wrapped into
a `Value::Result(Err(...))` with no VFS step to show for it -- close
enough to a real, caught failure that a first hand-verification pass
misread it as the self-recursion actually working (one real failure plus
one silently-swallowed internal error looks identical to two real
failures unless you check the count). The real bug surfaced two ways: an
automated test asserting the *count* of real steps failed outright, and
once fixed, the fix immediately produced a stack overflow on the existing
example -- a closure retrying the exact same failing operation with no
changing state now genuinely recursed, forever, since nothing ever made a
later attempt behave differently. Fixed by having `call_closure` insert
the closure into its own fresh `env` before running its own body -- on
*every* call, not just the first, which is what makes arbitrarily deep
recursion work rather than one level. The name it goes in under is the
one its `let` gave it (`value::Closure::own_name`). It was first the name
the call was made through, which for a closure passed to a parameter is
the parameter's: that hid whatever the body meant by the same name. The
shipped example was redesigned alongside the
fix to retry into a genuinely different fallback target on the second
attempt, so the recursion is real *and* terminates.

**Generic closures, `fn<T>(...)`**: `Expr::Closure` gained its
own `type_params: Vec<String>`, mirroring `FunctionDecl`. Because a fresh
type-parameter name is only recognized inside a closure literal's own
declared `<...>` list at parse time (not inferred from surrounding
context), a generic closure is only expressible nested inside an
already-generic enclosing function/closure sharing the same
type-parameter name -- the parser's `type_params_in_scope` now *merges*
with the outer scope in both `parse_function_decl` and the new
`parse_closure_expr`, instead of clobbering it, since closures can nest
this way. `check_closure_call_args` was rewritten to perform the same
`PoolState::Var` unification a named function's call-site checking
already does, rather than a flat equality comparison -- surfacing and
fixing a real, latent false-positive `E-ARG-TYPE-MISMATCH` along the way
(a `Pool<Var>`-typed expected parameter was being compared for flat
equality against any concrete argument, which is always unequal).

**`nucle plan` follows the program** the way the interpreter runs it
(`sim_backend::Planner`): one declaration after the other, into every call,
with a scope that knows which file, pool, closure or enum value each name
holds. Scopes and callees go by the interpreter's own rules (`names.rs`), so
a step is listed where the run does it, with the file and the pool the run
would use, and an operation written as an argument is listed like any other.
What only a run knows, such as whether a store worked, leaves every arm of a
`match` on it in the plan, each with what it hangs on (``if `store a.txt into
hot` fails: store b.txt into cold``). What the arms give is kept for both sides
(`Held::Either`), so a step further on that goes by it is listed for each. A loop
over a pool's files goes over those the plan has stored there and those the pool
had before, which `nucle --pool-dir DIR plan` reads from the pool in that
directory. Without one a note names the loop, since the plan is then of a run that
starts with empty pools. A loop whose files hang on such a `match` is shown once.
What is sure to fail ends the plan where it ends the run: a delete of a file that
the pool does not have, or a `store` with `retain` into a pool that declares no
storage conditions, which is not listed. A note says which it was. The monitor
(`nucle_lang/tests/soundness.rs`) compares each generated program's plan with
what it did: every operation is in the plan, in order, and not under a condition
that was not met, and where everything worked the steps that hang on nothing
else are exactly what ran. It does the same with the batch for a lab, and half of
the programs run on a pool that has files from before.

A plan has to end where the program might not, so a call that comes to itself
again from an arm that may not run is listed once. Two calls are the same if they
run the same code with the same arguments and, for a closure, everything it
captured is the same: a closure may have the name of the function it calls, and
two from one literal can do different things. Wherever a call is not followed, a
note says why and what the part left out may do, for example `the plan shows a
call of 'maybe' that can repeat itself only once; what it leaves out may delete
and store`. The effects in it are the checker's, for that call and the closures
it may be of, so a delete is named where one of them has one. Where it is not
known what is called, they are those of the whole top-level declaration.

This is also why no cycle-guard machinery was needed for *mutual*
recursion between closures: capture only ever sees bindings from *before*
the literal's own position, so two independently-`let`-bound closures can
never see each other.

`effects.rs` needed a real change, not just an additive match arm -- the
one place this feature couldn't stay purely additive. Its walk had no
visibility into typeck's per-scope state, so it now takes an
`effects::Scope`: what each name in scope means, and what calling it does
if it holds a closure. A closure is worked out once, where it is written
(`effects::Callable`), and typeck keeps a `Scope` of its own that
`check_let`, `bind_param` and `bind_pattern` add to as they check, which
its confirmation gate reads -- the one place that actually gates
compilation. A `Fn(...)`-typed *parameter*'s call was left as a
real, deliberately open gap at the time (its real body isn't knowable
until runtime, so it was optimistically treated as `Pure`/confirmed, no
worse than the pre-existing "can't resolve, assume Pure" fallback for
any unresolvable name) -- closed by effect-annotated function types,
below -- see the
"Closures" section of [docs/grammar.md](grammar.md) for the full
semantics.

### Closures passed to `Fn(...)` parameters

Inside a function, a call to an unannotated `Fn(...)` parameter can't be
analyzed: which closure arrives is only known where the function is
called, so its effects are worked out there.

- `effects::ProgramEffects` joins into a call's effect the real
  effect of each closure the call passes to an unannotated `Fn(...)`
  parameter of its callee: an inline literal's body directly, a name the
  way a call to it would resolve (a `let`-bound closure, or a parameter
  forwarded from an enclosing function). `run(fn() -> Void { delete "a"
  from archive confirm physical_key })` is Destructive where it is
  called, though `run` on its own is Pure. Annotated parameters already
  contribute their declared ceiling through the callee's body. The
  closure is joined whether or not the callee calls it on every path, the
  same over-approximation an untaken `if` branch gets. Confirmation is
  unchanged: each closure's own operations are already checked where the
  closure is written (`E-DELETE-UNCONFIRMED` and the rest), so a closure
  passed through a parameter never runs anything unconfirmed.

### Effect-annotated function types

The other real gap `Fn(...)`-typed parameters left open: their call
inside a function body couldn't have its effect analyzed at all, since
the concrete closure a caller passes isn't knowable until runtime.
`TypeExpr::Fn` gained a third field, `Option<FnEffectAnnotation>`
(`Hardware`/`PhysicalKey`, mirroring the *only* two confirmation
keywords the language already has -- `confirm hardware` for
`Synthesis`/`Sequencing`, `confirm physical_key` for `Destructive`) --
`None` for every `Fn(...)` type written before this feature, preserving
today's exact behavior unconditionally. Surface syntax reuses the exact
existing `confirm`/`hardware`/`physical_key` tokens
(`Fn(...) -> T confirm hardware`), so no new lexer tokens were needed.

**The soundness argument, and the hole an architecture-review pass found
in the first draft.** The only place a *concrete* closure value is ever
created is an `Expr::Closure` literal -- a parameter, a `let`-bound name,
or a captured name inside a nested closure is always just an alias to a
closure created somewhere else. So the actual invariant needed is: a
call to any `Fn(...)`-typed expression is sound to trust as
`(declared_effect, confirmed=true)` as long as every concrete closure
ever bound into that annotated slot was checked against the ceiling
*once*, wherever it was concretely bound -- not re-derived at the
parameter's own call site. The first draft's design checked this only
for the explicit-argument-passing case; a dedicated review pass found
that a *capture* (an inner closure calling an annotated *outer*
parameter, never passed as an explicit call argument at all) was never
covered, which would have made the ceiling untrustworthy for that case.
The fix, adopted in the final design: run the *same* effect computation
uniformly everywhere a concrete closure is bound into an annotated slot
(`effects::Walk::fits`, for a `let`, an argument and an enum's payload),
always using what the *current* scope says its names do --
this naturally resolves the capture case for free (the enclosing
function's own annotated parameters are already in scope when the inner
closure's effect gets computed) and the *forwarding* case too (an
annotated parameter passed straight through as another function's
compatibly-annotated parameter resolves via its own trusted ceiling,
no real body needed) with no special-casing for either.

Concretely: `effects::Scope::bind_param` binds an annotated parameter to
what its ceiling allows and an unannotated one to a number of its own, and
`Callable` keeps, beside a closure's effects, the numbers of the
unannotated parameters it may call. A call to a closure leaves out the ones
that are its own, since each call fills those, and
`effects::check` asks for `Callable::under_ceiling`, where
calling any of them counts as every effect.

**Deliberately not attempted**: distinguishing `Synthesis` from
`Sequencing` at the annotation level -- the language's own `confirm
hardware` doesn't distinguish them either, and `nucle_hardware`'s
`collect_hardware_requests`/`middle::lower_program` are already strictly
top-level-scoped, never walking into any function or closure body at all
(verified directly: `Declaration::Function` is an explicit no-op there),
so this analysis's output was never going to reach that pipeline either
way, annotated or not. `sim_backend.rs`'s narrator remains genuinely
unable to see through an annotated parameter's call -- a declared
ceiling is not a real body to synthesize a concrete VFS step from; only
whole-program flow analysis (the option not taken) could close that
specific, narrower gap.

**A second, unrelated real bug found while building the verification
example.** A gate in `codegen.rs` decided which top-level `let`s were
evaluated at all, and let through only calls to `Result<_, _>`-returning
functions: a top-level `let result: Void = do_thing()` silently never ran
`do_thing`'s body, stores and deletes included. It was widened to every
return type but `Pool<...>`/`Strand`/`Sequence`/`File`/`Recovery`, which
left the same hole for those five, and is now gone: a top-level `let` is
evaluated like one in a function body.

**Two holes the runtime monitor found later.** The induction above holds
only if the effect computed at each binding site is right, and it was
wrong in two ways that let a closure past its ceiling. The walk saw a
`let`-bound closure only where the checker was standing, so a function
that deleted through a closure it bound itself counted as Pure, and a
closure calling that function fit `confirm hardware`. And the walk kept
only the worst effect, so a closure that both stored and deleted counted
as Destructive and fit `confirm physical_key`, store and all. The walk now
carries the closures in scope through every block (the same walk serves
`effect_summary` and MIR lowering), and keeps
every kind of effect in an `EffectSet`; `effect_satisfies_annotation`
applies to each kind and a ceiling holds only if all fit. The monitor
itself is described in [soundness.md](soundness.md).

A third hole was the induction's own premise: that the walk sees every
closure that can reach a call. A closure returned by a function, or taken
out of an enum, is a value it never sees the body of, and a call through
one counted as Pure, so it fit every ceiling. Such a call now has every
effect (`EffectSet::all`), and so fits no ceiling unless the `Fn` type it
comes through declares one, which the checker enforced where the value
was bound. An unannotated `Fn` parameter is still `Pure` inside its
function, because each call site joins in the closure it passes; to keep
that distinction, unannotated parameters enter the scope as what they
are, and a name found nowhere is the untraceable case. A `let again =
wipe` resolves to `wipe` and an annotated binding to its ceiling, and
`function_table` includes imported functions, so calls into packages
resolve to their bodies.

That `Pure` is right for reporting and wrong under a ceiling. A function
that passes its unannotated parameter on to a `confirm hardware` slot
runs whatever closure its own caller chose under that ceiling, and the
caller's choice is checked against no ceiling at all. So under a ceiling a
call through such a parameter has every effect (`Callable::under_ceiling`).

Two more holes were in what the walk looked at. It skipped a call's
arguments, so `note(delete "a.txt" from archive)` was Pure and its delete
needed no confirmation. And it looked a callee up among the functions, then
the closures, then the parameters, where the checker and the interpreter
take the innermost binding of the name, so a harmless function answered for
a closure of the same name. `effects::Walk` now matches every form of
`Expr` and `Declaration` with no catch-all arm, as does
`TypeChecker::check_operations`, which holds each operation in an
expression to the rules its statement form has; and `Scope` holds one
binding per name. A closure's names are resolved where it is written, once.
Before, each call walked the callee's body again in the scope of the call,
which gave a captured name whatever meaning it had there, and took time
exponential in the depth of calls. `ProgramEffects` now holds one result
per function, found as a least fixed point over the calls between them.

The interpreter had two of the same kind. A closure was entered into its
own environment under the name it was called through, not its own, hiding
whatever its body meant by that name; and what one pass of a `for f in
files of pool` loop bound was still there in the next pass and after the
loop. `value::Closure::own_name` and an environment per pass fixed them.

[soundness.md](soundness.md#the-machine-checked-core) proves in Lean that
these rules, `ceiling_view` included, keep the confirmation, effect-report
and ceiling promises for a core of the language.

See the "Effect-Annotated Function Types" section of
[docs/grammar.md](grammar.md) for the full surface semantics, and
[`docs/examples/effect_annotated_closure.nsl`](examples/effect_annotated_closure.nsl)
for a complete, runnable example -- verified directly with `nucle doc`,
which now shows both functions in the example correctly reporting
`Destructive (confirmed)` rather than the previous, silently wrong
`Pure`.

### Language Server (`nucle_lsp`)

`nucle_lsp` is a thin LSP protocol adapter, not a second compiler: every
answer it gives comes from `nucle_lang::analyze` (`typeck::
check_program_with_symbols` under the hood), the exact same pass `nucle
check` and the playground already run. `typeck::TypeChecker`'s own
scope-tracking (`pools`, `functions`, `strands`, `sequences`, `bindings`)
is exposed as a `SymbolTable` — top-level declaration name/span pairs —
specifically so the language server doesn't re-derive a second, possibly
divergent notion of "what's declared where." `nucle_lsp/src/backend.rs`
implements:

- `textDocument/didOpen`/`didChange` → `publishDiagnostics`, using the
  same `Span`/error `code` every CLI diagnostic already carries.
- `textDocument/hover` — finds the identifier at the cursor by slicing the
  open document's text (not a second AST — the server keeps document text
  in memory and re-parses on every request, since NucleScript programs are
  small and re-parsing is cheap), then looks it up in the `SymbolTable`.
- `textDocument/definition` — same lookup, returning the declaration's
  span as the jump target.
- `textDocument/documentSymbol` — the whole `SymbolTable` as an outline.
- `textDocument/completion` — context-aware keywords, types, profiles,
  codecs, built-ins, and symbols from the compiler-owned table.
- `textDocument/references` and `textDocument/prepareRename`/`rename` —
  whole-document identifier references and a guarded rename that refuses
  keywords, built-ins, and unresolved names.
- `textDocument/semanticTokens/full` — declaration/reference classes for
  functions, variables, types, enums, enum members, parameters, and
  properties, with all LSP positions converted to UTF-16 code units.

Verified with in-memory duplex-pipe integration tests
(`nucle_lsp/tests/diagnostics.rs`) that speaks the real Content-Length-
framed JSON-RPC protocol — not just unit tests of the internal Rust
functions — and cross-checks the published diagnostics against
`nucle_lang::check_source`'s own output for the identical source, so the
server can't silently drift from what the CLI reports.

The VS Code extension (`editors/vscode/nuclescript/src/extension.ts`)
spawns the `nucle-lsp` binary over stdio via `vscode-languageclient` — the
one place in this stack that's TypeScript rather than Rust, kept to
"spawn and connect" with no logic of its own. `src/serverDownload.ts`
resolves which binary to spawn: an explicit `nuclescript.serverPath`
setting, then `nucle-lsp` on `PATH` (local development), then a prebuilt
binary for the current OS/architecture downloaded once from
`.github/workflows/release-vscode-extension.yml`'s GitHub Release output
and cached in the extension's global storage — the path a marketplace
install (no local Rust toolchain) needs.

`src/formatProvider.ts` (Format Document) and `src/runProvider.ts`
(`NucleScript: Run File`) both shell out to a separate `nucle-cli`
binary rather than `nucle-lsp` — different executable, same three-tier
resolution, via `src/cliDownload.ts`. It shares the actual HTTPS
fetch-and-cache logic with `serverDownload.ts` (factored into
`src/download.ts`) but downloads from the main NucleOS repo's own `v*`
release tags instead of `nucle-lsp-v*`, since `nucle-cli` ships as part
of NucleOS itself and is versioned independently of the extension —
`cliDownload.ts` pins a specific tag (`CLI_RELEASE_TAG`) rather than
deriving one from the extension's version. `runProvider.ts` runs
`nucle-cli run <file>` as a VS Code `Task` (`ShellExecution`) rather than
a raw child process, so its output shows up in an integrated terminal
the way a real "Run" command would, and argument quoting is handled by
the Tasks API instead of by hand.

The extension is published on the Marketplace under the `nuclescript`
publisher; see the extension's own
[CONTRIBUTING.md](../editors/vscode/nuclescript/CONTRIBUTING.md) for how
to ship an update (a manual `.vsix` upload, or the CI workflow if
`VSCE_PAT` is configured as a repository secret).

### Formatter (`nucle fmt`)

One canonical, zero-configuration style, `gofmt`-style: there is exactly
one way `nucle fmt` writes a given program, so a diff never contains
unrelated whitespace churn. `nucle_lang::formatter::format_source`
deliberately does **not** print from the AST — the AST drops comments and
normalizes literal spellings by design (see `ast.rs`), so printing from it
would silently delete every `//` comment. Instead it re-renders the real
token stream (`lexer::Lexer`, which already carries each token's
line/column from the lexer's own span-tracking work) plus a small dedicated scan for
comments (the one thing tokenizing discards), consulting the parsed
`Program` for exactly one thing: each top-level declaration's start line,
used to force exactly one blank line between top-level declarations
without splitting a leading doc comment away from the declaration it
documents.

Concretely, formatting keeps every line-break the input already has (no
line-wrapping heuristics for this first cut, matching how `gofmt` leaves
most multi-line constructs alone), recomputes indentation from bracket-
nesting depth, recomputes inter-token spacing from a small rule table, and
collapses blank-line runs to at most one everywhere. Because every rule is
a pure function of (tokens, comments, which line-breaks exist), running
the formatter on its own output is a no-op by construction, verified by
`nucle_lang/tests/formatter.rs` sweeping every file under `docs/examples/`
for both idempotence and "formatting never changes the parsed program."
`nucle_cli`'s `Fmt` command exposes `--check` (CI, exits non-zero if not
already formatted) and `--write` (rewrite in place); `nucle fmt -` reads
the buffer to format from stdin instead of a file, which is what the VS
Code extension's `Format Document`/format-on-save provider
(`src/formatProvider.ts`) shells out to, so there's exactly one formatting
implementation rather than a second one duplicated in TypeScript or the
language server.

### Test runner (`nucle test`)

`test "description" { ... }` (`ast::TestDecl`) is a named block of
declarations; `assert <condition>` (`ast::AssertOp`, valid anywhere a
declaration is, not just inside a test) is evaluated by the *exact same*
`typeck::TypeChecker::eval_condition` an `if` condition uses — there's no
separate assertion DSL, reusing `if`'s own existing
comparison operators. That's also why an assertion is checked at
type-check time rather than deferred to some later "runtime" phase:
NucleScript's probabilistic properties (a pool binding's inferred error
rate) are deterministic formulas computed at compile time already, not
something measured empirically, so there's nothing for an assertion to
wait for. A false assertion is reported as an ordinary `E-ASSERTION-FAILED`
diagnostic at its own span — `nucle check` surfaces one anywhere in a
program as a real bug on its own, with no dependency on `test_runner.rs`
at all.

`nucle_lang::test_runner::run_tests` is what turns that into pass/fail per
test: it runs `typeck::check_and_desugar` once over the whole program (a
*real* compile error anywhere — anything other than a failed assertion —
aborts the entire run before any test executes, the same way a type error
in a Rust test file stops `cargo test` from running anything), then for
each `TestDecl` in the desugared output, groups every `E-ASSERTION-FAILED`
diagnostic whose span falls within that test's line range into its
result. Independently, it builds a small "virtual program" per test (the
file's own non-test top-level declarations — pools, lets, functions — plus
that one test's body) and runs it through the exact same
`codegen::compile_program`/`execute_program` path `nucle run` uses,
against a fresh `NucleOS` instance per test for isolation — so a test can
also catch a genuine VFS failure (a `retrieve`/`delete` erroring out), not
just a failed assertion. `nucle_cli`'s `Test` command reports `cargo
test`-style pass/fail output (or `--json`).

With `--json`, a command prints one JSON value on standard output and nothing
else there. One that fails exits with 1 and prints `"ok": false` and an `error` with
a `message`, which is on standard error too, and beside them whatever it has: the
files that `restore` did write, for one. An answer that is a list otherwise is under
`results` then. The same goes for a command line that is refused, with exit code 2.
Only `check` and `test` have what is wrong with a program as diagnostics. A command that
reads a NucleScript file always prints a value, with `ok`, which is what the exit status says, and `language`. `check` adds
`diagnostics`, and so do the others but `test`, which has them as
`compile_errors`:

| Command | Also has |
|---|---|
| `test` | `results`: `name`, `passed` and `failures` with `message`, `line` and `column` |
| `run` | `steps`, `simulated` (files that were only simulated), `pool` (its status at the end), `pool_dir`, `saved` and `files_in_memory_only` |
| `plan` | `notes` and `steps`: what each is under `step`, its fields, and under `when` what it hangs on, outermost first |
| `fmt` | `file`, `formatted`, and `content`, or `written` with `--write` |
| `doc` | `file`, and `content`, or `output` with `--output` |
| `explain` | `notes` and `declarations`: `name`, `kind`, `effect` (the worst), `effects` and `confirmed` |

`fmt` and `doc` have `diagnostics` only if the file does not parse. Where
something stops them, `run`, `plan`, `explain`, `fmt` and `doc` have an `error` with a
`message` and, if a statement failed in a run, its `line`.

The VS Code extension now wires `nucle test --json` into a native
`TestController`. A brace/string/comment-aware discovery pass registers
top-level `test "..." { ... }` blocks in source order; runs save dirty
documents, invoke the resolved `nucle-cli`, map failed test spans back to
source, stream output, and honor cancellation. The discovery/parser layer
has its own Node unit tests so editor behavior is verified without
requiring an Extension Host process.

### Doc comments and `nucle doc`

`///` is a real, distinct token (`lexer::TokenKind::DocComment`), not a
plain `//` comment with an extra slash discarded during tokenizing.
`parser::Parser::consume_doc_comment` accumulates every consecutive `///`
line immediately before a declaration into one `\n`-joined string, and
attaches it to a `doc: Option<String>` field -- present only on
`PoolDecl`/`StrandDecl`/`SequenceDecl`/`FunctionDecl`/`PipelineDecl`, the
five kinds of declaration with a real name and signature worth looking up
in generated docs. A `///` before anything else (a `let`, an operation,
`if`/`for`/`test`) is rejected with a parse error naming the offending
keyword (`reject_doc_comment`) rather than silently discarded — there's
no field to attach it to, so it's always a mistake worth surfacing.

`docgen::generate_docs` walks a `Program`'s top-level declarations of
those five kinds and renders one Markdown document, grouped by kind: each
entry gets its doc text (if any), its real NucleScript signature (not a
paraphrase), and its effect (via the same `effects::decl_effect_info` the
playground/`nucle explain` use, so a function that ends up `Synthesis`
because it calls `store` shows that, not just its declared return type).
An *un*documented declaration still gets an entry — the output is meant
to be a complete reference, not just whatever a program's author
remembered to comment. `nucle doc <source> [--output <file>]` exposes this;
default is stdout.

### Project scaffolding (`nucle new`)

`nucle new <name>` creates a directory with `main.nsl` (a self-contained
probabilistic-pool program that needs no external sample file, so `nucle
check`/`nucle run` succeed against it completely unmodified), a
`README.md` with the basic command reference, and an empty `nucle.lock`
(`lockfile::LockFile::default()`, serialized the same way `nucle package
lock` writes a populated one) — ready for `nucle package install` to
start populating once the project actually depends on something.

## NucleScript Playground

The interactive playground has four tabs, each backed by the real engine rather than reimplemented or mocked logic, and ships two ways from the same source:

- **`nucle_wasm`** compiles the compiler frontend/codec/ECC/noise engine to `wasm32-unknown-unknown` via `wasm-bindgen` and runs it entirely client-side — no server at all. It disables `nucle_lang`'s default desktop `runtime` feature, so browser analysis does not pull `nucle_vfs`'s file locking and at-rest encryption dependencies into WASM. Live at [nuclescript.github.io/playground](https://nuclescript.github.io/playground/), rebuilt and redeployed to GitHub Pages by `Nuclescript/playground`'s `.github/workflows/pages.yml` on every push.
- **`nucle_playground`** is a thin `tiny_http` HTTP server exposing the same operations over `POST /analyze`, `/benchmark`, `/pipeline-demo`, `/shelf-life`, for anyone who wants a native binary instead of a browser tab. It reads at most 1,048,576 bytes of a request.

Both frontends call into the exact same logic — `nucle_wasm` and `nucle_playground` both depend on `nucle_demo_core` (a pure, I/O-free crate holding the benchmark and pipeline-visualizer implementations) plus `nucle_lang::playground::analyze_source` for the Write & Run tab, so there is one implementation to keep correct, not two that can drift.

- **Write & Run**: returns `PlaygroundReport` as JSON containing compiler diagnostics, simulator steps, and optimizer notes — the same `analyze_source` API `nucle check --json` uses.
- **Benchmark Explorer**: accepts `{ codec, profile, redundancy, data }` and returns density, GC distribution, homopolymer violations, and an estimated cost — all from `nucle_codec::benchmark` — plus a `recovery_probability` computed by actually running Reed-Solomon parity + `NoiseEngine` simulation + decode across 20 trials. The frontend debounces control changes (codec/profile/redundancy sliders) and re-runs live.
- **Pipeline Visualizer**: encodes real input via `TernaryCodec`, adds RS parity, runs it through `NoiseEngine` at 10 reads per strand, and returns per-strand before/after sequences (one sample read each), how many reads survived, whether the strand's consensus came out exact, and drop/corruption flags so the frontend can animate encode → noise → recovery. Recovery is attempted for real (`vote_groups`, then `rs_decode_voted`, then codec-decode, the path `dna_read` takes), and a failure shown in the UI is a genuine failure at that redundancy/profile, not a scripted outcome. It used to decode a single read per strand; at Illumina and Nanopore noise that left more wrong strands than Reed-Solomon parity covers, and 20 of 20 test messages failed for both. With coverage and consensus, 20 of 20 recover under Illumina and 18 of 20 under Nanopore at redundancy 3. The noise seed comes from the message, so a message replays the same run and different messages see different noise.
- **Shelf Life**: accepts `{ medium, celsius, strand_len, data_strands, parity_strands, copies_per_strand, target_percent }` and returns the break rate, strand half-life, shelf life, a 48-point log-spaced recovery-versus-age curve and a four-temperature comparison, all from `nucle_synth::decay` (see "Storage decay" above).
- **Frontend**: A single glassmorphic dark-themed page with tab navigation between the four modes; the tab bar scrolls sideways on narrow screens instead of clipping tabs; plain HTML/JS, no build tooling. The WASM build's copy (`nucle_wasm/www/index.html`) calls straight into WASM functions instead of `fetch()`-ing a server, but is otherwise the same UI.
- **`wasm32` portability note**: `std::time::Instant`/`SystemTime` panic unconditionally on `wasm32-unknown-unknown` ("time not implemented on this platform"). `nucle_codec::benchmark` uses the [`web-time`](https://docs.rs/web-time) crate instead — a drop-in replacement that re-exports `std::time` unchanged on every other target and backs it with `Performance.now()` in the browser — so the same timing code works natively and in WASM.
- **Published standalone**: A self-contained snapshot of this workspace (verified to build independently from a fresh clone) is published at [github.com/Nuclescript/playground](https://github.com/Nuclescript/playground). For zero setup, prebuilt Linux/Windows/macOS binaries of `nucle_playground` (frontend embedded via `include_str!`, no external files needed) are published on that repo's [Releases page](https://github.com/Nuclescript/playground/releases) via a tag-triggered GitHub Actions workflow — free to run and host, since public-repo Actions minutes, Pages hosting, and Release storage all have no cost.

## Biological Constraints

DNA chemistry sets limits that a strand should stay within. Only Fountain's data
strands are screened against them when they are made; the other codecs keep some
by construction, and `nucle hardware order` checks the oligos of an order:

| Constraint | Value | Reason |
|-----------|-------|--------|
| GC Content | 40–60% | Synthesis fidelity, PCR amplification balance |
| Homopolymer max | 3 bases | Sequencing accuracy (especially Nanopore) |
| Secondary structure | No palindromes > 6 nt | Prevents hairpin formation during PCR |
| Strand length | 150–200 nt typical | Synthesis yield vs. data density tradeoff |

## Error Channel Model

[channel.md](channel.md) describes the simulated channel: what happens to a
strand from synthesis to reads, the real pools its numbers come from, and how
its reads compare with those of pools it was not fitted to. In short, a strand
is lost because the tube held no molecule of it or the sequencer drew no read,
and errors made in synthesis are in every read of a molecule.

### Measured array-pool channels

Two profiles, `array-hifi` and `array-lofi`, come from the raw reads of one
study. Gimpel, Remschak, Stark, Heckel and
Grass ("Comparison of state-of-the-art error-correction coding for
sequence-based DNA data storage", Nature Communications 2026; ENA study
ERP173549 / PRJEB90546) synthesized one benchmark pool of 11,293 129 nt
oligos, twelve codec configurations including Fountain, Goldman, Yin-Yang and
HEDGES, under a high-fidelity and a low-fidelity scenario and sequenced both
on an Illumina iSeq 100 (2×150). Every read pair of runs ERR15127739 (high
fidelity, 692,992 assigned pairs) and ERR15127744 (low fidelity, 1,041,806)
was assigned to its reference by 12-mer voting and aligned with a banded edit
distance, with indels left-normalised so that both mates of a pair can be
compared. An error both mates share is in the molecule (synthesis or PCR);
the single-read rate minus the shared rate is what the sequencer added. The
460 Goldman-pool references built from near-identical tandem repeats cannot
be placed unambiguously and are excluded, leaving 10,833.

![Per-base error along the oligo, by sequencing cycle, against the old defaults, by homopolymer length, and coverage spread for the two ERP173549 pools](images/erp173549_error_profiles.png)

*(a, b) Read-1 error per position, single read (solid) and both mates
agreeing (dashed). (c) Substitutions per sequencing cycle. (d) Molecule-level
rates and the read-1 sequencing-attributed rates (squares) against the
Twist and Illumina defaults before this change. (e) Indels by homopolymer run
length. (f) Reads per oligo over the mean.*

| Read 1, per base | `array-hifi` | `array-lofi` |
|---|---:|---:|
| Substitution | 0.075% | 0.98% |
| Insertion | 0.0056% | 0.10% |
| Deletion | 0.028% | 0.43% |
| Error-free reads | 91.0% | 19.3% |
| Share of errors both mates show | 74% | 95% |
| Dominant substitutions | G>T, about a quarter | transitions, about 70% |
| First-base substitution factor | 6.5× | 1.33× |
| σ of ln(reads per oligo) | 0.77 | 1.14 |
| Oligos with no reads | 81 | 58 |

`HardwareProfile::ArrayHighFidelity` and `ArrayLowFidelity` carry these
numbers, and `MeasuredFeatures` the structure behind them: a 4×4 substitution matrix in place of a uniform choice
of wrong base, linear 5′→3′ ramps for each error type, the first-base spike,
and deletion and insertion factors for homopolymer runs of 1 to 6+ (the
high-fidelity pool deletes 2.4× more often inside runs of 6 or more).
Coverage is the other half of the measurement: real pools do not give every
oligo the same number of reads. How uneven these two are, and how many strands
they lose when few copies are taken, is in [channel.md](channel.md).
`nucle_synth/tests/measured_channel.rs` checks the simulated rates, spectrum
and homopolymer ratio against the measurements.

The same runs corrected the Illumina profile. On the high-fidelity run,
where the molecules are clean enough to separate the two sources, the
sequencer added 2.8 × 10⁻⁴ (R1) to 7.1 × 10⁻⁴ (R2) substitutions per base
but only 2.8 × 10⁻⁶ to 1.9 × 10⁻⁵ insertions and deletions, 5 to 40 times
below the 10⁻⁴ the profile had used. Illumina indels are now 10⁻⁵ each. (On the
low-fidelity run the subtraction leaves up to 1.3 × 10⁻⁴ for R1 deletions,
but there 95% of all errors are shared and the remainder is small against
them.)

The reads of both runs, up to 30 read-1 inserts per reference, also test the
decoder directly; see [Measured on real Illumina reads](#measured-on-real-illumina-reads).

### Storage decay

The table above covers writing and reading. Between the two, stored DNA
breaks: each phosphodiester bond fails as a first-order process, and a strand
with any break cannot be amplified because PCR needs both primer sites on one
molecule. `nucle_synth::decay` models this with the Arrhenius law
`k(T) = k_ref · exp(−Ea/R · (1/T − 1/T_ref))` and published kinetics:

| Medium | Ea | Reference rate | Source |
|---|---:|---|---|
| `encapsulated` (dry, anoxic capsule) | 197 kJ/mol | 3.82 × 10⁻¹⁵ breaks/nt/s at 25 °C | Coudy et al., PLoS ONE 2021 |
| `bone` (buried fossil bone) | 127 kJ/mol | 5.50 × 10⁻⁶ breaks/nt/year at 13.1 °C | Allentoft et al., Proc. R. Soc. B 2012 |
| `silica` (silica particles, 50% humidity) | 155 kJ/mol | 2.9 × 10⁻⁸ breaks/nt/s at 70 °C | Grass et al., Angew. Chem. 2015; Heckel et al., Sci. Rep. 2019 |

A molecule of `L` nucleotides survives `t` years with probability
`exp(−k·L·t)`. A sequence is lost when the sample held no copy of it or every
one has broken. `--copies` is the average, and strands get more or fewer, as in
a pool from Twist ([channel.md](channel.md)): at 10 copies 0.9% of them have
none on the first day. A file is lost when more sequences are gone than its
Reed-Solomon parity can rebuild, a binomial tail.
`ShelfLifeQuery::shelf_life_years` bisects for the age at which whole-file
recovery falls below a target probability. In the noise engine,
`SimulationConfig::with_storage` breaks molecules before they are amplified, at
the same rates, and damages bases of those that are left.

All three are extrapolations: Coudy measured at 100–140 °C, Allentoft's
activation energy comes from in vitro depurination between 45 and 80 °C, and
Grass aged silica at 70 °C. No paper states silica's rate per nucleotide, so
it is derived: Grass et al. stored 158 nt strands in silica for a week at
70 °C and 50% relative humidity, and Heckel, Mikutis and Grass (Sci. Rep.
2019) describe that treatment as four half-lives, which gives a strand
half-life of 1.75 days and 2.9 × 10⁻⁸ breaks per nucleotide per second. W. D.
Chen's 2019 ETH Zurich thesis tabulates the same data as 4.37 × 10⁻⁶ s⁻¹ for a
150 nt strand, the same per-nucleotide rate, and with Ea = 155 kJ/mol the
week equals about 2,000 years at 9.4 °C, the figure Grass et al. give. Two
independent readings of Grass's data put a 150 nt strand's half-life at 8
years at 25 °C (Coudy et al. 2021, Fig. 6) and 540 years at 10 °C (Doricchi et
al., ACS Nano 2022, Table 1); this model gives 18 and 500, so treat the rate
as good to about a factor of 3. All of these measure the PCR-amplifiable
fraction, which is what the survival model counts. `StorageMedium::Custom`
accepts any other measured kinetics.

## Codec Strategies

### Ternary Rotating Cipher (Goldman et al., 2013)
- Converts binary → base-3 (ternary)
- Rotating mapping rule eliminates all homopolymers by construction
- Overlapping segments provide natural redundancy
- Density: at most 1.33 bits/nucleotide, 6 bases for each byte, before indices and primers

### DNA Fountain (Erlich & Zielinski, 2017)
- Luby Transform (LT) codes applied to DNA storage
- `encode_batch(data, start_seed, count)` returns an exact screened batch and
  the next seed, allowing deterministic continuation without repeated droplets
- NucleOS can materialize a larger batch as a new immutable version with
  `extend-fountain`, preserving the prior representation and history
- Reversible seed/payload whitening makes constraint screening effective for
  arbitrary binary input; the VFS also screens the final primer-tagged strand
- Density: well under the paper's 1.57 bits/nucleotide; see [references.md](references.md)
- Peeling falls back to GF(2) Gaussian elimination for every full-rank subset
- The encoder checks the equations of the droplets it chose and adds more
  until the file decodes (`DnaCodec::encode`), or decodes with any two of
  them lost (`encode_accepted`, which the VFS uses); see
  [Fountain in the VFS](#parity-planning)
- Each droplet's segments and whitening mask are rebuilt from its seed
  when a file is read, so the numbers a seed produces can never change.
  They come from `nucle_codec::stable_rng::StableRng`, a fixed copy of the
  generator the existing archives were written with (rand 0.8's ChaCha12
  `StdRng`, its PCG32 `seed_from_u64` and its `f64`, `u8` and `usize`-range
  samplers), checked against rand 0.8 draw for draw and pinned by digests
  of its streams and of Fountain encodings. A pool's primer library, also
  rebuilt from a seed on open, uses it too. So do the noise simulator
  (`nucle_synth`), the blind evaluation of real reads and the clustering
  tests' simulated reads, so every seeded run and measurement in this
  document replays the same draws. With nothing stored or measured left on
  rand, the workspace moved to rand 0.10, which changed what a seeded
  integer `gen_range` returns; rand now serves only the CLI's benchmark
  bytes and the CRISPR simulator, whose `u8` and `f64` draws 0.10 left as
  they were

### Yin-Yang Codec (Ping et al., 2022)
- Two complementary mapping rules achieve GC balance by construction
- Yang rule: `0 → {A,T}`, `1 → {C,G}` — structural 50% GC guarantee
- Yin rule: context-dependent (previous base) mapping reduces homopolymers
- Highest density: 2.0 bits/nucleotide theoretical, ~1.85 effective
- Best suited for real-world data with natural bit entropy

### Screened Yin-Yang and ternary
`yin-yang-screened` and `ternary-screened` (`nucle_codec::screened`) are for
strands that a vendor has to make. Yin-Yang writes a file of zeros as
`ATATAT...` from end to end, and Reed-Solomon parity over ternary or Yin-Yang
strands has any bases at all: 28 to 52% of those strands are outside what
published pools kept to ([the table](hardware-providers.md#strands-a-vendor-can-make)).

- Each strand is written in 16 ways and the best is kept. Its bytes are XORed
  with a keystream that depends on the way, or choice, and on the strand's
  number. A choice is good if the strand with its primers has 40 to 60% G and C
  and no base more than 4 times in a row. Of the good ones, the one with the
  fewest runs of 4 is kept, then the fewest runs of 3. All strands written this
  way were good in the five kinds of file tried, zeros and 0xFF among them. A
  single choice fails 38.5% of the time, and all 16 do for one strand in 10
  million. The nearest is written then, and `nucle store`, `migrate` and the
  order check name the strand.
- The choice takes the first four bases, as the byte `choice ^ 0x96` at two bits
  a base. Readers only need it to undo the keystream, so a later release can
  choose in another way and write the same format.
- `yin-yang-screened`: 148 bases for data and parity alike. After the choice, by
  the Yin-Yang rules, come the strand's number (2 bytes, high first, parity
  after the data) and 34 bytes. The file, after its length in 4 bytes (high
  first), fills the data strands, padded with zeros. The parity is over those 34
  bytes and not over bases, so it has no patterns of the data.
- `ternary-screened`: the data strands of `ternary` as they are, with no choice.
  They have no base twice in a row, and with primers 38.6 to 60.4% G and C in
  755,712 strands of five kinds of file, 31 of them outside 40 to 60%. That is
  well within what both vendors take, and a choice would add 4 bases to each. A
  parity strand is the choice and then the 41 bytes of parity
  over whole data strands at two bits a base, 168 bases. It has no number of its
  own ([how it is told](#files-from-reads-alone)).
- The keystream's byte `i` for strand `n` and choice `c` is byte `i % 8`, low
  first, of the 64-bit word `z` that
  `z = n<<32 ^ c<<16 ^ i/8 ^ 0x6E75636C77726974`,
  `z = (z ^ z>>30) * 0xBF58476D1CE4E5B9`,
  `z = (z ^ z>>27) * 0x94D049BB133111EB`, `z = z ^ z>>31` give. `n` is
  1,048,576 for the bytes of a number, and 0 for ternary parity.
- With primers and 16 parity strands to a full stripe, `yin-yang-screened` holds
  1.336 bits per base, 2.9% less than `yin-yang`, and `ternary-screened` 0.914
  against 0.915. HEDGES holds 0.619.
- A wrong base in the last two of the choice or in the number costs the strand.
  In `yin-yang-screened` its number then almost never fits its place, so it
  counts as lost, which takes half the parity of a wrong one.

They are not the default: 1.x stores what it stored. `nucle hardware order` and
`export` use them for pools that say Yin-Yang or ternary, and `--codec` or
`codec: YinYangScreened` asks for them.

### HEDGES (Press et al., 2020)
- `nucle_codec::hedges::HedgesCodec`, a rate-1/2 variant of the PNAS 2020
  code: each base carries one bit, chosen among the three bases that differ
  from the previous one in an order set by a hash of the bit position and the
  previous 12 bits, so it never writes a homopolymer
- Decodes from a single read. The three codecs above shift every base after
  an insertion or deletion and need a consensus of many reads first; HEDGES
  searches for the cheapest bit sequence that explains the read with
  substitutions, insertions and deletions (A* over bit position, read
  position, recent bits and previous base)
- Edit costs are `-10 ln p` for the channel's per-base rate of each edit
  (`EditCosts::for_channel`), defaulting to the measured `array-lofi`
  channel, so the cheapest path is the most likely one
- Each 152 nt strand holds a 2-byte index, 16 data bytes and a CRC-8. When
  the cheapest path fails the CRC, the search continues to the next-cheapest
  complete path, up to 16 of them, before giving up (list decoding). Reads
  that still fail are erasures for an outer code
- Density: 1 bit/nucleotide raw, 0.84 bits/nucleotide of data after index
  and CRC

Single reads, no consensus, `cargo run --release -p nucle_codec --example hedges_channel`:

| Channel (sub / ins / del per base) | Mean edits per read | Decoded from one read |
|---|---:|---:|
| Measured `array-lofi`: 0.98% / 0.10% / 0.43% | 2.3 | 99.2% of 500 |
| 1% / 1% / 1% | 4.5 | 83.6% of 500 |

The example checks every decode against the original data, and none of the
1,000 reads decoded to wrong data. At 1% / 1% / 1%, 77 of the 82 failures
hit the 400,000-state search limit and 5 ran out of candidates. A CRC-8
still passes about one wrong candidate in 256, so a read that reaches list
decoding has up to a 16-in-256 chance of a wrong answer; when several reads
cover a strand, `decode` takes the most common payload per index.

In the VFS (`--codec hedges`, `CodecKind::Hedges`, `codec: Hedges` in
NucleScript) two things differ from the other codecs. Reads are not voted
first: `HedgesCodec::repair` decodes each read of a strand on its own and
re-encodes the first payload two reads agree on, so the strand comes back
exact; only strands where no read decodes fall back to consensus. And the
Reed-Solomon parity is computed over the 16 data bytes of each strand and
written as HEDGES strands with the indices after the data strands, the
inner-HEDGES, outer-Reed-Solomon layout Press et al. describe. The other
codecs' parity covers the bases of their strands; it used to come out four
times their length (one base per Reed-Solomon symbol, a symbol written as 4
bases), about 600 nt, and through low-fidelity reads about half of it came
out of consensus wrong. See "Reed-Solomon over strand bases" below for what
changed.

Reading a HEDGES file takes three steps:

1. **Trial.** The first 8 strands are decoded read by read, in parallel, at
   20,000 search states per read. On the measured low-fidelity channel 81 to
   100% of those reads decode; at Nanopore-grade noise about one in ten does.
   If half or more decode, the remaining strands are also decoded read by
   read, at 50,000 states per read. The bar was a quarter, which Nanopore
   reads pass now and then, and a read that does not decode takes a hundred
   times as long as one that does.
2. **Consensus fallback.** A strand whose reads do not decode on their own,
   or every strand once the trial has failed, is rebuilt from the
   length-aware consensus of its reads (`build_consensus_with_length` at
   HEDGES's 152 nt), and that consensus is decoded with soft decisions:
   `HedgesCodec::decode_consensus` sets each base's substitution and
   insertion cost from the share of reads that agreed on it (a base all
   reads agreed on costs about 62, one only a third agreed on about 7), so
   the search spends its budget where the reads disagreed. On a consensus
   with five wrong bases in disputed columns, the soft search finishes in
   3,000 states where the plain one runs out.
3. **Parallel.** Strands are independent, so after the trial they are
   decoded on every available core, up to 16 threads
   (`nucle_codec::parallel`), handed out one at a time so a few hard strands
   do not leave the other threads idle. A search keeps every state it has
   seen, so at the full budget one that finds nothing holds 73 MB; at most six
   of those run at once in the program, however many files it is reading. That
   has a price where most searches find nothing. A 10 KB file at 3 Nanopore
   reads per strand, too few for its 40 parity strands, took 67 s to refuse and
   460 MB on a PC with 24 threads, and with sixteen at once 52 s and 999 MB. At
   10 reads, where it comes back, both took 1.4 to 1.5 s.

The search itself keys its visited states with a multiply-and-rotate hash
instead of the default SipHash, which halved single-read decoding time
(500 reads of the measured low-fidelity channel: 14.0 s to 6.4 s, the same
496 decoded).

Of 100 files of 1 KB with 16 parity strands per stripe, how many come back
through the [simulated channel](channel.md), with 95% intervals. Ternary writes 58
strands for such a file and HEDGES 80:

| Channel | Reads per strand | Copies | Ternary | HEDGES |
|---|---:|---:|---:|---:|
| `array-lofi` | 6 | 1,000 | 76 (67-83) | 98 (93-99) |
| `array-lofi` | 6 | 10 | 27 (19-36) | 93 (86-97) |
| `array-lofi` | 3 | 1,000 | 1 (0-5) | 34 (25-44) |
| `array-lofi` | 3 | 10 | 0 (0-4) | 15 (9-23) |
| `array-hifi` | 3 | 1,000 | 100 (96-100) | 96 (90-98) |
| `array-hifi` | 3 | 10 | 91 (84-95) | 84 (76-90) |
| Illumina | 3 | 1,000 | 100 (96-100) | 100 (96-100) |
| Illumina | 3 | 10 | 100 (96-100) | 100 (96-100) |
| Nanopore | 6 | 1,000 | 66 (56-75) | 100 (96-100) |
| Nanopore | 6 | 10 | 31 (23-41) | 100 (96-100) |
| Nanopore | 3 | 1,000 | 0 (0-4) | 37 (28-47) |
| Nanopore | 3 | 10 | 0 (0-4) | 19 (13-28) |

HEDGES spends more DNA and wins where insertions and deletions decide the
outcome. Where few strands are read wrong, as on `array-hifi`, ternary does better:
it has 42 data strands to HEDGES's 64, so the same 16 parity strands make up for a
larger share of lost ones. The `array-lofi` rows at 3 reads
are limited by coverage: that pool's spread leaves more strands with no read at all
than 16 parity strands can replace. From 3 nanopore reads 8% of the strands have no
read and up to 22% of the others do not decode. Parity planned for the channel
brings all 100 files back in each of these cases (see
[Parity planning](#parity-planning)).

Before the trial ran in parallel and the consensus was length-aware and
soft-decoded, 5 of 10 files came back from 3 nanopore reads per strand, at 17.4 s
each, through the simulator of that day, which lost few strands; with both, 10 of
10 did, at 0.59 s each.

### Largest file per codec

All codecs but Fountain write each strand's number into the strand, so the width of
that number caps the file. A file past the cap is refused before anything is
stored, with the limit and a codec that takes it.

| Codec | Strand number | Strands | Largest file |
|---|---|---:|---:|
| Ternary | 12 base-3 digits | 531,441 | 13,286,021 bytes |
| Yin-Yang | 16 bits | 65,536 | 2,326,524 bytes |
| `ternary-screened` | 12 base-3 digits, parity not included | 531,441 data | 13,286,021 bytes |
| `yin-yang-screened` | 16 bits, parity included | 65,536 | 2,228,220 bytes, 2,210,812 at the default parity |
| HEDGES, no parity | 16 bits, 24 past 65,536 strands | 16,777,216 | 268,435,456 bytes |
| HEDGES, `p` parity per stripe | the same, parity included | 65,536 × (256 − `p`) data | 1,048,576 × (256 − `p`) bytes: 266,338,304 at the default 2 |
| Fountain | none (64-bit seeds) | | 4,294,967,295 bytes, its 32-bit length |

HEDGES used to end at 65,536 strands, a megabyte. A file of more, which no
release before could write, numbers its strands with 24 bits, and its strands
have 160 bases instead of 152, 5% more. How many strands there are, parity
included, tells a reader which it is (`hedges_codec_for`), so nothing is
recorded, and smaller files are what they were.

Fountain's cap is out of reach in practice: every droplet screens
hundreds of candidates, and one in twenty of those sums half of all segments,
so the time grows with the square of the size. See
[DNA Fountain](#dna-fountain-erlich--zielinski-2017) for the times.

Every codec but HEDGES refuses an empty file, and Reed-Solomon takes at most
255 parity strands per stripe, since a stripe is 256 strands with at least
one of data. The archive header keeps a file's version and strand counts in
16 bits, or in 32 when a pool holds a number that does not fit (see
[Self-describing archive header](#self-describing-archive-header)).

These limits used to be casts. Yin-Yang wrapped its number at 65,536
strands, so a 2,400,000-byte file (67,606 strands) was stored and came back
as a content hash mismatch. Such a file can be read again: a pool keeps its
strands in order, and the decoder uses that to undo the wrap. A parity of
256 or more wrapped a strand's position in its stripe and made the read
panic; those files are read from their data strands alone.

### Putting strands back in order

Ternary and Yin-Yang strands are placed by their numbers
(`nucle_codec::assemble`), and the length at the start of the file says how
many there should be. Copies that agree count once, a majority settles
copies that do not, and strands past the end are ignored. When the right
number of strands arrives in order, as from a pool, a strand whose number
was misread is still taken for the one at its place. Anything else that is
missing or disputed is an error that lists the strand numbers. The decoders
used to sort by number and join what they had, so a duplicate or a gap
shifted everything after it and other bytes came back as the file. The
Yin-Yang decoder also called a last strand of two payload bases too short,
so without parity one file size in 71 (32 bytes, 103, 174 and so on) was
stored and could not be read.

## Error Correction Architecture

Two-layer coding scheme (industry standard):

1. **Inner code** (per-strand): Handles substitutions, insertions, deletions within individual strands
2. **Outer code** (cross-strand): Handles strand dropouts and residual errors

```
Data → [Selected codec: Ternary/Fountain/Yin-Yang] → [Optional outer RS] → [Primers] → DNA
DNA → [Primer retrieval] → [Consensus] → [Outer RS decode] → [Recorded codec decode] → Data
```

### Current status

The consensus stage and combined error-and-erasure Reed-Solomon outer code are
both implemented and wired together in `dna_read`. The ternary decoder remains
strict — it rejects a noise-corrupted strand rather than attempting soft
decoding — so `dna_read` first sorts a simulated pool's reads by the strand
they are of and runs `nucle_ecc::consensus::build_consensus` per group before RS
decode. It sorts them as `nucle restore` does, from the reads alone: the file's
primers pick them out of the pool, and what a strand starts with says which one
it is ([channel.md](channel.md#how-reads-are-sorted)). `PoolEntry::source_index`
still holds the strand each read came from, for measuring; only files whose
simulated reads were left labelled, as in pools from before this, are sorted by
it. Consensus corrects substitution/indel noise across copies;
Reed-Solomon then corrects residual same-length wrong-but-present strands
and reconstructs known missing strands: always within
`2*errors + erasures <= parity_count`, and mostly up to one wrong strand less
than the parity that lost strands leave (see
[Reed-Solomon over strand bases](#reed-solomon-over-strand-bases)). Actual
consensus still requires
sequencing coverage (`coverage_depth > 1` in `SimulationConfig`) — a single
read has nothing to vote against.

### Reed-Solomon over strand bases

For the codecs other than HEDGES, Reed-Solomon covers the bases of the
strands: symbol `i` of every data strand, read across the stripe, is one
codeword. Two things made that weaker than it looked, both found while
measuring why the ternary codec lost files through noisy reads.

**The decoder missed wrong strands late in the codeword.** The
Berlekamp-Welch decoder guessed the number of wrong strands `e`, counting
down from the most the parity allows. Above the real count its square
system was singular, and at the real count it built the system from only
the first `2e + k` strands, then checked the answer against all of them. A
wrong strand past those first points, which is where parity strands sit,
made every guess fail however much parity was left, so more parity meant
more places for a wrong strand to land outside the system. Through
Illumina reads at 3 per strand a 1 KB ternary file came back 8, 7 and 6
times in 10 at 16, 32 and 48 parity strands. `decode_stripe` now uses
Gao's algorithm (S. Gao, 2003): interpolate through every available strand,
run the extended Euclidean algorithm against the product of `(x - x_i)`
until the remainder's degree falls below `(N + k) / 2`, and divide. It
corrects up to half the parity in wrong strands wherever they sit, in
O(N^2) per symbol rather than one O(N^3) solve per guess: 10 of 10 at all
three parities, and reads 6 to 70 times faster. A unit test puts two wrong
strands at the very end of the codeword at parities 4 to 64, with and
without erasures; the old decoder failed 7 of those 9 cases.

**A wrong strand is wrong all along.** Correcting each byte position on its
own takes two parity strands for a wrong strand, one to find it and one for its
value, so parity 8 corrects four. But a strand that got a wrong vote or another
strand's reads is wrong at most of its positions, and so the same few strands
are wrong at every position of the stripe. Taken together the positions show
which ones: a polynomial whose roots are the wrong strands makes a recurrence
of every position's syndromes, and a few positions have enough equations for
its coefficients. This is the decoding of interleaved Reed-Solomon codes
(Bleichenbacher, Kiayias and Yung 2003; Schmidt, Sidorenko and Bossert 2009).
The strands it finds are then restored like lost ones, for one parity strand
each, so parity 8 corrects seven, or in general one less than the parity left
over from lost strands.

That bound holds for errors that have nothing to do with each other, as random
bases or the reads of strands from elsewhere have. It is not a guarantee as
half the parity is. When strands of one stripe have changed places, what is
wrong with one is made of what is wrong with the others, and the positions say
less than they seem to: of 45 stripes with three strands swapped at parity 3,
20 came back as another codeword, where the earlier decoder refused them. See
[What is left to the hash](#what-is-left-to-the-hash).

`wrong_strands` looks at all damaged positions first
and then at small samples of them, since here and there another strand can be
wrong too, and takes a result only if at least four bytes of parity beyond
those it needed agree with it. It runs only for a stripe that failed position by
position.

With strands of one stripe replaced by random bases, 20 files each read back, and 40
of the Fountain files of 1 KB, which have about 108 strands. None was read back wrong:

| Codec | File | Parity | Wrong strands | Files right |
|---|---:|---:|---:|---:|
| ternary, Yin-Yang, Fountain | 1 KB | 4 | 2, 3 | 20 of 20 each |
| ternary, Yin-Yang, Fountain | 20 KB | 8 | 4, 5, 6, 7 | 20 of 20 each |
| ternary, Yin-Yang | 20 KB | 16 | 8 to 15 | 20 of 20 each |
| ternary, Yin-Yang | 1 KB, 20 KB | n | n, n + 1 | 0 of 240 |
| Fountain | 1 KB | 4 | 4, 5, 6, 8 | 40 of 40 each |
| Fountain | 1 KB | 4 | 12, 16, 20 | 36, 35 and 29 of 40 |
| Fountain | 1 KB | 4 | 25, 30 | 17 and 6 of 40 |

Before, none of 20 ternary files of 1 KB at parity 4 came back with 3 wrong
strands. Through simulated sequencing, 100 files of 4,000 bytes at each
coverage, the same ones each time, with the 95% interval of the share that 100
files leave open. The last column is with a later consensus, which leaves fewer
strands wrong; the two before it were made with the one before. All three are of
the older channel, `independent-copies`, which hardly ever lost a strand:

| Channel | Codec | Parity | Right before | With this decoder | And with a later consensus |
|---|---|---:|---:|---:|---:|
| Nanopore, 6 reads per strand | ternary | 8 | 80 (71 to 87) | 92 (85 to 96) | 97 (92 to 99) |
| Nanopore, 6 reads per strand | Yin-Yang | 8 | 50 (40 to 60) | 68 (58 to 76) | 100 (96 to 100) |
| Nanopore, 6 reads per strand | ternary | 16 | 100 (96 to 100) | 100 (96 to 100) | 100 (96 to 100) |
| Nanopore, 6 reads per strand | Yin-Yang | 16 | 98 (93 to 99) | 100 (96 to 100) | 100 (96 to 100) |
| Illumina, 2 reads per strand | ternary | 8 | 57 (47 to 66) | 60 (50 to 69) | 58 (48 to 67) |
| Illumina, 2 reads per strand | Yin-Yang | 8 | 83 (74 to 89) | 87 (79 to 92) | 86 (78 to 91) |

An independent run of ternary at 6 Nanopore reads and parity 8 gave 79 before
and 96 with this decoder and the consensus before.

At 4 Nanopore reads and at 1 Illumina read none came back either way, and at 8
and 3 all did.

Through [`molecules-1`](channel.md) hardly any of these files come back from so
few reads. A strand gets 6 reads on average there and many get fewer, so that from
6 Nanopore reads 3 strands in 10 come out wrong or not at all, which is more than
either parity makes up for. From 4 and 6 Nanopore reads and from 1 and 2 Illumina
reads none of 100 files came back in any codec. From more:

| Reads | Parity | ternary | Yin-Yang | `ternary-screened` | `yin-yang-screened` |
|---|---:|---:|---:|---:|---:|
| 8 Nanopore | 8 | 0 | 0 | 0 | 0 |
| 8 Nanopore | 16 | 6 | 0 | 5 | 1 |
| 3 Illumina | 8 | 0 | 7 | 0 | 1 |

`nucle_vfs/tests/wrong_strands.rs` measures the first table here and the last
again.
HEDGES strands carry a CRC, so a wrong one already counted as lost.

That decoder interpolated the whole stripe at every byte position, damaged
or not, and the encoder redid a Lagrange interpolation for every parity
byte, all with bitwise field multiplication. Both now work on whole strands
with logarithm tables. The weight of data strand `i` in a parity strand
depends only on the number of data strands, so the encoder works the
weights out once per stripe and each parity strand is a weighted sum of the
data strands. The decoder starts with the syndromes, sums over the strands
that arrived that are zero wherever they agree; an undamaged stripe is done
then, and a missing strand is another weighted sum. Only a byte position
with a nonzero syndrome is corrected, with the Berlekamp-Massey algorithm
and Forney's formula. Up to half the parity the correction is unique, so
the answers are Gao's: the parity bytes are the same for all 32,640
combinations of stripe size and parity strand, and 20,005 randomly damaged
stripes decode, or fail, alike. `nucle_ecc/tests/reed_solomon_reference.rs`
keeps the earlier algorithm to compare with; it tries a sample, and all of
them with `NUCLE_RS_ALL=1 NUCLE_RS_CASES=20000`. Processing a file at 16
parity strands per stripe, before and after (one core, release build, no
noise):

| File | Codec | Write | Clean read |
|---:|---|---:|---:|
| 100 KB | ternary | 77.8 s, 0.10 s | 3.7 s, 0.14 s |
| 100 KB | Yin-Yang | 51.7 s, 0.01 s | 2.4 s, 0.02 s |
| 1 MB | ternary | 768 s, 1.1 s | 42 s, 1.4 s |
| 1 MB | Yin-Yang | 495 s, 0.09 s | 21.8 s, 0.19 s |
| 950 KB | HEDGES (inner code on 4 threads) | 442 s, 2.6 s | 28.6 s, 4.8 s |

**One stripe past correction used to discard the others.** A file of more
than 252 data strands at parity 4 has several stripes, each corrected on its
own. When one had lost more than its parity covers, the correction of all of
them was thrown away. What was corrected is kept now, for HEDGES files and
blocks as well as for the codecs whose strands are voted
(`pipeline::Recovered`). Such a file can still only be read if its codec has
strands to spare, as Fountain has. Otherwise the error says why it could not:
which stripes of how many, and which of their strands are missing, or that too
many of them are wrong.

Reading a 10 MB ternary file took 1.6 GB of memory and 38 s. A strand has a
byte for each base, which with the primers is eight for each byte of a ternary
file. The read had up to ten copies of them, and the vote kept eight bytes for
each base to say how sure it was, though most strands had one read. Strands that
need no correction now stay where they are (`Slot` in `nucle_ecc::pipeline`),
the vote keeps what its least certain base got, and the pool's state is written
straight into the document that is saved. The same read takes 516 MB, most of it
the pool and the file's strands without their primers, and 9 s: the search for
the primers makes one table of distances for each end where it made nine.
`nucle_vfs/tests/memory.rs` counts the bytes held.

**Parity could not restore a file that lost every full-length strand.** A
restored strand comes out in whole symbols of 4 bases and has to be cut to
the length it was written with. That was taken from the data strands that
arrived. A ternary strand is 162 bases, 40.5 symbols, and a Yin-Yang file
ends in a strand of any length, so a file of one to three strands that lost
its long ones came back two bases too long, or cut to the last strand's
length, and did not decode. Removing every set of strands that the parity
covers from every file of 1 to 100 bytes at parity 1 and 2, and a few at
parity 4, 198 of 2,541 ternary reads and 314 of 1,994 Yin-Yang reads
failed. The length was known all along: the codec and the file's size fix
it. `DnaCodec::strand_length` gives it, `dna_read` passes it along
(`pipeline::StrandLayout`), and all of those reads succeed
(`nucle_vfs/tests/lost_strands.rs`).

**Parity strands were four times the data strands' length.** Each symbol
was one base, but a parity symbol is any of 256 values and takes 4 bases to
write, so a 162 nt ternary strand had 648 nt parity strands. Through the
measured low-fidelity channel at 6 reads per strand, 55% of them came out
of consensus right. Now each symbol is 4 consecutive bases of a strand
(`RsConfig::with_bases_per_symbol`, `pipeline::pack_bases`), so a parity
row is a quarter of the strand in symbols and writes back at the data
strands' length: 164 nt for that file, at a quarter of the DNA. A wrong
base still spoils one symbol. Files record the layout
(`DnaFile::rs_bases_per_symbol`); files and pools saved before it read as
one base per symbol.

The two together, for the same 1 KB ternary file, 10 runs per row through the
simulator of that day, which lost few strands (the decoder fix alone in the middle
column):

| Channel | Reads per strand | Parity | Before | Gao, 648 nt parity | Gao, 164 nt parity |
|---|---:|---:|---:|---:|---:|
| `array-lofi` | 6 | 32 | 0 / 10 | 2 / 10 | 9 / 10 |
| `array-lofi` | 6 | 48 | 0 / 10 | 7 / 10 | **10 / 10** |
| `array-lofi` | 3 | 48 | 0 / 10 | 0 / 10 | 5 / 10 |
| Illumina | 3 | 16 | 8 / 10 | 10 / 10 | 10 / 10 |
| Illumina | 3 | 48 | 6 / 10 | 10 / 10 | 10 / 10 |

Files of 1 KB that come back of 100 now, through the present channel at 1,000 and
at 10 copies of each strand, with 95% intervals:

| Channel | Reads per strand | Parity | 1,000 copies | 10 copies |
|---|---:|---:|---:|---:|
| `array-lofi` | 6 | 32 | 100 (96-100) | 100 (96-100) |
| `array-lofi` | 6 | 48 | 100 (96-100) | 100 (96-100) |
| `array-lofi` | 3 | 32 | 57 (47-66) | 21 (14-30) |
| `array-lofi` | 3 | 48 | 100 (96-100) | 91 (84-95) |
| Illumina | 3 | 16 | 100 (96-100) | 100 (96-100) |
| Illumina | 3 | 32 | 100 (96-100) | 100 (96-100) |
| Illumina | 3 | 48 | 100 (96-100) | 100 (96-100) |

Marking strands that fail a cheap check (wrong length, a homopolymer the
rotating cipher never writes) as erasures was tried and dropped: most
wrong ternary strands carry one or two substitutions, which cost parity
only at the symbols they spoil, while an erasure costs it at every symbol.

### What is left to the hash

More damage than parity can correct does not always look like it. It can make
another codeword, and then Reed-Solomon gives back strands that are not the
file's. That was always possible past half the parity, and looking at all
positions together adds a way when the errors depend on each other. So a result
is never taken on Reed-Solomon's word. Every command compares it with a part of
the SHA-256 of what was written:

| Command | Bytes compared | Results compared for one read |
|---|---:|---|
| `retrieve`, `scan`, `migrate` | 8 | one for each retry, a few thousand at most |
| `block read` | 4 | 1 |
| `block read` of a block from v0.1.98 or earlier | 0 | 1, given with a warning |
| `restore` | 4 | one for each primer pair with reads and each parity per stripe that fits the header's counts |

A wrong result passes 4 bytes once in 4.3 billion times. The decoder tries more
sets of strands inside a stripe than it did, but gives out only the first one
that four bytes of parity agree with, so a block read still compares one result
and a `restore` as many as before. With 100 to compare, a file that is past
rescue is mistaken for itself once in 43 million times. So 4 bytes are still
enough where 4 are stored. Only `retrieve` compares many, and it has 8.

### How far a failed read goes

A stripe can still be past correction: with strands wrong at different places,
or as many of them wrong as there is parity. `retry_decode_within` then marks
one more of its strands as lost and decodes the stripe again, for every strand
and as many rounds as the parity has room for, starting with the strands whose
reads agreed least. That is at most a few thousand decodes of one stripe, a
second or two. A result that enough of the parity agrees with settles the
stripe; one that uses all of the parity can only be told by the hash of the
whole file, so the stripes that are left are searched together. For one stripe
that finds what there is to find place by place. For several it finds strands
whose reads agreed least.

Strands that are wrong all along are [found together](#reed-solomon-over-strand-bases),
which fails, or takes a right strand for a wrong one, where two others have an
error in the same place. So last each strand of a stripe is left out in turn and
the wrong ones are looked for once more. Of 700 files of 1 KB from 10 Nanopore
reads per strand one was lost at 16 parity strands, with 5 strands missing, 8
wrong all along and two with an error in one place; it comes back so.

Before any retry the codec is also given the strands as they were read. It
finds their order in them, so strands that changed places need no correction,
and correcting them can make another file of them. A strand that needed no
correction but has the length of another strand is taken for that one and not
cut to the length its place has.

A Fountain file needs only enough of its droplets, and those it has beyond
that are checks on the others. A set of droplets in which every segment cancels
has to sum to zero. A wrong droplet makes every check it is in wrong by the same
bytes, and that tells which it is, as long as there are a few checks more than
wrong droplets (`wrong_droplets` in `nucle_codec::droplet_rank`). The decoder
puts those aside. It needs neither parity nor the file's hash for it: files of
5 and 20 KB, with 157 and 626 droplets to spare, came back in 40 of 40 trials
each with up to 39 and 119 droplets wrong.

The error of a droplet has 128 bits, so no more wrong ones than that show at
once. But the droplets come sorted, the likeliest to be right first, and the
first checks are made of the first droplets, few of which are wrong. So up to 120
are told from as many checks as they are in, the other checks are added up so
that none of those is left in them, and it goes on with the next. Four things
are looked after:

- Two or three droplets with the same bit wrong, such as by the same base read
  wrong, may not show one by one. They are found as a pair or three that explain
  what is left.
- Where few droplets hold a segment, all the checks can say is that one of a
  group is wrong. The least likely to be right is taken for it. Such a group can
  also be a third of the file, as long as few checks are there. Then only those of
  the small groups are told, and with them out of the way the next checks reach
  further and split the large one.
- If the file does not have its hash then, each of the others of a group is tried
  in the place of the one that was taken, and from there each that may be in place
  of others then, up to 300 tries and fewer for a large file. `nucle restore` and
  `dna_read` do it all again with the droplets in a slightly different order, up to
  24 times for 1 KB, 3 times from 3 to 60 KB and once for more. So for a file of
  170 KB with thousands of droplets of another one among its own, each selection
  of its reads takes some seconds, and it is refused in less than a minute.
- What is left out is used only where the rest is not enough, and of the rest the
  first droplets that are enough.

`nucle restore` and `dna_read` sort the droplets by their votes: for each base the
chance that it is wrong is taken as 0.2 to the power of the reads by which its
vote was won, and the sum over the strand is the doubt about it. At 100 KB from 5
Illumina reads none of the 8,300 droplets with the least doubt was wrong, of 114
wrong ones among 9,342. It is done for up to 16,384 droplets, 170 KB, where one
round takes some seconds. A larger file is tried without the stripes that stay
past correction, or without each stripe in turn if none shows that it is wrong.

The check does not help where the wrong droplets are no minority: in a file of
under 100 bytes three of its 5 to 15 can be, and the right ones can look wrong
instead. So the droplets are decoded as they are as well
(`DnaCodec::decode_right`), and if neither gives a file with the right hash,
`retry_decode_within` leaves out one, then the least certain and one more, which
are the two every file can spare, and then tries up to 1,000 sets with some left
out at random.

Of 3,000 Fountain pools with a file of 100 to 1,000 bytes at parity 2 to 4, with
up to one strand lost more than the parity and up to two more made wrong,
v0.1.98 reads 1,529 and this reads those and 1,405 more. Of 2,500 with a file of
1 to 300 bytes, at parity 0 to 4 and one to four droplets wrong, 2,413 are read.
`nucle_ecc/tests/retry_reference.rs` keeps the search of that release to compare
with, for all codecs.

The retries used to go through the strands of the whole file and decode all of
it each time. At 200 KB, parity 8 and one failed stripe that was 66,092
retries, of which a minute was enough for 4,469, nearly all of them with
strands from stripes that were fine. There were none at all if the file had
lost as many strands as one stripe has parity.

The search ends at `RETRY_WORK`, counted in symbols added to syndromes plus
what decoding and hashing the file takes, and not in time, so that what can be
read does not depend on the machine. It is about a minute on one core, enough
for dozens of failed stripes; `MIN_RETRIES` are made whatever they cost. A
large Fountain file that nothing can read uses all of it: with 30 to 40% of its
droplets wrong, one of 20 KB took 77 seconds to refuse and one of 60 KB 114. The
error says how many stripes failed and how many retries were made of how many.

### Parity planning

A fixed parity count either spends DNA a clean channel does not need or loses
files on a noisy one. Through the measured low-fidelity pool at 3 reads per
strand, the coverage spread leaves 22.6% of strands with no read at all, and of 100
HEDGES files of 1 KB (64 data strands) with 16 parity strands 34 came back.
`NucleOS::plan_parity` and `nucle parity <file>` measure what one file loses
through one channel and plan the parity from that:

1. **Unread.** The file's own strands, tagged with a primer pair and repeated
   to 4,000, go through the configured noise. A strand is unread when none of
   its reads comes back with both primers recognizable, since `dna_read` can
   use no other.
2. **Decode trial.** Whole noisy copies of the file, 512 strands in all, go
   through the decoder `dna_read` uses for each strand (HEDGES read by read
   or by soft-decoded consensus, the other codecs' consensus vote), and each
   result is checked against what was written: nothing back (undecoded) or
   another strand (wrong). The trial is much smaller than the unread sample,
   so each of its rates is taken at the upper end of its 95% Wilson interval.
3. **Parity.** What a stripe survives is what the decoder does. A missing
   strand takes one parity strand. Strands that are wrong all along are found
   together and take one each, and one more for the finding. Strands with a few
   wrong symbols are corrected at those places, for two at each place, so they
   take two for each of them that is wrong in the same place, less one if they
   are several, since each strand is left out in turn. The trial counts the two
   kinds apart: those with a quarter of their symbols wrong or fewer, and the
   others. Losses are independent in the simulator, so the chance that a stripe
   survives is a sum over how many there are of each kind
   (`nucle_synth::planning::failure_probability`), and `parity_for` picks the
   smallest parity that keeps the chance of losing any stripe at or below
   `--max-failure` (0.1% by default), with stripes of `256 − p` data strands as
   `ReedSolomon` cuts them. `nucle check` and `nucle run` reckon by the same
   rule how often a store brings its file back, from the shares as they were
   found and not at their upper ends ([channel.md](channel.md#what-a-program-is-told)).

   The plan used to take each wrong strand for two missing ones. For 1 KB in
   ternary from 10 Nanopore reads per strand that gave 46 parity strands, where
   700 of 700 files came back at 12. It gives 19 now. Of 3,000 files none was lost
   at about the planned parity in any of four cases: that one at 20 parity strands,
   the same from 10 Illumina reads at 7 (the plan is 8), Yin-Yang from 10 Nanopore
   reads at 25 (24), and 512 bytes in HEDGES from 6 reads of the low-fidelity array
   at 17 (19).

   Not for Fountain. Its file cannot use the parity once a droplet is lost, since
   nothing says which one it was, and what its spare droplets make up for follows
   from no formula. So `NucleOS::plan_droplets` counts: the whole file goes
   through the channel, each time with other noise, and is read as `dna_read`
   reads it, first with as many droplets as a store writes, and where more are
   lost than `--max-failure` allows, with a third more, up to three times as many.
   Files of 1 KB are sent up to 20 times, of 10 KB 6 times from 10 reads per
   strand and of 50 and 100 KB 4 times, four side by side, which takes 4 to 30
   seconds on four cores for each number of droplets. More droplets are tried up
   to 50 KB, until two numbers of them in a row bring back no more than fewer did.
   A file with more than 100,000 reads or 10,000 droplets is not counted. It is
   judged by the largest files that were counted before at that depth: only if no
   more of them were lost than `--max-failure` allows is it planned for, with what
   share of its droplets would be lost and read wrong. For a channel of which none
   were counted there is no plan. The answer is how many came back and what share
   can still be lost with such a count, by the one-sided 95% bound of Clopper and
   Pearson: 14% with 20 of 20 and 53% with 4 of 4. `nucle store --channel` writes
   the droplets that are planned and no parity. Of 40 files of 10 KB from 10
   Nanopore reads per strand 11 came back as they are stored, and 37 with a third
   more droplets. The plan used to be 16 parity strands for 10 KB from 10 Illumina
   reads, where 20 of 20 files came back without any.

The planning noise is seeded apart from the write, so it never shifts the
noise the archive itself sees. For one HEDGES file of 1 KB, what the plan finds,
how often it expects the file to be lost at 16 parity strands, and the parity it
gives; and of 100 files of that size how many came back at 16 parity strands and at
the parity planned for each of them, with its average:

| Channel | Reads per strand | Copies | Unread | Undecoded / wrong (95% bound) | Predicted loss at 16 parity | Back at 16 | Planned parity | Back at planned |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `array-lofi` | 3 | 1,000 | 22.6% | 4.7% / 1.5% | 95.7% | 34 | 48 | 100 at 46 |
| `array-lofi` | 3 | 10 | 25.4% | 3.9% / 1.5% | 98.3% | 15 | 52 | 100 at 52 |
| `array-lofi` | 6 | 1,000 | 12.0% | 4.5% / 1.5% | 30.6% | 98 | 30 | 100 at 27 |
| `array-lofi` | 6 | 10 | 15.7% | 3.6% / 1.5% | 55.2% | 93 | 34 | 100 at 33 |
| `array-hifi` | 3 | 1,000 | 14.6% | 0.8% / 1.5% | 22.1% | 96 | 28 | 100 at 28 |
| `array-hifi` | 3 | 10 | 17.2% | 0.7% / 1.5% | 42.4% | 84 | 32 | 100 at 32 |
| Nanopore | 3 | 1,000 | 8.4% | 21.5% / 1.5% | 98.7% | 37 | 53 | 100 at 64 |
| Nanopore | 3 | 10 | 11.0% | 25.7% / 1.5% | 100.0% | 19 | 68 | 100 at 68 |

At 16 parity strands fewer files are lost than the plan expects, 66 of 100 against
95.7% in the first row and 2 against 30.6% in the third. The plan takes the
shares that its trial finds at the upper ends of their intervals. The strands
without a read alone, whose share is measured on more strands, lose the file 66% of
the time in the first row. The bounds cost DNA: counting unread strands alone, that
row needs 36 parity strands, and the trial's bounds add 12, the price of measuring
decode failures on 512 strands rather than thousands. It also makes the plan
differ from file to file: from 3 Nanopore reads of 1,000 copies it is 53 for the
file here and 64 on average over the 100.

A plan for that file takes about 2 s on the low-fidelity channel and 8 s on
Nanopore. For the ternary codec it puts a number on the codec trade-off: on the
low-fidelity channel at 6 reads per strand up to 30% of its strands come out of
consensus wrong, two thirds of those in a few places, and the planner asks for 42
parity strands per stripe where HEDGES needs 30. Ternary has fewer data strands, so
the file still takes 84 strands in ternary and 94 in HEDGES.

`nucle store` and `nucle migrate` take the same channel (`--channel
array-lofi --coverage 3`) and write the planned parity unless `-r` overrides
it; without a channel they keep 2 parity strands, enough only for clean
reads. When the chosen codec needs more parity strands than data strands on
that channel, or no parity meets the target, they say what HEDGES would need
instead.

**Fountain in the VFS.** `CodecKind::Fountain` is a real storage selection,
not just a benchmark option. Writes and migrations store `dna-fountain` on the
`DnaFile`, `StorageManifest`, `WriteResult`, and `VersionInfo` paths already
used by the other codecs; `decode_dna_file` resolves that field independently
for every current or historical version. This is why a
Ternary → Fountain → Yin-Yang migration chain remains readable at all three
versions after persistence and process restart.

Each representation persists its complete `FountainConfig` (16-byte segments,
1.5× initial overhead, deterministic seed 42, screening budget, and constraint
thresholds by default). A reversible Feistel permutation of the seed and a
seeded payload mask remove the A-rich raw-header failure without losing any
information. Candidate cores are screened, then the VFS screens the complete
primer-tagged molecule and continues the seed stream until the requested batch
is full; budget exhaustion is an error, never a partial successful write.
`encode_batch` exposes the continuation seed, and `dna_extend_fountain` /
`nucle extend-fountain` re-encode a larger batch as the next immutable version.

**A stored Fountain file survives any two lost droplets.** The overhead only
sets how many droplets there are, and whether that many random equations
determine the file is luck. At small sizes the luck is poor: a 16-byte file
is 2 segments, and its 3 droplets were often three sums of the same one.
`store` reported success and the file could not be read back, with nothing
lost and no noise:

| File size | Droplets before | Files lost before | Droplets now | Files lost now |
|---:|---:|---:|---:|---:|
| 16 B | 3 | 227 of 1,000 | 5.7 | 0 of 1,000 |
| 32 B | 5 | 104 of 1,000 | 7.5 | 0 of 1,000 |
| 100 B | 11 | 270 of 1,000 | 15.0 | 0 of 1,000 |
| 300 B | 29 | 82 of 200 | 34.8 | 0 of 1,000 |
| 500 B | 48 | 107 of 200 | 54.8 | 0 of 500 |
| 1,000 B | 95 | 18 of 60 | 101.7 | 0 of 150 |
| 2,000 B | 189 | 5 of 60 | 192.8 | 0 of 150 |
| 5,000 B | 470 | 0 of 24 | 470.0 | 0 of 24 |

Random files, stored with no parity and read straight back; droplet counts
are averages.

The encoder now checks the droplets it has. `nucle_codec::droplet_rank`
splits them into a basis, one droplet per segment, and spares, each a sum of
some basis droplets. The file decodes when the basis is complete; it decodes
with any one droplet lost when every basis droplet has a spare leaning on
it; and with any two lost when every one has two and no two basis droplets
have the same ones. When the droplets the overhead asks for fall short, the
encoder goes on through the seeds and takes only droplets that improve the
set, until the VFS's promise of two losses holds
(`FOUNTAIN_LOSSES_SURVIVED`). It holds exactly, for every pair, and needs no
Reed-Solomon parity. Unit tests compare the check with removing every pair
in turn. Losses beyond two are not promised but usually survived. Of 200
files per size, each with that many random droplets removed, these came back:

| File size | 1 or 2 lost | 3 lost | 4 lost | 5% lost | 10% lost |
|---:|---:|---:|---:|---:|---:|
| 16 B | 100% | 92% | 49% | | |
| 100 B | 100% | 99.5% | 97.5% | | |
| 300 B | 100% | 100% | 100% | 100% | 98.5% |
| 500 B | 100% | 100% | 99.5% | 100% | 99.5% |
| 1,000 B | 100% | 100% | 100% | 99.5% | 98.5% |

The first droplets are still the ones the overhead asks for, in seed order.
Each added one is a strand to synthesize, so the encoder holds out for those
that mend at least half of what is left to mend. The margin costs a small
file much and a large one little.

**Every write is read back before it is stored.** `dna_write_with_codec`
strips the primers off the tagged strands and decodes them, whichever codec
wrote them, and refuses the write if the file does not come back. For a
megabyte that adds 1 to 5 s. Simulated noise is added after that check,
since losing a file to a noisy channel is what a simulation is there to
show.

Decode peels first: a droplet with one unknown segment gives it, and summing
that segment out of the others leaves more such droplets. What peeling leaves
is solved by elimination over GF(2), so every full-rank set decodes.
Pre-whitening raw Fountain strands are attempted as a legacy
fallback. Tests cover arbitrary binary screening, non-repeating continuation
batches, legacy decode, deterministic droplet loss, final primer-tagged
constraints, four arbitrary known VFS erasures recovered by RS, persisted
configuration, CLI process restarts, extension, and migration history. The
segment count comes from the file's size in the catalog. Without a size, each
count the droplets could determine is tried, and one is accepted only if the
file it gives has that many segments and every spare droplet agrees with it.

Encoding time goes to the screens: about 560 seeds are tried for each droplet
that passes the codec's own, and 1,430 for each that passes with its primers
on. A seed whose own 32 bases break a limit, alone or after the primer before
them, is refused before its segments are drawn: four in five are. Whether a
droplet passes depends on no other, so many seeds are tried at once, on every
core, and the droplets are taken in the order of their seeds as before. In a
file of 1 MB one droplet in twenty sums 31,250 segments. Those are summed as
they are drawn, without listing them.

That a file survives any two losses used to be kept account of droplet by
droplet, in 16 KB for each segment of a file of 1 MB. Files of more than 2,048
segments are now asked first (`surely_survive_two_losses`): 64 random sets of
droplets that sum to zero show for every two droplets that the file can do
without both, or else the account is kept after all. In the decoder a droplet
of many segments has a bit for each, where lists of them took 4 GB for a file
of 1 MB.

The droplets are the same. On a PC with 24 threads, busy with other work,
finding them took:

| File | Before | Now |
|---:|---:|---:|
| 100 KB | 29 s | 1.2 to 1.6 s |
| 300 KB | | 7 to 9 s |
| 1 MB | over 20 minutes | 75 to 128 s |

and a file of 1 MB is read in 9 s. What is left is the droplets of
half the file, 24 ns for each segment drawn. A version of the encoding whose
largest droplet has 200 segments took 7.7 s for 1 MB in a trial, and 1.5 s to
decode, and its droplets still survived any two losses. It would need a field in
`FountainConfig` that files without it are read without, and a measurement of
how many more losses such files survive.

The remaining boundary is physical, not hidden software debt: these checks are
in-silico filters, not a wet-lab synthesis or sequencing result. A finite stored
batch also cannot recover a rank-deficient survivor set. The hard guarantees
are two lost droplets anywhere in the file, and outer Reed-Solomon when
requested: `2*errors + erasures <= parity_count` per stripe. Beyond both,
recovery depends on the rank of what survives, and on the damage: strands that
are wrong throughout, each in its own way, are corrected up to one less than
the parity.

**Illumina worked first; Nanopore required several additional fixes before it also passed.** The historical investigation is retained here because each incorrect intermediate diagnosis produced a useful regression test. First diagnosis: `build_consensus` voted by raw position, which breaks under indels. Fixed by aligning each read to the reference before voting (Needleman-Wunsch). Second, bigger diagnosis: `nucle_index::primer::PrimerPair::{matches_forward, untag_strand}` matched primers by exact position, so a single indel landing inside a primer — routine at Nanopore's ~4%/base indel rate — made CRISPR retrieval drop the whole strand before it ever reached consensus; this, not the voting algorithm, was the dominant blocker. Fixed via bounded edit-distance boundary search (`nucle_index::primer::tests::test_untag_tolerates_*`).

Third: pairwise realignment against one arbitrarily-picked noisy reference read turned out to have a hard ceiling once a single read carries several simultaneous indels (the realistic Nanopore regime for a 150+nt strand) — the reference's own errors and each read's individual drift compounded into wrong votes scattered across the strand. Fixed by replacing pairwise realignment with genuine **partial-order alignment (POA)**: `nucle_ecc::consensus::PoaGraph` folds every read into one shared DAG instead of comparing each to a single anchor, with edge weights (not just node visitation) so a majority "don't insert here" can correctly outvote a minority stray insertion at any position, including the very first or last base (`nucle_ecc::consensus::tests::test_boundary_insertion_outvoted_by_clean_majority`, `test_consensus_corrects_frame_shifting_indels`). Getting this right took real trial and error: a scoring tie let plain substitution runs get spuriously realigned, "maximize total nodes visited" always preferred a detour over stopping short of it, and node identity based on predecessor-set equality could alias two genuinely different reference positions together once enough reads had passed through — each is now a dedicated regression test. The graph is also fuzz-tested against realistic Nanopore error rates at 50x coverage for crash-safety (`test_high_coverage_realistic_nanopore_fuzz_does_not_crash`): a self-loop could otherwise form via the exact-base-match fast path, which the sibling-reuse cycle checks didn't cover, so the cycle check now lives in the single choke point every edge passes through (`PoaGraph::add_pred_if_missing`) instead of being re-derived per call site.

With all of that fixed, `build_consensus` also runs multi-round polishing now, not just a single POA pass: after the first pass, it reseeds a fresh graph from that pass's own (already-corrected) result — unweighted, so the backbone doesn't get double-counted as an extra vote — and re-folds every read, repeating to a fixed point, the same iterative approach real long-read polishers (Racon, Medaka) use. Getting this to *actually* be safe took a real caught-and-fixed regression of its own: the first attempt at it briefly broke the working Illumina case, from double-counting a read's vote once via the unweighted-seed omission being missing and once via the fold — fixed by `PoaGraph::seed_unweighted`, which is exactly the fix, not a workaround to avoid polishing. Polishing is verified safe (full workspace suite green, including Illumina) and does measurably help.

A synthetic 30-read stress test (3-6 edits each over a 43nt sequence — a higher combined edit rate than Nanopore's own ~7%) still landed 1 base off even after polishing converged, and the *first* diagnosis for that — "column identity occasionally fragmenting near a compounding cluster of edits" — turned out to be wrong once actually tested. The real cause: sequential POA construction is fold-order dependent. Whichever read gets folded into the graph first shapes which alternate nodes exist at all, and a later read can "snap" onto an early alternate for loosely-related reasons even when its own content doesn't really support it, letting an accidental fold-order majority snowball around the wrong interpretation at a position where several reads' unrelated edits happen to cluster. Polishing alone can't fix this, because every round reuses the same fold order — confirmed directly by folding the exact same reads in reverse order and getting the exactly correct answer instead, with no other change. `build_consensus` now re-runs the pipeline with a second (reversed) and, if needed, a third (rotated) fold order, taking whichever result at least two of three orderings agree on. This fully resolves the stress test (exact match, not just "close"; see `nucle_ecc::consensus::tests::test_consensus_exactly_recovers_original_under_many_simultaneous_indels_per_read`), and it's gated on the primary pass's own weakest per-position confidence (`< 90%`) so the extra orderings only run when there's a real reason to doubt the first answer — a clean, high-agreement result at realistic Illumina-grade noise returns after one pass, unchanged in cost.

Nanopore's own full end-to-end recovery still failed at realistic settings even with all of that, and chasing why surfaced a bug that wasn't in the consensus algorithm at all: `nucle_codec::ternary::TernaryCodec` pads unused strand length with a *constant* trit, and its 4-byte length header has several leading zero bytes for any file under 16MB. The rotating cipher maps a constant trit to a constant rotation relative to whatever base precedes it, so a long run of one trit value degenerates into a short, fixed-period base cycle once it goes through the cipher — a run of trit `0` became a literal `TATATATATATATATATATATAT...` repeat, dozens of bases long, at the start of essentially every encoded file. That self-inflicted tandem repeat — nothing to do with noise or the aligner — is exactly the kind of region that's hardest for any consensus scheme to recover under indel noise, and was the real cause of several residual errors that looked, at first glance, like a fundamental POA limitation. Fixed with `TernaryCodec::whiten_segment`: every strand's trits (including its padding) are XOR-added (mod 3) with a deterministic, position-addressable pseudo-random stream before the cipher sees them, and un-whitened per-strand at decode using that strand's own known index — position-addressable rather than a sequential-state PRNG specifically because overlapping segments see the same absolute trit position more than once, and decode doesn't know a strand's real-data/padding boundary until after decoding its length header, so unwhitening has to work without needing that boundary.

Verified: the ground-truth encoded strands for the `nucle_vfs` Nanopore tests no longer contain any long repeats (previously up to 140+ characters of a 2-base alternation), and residual consensus errors under real Nanopore noise are now small, localized 1-2-base insertions rather than sprawling repeat-region corruption. At real Nanopore noise density nearly every position is genuinely contested, so the confidence gate rarely skips the extra fold orderings — a real, non-hidden compute cost that buys real correctness where it's needed.

That narrowed the remaining gap to "Reed-Solomon can't correct a strand that survives consensus wrong-but-present rather than missing" — but Reed-Solomon itself turned out to have two real, previously undiscovered bugs of its own, unrelated to consensus or the codec. First: parity symbols are arbitrary GF(256) values spanning the full 0-255 range, but `dna_write` packed each one into DNA via the same 2-bit `Nucleotide::from_bits` used for data strand bytes (which are always pre-restricted to 0-3) — any parity byte outside that range was silently dropped, destroying the overwhelming majority of every parity strand's content without ever raising an error. Second: `consensus_then_rs_decode`'s parity conversion collapsed a strand that failed consensus out of the array entirely (`filter_map`) rather than leaving a gap at its position, which shifted every later parity strand onto the wrong evaluation point (`x = k + j` used the strand's position in the surviving subset, not its true configured index) and corrupted the whole stripe regardless of how many strands were actually wrong. Fixed by packing each parity byte into 4 bases (`Nucleotide::byte_to_bases`/`bases_to_byte`, `DnaStrand::from_packed_bytes`/`unpack_bytes`) and representing every erasure — data or parity — as `Option`-per-slot end to end, so a missing strand's true codeword position is never lost (`reed_solomon::tests::test_rs_parity_reindexing_does_not_corrupt_decode`).

With those two bugs fixed, `ReedSolomon::decode_stripe` was rewritten from plain erasure-only Lagrange interpolation to genuine combined error-and-erasure decoding via the Berlekamp-Welch algorithm (`GF256::solve_linear_system`, `GF256::poly_divmod`, and a `try_welch_decode` since replaced by Gao's algorithm, see "Reed-Solomon over strand bases"): it can now blindly correct up to `parity_count / 2` strands that come back from consensus wrong-but-present, without ever being told which ones, in addition to reconstructing up to `parity_count` known-missing strands — combinable per the standard `2*errors + erasures <= parity_count` bound. Verified directly with dedicated unit tests (`test_rs_corrects_silent_error_without_knowing_position`, `test_rs_combines_erasure_and_blind_error`), and the full workspace suite — including the 50x-coverage Nanopore fuzz test — passes with zero regressions.

Nanopore's full end-to-end recovery still failed at realistic settings even with all of this (verified at 50x coverage and 12 parity strands; `nucle benchmark -p nanopore -r 4` and `-r 12` both reported FAIL at the CLI's real defaults, ~14% combined error rate). Direct ablation, comparing `-r 0` through `-r 50` on identical noisy input, produced the *exact same* decode failure at every redundancy level, ruling out Reed-Solomon as the cause. This was reported, for a while, as an open research problem: "consensus itself does not reliably converge to the correct sequence at Oxford Nanopore's real per-base error rate."

**That conclusion was wrong — not because the ablation was reasoned about incorrectly, but because the "~14% combined error rate" it was measured at was never the real rate.** The test (and every CLI command using `--profile nanopore`: `simulate`, `bench`, `benchmark`, `pipeline`) set *both* `synthesis_profile` and `sequencing_profile` to `OxfordNanopore`. `NoiseEngine::simulate` correctly applies both stages in sequence — synthesis and sequencing are genuinely different physical processes with independent error sources — but synthesis and sequencing on the *same* Nanopore device isn't a real pipeline (you don't synthesize DNA on a nanopore sequencer), and handing the noise engine the same high-error profile for both stages silently doubles the effective per-base rate. Measured directly: `nucle simulate --profile nanopore` reported **~13-14%**, not the ~7% (3% substitution + 2% insertion + 2% deletion) this document had been citing as "Nanopore's real per-base rate" the whole time. The correct pairing — `SimulationConfig::twist_nanopore()`, realistic Twist synthesis + noisy Nanopore sequencing — already existed in `nucle_synth`; it just wasn't the one the test or the CLI used.

With the correct pairing, consensus + Reed-Solomon **does** converge reliably at realistic coverage/redundancy, verified directly rather than assumed: 15x coverage / 6 parity strands recovers exactly on 5/5 seeds (`nucle_vfs::tests::test_roundtrip_survives_nanopore_noise_via_consensus`, always-run), and the *exact* original 50x/12 scale this "wall" was first diagnosed at also recovers exactly on 5/5 seeds under the fix (`test_nanopore_recovery_is_reliable_at_the_original_diagnostic_scale_thorough`, `#[ignore]`d for cost, not because the answer is in doubt). `nucle_synth::noise::stages` pairs `Illumina`/`OxfordNanopore` (sequencing-only technologies in this project's catalog) with `TwistBioscience` synthesis everywhere the CLI simulates noise, rather than the same profile for both stages — `nucle benchmark -p nanopore -r 4`/`-r 12` then reported ~7% error rate per file (the rate documented at the time) and **PASS** for every standard fixture at `-r 12`, a complete reversal from the FAIL this section used to describe. With the profile fitted to a real pool since, the two report 4.8 to 5.9% per file, and every fixture passes at both. `Twist`/`Pristine` are left paired with themselves in that helper: Twist's own error rate is low enough that doubling it is immaterial, and Pristine doubled is still zero. The pairing now lives in one place, `nucle_synth::noise::realistic_stage_pair` (with `SimulationConfig::realistic` built on it). NucleScript's `simulate store` and the playground's shared demo core had kept applying a sequencer pool's profile to both stages, so `simulate store` into a Nanopore pool ran at the doubled rate the CLI had already stopped using; all three now call the shared helper.

Two findings of that investigation stayed open. The consensus was the path with the most votes on its edges, which favours an inserted base; that is fixed (see "Choosing the consensus from the votes"). And where a vote is close, three fold orders are compared (`CONTESTED_CONFIDENCE_THRESHOLD`), which shows that the result does not depend on the order the reads were folded in. It does not show that the result is right: three orders can agree on the same wrong base.

### Choosing the consensus from the votes

Reads folded into the partial-order graph agree on some bases and split over
others. The consensus used to be the path through the graph with the largest
sum of edge weights. An inner base counts twice in that sum, on the edge in
and on the edge out, and the edge that passes it by counts once. So of ten
reads, six exact and four that shared one inserted base, the four won by 8 to
6. No weight on the edges mends this, because whether four reads in ten have
gained a base or six have lost one depends on the channel.

`PoaGraph::likeliest_path` asks which sequence makes the reads most likely.
The bases that reads have at one place form a column. Taking a base in it
says that the reads with another base there misread it and that the reads
with none lost it; passing the column by says that every read with a base
there gained one. The three error rates come from the reads. They are counted
along the path chosen so far and the path is chosen again, until it stands
still. A split can stand still either way, with or without the base, each
making its own rates look right, so both a channel that loses bases and one
that gains them are tried, and the likelier outcome is kept. The k-th equal
base in a row has k chances of having been lost, since which one of a run a
read lost cannot be told.

The confidence of a base is the share of the reads that have it.

### Measured on real nanopore reads

Simulated noise only tests the model of the channel, so `nucle_ecc::realdata`
also scores consensus against real reads: the Clustered Nanopore Reads dataset
(Srinivasavaradhan, Gopi, Pfister and Yekhanin, ISIT 2021), 10,000
Twist-synthesized 110 nt strands with 269,709 Oxford Nanopore MinION reads.
`nucle_ecc/examples/real_reads.rs` runs the full set; a 50-cluster sample under
`nucle_ecc/tests/fixtures/cnr/` runs in CI. [benchmark.md](benchmark.md) scores
all 10,000 clusters, and five more public datasets, next to published figures.

On the first 2,000 clusters (5.77% raw per-base error), the partial-order vote
alone recovers 84.3% of strands exactly, leaving 0.213% per-base error. The
failures have one shape: a homopolymer called one base short or long, or two to
four junk bases on an end. A majority of the cluster's reads share the error,
so no vote can remove it.

`nucle_ecc::polish` adds the one fact the vote ignores, the strand length the
codec wrote. Starting from the vote, it treats the consensus as a candidate
median string. While the length is wrong, it applies the single insertion or
deletion that keeps the summed edit distance to all reads lowest. Then it
applies substitutions while they strictly lower that sum. Where no
substitution helps it tries a move, the best deletion and then the best
insertion, since a strand of the right length can have a base too many in one
run and one too few in another. Of edits that score alike, it inserts into the
longest run and deletes from the shortest: reads shorten long runs and seldom
lengthen them. Forward and backward
alignment matrices per read score each candidate edit in time linear in the
read length, and only the cells near the diagonal are filled in, since an
alignment further off than the read's distance plus one cannot be the best
after any single edit. Results:

| Decoder | Exact | Residual error |
|---|---:|---:|
| Partial-order vote | 84.3% | 0.213% |
| Vote + median polish, length unknown | 80.3% | 0.230% |
| Vote + length-aware median polish | 95.0% | 0.093% |

With the edge-weight rule the vote recovered 81.8% and the length-aware polish
94.7%. The gain is small and real. On all 9,984 strands with a read the polish
went from 9,395 to 9,433 exact: 75 gained and 37 lost, or 0.38 points more
(95% interval 0.17 to 0.59). On the first 3, 5, 10 and 25 reads of up to 2,000
strands from each of eleven other published sets, nanopore and Illumina (MGC+,
LCRC, ERP173549), 72,102 of 82,506 came out exact where 71,995 did: 580 gained
and 473 lost, or 0.13 points (0.05 to 0.21, taking every strand at every depth
for one of its own). Both were scored more than once while this was being
worked out, and two faults of earlier attempts were found on them, so they are
not a test on unseen data.

One figure is lower. The vote alone, with no length, recovers 94.2% of the
whole low-fidelity ERP173549 pool, where it recovered 95.5%: most reads there
lack the first base or two of their strand, and the old rule put them back.
With the length that pool is at 97.0%, as before. No file or block is read with
the vote alone. It is left where a header of an earlier release is looked for,
beside votes polished to that header's lengths.

Without the length, polishing still lowers per-base error but recovers fewer
strands exactly, because a minimal-total-edit string can still be the wrong
length. `dna_read`, the parity planner, the block devices and the demo know
the length of every strand from the codec and the file's size, and
`nucle_ecc::pipeline::vote_groups_of_lengths` polishes the groups whose vote
has another length, or a base that fewer than 7 in 10 of the reads have.

Some reads miss a whole stretch of their strand, because synthesis stopped
early or a molecule broke. Where most of a group's reads do, so does the
vote, and polishing cannot make up thirty bases one at a time. The written
length says which reads are whole. When most reads, or the vote, are off by
more than one base in twenty, the vote of the whole ones alone is tried too,
and the strand that the reads differ less from, beyond the bases they are
short of, is kept (`consensus::fit_to_length`).

`vote_groups` is for callers that do not know. It takes the length shared by
a clear majority of a file's voted strands and polishes only the groups that
disagree; with no clear majority it changes nothing. The read path used to
rely on that guess, and Yin-Yang does not pad its last strand: it was
stretched toward the length of the others, 48 bases to 72 in one file. With
no parity none of 20 Yin-Yang files of 1,000 bytes came back from 10
Illumina reads per strand, though the vote had every strand right, and with
parity one parity strand was spent repairing it. All 20 come back now. A
last group that votes shorter is left alone even without the lengths, since
its reads cannot settle whether the strand is short or they are.

### Speed of the consensus

Aligning a read to the partial-order graph filled in a table of every read
position against every node. Counted as what is lost against matching every
base, no step of an alignment has a negative cost, so a cell that has
already lost more than the best whole alignment does cannot lead to it. The
table is now filled only where the loss stays within a budget, starting at
about two substitutions and doubled until an alignment fits
(`PoaGraph::align`). That finds the same alignment as the full table, down
to the choice between equal ones, which a unit test checks on growing
graphs, repeats and unrelated reads. Reads that all agree skip the graph.
Groups are voted on every core up to 16 threads, and the result does not
depend on how many.

On 4,648 simulated groups across Illumina, Nanopore, the two measured
arrays and Twist, at 5 to 30 reads, every sequence and every confidence was
the same as before. The 4,001 strands of a 100 KB ternary file at 10
Illumina reads each took 0.76 s on 4 cores where they took 28.3 s on one;
1,001 strands at 10 Nanopore reads, 2.2 s where they took 18.3 s.

All of the above uses the dataset's cluster labels. A real sequencing run has
none: reads arrive shuffled, with nothing saying which strand each came from.
`nucle_ecc::cluster::cluster_reads` recovers the groups from the reads alone,
following the candidate-then-verify shape of Rashtchian et al., "Clustering
Billions of Reads for DNA Data Storage" (NeurIPS 2017). Each read becomes a
MinHash sketch of its 8-mers. Locality-sensitive hashing over 32 single-value
bands proposes candidate pairs, and the edit distance confirms each one
before union-find merges it, so a hash collision alone never joins two
strands. A bucket can hold reads of several strands (strands that share an
index or a motif land together), so each read in a bucket is checked against
one representative of every cluster already in that bucket, up to 32, rather
than against its neighbour in the bucket. The buckets of a band are worked on
at once, on every core, and the edit distance is counted 64 bases at a time
(`nucle_ecc::distance`, Myers 1999). `realdata::evaluate_blind` pools
and shuffles every read, clusters, takes the length-aware consensus of each
cluster (at most 64 reads, since agreement saturates long before that; a
single read stands as its own guess), and counts references recovered
exactly. The polish length is the references' length; when they come in
several, as an order sheet's header and data strands do, each cluster takes
the one nearest its median read length (it used to be the commonest
length, which lost every header strand of a flanked order sheet). On the same 2,000 clusters:

| Merge threshold (edit distance / length) | Clusters | Purity | Recovered |
|---:|---:|---:|---:|
| 0.15 (default) | 2,096 | 100.00% | 94.95% |
| 0.20 | 1,998 | 99.86% | 94.90% |
| 0.25 | 1,832 | 92.57% | 83.75% |

With the true labels the same consensus recovers 95.00%, so at the default
threshold blind decoding loses one strand. (The first version of the
clustering compared each read only with the bucket's first read and its
neighbour; it split the same reads into 2,426 clusters and recovered 0.3
points less.) Over-splitting costs little, because each fragment of a strand's
reads still votes to the right sequence. Over-merging is what hurts: at 0.25, chains of
near-threshold pairs join distinct references (the dataset notes its
references are not uniformly random), and a merged cluster's vote matches
neither. The default stays at the threshold that kept every cluster pure.
`nucle reads <Centers> <Clusters> [--limit N] [--blind]` runs both
evaluations from the CLI.

### Measured on real Illumina reads

The second dataset is Illumina: runs ERR15127739 (high fidelity) and
ERR15127744 (low fidelity) of ENA study ERP173549, Gimpel et al. 2026. Read
1 of every pair was assigned to its designed 129 nt reference by 12-mer
voting and trimmed of adapter, and up to 30 inserts per reference were
written in the CNR layout (`Centers.txt`, `Clusters.txt`); all 11,293
references are kept, the repetitive ones included, and 11,210 and 11,218 of
them have at least one read. The references come from
[fml-ethz/dt4dds-benchmark_notebooks](https://github.com/fml-ethz/dt4dds-benchmark_notebooks)
(`07_PoolExperiments/final/combined/padded_indexed.fasta`, GPL-3.0), which is
why no sample of this set ships with the tests. Same example, same decoders:

| Decoder | High fidelity, 306,408 reads, 0.16% raw error | Low fidelity, 292,119 reads, 1.70% raw error |
|---|---:|---:|
| Partial-order vote | 99.74% (0.005% residual) | 95.41% (0.152%) |
| Vote + median polish, length unknown | 99.70% (0.007%) | 93.18% (0.204%) |
| Vote + length-aware median polish | 99.76% (0.004%) | 96.81% (0.113%) |
| Labels discarded: cluster with a fitted threshold, then length-aware polish | 99.71% (purity 100%) | 95.79% (purity 99.80%) |

The length-aware polish matters most on the noisy pool, where it fixes 157
strands the vote got wrong. What remains there is mostly coverage: the
low-fidelity pool's wide spread (σ 1.14) left 629 references with five reads
or fewer, and those were recovered 53% of the time against 99.9% for
references with 21 or more.

Blind decoding first ran at the nanopore threshold, 0.15, and fell five
points short of the labels (93.93% and 92.16%).
`nucle_ecc/examples/blind_breakdown.rs` sorted the 676 references it missed
in the high-fidelity pool: 436 were tandem-repeat references from the
Goldman part of the pool, many of them a few bases from one another; 172
were outvoted inside a cluster another reference dominated; 27 fail even
with the true labels; 41 had other causes. A 15% edit distance is the right
merge test for MinION reads at 6% error, and far too loose for Illumina
reads at 0.16%: it joins references that differ by a handful of bases.

No fixed threshold serves both, so `ClusterConfig::fitted` measures the
noise before clustering. `cluster::mate_distances` samples 2,000 reads and
finds each one's closest LSH bucket-mate (candidates ranked by bands shared;
buckets of more than 1,024 reads, a motif many strands share, are ignored),
which is almost always another read of the same strand. The threshold is 1.6
times the 90th percentile of those distances, kept between 0.03 and 0.15.
The estimate takes 2 to 8 seconds against minutes of clustering:

| Merge threshold | High fidelity | Low fidelity | CNR, first 2,000 (MinION) |
|---:|---:|---:|---:|
| 0.03 | 99.71% | 94.42% | |
| 0.05 | 97.07% | 95.79% | |
| 0.08 | 95.66% | 94.05% | |
| 0.10 | | | 93.40% |
| 0.13 | | | 94.65% |
| 0.15 | 93.93% | 92.16% | 94.95% |
| 90th percentile of mate distance | 0.000 | 0.031 | 0.097 |
| **Fitted threshold** | **0.030 → 99.71%** | **0.050 → 95.79%** | **0.150 → 94.95%** |

At the fitted threshold the breakdown of the high-fidelity pool finds 29
misses instead of 676: 26 fail even with the true labels and 3 are
tandem-repeat references. Too tight a threshold over-splits instead (64,099
clusters for the low-fidelity pool's 11,218 references at 0.03), which costs
less than over-merging but still loses strands whose reads end up in
fragments too small to outvote their errors. `nucle reads --blind` uses the
fitted threshold and prints it.

#### The same pools, decoded by a NucleScript program

The numbers above came from the Rust examples. To get them from the
language itself, `scripts/erp173549/prepare.py` rebuilds both pools from
the published data (read 1 of each run from ENA, and the references at a
pinned commit of the notebooks repository; Python standard library only),
and `scripts/erp173549/decode.nsl` decodes each pool with `decode reads`,
once with the labels and once `blind`:

```bash
python scripts/erp173549/prepare.py
cd scripts/erp173549 && nucle run decode.nsl
```

The script trims a little differently from the preparation above. In the
low-fidelity pool only about two reads in three carry an exact copy of the
adapter, since the adapter was synthesized with the oligo and carries its
errors, so the script also finds it by its last ten bases, then by its
first six near position 129, and failing both cuts the read at 129. It
keeps slightly more reads, with slightly more error. The program took 20
minutes for the two pools, with a release build in November 2026. What the
functions it calls gave on 24 December 2026:

| | High fidelity | Low fidelity |
|---|---:|---:|
| Reads kept | 306,715 (0.22% raw error) | 292,942 (1.85% raw error) |
| References with a read | 11,209 | 11,224 |
| Labels kept | 99.74% (11,180 exact, 0.007% error left) | 96.99% (10,886 exact, 0.109% left) |
| Labels discarded | 99.73% (threshold 0.030, 13,984 clusters, 100% pure) | 95.77% (threshold 0.050, 23,321 clusters, 99.84% pure) |

In November they were 99.73%, 96.94%, 99.73% and 95.82%. The table above was
not measured again; every figure here is within 0.2 points of it.

### Measured consensus curve

`consensus_vote(source, coverage: c)` gives its result the source's error
rate times the share of error a consensus of `c` reads leaves. A source that
is a consensus itself has no reads left to vote on, and the result keeps its
rate. That share
was 1/c², a guess the type system treated as a bound. Real reads leave
more: at 10 reads per strand the MinION sample kept 3.7% of its error, not
1%. The share is now measured.

`nucle_ecc/examples/coverage_curve.rs` takes every strand with at least
`c` reads, keeps its first `c`, decodes them with the published decoder
(partial-order vote, then median polish to the strand length), and divides
the per-base error left by the reads' own:

```bash
cargo run --release -p nucle_ecc --example coverage_curve -- Centers.txt Clusters.txt
```

It ran on 24 December 2026 on the MinION sample in the repository (50
strands, 5.76% raw error) and on both ERP173549 pools as
`scripts/erp173549/prepare.py` builds them (11,293 strands each, 0.22% and
1.85% raw error). Each cell is the error left as a share of the raw
error; a cell in parentheses rests on fewer than 30 strands and is not
used:

| Reads per strand | MinION, 50 strands | Illumina, high fidelity | Illumina, low fidelity | Type now | 1/c² before |
|---:|---:|---:|---:|---:|---:|
| 2 | 0.8711 | 0.6581 | 0.7911 | **0.8711** | 0.2500 |
| 3 | 0.2241 | 0.1699 | 0.2016 | **0.2241** | 0.1111 |
| 4 | 0.1231 | 0.0845 | 0.1379 | **0.1379** | 0.0625 |
| 5 | 0.0600 | 0.0383 | 0.0524 | **0.0600** | 0.0400 |
| 6 | 0.0537 | 0.0331 | 0.0360 | **0.0537** | 0.0278 |
| 8 | 0.0197 | 0.0239 | 0.0127 | **0.0367** | 0.0156 |
| 10 | 0.0367 | 0.0176 | 0.0062 | **0.0367** | 0.0100 |
| 12 | 0.0225 | 0.0165 | 0.0024 | **0.0225** | 0.0069 |
| 15 | 0.0162 | 0.0155 | 0.0013 | **0.0210** | 0.0044 |
| 20 | 0.0210 | 0.0160 | 0.0007 | **0.0210** | 0.0025 |
| 25 | (0.0000) | 0.0091 | 0.0003 | **0.0210** | 0.0016 |
| 30 | (0.0000) | 0.0004 | 0.0002 | **0.0210** | 0.0011 |

`nucle_lang::probabilistic` keeps the three columns and builds the curve
from them:

- at each coverage, the worst of the three read sets;
- a coverage between two measured ones takes the lower one's share, and a
  coverage past a set's last measurement keeps its last share, so nothing
  is extrapolated;
- each share is the largest measured at that coverage or above, so more
  reads never make the type worse;
- a point measured on fewer than 30 strands is left out (the MinION
  sample at 25 and 30 reads: 23 and 19 strands, with no error left);
- one read leaves the rate unchanged, as before
  (`E-CONSENSUS-NOOP-COVERAGE`).

The MinION sample is the worst of the three at every coverage but 4, so it
sets nearly all of the curve: an Illumina pool is typed with more error than
its own reads left. Two reads barely help (0.87 of the error left): where
they disagree there is no majority. The share falls fastest between 2 and 5
reads.

Each row uses the strands with at least `c` reads, so the deepest rows
rest on the best-covered strands. The high-fidelity pool's residual falls
24-fold between 25 and 30 reads, which looks like the selection rather
than five more reads. The curve does not use it: the MinION share at 20
reads holds past 20.

What the types say now: a Nanopore pool's 5% becomes 0.18% at 10x
(0.05% before) and 0.11% at 30x; an Illumina pool's 0.35% becomes
0.013% at 10x (0.0035% before). `nucle_lang/tests/consensus_curve.rs`
pins the curve: it never rises, it covers every measured point, the
MinION column matches what the decoder does today on the sample in the
repository, and the checker infers it.

Three limits. The MinION column rests on 50 strands; the full Clustered
Nanopore Reads set has 10,000 and would narrow it. No Twist or IDT reads
were measured, so those pools get the same curve applied to their
profile's rate. And the ERP173549 pools were prepared with at most 30
reads per strand, so nothing past 30x was measured.

## Retrieval Architecture

```
Query → [Vector Index] → [Primer Resolution] → [Strands of the file]
```

- Each file tagged with unique PCR primer pair
- Vector index enables content-addressable lookup
- `nucle_index::crispr_sim` simulates picking strands by primer, with a share
  of targets missed and of other strands picked. `dna_read` runs it only for
  strands that lie in the pool by number: it stops if nothing is found, and
  takes the strands from the catalog, so what it misses or picks wrongly does
  not reach the decoder. Simulated reads are picked by
  `nucle_index::locate`, and those it misses or takes for another file's are
  missing or wrong for the decoder too

**Honest naming: this is metadata similarity, not semantic search.**
`nucle_index::vector_index` represents each file as a fixed-length vector
of hand-engineered features (filename characters, log-scaled size,
content-hash bytes, file-type one-hot) and ranks by cosine similarity
over those slots — real, complete, and well-tested for what it does
(obviously similar files score higher), but it's not a learned/neural
embedding and never looks at file *content*, only metadata. It can't
understand "find my large document about DNA" the way a real embedding
model would. `embed_query`'s own doc comment already says it "simulates
what an embedding model would produce" — which is exactly the gap: a
real embedding, whether a local model or an external API call, would be
a genuine architecture change (a new, meaningful dependency either way),
not a small fix, and hasn't been built. Until then, every "semantic
search" reference in code comments/docs/CLI help text has been reworded
to "metadata similarity" so nobody mistakes hand-engineered feature
matching for content understanding.

## VFS Abstraction

The VFS layer presents DNA storage as a device:

```rust
// Core syscall-style interface
fn dna_write(name: &str, data: &[u8], redundancy: u32) -> Result<FileHandle>;
fn dna_read(name: &str) -> Result<Vec<u8>>;
fn dna_read_version(name: &str, version: u32) -> Result<Vec<u8>>;
fn dna_history(name: &str) -> Vec<VersionInfo>;
fn dna_rename(old_name: &str, new_name: &str) -> Result<RenameResult>;
fn dna_stat(pool: &DnaPool) -> Result<PoolStats>;
fn dna_delete(name: &str) -> Result<()>;
```

### Durable, cross-process persistence

`NucleOS::new(max_files)` is still purely in-memory (used for short-lived/scratch instances — benchmarks, `nucle doctor`'s roundtrip probe). For a real, durable pool, `NucleOS::open(pool_dir, max_files)` loads whatever a prior `NucleOS::persist(pool_dir)` call wrote to `pool_dir/state.json` (or initializes fresh state if the directory is new), and `persist` writes back atomically and keeps the state it replaces (see [Files that survive a crash](#files-that-survive-a-crash)). Only `pool`/`catalog`/the primer-index counter are actually persisted. Primers regenerate from a fixed seed, but the persisted `primers_used` counter now overrides a too-small reopen hint so every historical address remains resolvable; a pool opens with one more pair than it has used, and when writes consume the library it goes on from where it stopped, to twice as many. Each new pair is compared with all others, packed 32 bases to a word. A store used to make every pair twice, which at 1,000 files was more than half its time. `search` is rebuilt by replaying every current catalog entry, so neither primers nor search need their own on-disk copy. `nucle_cli` resolves where a pool lives via (in priority order) an explicit `--pool-dir` flag, `NUCLEOS_POOL_DIR`, or a project-local `.nucleos/` directory created on first use (see `resolve_pool_dir`/`open_pool`/`change_pool` in `nucle_cli/src/main.rs`). This is what makes `nucle store` in one process visible to a `nucle retrieve` in a later, separate one.

#### Files that survive a crash

A file that is renamed into place without being flushed can come back from a
power cut as zeros: the new name reached the disk and the bytes did not. That
happened to a pool of 134 files, whose `state.json` was 2.4 MB of zero bytes
after the PC went down 20 seconds after a store, with no earlier copy.

`nucle_durable` writes every file whose loss costs data:

- **Flushed, then renamed.** The new contents go to `<name>.tmp`, are flushed
  to the disk, and only then take the file's name. On Unix the directory is
  flushed too. Windows has no such call; NTFS journals the rename.
- **A checksum.** Pool state, pool keys and block-device images carry the
  SHA-256 of the rest of the document in a `sha256` field. Older releases
  skip the field, and a file without one, written by them, still opens. Another
  program can write such a file anew and leave its values as they are: `jq`,
  Python's `json`, an editor, a transfer as text. The text is made again as it was
  saved, and only the checksum says whether it is that. If it is, the file opens
  without a word, and otherwise it counts as damaged. For this the maps in a state
  are written in the order of their keys, so that a program that sorts them, or
  writes `3.0` as `3`, has not taken away what the checksum is of.
- **The last good copy.** A save keeps the file it replaces as
  `<name>.previous`, and renews that copy only once the new file has the
  current one's name, so a save that fails has changed nothing. When the
  current file is missing or fails its checksum, the previous one is opened,
  with a warning on standard error that says what is wrong with the file and
  what went with it (see [Lost saves](#lost-saves)). The next save moves the
  damaged file to `<name>.damaged` and leaves the good copy where it is. If one
  is there, the next is `<name>.damaged.2`, and so on: each can be all that is left
  of something, and none is replaced by another. With
  no good copy, a file that fails its checksum and still parses is opened with
  a warning: parity can mend the bases of a strand, and every file in a pool is
  checked against its hash when it is read. If nothing can be read, opening is
  an error that names both files.

So a crash costs at most the save that was under way. Damage found later costs
the last save, and more if a release up to v0.1.98 made the last ones (see
below). A pool takes twice the disk space for it. `config.json`, the
list of users who may confirm, is flushed but has no copy to go back to: an
older list could let in a user since taken off it.

##### The state's format

`state.json` holds the strands, the catalog and a few counters, and is written
again as a whole for every change. In format 1 every base was a quoted letter
on an indented line of its own, 17 bytes for 2 bits: three files of 200 bytes
took 125 KB. Format 2 writes a strand as a string, without indentation:

```json
{
  "sha256": "5e8b...",
"version":"this pool was saved by a later release of nucle; update nucle to open it",
"format":2,"saves":3,"primers_used":3,"max_nucleotides":null,"next_strand":33,
"strands":{"archive-0a82...":[[0,0,0,0,"ACGTCAGT..."],[9,0,0,1,"GTCA..."]]},"catalog":{...}}
```

(on one line after the checksum). A strand is its ID, its index and source
index in the file, 1 if it is parity, and its bases. The same three files take
9.7 KB, of which 6.7 KB are bases.

Pools in format 1 are read as before. The first save, which a `retrieve` can be
too, writes format 2 and keeps the old file as `state.json.previous`, so a crash
in between leaves the pool in one format or the other, whole. Releases up to
v0.1.98 do not look for a format, but they expect a number for `version`. They
refuse the pool, change nothing, and print the sentence that is there instead.
To go back to such a release, rename `state.json.previous`, which is in the old
format until the second save. A format later than 2 is an error in this release
and not damage: the older copy beside it is not opened.

The number stands for the fields. Two builds that both wrote format 2 had one
field that differed. Each took the other's pool for damaged, opened the save
before, and its next save replaced the newer one. So a change of any field needs
a new number: `the_fields_of_format_2_do_not_change` in `state.rs` compares the
names and types in a saved state with a list. And a state that matches its
checksum is what was saved, so if it does not read, that is an error, for a
block-device image too. The file and its copy stay as they are. The same goes
for a state or an image without a checksum that is whole JSON and lacks a field.

A state whose numbers cannot be right costs the file they are about and not the
pool. Counts used to be allocated for on the state's word: one of 4,000,000,000
strands asked for 96 GB and ended the program. `DnaFile::impossible` holds each
file's counts and sizes against the strands that are there before it is read,
and the error names the file and the number. A negative number, or one its field
has no room for, is said when the pool is opened. The IDs of strands are the
pool's own, so if they cannot be right the strands get new ones. A pool can give
out 65,536 primer pairs. One that says it has given out more can be read, and
nothing can be stored in it. `nucle_vfs/tests/wrong_numbers.rs` sets the numbers
of a state wrong one after the other.

So an older release can share a pool with this one only while the pool is in
format 1. What follows about older releases is for such pools.

##### Lost saves

When a pool is opened from the previous copy, the warning lists what the audit
log has after the save that copy is of, and says "at least": the log can lack
an entry. Releases up to v0.1.98 save `state.json` without renewing the copy
and log changes without the version they were saved in. After such a release has
used the pool, the copy can be several saves old, and all of them are listed.
It can also have made the very save the copy is of, so an entry of its own is
listed only if the copy does not show the change.

A command that only reads saves nothing then, not even what it found out about the
file. It did, and so the older copy became the pool, and the next command said
nothing of it. A change does go on from the copy. What is older for that is known
from the audit log as long as it is so: the newest write of a file whose archive ID
the pool does not have was lost. The file's next store, or its deletion, ends that,
also the deletion of a file that is not there any more.
A change is logged after it is saved, under the same lock. So a reader that finds
something lost, in a log that has not got as far as the state, reads the log again
once the lock is free, for five seconds at most. An entry that is not there then
never comes, because the process was killed or the disk was full.
The save that goes on from the copy gives each of these files an entry of its own,
`missed`. So the log of a release up to v0.1.98, which has no version numbers, is
enough after that save too. If such a log shows no change that the copy lacks, any
file can be older, until the next save. It is the same if the log is gone together
with the state: after the next save nothing tells an older file from a new one, and
`retrieve` gives it with exit code 0. Store the files again that changed last.

No new version is made of older bytes: it would pass for what was stored last.
`migrate` and `extend-fountain` refuse such a file, for `nucle agent` too, and
`rename` moves it with what is said of it, and gives no other file the name of one
that is missed.

If neither `state.json` nor its copy is there and the audit log has changes in
it, the pool is not a new one: every command says that its state is gone and
exits with 1. It used to open as an empty pool. To start one in the same
directory, move `audit.log` out of it first.

No version number is used twice, so that a process that still has a lost
version open is refused when it saves. What numbers an older release used is
not known, so the first save after a loss takes the time in seconds since 1970
as its version, which no count of saves reaches.

The primer pairs of lost files do not come back. Their strands may still be in
the tube, and would be amplified together with those of a new file that got the
same pair. So the number of pairs given out is also in `primers.json`, written
before the state that uses them. An older copy of the state, a new pool in the
directory of one whose state is gone, and a copy put back by hand all go on from
there. The file can be lost or damaged itself, and releases up to v0.1.98 do not
write it, so the count is also never lower than the number of stores in the
audit log, or than the last pair that it says a store took. After a loss every
store that the log has since the copy, and no pair of, counts as one
more pair, too. If both the file and the log are gone, the pairs given out
since the copy are not known.

The bases of a pair can leave a small Fountain file too few droplets that are within
the limits: two of the first 200 pairs do. Such a pair is passed over for the next
one. `primers.json` keeps it, with the size of the file, for a larger file or one in
another codec. It is taken out before the state is saved that uses it, so what is in
there has never been given out. If the file is lost, or older than the pool, the pairs
in it count as given.

##### After a delete

The copy of the save before still has the strands of a file that was just
deleted. They used to stay there until the next save, with nothing said. A save
after a delete writes the new state into both files, as turning encryption on
does, and removes what an interrupted save had left. There are still two good
copies. `state.json.damaged` is not removed: it can be the last that is left of
files that a disk lost. The command names it, and the copy as well if that could
not be written. If the state is damaged after that, the pool opens from its copy,
and the warning says that by the audit log no file is missing.

##### The key and its copy

Turning encryption on or off rewrites the previous copy as well and removes
unfinished files. `state.json.damaged` is encrypted or decrypted with the rest and
stays, since it can be all that is left of a file; it used to be removed without a
word. So no plain text stays behind; if a file cannot
be cleared, `encrypt-pool` fails and names it. The key never changes and is
kept twice, as `key.json` and `key.json.previous`. A `key.json` that is missing
or damaged is put back from the copy, with a warning, once the copy has opened
the pool.

Releases up to v0.1.98 know neither copy. When one of them decrypts a pool, the
copy of the key stays behind; the pool counts as encrypted only if its state
is, so it stays decrypted, and the next save removes the copy. When one of them
encrypts a pool, `state.json.previous` stays behind in plain text. Opening the
pool warns of it, and the next save encrypts it. If `state.json` is damaged
before that, the plain copy is refused like any other plain state in an
encrypted pool, and `encrypt-pool --finish` takes it.

##### A plain state in an encrypted pool

Whoever can write to the directory can put a `state.json` of their own there. It
used to be opened with the owner's key, and its files given out, with half a
sentence of warning. A state that is not encrypted was not written with the key,
so it is refused, in the place of the state as in that of its copy, and nothing
is changed.

There is one honest reason for such a state: `encrypt-pool` or `decrypt-pool` was
cut off. Before either has a plain state beside the key, `key.json` gets the
SHA-256 of just that state, encrypted with the data key, and it is taken out when
the change is done. Only someone with the key can write that, so the pool opens
after an interruption at any point, and no other plain state does. The tests stop
both commands between every two writes.

Releases up to v0.1.98 left no such word. What one of them left cannot be told
from what a stranger put there, so the owner has to say so:
`nucle --pool-key ... encrypt-pool --finish` takes the plain state for the pool's
own, encrypts it and says how many files are in it.

A stranger who can remove the key files too leaves a plain pool, in which nothing
says that it was encrypted. The owner does, by giving `--pool-key`: a pool that is
not encrypted is refused then, before anything of it is read or written. Before,
it was read as the owner's, with a note, and what was stored after that went to
the disk in plain text. For `NUCLEOS_POOL_PASSPHRASE`, which can be there for other
pools, it is a warning. If both key files are gone and the state is still
encrypted, every command says that the key is missing and which files to put
back. It used to say that the state does not parse.

Tests put every one of these files through zeros, a cut in the middle, zeros
from the middle on, an empty file, one changed base and no file at all.

**Concurrency safety.** Several processes can change one pool, and they take turns. A command that changes it goes through `nucle_vfs::update::update`, which holds an exclusive lock on `pool_dir/.lock` while it opens the pool, makes the change and saves it, so each starts from what the one before it saved. Commands used to open the pool first and lock it only for the save, which was refused if anyone had saved in between: of 12 parallel stores 10 were refused, with a message that began "Operation succeeded". All 12 are kept now.

A command waits 60 seconds for the lock, or `--wait SECONDS`, and then says that nothing was stored, deleted, renamed or migrated. `--wait 0` gives up at once.

A command that had to wait may find a pool other than the one it was given for. It looks at the pool when it finds the lock taken, and again when it gets it. If its change touches a name whose versions are not the same both times, it is refused, says which file another process changed, and does nothing. So a `delete --confirm` does not remove a version stored while it waited, and a store does not put its version on top of one nobody has seen, not even when the name was free. Of several parallel stores of one name, one is kept and the others are refused. Changes to other files are no obstacle. What the user last saw in `nucle list` is not known, so a file changed before the command was given is changed like any other.

What a command goes by is looked at again when it has the lock. A pool can be decrypted, encrypted or replaced while a command waits: with `--pool-key` it is refused then if it is not encrypted any more, and without a key if it is encrypted by now, and nothing is written. The list of who may confirm (`config.json`) is changed under the same lock.

`nucle --pool-dir DIR run program.nsl` is one such change: the program runs on the pool that `update` opened (`nucle_lang::load_source_file`), and its error leaves the pool unsaved, so a run is in the pool as a whole or not at all. Without `--pool-dir` a program runs on `NucleOS::new`, as it always has, and the command says that its files are gone.

A read does not take the lock. If it found out something about the file that the pool does not have yet, it records that afterwards, waiting at most 5 seconds; when it cannot, it says so and the read still counts.

`NucleOS::open` and `persist` are there for programs that keep a pool open. `persist()` compares the `version` counter in `PersistedState` with the one it loaded, under the same lock, and refuses if another process has saved since, so nobody's change is overwritten unseen. An instance is saved in the directory it was opened from, or first saved in, and in no other: its log and its key are there. The number of saves does not tell one pool from another that was saved as often, so the checksum of the state it was opened from is compared too, or the nonce of an encrypted one.

**Capacity limits.** `PersistedState`/`NucleOS` carry an optional `max_nucleotides` (`None` by default — unbounded, matching earlier behavior). `nucle capacity [max] [--unlimited]` reports current usage/limit when called with neither argument, or sets/clears the limit (persisting it so later invocations against the same `pool_dir` enforce it too — the limit is pool-level configuration, not a per-invocation flag). `dna_write` checks the incoming file's real, final strand-and-parity nucleotide count — computed *after* codec/ECC encoding, not estimated from raw input size — against `used + incoming` before touching the pool at all, so a refused write leaves no partial strands, no catalog entry, and does not consume a primer address.

**Audit log.** `NucleOS` carries an optional `pool_dir` (set by `open()`, left `None` for an ephemeral `NucleOS::new()` instance) so `dna_write`/`dna_read`/`dna_delete`/`dna_rename` can append one JSON line to `pool_dir/audit.log` per call, success or failure. A change is only in memory until the pool is saved, so its line waits for that (`audit::Trail`): when `persist` succeeds it is logged with the pool version it is in (`saved_as`), when `persist` is refused it is logged as a failure with the reason, and when the pool is closed without saving it is logged as never saved. The log used to say `success` before the save, so of 12 parallel stores, 7 of them refused, it listed 12. The log is an append-only file (`nucle_vfs::audit`), never rewritten, so a crash immediately after an operation can at worst leave one truncated trailing line, never corrupt an earlier entry (a line that fails to parse on read is skipped, not fatal, and the next event starts a line of its own). Each event carries a timestamp, operation, filename, resolved archive ID, success flag, and detail. Migration is a version-preserving `dna_read` + `dna_write`, so it produces those two underlying events and never deletes the old content chain. An audit-log write failure does not fail the underlying operation: this is an observability trail, not a durability guarantee. The command says so, though, because later commands go by the log when they look for files that were lost: one whose deletion it lacks looks like one of these, until `delete` is given its name once more. `nucle audit [--tail N]` reads the log back, oldest first (or only the most recent N).

**Encryption at rest.** `pool_dir/state.json` — the file holding every stored file's actual DNA strands and catalog — can optionally be encrypted, protected by a passphrase. This is envelope encryption, not direct passphrase encryption: a random 256-bit data-encryption key (DEK) encrypts `state.json` itself (ChaCha20-Poly1305, a fresh random nonce per write), while the DEK is wrapped by a key derived from the passphrase via Argon2id (a deliberately slow, memory-hard KDF) and stored in `pool_dir/key.json`. The split matters beyond taste: Argon2id only runs once, when a pool is unlocked (`NucleOS::open_encrypted`), not on every single `persist()` call a `store`/`retrieve`/`migrate` triggers — direct passphrase encryption would add real per-command latency instead. `nucle encrypt-pool`/`decrypt-pool` (both needing `--pool-key`/`NUCLEOS_POOL_PASSPHRASE`) call `NucleOS::enable_encryption`/`disable_encryption`, which reuse `persist()`'s own atomic-write-plus-lock machinery rather than a separate code path — turning encryption on or off is just "read the current state under the *old* key assumption, write it back under the *new* one," a deliberate split inside `persist_inner` between the key used to verify the existing on-disk version (always `self.dek`) and the key used to encode the new write (an explicit `write_dek` override, only ever different from `self.dek` during this one-time transition). That, plus the hash of the plain state that the key file holds during the change (see "A plain state in an encrypted pool" above), is what makes a crash mid-transition self-healing rather than a stuck, unrecoverable state. Deliberately scoped to just `state.json`: `audit.log` and `config.json` stay plaintext (operation metadata/filenames, not file content) — a real, documented limitation, not a silent gap. Also honest about what this doesn't protect against: forgetting the passphrase means permanent, by-design data loss (no recovery mechanism — one would be a backdoor), and a wrong passphrase vs. a corrupted key file deliberately produce the same generic error, since distinguishing them would leak information a real system shouldn't.

**Proactive integrity scanning.** Corruption was previously only ever discovered *passively* — a `dna_read` happening to run into it. `NucleOS::dna_scan(prefix)` (`nucle scan [prefix]`) is what lets an operator instead ask "is anything already broken?" for the whole pool (or a name-prefixed subset, matching `dna_list`'s own convention) in one pass. There's no cheaper check available than attempting the real decode — no per-strand checksum exists anywhere in this codebase (only `DnaFile::content_hash`, a whole-file hash) — so `dna_scan` reuses `dna_read`'s own decode/consensus/hash-check pipeline verbatim for every file, rather than inventing a second, parallel one; this is a deliberate reuse, not a shortcut, and it means a scan appends the same audit-log event and updates the same recovery manifest a real retrieve would for every file it touches, even though it never prints or returns any file's actual content. Each result also reports the pool's actual strand count for that file against `DnaFile::total_strands()`'s expectation — informational context alongside the real recovery attempt (not a gate on attempting it, since ECC/consensus might still recover a file missing some strands), useful for telling "some strands silently vanished from `state.json` outside the normal `dna_delete` path" apart from "everything's present but the content itself doesn't recover." `nucle scan` exits non-zero if anything's corrupted, for scripting/CI. Unlike `nucle doctor` (below), which deliberately never touches the real persisted pool, `dna_scan` exists specifically to exercise it — the two are not the same kind of check, and doctor's own ephemeral-instance choice doesn't extend to this command.

**Prometheus metrics exporter.** `nucle serve [--port] [--bind]` is NucleOS's first long-running process and its first network listener — everything else in this project runs, does one thing, and exits. It is deliberately scoped narrowly: NucleOS is still a one-shot CLI, not a network-attached storage service, so `serve` never handles `store`/`retrieve`/etc. itself — those still only ever run as direct, separate CLI invocations against the same `pool_dir`. What `serve` does is expose that `pool_dir`'s *current state* as Prometheus text at `GET /metrics`, re-opening the pool fresh on every single scrape (`nucle_vfs::metrics::collect`) rather than caching a snapshot from startup — other processes are mutating `pool_dir` concurrently while the exporter runs, so a stale cache would defeat the entire point. Metrics are pool-state gauges (file/strand/nucleotide counts, redundancy ratio, encryption status, configured capacity if any, whether the state is damaged and an older copy of it was opened, and how many files are older or missing since) plus one labeled counter derived from `pool_dir/audit.log` (`nucleos_audit_events_total{operation, success}`) — there are no request-latency histograms, because there's no in-process request traffic to measure; each CLI command is its own separate process, `serve` never touches them. The Prometheus text exposition format is hand-rolled string formatting in `PoolMetrics::to_prometheus_text`, not the `prometheus` crate — that crate's registry/global-state machinery is built for instrumenting a long-running request handler, a mismatch for rendering one already-computed snapshot; for a small, fixed metric set, avoiding it is both simpler and one fewer dependency. Uses `tiny_http` (already a workspace dependency via `nucle_playground`) in the same single-threaded blocking-loop style as that crate's own server, rather than pulling in an async framework for a single low-traffic endpoint. Binds to `127.0.0.1` by default — exposing beyond localhost (`--bind 0.0.0.0`) is an explicit, deliberate opt-in, not the default, since this is a genuine network listener now. A scrape error (a locked or momentarily-corrupted pool, a wrong `--pool-key`) surfaces as a single failed HTTP request (500), not a crashed exporter process.

**Per-tenant pool isolation.** A global `--tenant <name>`/`NUCLEOS_TENANT` resolves the pool directory to a `tenants/<name>/` subdirectory of whatever `--pool-dir`/`NUCLEOS_POOL_DIR`/the `.nucleos/` default would otherwise resolve to (`resolve_pool_dir` in `nucle_cli/src/main.rs`) — every existing command picks this up automatically with zero changes to its own body, since tenancy is purely an input-resolution concern, not something threaded through `nucle_vfs`'s business logic at all (`NucleOS`/`dna_write`/`dna_read`/etc. have no notion of "tenant" and never will). This is real isolation via separate storage, deliberately not a shared pool with per-file tenant tags and access filtering: each tenant gets its own wholly independent `state.json`/`audit.log`/`key.json`/`config.json`, so there's no shared mutable state for a filtering bug to leak across tenants with, and every existing feature (persistence, concurrency safety, capacity limits, the audit log, encryption at rest, integrity scanning, the metrics exporter) already works per-tenant for free, unmodified. Omitting `--tenant` is byte-for-byte today's pre-tenancy behavior, unchanged. A tenant name becomes a literal path component, so `nucle_cli/src/tenant.rs` rejects anything empty, `.`/`..`, or containing a path separator, before it ever reaches `std::path::Path::join`. The name is also all that keeps tenants apart, and a disk can take two names for one folder: on Windows `--tenant ALICE` and `--tenant alice.` opened alice's pool, and could delete from it. A name that differs from an existing tenant's only in case, in dots or spaces at the end or in the Unicode form of its letters is refused and the tenant is named, and so is a short 8.3 name on Windows. This holds on every system, because two tenants on Linux would be one after the pool is copied to Windows. Folders that are there keep the spelling they have, also two that Linux keeps apart already. A new tenant's name has to be one that every system can give a folder. `nucle tenants` lists the tenant names that already have data (a plain `read_dir` over the base directory's `tenants/` folder, ignoring `--tenant` itself, since this command's job is enumerating tenants rather than operating inside one).

### Rewrite and versioning

`dna_write` on a filename that already exists used to be rejected outright
("file '<name>' already exists") — genuinely write-once at the file level,
independent of whether the underlying medium (in `nucle_blockdev`'s terms) is
write-once or rewritable. That's gone: a repeat write now stores the new
content as the *next version* rather than erroring. `Catalog` gained a
`version_history: HashMap<filename, Vec<DnaFile>>` alongside its existing
current-only `files`/`name_index` maps — `register()` archives whatever was
current into that filename's history instead of deleting it, so `list()`/
`dna_stat()`/`dna_list()` still only ever see one entry per filename (the
current version), not one per historical write, with zero change to their own
callers. Nothing physically disappears on a rewrite: the new version's strands
land under a fresh, content-addressed `file_id` and a fresh primer (both already
naturally unique per write, before this feature existed), so the old version's
strands simply keep occupying their own, still-addressable slot in the pool —
a rewrite is additive to the pool's real footprint, not a strand-for-strand
swap, matching a real "write another copy, don't erase the old one" medium far
more honestly than an in-place mutation would. `dna_history(filename)` lists
every version oldest-first, ending with the current one;
`dna_read_version(filename, version)` runs the exact same CRISPR/consensus/RS/
codec decode pipeline `dna_read` does, just against a specific version's own
`DnaFile` (both share a new private `decode_dna_file` rather than duplicating
that pipeline). `dna_delete` removes the *entire* version chain
(`Catalog::take_all_versions`, `DeleteResult::versions_removed`) — a history
entry with no current version to point back to would be an orphan nothing else
in this crate expects, so there's no "delete just the current version, keep
history around headless" mode. A superseded version's search index entry is
dropped at write time (search should only ever surface a filename's current
version, the same "one visible entry per name" principle `Catalog::register`
already applies), while its catalog/pool data stays fully intact.

Migration and rename obey that same lifecycle. `migrate_object` reads the current bytes and writes the re-encoded representation as the next version; it accepts every storage codec and no longer deletes first, so the pre-migration versions remain readable with their own recorded codec. `dna_rename` changes the logical name on the current record and every historical record while retaining archive IDs, primers, and pool strands, and refreshes the current search entry under the new name. Collisions are rejected before mutation.

This broke four shipped `docs/examples/*.nsl` programs and their execution tests in a genuinely instructive way: each one demonstrated `Result<T, E>`/`?`/closures'/pattern-matching's error-handling paths by storing the *same filename twice* and relying on the second write failing. Fixed by parameterizing the affected functions to take their target filename as an argument, calling each once with a real, existing file (the `Ok` path) and once with a filename that genuinely doesn't exist under `docs/examples/` (a real, universally reliable `Err` — `std::fs::read` failing — independent of pool state, capacity, or versioning) rather than trying to engineer a still-failing "duplicate write" through some other mechanism. A pool-capacity-based trigger was tried first and abandoned once measured directly: two real fixtures of deliberately different byte sizes (30 vs. 39 bytes) still encoded to byte-identical nucleotide counts under this codec's fixed strand sizing, so a capacity cap couldn't discriminate between "retry the same write" and "a different, smaller write" either — nonexistent-file was both simpler and the only approach that didn't depend on codec-specific size arithmetic at all. `WriteResult`/`DeleteResult` gained `version`/`versions_removed` fields, which meant regenerating `nucle_lang`'s `execution_baseline.txt` golden fixture (every "Stored '...'" line gained a `, version=N` suffix) — an expected, intentional diff the fixture's own test explicitly told me to regenerate, not a regression.

### Self-describing archive header

A pool's persisted catalog lives in `state.json`, beside the DNA. A tube of
strands read decades later arrives without it, so the pool holds a header
that lists its files: name, codec, size, version, data and parity strand
counts, parity per stripe, primer pair and the first four bytes of the
content hash (`nucle_codec::bootstrap`).

**Format version 3** (`nucle_vfs::header`), which is what is written now:

| | |
|---|---|
| Table | the bytes of `ArchiveHeader::to_table`: 6 bytes, then for each file its name and 12 to 32 bytes, then a CRC-16 |
| Rows | 14 table bytes each |
| Parity | Reed-Solomon over stripes of up to 100 rows, one parity row for every four, at least 3 |
| Strand | one HEDGES strand to a row, with its number and the count of rows, 152 nt |
| Primers | one fixed pair of 20 nt each, which no file is given |

The header used to be the weakest part of a pool. Its strands had no parity,
no code that corrects an error and no primers, so one that was not read, or
not read right, lost the list of files, and with it every file. A header for
one file is 5 strands of 192 nt now if its name has up to 8 letters, 6 if it
has up to 22 and more for a longer one, and any 3 of them can be lost. It was
2 to 4 strands of 60 and 162 nt that all had to be read. Simulated runs of 200
in which the header of one file could be read, before and now, by reads per
strand:

| Channel | 3 | 5 | 10 | 30 |
|---|---:|---:|---:|---:|
| low-fidelity array, measured | 11, 194 | 41, 200 | 87, 200 | 167, 200 |
| high-fidelity array, measured | 127, 200 | 160, 200 | 186, 200 | |
| Illumina | 195, 200 | 200, 200 | 200, 200 | |
| nanopore | 6, 198 | 131, 200 | 199, 200 | |

The runs now are the same with the reads turned round and adapters on.

A header costs more DNA than it did, and for many small files more than the
files. Names take most of it:

| Files | Letters in a name | Header now | Header before | The files' own strands |
|---:|---:|---:|---:|---:|
| 1, of 250 bytes | 17 | 6 strands, 1,152 nt | 3 strands, 384 nt | 20 strands, 3,840 nt |
| 10, of 20 bytes | 12 | 23 strands, 4,416 nt | 16 strands, 2,490 nt | 40 strands, 7,680 nt |
| 120, of 20 bytes | 12 | 260 strands, 49,920 nt | 170 strands, 27,438 nt | 480 strands, 92,160 nt |
| 120, of 20 bytes | 60 | 773 strands, 148,416 nt | too many files for it | 480 strands, 92,160 nt |

A tube filled by several orders holds a header for each. Every strand of a
header says how many rows it has, so headers that differ in that number are
told apart. A header for a tube that holds others is written with empty rows
at its end until no other has as many (`header::header_strands_of`), which
`nucle hardware order --in-tube` does; on its own it reads the same. Of two
that do have one size, the one with more reads is read, and what is left is then
the other's. If neither has the most reads of every row, the parity tells which
rows belong together: those of one header agree with its parity rows, and a
mixture does not. Which of the contents read for a row to take is what a set of
linear equations over bits says, 112 for each parity row, so not every choice
has to be tried. If more strands of both are lost than their parity covers, the
error says that two are mixed.
`restore` and `bootstrap inspect` list the files of all the headers they can
read, and say when there is one they cannot. One archive can be there with far
fewer copies than the other, so when a header is complete, the reads that are
like none of its strands are looked at by themselves. A single read that can be
decoded as a strand of another header, and is near to that strand, is enough to
say that there is one. Its files are missing then, and `restore` exits with 1.

If no strand of it can be decoded, reads are left over that the archives listed
do not account for: at least 3 with the primers of a header and the number of a
row, or at least 4 under one of the first 256 primer pairs that no listed file
has. `restore` gives their number on standard error, and for a trace of another
archive that is all: it exits with 0.

The reads under one such pair can also be a whole file, which the pool got after
the header was written that is among the reads. Then the file is missing, and
`restore` says so and exits with 1 (`unlisted_files` in `--json`). They are taken
for one if most are of strands that were read three times or more, if there are 16
of them, or if a listed file was itself read less than twice for each strand, as
in an export, where a file of one strand is one read. There 2 reads are enough, or
one that has both primers without an error. Chance has fewer: one read in 600 of other DNA
starts like the number of a row. A read is of a listed header if at most one
base in 6 differs from one of its strands. Noisy reads can differ in more, so
as many reads as are just inside that limit are allowed for on top of the 3. Nor
is a read of another header if it begins as one of these strands and goes on,
from some base, as one ends, with as few errors in both parts together. One
molecule in 200 lacks a stretch of its strand, up to half of it, and so do all
reads of it.
Of 400 runs of one archive, 300 times through Illumina and the two arrays and
60 times through nanopore, none had such a note, nor had 300 with random reads
or random inserts under the primers of a file or a header. Nor had 200 runs of
two archives and 200 of three, each read 10 to 300 times through the same
channels or with one independent error in 17 or in 10 bases, and all their
headers were listed. A second archive is noticed from one read of each strand on.
Beside one read 100 times through nanopore, of 24 whose strands were read once,
1 was listed, 14 were said to be incomplete and 9 left such a note; of 24 read
twice, 17 were listed and 7 were said to be incomplete.

These runs used the older channel, in which each read has errors of its own.
Through [`molecules-1`](channel.md), where molecules can lack a stretch, 1,000
runs of one archive had no such note, and none ended with 1 for another archive:
100 each at 10, 60 and 200 Illumina reads and at 10 and 60 Nanopore reads per
strand, from 1,000 and from 10 copies. Nor had the header in 20 runs at 200
Nanopore reads. Of 48 archives read once beside one read 100 times through
Nanopore, 17 were listed and 31 were said to be incomplete.

**Versions 1 and 2** are still read. They follow the two-level layout the DNA
Data Storage Alliance described in its 2024 specifications, though not its
byte layout: a sector zero in a code simple enough to re-implement from its
description, pointing to a sector one that holds the file table.

| Strand | Bytes | Length | Contents |
|---|---:|---:|---|
| Sector zero | 10 | 60 nt | tag `NU`, format version (1 or 2), default codec, data strand length, Reed-Solomon parity per stripe, sector-one strand count, CRC-16 |
| Sector one, each | 27 | 162 nt | tag `N1`, index, count, used length, 20 bytes of the file table, CRC-16 |

Both sectors use one code: bytes are XORed with a 32-bit linear congruential
stream (keeping GC near 50%), split into six base-3 digits each, and every
digit picks one of the three bases that differ from the previous base. The
module doc spells out the constants. Version and strand counts take 16 bits
each in version 1 and 32 in version 2. A version that is not known is refused
rather than misread. Headers of several orders in one tube are told apart by
their number of sector-one strands (`ArchiveHeader::every_from_strands`).
Releases up to v0.1.99 look for a sector zero, so they find no header in an
export or an order sheet written with version 3.

A header is whatever the reads say it is, so its numbers are checked before
anything is allocated for them (`FileEntry::impossible`): the data strands
must be the number a file of that size takes with that codec, within what the
codec can number. A file that fails is reported and the others are restored.

Two counts this version would not write are accepted, because releases up to
v0.1.97 did (`FileEntry::unusual`): 256 or more parity strands per stripe,
which no version can decode with, so the file is restored from its data
strands alone; and more Yin-Yang strands than its numbers go to, which only
the pool directory can put in order. `bootstrap inspect` says so beside the
entry.

`NucleOS::archive_header()` builds the header from the catalog (default codec
= the one most files use). `nucle bootstrap export <out.fasta>` writes a
pool's strands behind a header that lists exactly those (`nucle_vfs::export`):
the current version of each file, or every version with `--all-versions`. They
come file by file, by name, version and strand number, so one pool always
gives the same file, and the command names the older versions it left out.
Before, an export also held the strands of older versions, which its header
did not list, in an order that changed each time; such exports read as they
did. `nucle restore` writes an older version as `<name>.v<version>`.
`nucle bootstrap inspect <reads>` recovers the file table from FASTA, FASTQ,
an order sheet's CSV or one sequence per line, with no pool or `state.json`.

### Files from reads alone

`nucle restore <reads> --out <dir>` goes on to the files themselves
(`nucle_vfs::restore`), from what a sequencer returns and nothing else.

**Finding strands in reads** (`nucle_index::locate`). A read may come from
either of a molecule's two strands and has sequencing adapters outside the
primers. So both primers are searched for along the whole read and along its
reverse complement, allowing 4 edits in 20 bases, and what lies between them
is the strand. A read that holds two molecules joined together gives both.
Myers' bit-vector algorithm makes the search a few instructions per base and
primer. The work per read has a limit: 4,000 bases of it are looked at, and at
most 64 primer pairs, those that share the most runs of 8 bases with it.
`restore`, `bootstrap inspect` and `decode reads` all find strands this way.
They used to need a read to start within 4 bases of its primer and to run the
way the strand was written.

Many nanopore reads end inside the last primer. In the three MinION runs of the
LCRC set one primer or the other cannot be found in 37% to 49% of the reads,
and 88% to 98% of those still hold their whole strand. So one primer with at
most 2 edits is enough where the length agrees: the strand ends where its
written length says, within one base in 16, at the place where what is left of
the read fits the other primer best. The table compares a search that needs
both primers and takes one strand from a read (first number) with this one
(second) on the raw reads of those runs: the reads it finds a strand in, and
how many of the 11,745 strands the consensus then gives exactly, at the depth
where the first search has 3 or 5 reads of each. Reads were given to strands by
their content:

| LCRC run | Reads with a strand | Reads with two or more | Exact at 3 reads | at 5 |
|---|---:|---:|---:|---:|
| SRR33980961, fast calls, real time | 62.8%, 91.9% | 3.6% | 561, 2,356 | 1,667, 3,449 |
| SRR33980962, fast calls | 51.4%, 93.8% | 3.6% | 1,620, 6,041 | 5,013, 8,180 |
| SRR33980959, super-accurate calls | 58.8%, 91.6% | 29.2% | 9,825, 11,684 | 11,405, 11,717 |

One primer can be another file's by chance, so such a read does not count for
as much. Where a strand has reads with both primers, one with a single primer
is used only if it is like one of those (30% edits at most; two strands differ
by more), and a file that does not decode with these reads is tried without
them. Among 4,096 primer pairs, in a fifth of the reads of the three runs, 19
of the 42,428 strands found by one primer went to another file, and 54 of the
74,323 found by both.

**Which reads.** A run has millions of reads, and few of them are the header's,
so only reads that can be are looked at closely. Those of a format 3 header
have its primers. The strands of an older header have none, but the first 12
bases of each are one of two sequences. A read is a candidate if it holds one
of the two with at most one error and as many bases after it as the strand
has, which 1 random read in 1,000 does, and 5 in 6 nanopore reads of the
header. Of these, 1,024 at most of each kind of strand are compared with each
other for a consensus, those with the exact 12 bases first. That is 4 reads of
each of the 256 strands that the largest older header has, enough for some of
them to come out right. If one does, four times as many are compared, and so
on up to 64 of each, because this header has no parity and needs every strand.
The other sixth of the reads, with more errors in their first bases, are found
at the end by their likeness to the consensus of those before, of which 1 base
in 6 may differ. Nanopore reads of a strand of 162 bases differ from it by up
to 20. If no strand comes out right, there is no header.

The strands of a header for files with names that are alike differ from each
other by as few as 15 bases, and reads of two or more of them are then sorted
together and give one. But a strand says how many there are, so those that are
missing are known by number, and with it the first 30 of their bases. The reads
are given to the strands by that, then to the one they are nearest to of those
that were voted, and voted again. If the vote is not right by its checksum, the
strand is looked for among those that can be written: no base comes twice in a
row, and only 256 of 729 groups of six bases stand for a byte. Of the 32 nearest
to the reads, one with the right checksum is taken. Of 40 headers for 5 to 100
files, among 3,000 random reads, 39 are whole at 12 nanopore reads of each
strand, where 13 of 20 were, and 28 at 6, where 3 of 20 were.

What is still missing then is a gap in the file table. `restore` lists the files
that the table has whatever stands there, and says which bytes are not known
and how many files are not listed. After a gap nothing says where an entry
starts, and the end of a long name can look like a shorter one. So every way is
followed in which entries that a file can have fill the table, with as many
files as it says, and an entry counts if it is in all of them. `restore` then
exits with 1. Other commands do not take such a header.

The strands of a format 3 header are looked at in the same way, 2,048 first, then
up to 20,000 or 16 for each strand the header says it has. When there is no header, the error says how many reads
there were, how many were candidates and how many were compared. Every read
used to be compared with the others when no header was found, so that 200,000
random reads took over 150 seconds.

The same goes for a file's reads. How a strand starts depends on its number
alone, whatever the file holds, so of many reads under a file's primers those
that start as one of its strands does, with one error at most, are decoded
first. If there are too few of them or they do not give the file, others
follow: 64 reads for each strand the file has, or 2,048 for a small one, and
four times as many if half its strands were found in those. 30,000 reads of
random bases under one file's primers, with 30 of each of its strands among
them, took over 150 seconds and take 0.4; 300,000 take 1.8.

Four cores, functions built with optimization, reads of 150 random bases beside
30 of each strand of a pool with one 500-byte HEDGES file:

| Reads | 200,000 | 2,000,000 |
|---|---:|---:|
| No header among them | 0.3 s, 91 MB | 3.4 s, 859 MB |
| `--flank` with another pair | 0.2 s | 1.6 s |
| Restored under an old header, Illumina | 0.8 s | 8.4 s |
| Restored under an old header, nanopore | 4.9 s | 12.4 s |
| Restored under a format 3 header, nanopore | 6.0 s | 10.4 s |

Reading the reads' file takes 0.4 and 4 seconds more. The memory is the reads',
about 430 bytes for each while the file is being read; decoding nanopore reads
of a HEDGES file took up to 1.5 GB.

A limit can lose what the search without one found, so both were run on 215
pools with headers in formats 1 and 2: 1 to 191 files, of HEDGES alone or of
all codecs, read 5 to 50 times through the Illumina or the nanopore profile, in
file order or shuffled, alone and among 20 times as many random reads. On 126
of them the search without a limit finished in 120 seconds. It listed 1,714
files and restored 1,591. All of these are listed and restored now, among
1,780 listed and 1,778 restored. On the other 89 it got 120 seconds for the
header's reads alone and listed 2,679 files, and all of these are listed now,
among 3,719. No pool gave less among random reads than alone.

**Which file.** The primer library is generated from a fixed seed, so a fresh
one holds the pairs the writing pool gave its files, and the header says which
pair is whose. Older headers do not. A pool takes a new pair for every store,
new versions and deleted files included, so for those the first 4,096 pairs
are tried, where there were as many as files before, or 10, and the hash tells
which file a pair's reads are. A pair's reads are not tried as a file if fewer
than 1 in 8 starts as one of its strands does. The three files whose strands
are most like the reads', in number and length, go first, and the others when
all pairs have been tried as those. What the reads give is worked out once for
all files with the same number and lengths of strands, so another of them takes
no more than decoding it and comparing its hash. 13,660 nanopore reads of a
pool of 125 files took 429 seconds on four cores and take 85. All 125 come
back, where 119 did. What is left is the time it takes to decode the reads,
about 5 seconds of one core for a HEDGES file from 50 nanopore reads per
strand. `restore` says on standard error what it is trying.

Two pools in one tube that both began with the first pair have files with the
same primers, so there are two strands of each number. Which of them belong
together the parity strands say, as they do for headers of one size, and the
hash confirms it. That is for all codecs but Fountain, whose strands have no
place of their own, and for strands that are there once each, as two exports in
one file are: there what one read alone says counts, which among more reads is
taken for a misreading. Two files of 700 and 650 bytes, two of 5,000 and two of
30 and 16 came back from strands that are there once each in every pair of
codecs but Fountain with Fountain, and the larger ones also with two or three
copies of one file's. Of two Fountain files, both came back at 700 and 650
random bytes, none at 5,000, and one of 5,000 with three times the copies. What
is left is tried by depth, if one file was read at least 1.3 times as often, and
a file of a few strands with every choice of one for each number, up to 16,384.
The reads of a number are not voted as if they were of one strand where they are
of several, which used to take minutes and gave nothing. Of three pools with two
files of 40 to 400 bytes each, read 20 or 80 times through nanopore, all six
files come back in 3 to 17 seconds on four cores; with Fountain, none or one in
5 to 34 seconds. A file that is not found has the others' names in its error,
and the way to avoid it, which is `nucle hardware order --in-tube`.

**Which strand.** That depends on the codec:

- HEDGES puts a strand's number in the strand, parity included. If two in five
  reads start with a number, give or take one base, they go by it, and the
  others to the strand whose reads have the same 16 bases somewhere. The strands
  that decode then say, base by base, how they were written. If some are missing
  that the file needs, every read is looked at once more: it goes to a missing
  strand if it has fewer errors against that number's version of the nearest
  strand than against the strand itself, or if it is like none and starts with
  that number most nearly. Of 6,000 strands at ten nanopore reads each, 3.5%
  were missing by the numbers alone if they held random bytes, and 3.9 to 5.2%
  if they held one line again and again, JSON or pieces of README.md. After this
  look it is 2.5%, and 2.1 to 2.5% for the text; 0.9% have no read. If that does
  not give the file, reads sort themselves one by one where single reads decode
  (a trial of eight decides), otherwise by the consensus of their clusters.
  Strands that hold the same 16 bytes differ only in the bases of the number, of
  the 12 bits after it and of the checksum, by as few as 3 of 152, so noisy
  reads of them make one cluster. A file of up to 16 bytes is one data strand,
  whose parity repeats it, and blocks of zeros are alike too. If a file does not
  come back and a cluster has more than 1.5 times a strand's share of the reads,
  its payload is put with each number the file has, each read goes to the strand
  its two ends are nearest to, and the strands are voted again, three times
  over.
- Ternary and Yin-Yang data strands start with their number. Parity strands were
  said to have none, and these codecs were not restored for that reason, but it
  does not hold: a parity strand is a weighted sum of its stripe's data strands,
  symbol by symbol, so its first bases are the same sum of their numbers,
  whatever the file holds. That names it, but it can also be the number of a
  data strand: at 41 ternary data strands and 8 of parity it is for three, and a
  quarter of file sizes have such a pair. A ternary data strand never has a base
  twice in a row and a parity strand has one in four, which tells them apart in
  a vote of any number of reads. Two such Yin-Yang strands are told apart by
  their lengths, 150 bases and 152. So the reads that start with a number and
  are as long as its strand, as clean ones and most Illumina reads are, go by
  their own number first and nothing else is looked at. Next go all reads that
  start with a number, whatever their length: those of one number are put
  together by likeness, and of two such clusters the larger is its strand and
  the other goes to what it is like. If that is not enough, so does each read
  that starts with no number. Only if that does not give the file either are all
  reads put together that are alike. Doing that first lost text that repeats
  itself: Yin-Yang writes a line again as the same bases, so that strands differ
  in the number alone, and two were taken for copies of one. From noisy reads,
  2,000 bytes of a table drawn with lines were lost at 10 reads per strand with
  2% of the bases wrong and 0.5% lost or gained, and a repeated line and JSON at
  20 reads with 3% of each, where random bytes came back. Yin-Yang strands of
  equal blocks differ in one base of their number, so of noisy reads they are
  taken apart in the same way as those of HEDGES when a file does not come back.
  Zeros are the limit: Yin-Yang writes them as `TATATA` all along, and nanopore
  reads lose and gain bases there. Of 20 files of zeros, at 10 and 30 reads per
  strand, all came back from Illumina reads. From nanopore reads, with 4 parity
  strands per stripe, 12 and 19 of 100 bytes and 1 and 20 of 1,000 bytes did. Of
  the HEDGES files one of 80 did not. Ternary and Fountain strands of equal
  blocks are unlike each other. The parity of a ternary or Yin-Yang file with
  one data strand is that strand again. If one vote of all the reads does not
  give the file, they are shared out among the strands, and Reed-Solomon
  corrects what is wrong with some of the votes: 200 of 200 ternary files of 16
  bytes come back from 6 nanopore reads per strand, where 176 did.
- A [screened](#screened-yin-yang-and-ternary) strand is read with its choice
  undone. `yin-yang-screened` strands then have their number, parity included,
  and `ternary-screened` ones start as ternary strands do.
- A Fountain droplet starts with its seed. Its place among the droplets, which
  is what the parity is over, follows only when all of them were read. So the
  parity of a Fountain file corrects wrong droplets here and cannot replace
  lost ones. The file's spare droplets do that, and with some lost, what is left
  of them still [shows which of the others are wrong](#how-far-a-failed-read-goes).

All but HEDGES start with 8 to 32 bases that say which strand it is, and noisy
reads have them wrong at times. The votes of 10 nanopore reads do in one of 20
strands, and a wrong Yin-Yang number is often another strand's. So a file that
does not come back from the starts is sorted once more, by the whole strand. A
strand's reads are then the largest cluster that starts like it and all that is
like that cluster, as far as reads of one strand differ here. Reads that are like
no strand's are put together with those they are like, voted again, and go to the
strand without reads that they start most nearly like, with up to two errors, if
there is one such. Files past about 1,800 strands have too many to compare and go
by the starts alone.

A pool's own read knows which strand each read is of, and `restore` now does as
well from the same reads. Of 200 files of 1,000 random bytes with 8 parity
strands, from 10 nanopore reads of 10 copies per strand, the pool gives back 152
in ternary and 110 in Yin-Yang, and `restore` 156 and 112. Only plain Yin-Yang
files that repeat one block stay behind, such as zeros: 84 of 100 of 100 bytes
and 32 of 100 of 1,000 bytes, where the pool gives 100 and 40.

A file of 500 bytes with 8 parity strands per stripe came back this often in 100
simulated runs, from reads as the strands were written, from reads in both
directions with up to 60 bases of adapter at each end, and from reads in both
directions of which 41% end or start 6 to 18 bases inside a primer and 5% are
two strands in one. The last row is the restore before all this, in 20 runs
where it says so; it gave back no file of another codec.

| Codec | Illumina, 10 reads | Nanopore, 10 reads | Low-fidelity array, 30 reads |
|---|---:|---:|---:|
| HEDGES | 100, 100, 100 | 100, 100, 100 | 100, 100, 100 |
| ternary | 100, 100, 100 | 100, 100, 100 | 100, 100, 100 |
| Yin-Yang | 100, 100, 100 | 100, 100, 100 | 100, 100, 100 |
| Fountain | 100, 100, 100 | 100, 100, 100 | 100, 100, 100 |
| HEDGES, before | 100, 0, 93 | 20 of 20, 0, 0 of 20 | 91, 0, 57 |

The reads are then voted, corrected and decoded as `dna_read` does it, and a
file is written only if it hashes to the header's record. One that is already
there is not replaced unless `--force` is given: it is listed with the reason, the
others are written, and the command exits with 1.

A name in the header came from DNA, and nothing is written outside the output
directory because of one. The file is written all the same, since the bytes have
no other way out: what leads away becomes a folder that says so, `_up` for `..`
and `_root` for the root, as in the names a program's files get.
`../data/report.bin` is written as `_up/data/report.bin`, and the command names
every file that it writes under another name than the archive has.

Every file gets a file of its own on the disk. Names that differ in a pool can
be one here: Windows and macOS take `a.txt` and `A.TXT` for the same, Windows
drops a dot or a space at the end, and two orders in one tube can each have an
`a.txt`. The second is written as `a.txt-2`, the next as `a.txt-3`, and so is a
file whose name a folder has. `--force` replaces what was there before and never
what the same command wrote. Which names are one is asked of the disk. What
Windows can give no file is written as the nearest name it can: `ab_cd` for
`ab:cd`, `_NUL` for `NUL`. The command says where each file is.

### Explicitly out of scope

Beyond durable persistence, concurrency safety, encryption at rest, proactive integrity scanning, per-tenant pool isolation, and rewrite/versioning (above), the following remain deliberate non-goals for the current design:

- **Roles / permissions / file ownership *within* a tenant's pool** — tenancy provides isolation *between* tenants (via separate storage), not access control *within* one: there's still no user model, no file ownership field, no roles. Every caller with access to a given tenant's `pool_dir` (or `--tenant` name) has full read/write within it. A real per-file ownership/permissions model would be its own, separate feature — appropriate once there's an actual need for it, not speculatively.
- **POSIX semantics** — no real directory tree, no symlinks, no `seek()`. The catalog is still a flat key-value map (name → blob), but names are ordinary strings that can look like paths (`"docs/report.txt"`) — `nucle store docs/readme.txt`/`nucle store downloads/readme.txt` from a relative path don't collide, and `Catalog::list_prefixed`/`nucle list <prefix>` filters by that prefix. This is prefix filtering over a flat map, not real tree traversal (no rename-a-directory, no recursive delete) — an absolute source path still strips to its bare leaf name, since that structure is local-filesystem noise, not an intentional namespace.

These boundaries are intentional. The VFS owns the question "how do I store and retrieve a named blob in DNA, durably?" — everything else belongs to layers above it.

## Agent

`nucle agent` takes one command in a sentence (`nucle_agent`). It reads by
rules, with no language model, and does what the whole sentence says or nothing:
a word that it has no place for ends the command with exit code 1, and the answer
says what was understood and what was not.

```bash
nucle agent "store readme.txt with 3x redundancy"
nucle agent "store readme.txt as notes.txt using the yin-yang codec"
nucle agent "store the text 'Call the lab' as todo.txt"
nucle agent "retrieve readme.txt"
nucle agent "retrieve readme.txt to copy.txt and replace it"
nucle agent "migrate readme.txt to codec hedges with 4x redundancy"
nucle agent "search for text files"
nucle agent "list files"
nucle agent "delete todo.txt" --confirm
```

- **Files.** A file is named by a word with a dot or a slash in it, or by
  anything in quotes. A sentence is about one file. A store reads it from the
  folder the command runs in, under the rules of `nucle store`; a text is stored
  only if it is in quotes and the sentence calls it a text, data, content or a
  message.
- **`3x redundancy`** is 3 Reed-Solomon parity strands per stripe, as
  `redundancy: 3x` is in NucleScript and `-r 3` for `nucle store`, and not three
  times the strands. The answer has the number of strands of either kind.
- **Retrieve** shows a file that is text, and writes any file where the sentence
  says. A file that exists stays unless the sentence ends with "and replace it",
  and the files of a pool stay in any case.
- **Delete** removes every version, so it needs `--confirm`, as `nucle delete`
  does, or the same word by itself at the end of the sentence. A migration keeps
  the version from before and does not.
- **A question** changes nothing: with a question mark, a sentence that would
  change the pool or write a file is refused.
- **Search** gives the files of a kind ("text files", "images"), which it knows by
  their extensions, or those with the words in their names. If there are none it
  says so, and ranks all files by the look of name, type and size.
- **`--json`** gives one JSON value for every sentence: `ok`, `command`, `plan`,
  `steps` and `error`, which has a `message`, or is `null`.

A step that fails leaves the pool as it was. The pool's status, its files and a
search do not wait for others that change the pool, and make none where there is
none. A retrieve does not wait to read either, and records what it found as
`nucle retrieve` does.

A program can give a sentence to `Executor::run`, which refuses a delete, since no
one is there to be asked; `Executor::run_with` takes a `confirm` for that. It can
also use the tools without sentences (`nucle tools` lists them): `Executor::execute`
runs a `Plan` of `ToolCall`s in order. If a step fails, those after it are not done
and are reported so, and what those before it did stays done. A `delete_file` that
a program puts in a plan itself asks for nothing, as `NucleOS::dna_delete` does not.
`Executor::execute_with` takes a `Files`, through which every file outside the pool is
read and written.

## Hardware Bridge and Provider Boundaries

The hardware boundary separates the high-level compiler planner from the physical/simulation hardware execution:

```
[NucleScript compilation] → [HardwareRequest batches] → [Provider implementation]
                                                            ├── MockProvider (simulates, instant)
                                                            ├── DelayedMockProvider (simulates real latency on a std::thread)
                                                            ├── FileExportProvider (JSON export)
                                                            ├── TwistProvider / IdtProvider / IlluminaProvider (real HTTP)
                                                            └── NanoporeProvider (real gRPC)
```

- **HardwareRequest**: Models a typed transaction representing a physical operation. `RequestType` has five kinds: `Synthesis`/`Sequencing`/`Destructive` (cost-bearing or destructive, always `confirmation: "hardware"`/`"physical_key"`, gated by `--confirm`) and two read-only kinds requiring no confirmation — `Qc { file_name, checks }`, derived from a `pipeline { ..., verify roundtrip }` stage (one for each time the batch asks for the file to be made, and after that request), and `Recovery { binding_name, consensus_method }`, derived from every `consensus_vote(...)` call (which always produces a `PoolState::Recovered` binding). Both are `effect: Effect::Pure` with an empty `confirmation` string — a deliberate design choice (not a default), since neither touches real synthesis/sequencing hardware or destroys data. Lives in `nucle_lang::hardware` — that module only ever defines and collects request *types*; it does not implement an execution trait itself. (An earlier `HardwareBridge` trait duplicated that concern with zero implementations and was removed in favor of `Provider` below, so there is exactly one execution-side trait, not two unrelated ones.)
- **Provider Trait**: The sole execution boundary, defined in `nucle_hardware::provider`. `submit(&self, batch) -> Box<dyn JobHandle>` is the required method — it returns immediately with a handle to poll (`status()`), block on (`wait()`), or wait for a bounded duration (`wait_timeout()`), rather than treating submission as completion. A timeout does not cancel the remote job. Vendor handles additionally return an opaque, non-secret `resume_token()`; each vendor provider validates that token and reconstructs a polling handle in a later process. `capabilities()` advertises the adapter's static request/profile contract and `validate_batch()` enforces it before side effects; this is intentionally not live SiLA-style discovery. `execute_batch` and `execute_batch_timeout` remain default methods over those primitives. `JobStatus` is `Pending`/`Running`/`RunningAs(String)`/`Unknown(String)`/`Complete(String)`/`Failed(String)`. `Unknown` is for a vendor that could not be asked, or a submission that got no answer, and has the reason: neither says that a job failed. `RunningAs` has what the vendor says where that is nothing known: the job is neither finished nor failed as far as can be told, and `hardware status` shows the words. Twist and IDT document none for an order, so theirs are read as whole words, those for a failure first, and an order is only complete if every word of its status says so or says nothing: "not shipped", "partially shipped" and "Incomplete" are not. `MockProvider`/`FileExportProvider` wrap their instant logic in an `ImmediateJobHandle` (already-terminal the moment it's created); `DelayedMockProvider` spawns a real `std::thread` per submission (sleeping a configurable delay before completing) to demonstrate genuine concurrent hardware submission.

**Real vendor adapters.** `nucle_hardware::{twist, idt, illumina, nanopore}` implement `Provider` against each vendor's actual, real public API — not mocks with a vendor's name on them. Twist, IDT, and Illumina are genuine HTTP clients (new `ureq` dependency, a small blocking client chosen to match `Provider::submit`'s synchronous signature rather than pulling an async runtime into the CLI layer for these three); Oxford Nanopore is a genuine gRPC client (new `tonic`/`tonic-prost`/`prost`/`tokio` dependencies), because ONT's real public API (MinKNOW) is fundamentally different in kind from the other three: it's a local instrument-control protocol with no cloud REST surface at all, not a cloud order-submission service. None of the four has been exercised against a live vendor account or instrument — there are no vendor credentials or ONT hardware in this project's development environment — but every request/RPC each one makes is the real, documented wire call, verified by reading each vendor's actual public developer documentation (or, for Nanopore, by vendoring the real `.proto` files from `nanoporetech/minknow_api` under `nucle_hardware/proto/minknow_api/` and compiling them with `tonic-prost-build` — see that directory's `README.md` for provenance/licensing).

Confidence varies honestly by vendor rather than being uniform:
- **Twist** (`twist.rs`): TAPI's auth model (a token tied to one account email) is confirmed from Twist's public developer portal, but its JSON schema sits behind an account-gated Swagger portal. Public clients show an order placed in four requests for genes and gene fragments, which the adapter's one request for an oligo pool is not, so the CLI does not send it to Twist's own hosts (see [hardware-providers.md](hardware-providers.md#twist)).
- **IDT** (`idt.rs`): the OAuth2 token endpoint (`https://www.idtdna.com/Identityserver/connect/token`) and its unusual auth flow (HTTP Basic client credentials *plus* an actual IDT account username/password, not a plain client-credentials grant) are confirmed from IDT's public docs. The published Swagger description has no request that places an order, so the CLI does not send the adapter's to IDT's own hosts either; the endpoint is the caller's own.
- **Illumina** (`illumina.rs`): BaseSpace Sequence Hub's v2 API base URL, `x-access-token` auth, and `AppSession`/`ExecutionStatus` resource model (with its real, documented `Running`/`Complete`/`TimedOut`/`Aborted`/`NeedsAttention` values) are all confirmed and public. What's *not* generically confirmed is the per-application launch endpoint (BaseSpace's docs detail *updating* an existing AppSession in depth, not the generic launch call), so `launch_path` is required rather than defaulted. Worth naming honestly: BaseSpace has no "commission a wet-lab sequencing run" API either — what it exposes is submitting/monitoring a secondary-analysis app against already-sequenced data, the same underlying reality as Nanopore (physical sequencing happens on owned hardware) wrapped in a genuinely-public cloud API instead of a local one.
- **Nanopore** (`nanopore.rs`): the real, vendored `.proto` files fully determine the wire format, so there's nothing to guess about message shapes or RPC names. The one caller-supplied unknown is the `protocol_identifier` to start, which is flow-cell/kit-specific and has no universal value.

Every adapter's HTTP calls go through a shared `ureq::Agent` (`http_client::new_agent`) with a bounded 5-second global timeout — an unreachable vendor endpoint fails a `submit`/`status` call cleanly instead of blocking the caller indefinitely. MinKNOW connect and RPC calls have the same bound. A caller that wants a bounded whole-job wait uses `JobHandle::wait_timeout`/`Provider::execute_batch_timeout`; expiry leaves the remote job and resume token intact rather than pretending to cancel work it cannot prove was cancelled. The REST adapters are tested against local `tiny_http` servers standing in for the real vendors (genuine HTTP round trips through request-building, authentication, response parsing, resume-token persistence, and a later CLI process's status poll) rather than mocking `ureq` itself. Nanopore has the equivalent local TLS gRPC stand-in, using a generated test certificate to exercise manager discovery, protocol submission, resume-token reconstruction in a fresh provider, and status polling without an instrument.
- **`nucle hardware capabilities` / `export` / `status`**: `capabilities [provider]` exposes the static adapter contract without credentials or network access; it is not live instrument discovery. Export first runs the compiler's own effect/confirmation check (`nucle_lang::typeck::check_program`) — a `.nsl` program missing `confirm hardware`/`confirm physical_key` in source is rejected before its requests are ever collected. It then requires an explicit `--confirm` flag whenever the collected batch contains any non-`Pure` effect, as a second, operator-level acknowledgment distinct from the language-level one. Local providers retain their previous behavior. Twist/IDT/Illumina/Nanopore require a strict provider-tagged JSON config whose secret fields are environment-variable names; HTTPS is mandatory except for explicit loopback test servers. Before submission, the central provider contract requires both the correct request kind and exact profile (`Twist`, `IDT`, `Illumina`, or `Nanopore` respectively); empty, mixed, destructive, QC, recovery, and profile-mismatched batches fail closed rather than being serialized into an incompatible vendor payload. A vendor submission is reported as `Submitted`, not complete, after its opaque token is appended and synced to a create-new JSON Lines job file. `nucle hardware status JOB --config CONFIG` validates the job/config/provider match, reconstructs each handle, and performs a fresh poll without repeating a submission. Unknown providers/fields, missing credentials, malformed IDs or job records, insecure endpoints, and job-file overwrites fail closed. Multi-source vendor exports compile and gate the complete set first, then persist each accepted token before submitting the next source. Full config schemas are in [Hardware provider CLI](hardware-providers.md).

**`--confirm`'s OS-user allowlist.** `--confirm` on its own is a bare, unauthenticated flag — anyone who can run the CLI can pass it. `nucle_vfs::confirm_policy` adds an optional, pool-scoped layer on top: `nucle confirm-users [--add|--remove USER]` manages an allowlist in `pool_dir/config.json` (empty/unconfigured by default — a no-op, identical to pre-existing behavior). Once at least one user is added, `nucle hardware export ... --confirm` additionally checks the invoking OS user (`$USER`/`%USERNAME%`) against that list before the provider ever sees the batch — checked once per invocation, only when the batch actually contains an effectful request, so a Pure-only (`Qc`/`Recovery`-only) batch never consults it at all. This is deliberately *not* presented as real access control: it's an environment-variable read, not a credential or a syscall-level identity check, so anyone with local shell access can set `$USER`/`%USERNAME%` to any allowed name before invoking the CLI. It catches accidents (a script or CI job running as the wrong user) rather than resisting a determined local attacker — real protection against that would need actual key management, out of scope here.

## Block-Device Abstraction

`nucle_blockdev` is a fixed-size, address-addressed block device sitting *parallel* to `nucle_vfs`, not underneath it. `nucle_vfs::dna_write(filename, bytes)` is a whole-file syscall with a catalog, primer-tagged retrieval, and no notion of a fixed block size or address space; a real filesystem driver instead needs `read_block(lba)`/`write_block(lba, data)` over a linear address space. `nucle_blockdev::BlockDevice` is exactly that seam:

```
[Filesystem-like consumer, e.g. nucle_blockdev::blob] → [BlockDevice trait]
                                                            ├── SynthesisArrayBlockDevice   (Atlas/imec-modeled, write-once)
                                                            └── RewritableNanoporeBlockDevice (Mizzou-modeled, rewritable)
```

**Why two backends, not a generic "slow disk" simulator with a config flag.** The two named real-world approaches have genuinely different physical constraints that shape what a block device built on them can and can't do, and the trait's own contract (`is_rewritable()`) exists specifically to expose that difference to a caller, not to decorate two otherwise-identical implementations:

- **`SynthesisArrayBlockDevice`** models the Atlas/imec approach: a dense electrochemical DNA-synthesis array on a CMOS ASIC, described publicly as "orchestrating and controlling millions of individual synthesis sites." A synthesized strand can't be un-synthesized, so this backend is **write-once** — writing an already-written block returns `BlockDeviceError::AlreadyWritten`. `write_batch` models the array's real parallelism honestly: it pays its configured `write_latency` once per chunk of `array_parallelism` blocks rather than once per individual write (verified by comparing elapsed time against the same writes done one at a time on an identically-configured device, not a fixed wall-clock threshold, so the test isn't flaky under CI/parallel-suite load).
- **`RewritableNanoporeBlockDevice`** models the University of Missouri (Mizzou) approach: per the team's own paper title, "synthesis-free and enzyme-free rewritable DNA memory through frameshift encoding and nanopore duplex interruption decoding" (*PNAS Nexus*). Because the write mechanism electronically restructures an existing molecule rather than synthesizing a new one, this backend is **genuinely rewritable** — `write_block` never rejects an overwrite; that's the whole point. The tradeoff their public reporting also describes: read and write both go through one serial nanopore sensor, not an array of parallel sites, so there's no `array_parallelism` knob here — every operation pays its own `op_latency`.

**Blocks are HEDGES strands.** Both backends write a block as HEDGES strands with Reed-Solomon parity over their bytes, the layout of a HEDGES file in a pool (`nucle_ecc::hedges_strands`), and read it back from several copies of each strand. Both noise profiles, `TwistBioscience` and `OxfordNanopore`, are indel-heavy, and an insertion or deletion changes a strand's length. An early version applied noise once and ran plain Reed-Solomon, which cannot correct that, and every read failed. The next voted a consensus of ternary strands first. Its parity was computed one base to a symbol, so a parity strand was 648 bases to a data strand's 162 and seldom came through nanopore reads, and it had nothing to check a block by. A HEDGES strand decodes through insertions and deletions and its CRC-8 rejects a wrong decode, and each block now carries four bytes of its SHA-256.

At the default settings, which did not have to change (8 reads per strand and 2 parity strands for nanopore, 5 copies and 2 for synthesis), random blocks read back:

| Backend | Block size | Reads failed before | Wrong bytes before | Reads failed now | Wrong bytes now |
|---|---:|---:|---:|---:|---:|
| `rewritable-nanopore` | 64 B | 20 of 200 | 2 of 200 | 0 of 400 | 0 |
| `rewritable-nanopore` | 256 B | 6 of 80 | 1 of 80 | 0 of 400 | 0 |
| `rewritable-nanopore` | 4,096 B (default) | 4 of 8 | 0 of 8 | 0 of 96 | 0 |
| `synthesis-array` | 256 B | 0 of 200 | 0 of 200 | 0 of 400 | 0 |
| `synthesis-array` | 4,096 B (default) | 0 of 24 | 0 of 24 | 0 of 96 | 0 |

**Images shared with older releases.** Blocks in older images are still read as the ternary strands they are; a block written again takes the new layout. Such blocks have no checksum, and damage past what their parity can mend can read back as other bytes: 5 of 45 damaged ternary blocks did. So `nucle block read` warns that it cannot verify a block without one, and `--json` has `"verified": false`.

An image that holds a HEDGES block is a version 2 image. Releases up to v0.1.98 read version 1 only and refuse it. They must: they know neither a block's `layout` nor its `checksum`, so they would report every new block as uncorrectable, and drop both fields for good on their next write to any block. A version 2 image has a strand as a string of its bases, under `packed_blocks`, with copies that are alike written once and counted. A base used to take a line, in every copy: eight blocks of 4,096 bytes on the nanopore device took 49 MB, and take 336 KB. `block read` saves such an image each time, and went from 1.6 to 0.6 seconds, most of which is decoding. The version 1 field `blocks` is there and empty, because older releases parse the whole image before they look at its version. An image without a HEDGES block stays version 1. A block whose layout was dropped, in an image shared with a build from before there was a version 2, is told apart by its strands' length, 152 bases for HEDGES and 162 for ternary, and is read. An image from a later release is an error, and never a reason to open the copy from the write before.

**A write is read back.** `write_block` decodes what it stored before it returns. Synthesis noise is permanent, so a block that does not read back is synthesized again, up to three times. A nanopore write is clean and its reads are not, so the write reads the block up to three times. If it never reads back, the write is `BlockDeviceError::WriteNotReadable` and the block is as it was: unwritten, or holding what it held. Writes used to report success for blocks that failed every read. The check costs one read, about 2 s for 4,096 bytes of nanopore on four cores of a desktop PC.

Where write-time and read-time noise get applied differs between the two backends for the same physical reasons as the write-once/rewritable split: `SynthesisArrayBlockDevice` bakes `TwistBioscience` noise in once, permanently, at write time (matching "you can't un-synthesize a strand" — reading later doesn't reroll it, it just recovers what's physically there); `RewritableNanoporeBlockDevice` writes noise-free (frameshift encoding isn't chemical synthesis, so injecting a synthesis-style error model there would misrepresent a method its own paper specifically bills as "synthesis-free") and instead applies fresh, independently-seeded `OxfordNanopore` noise on **every single read call** (via a `read_counter` folded into the noise seed, plus each block's own `write_generation` so re-reading a block after it's been overwritten never reuses a stale draw from a prior version) — matching "every access is a new pass through the physical sensor," not a permanent one-time event.

**`nucle_blockdev::blob`** demonstrates the point of the abstraction concretely: a minimal, deliberately-not-a-real-filesystem length-prefixed multi-block layout (`write_blob`/`read_blob`), written once against the `BlockDevice` trait and proven to round-trip unmodified across *both* backends in the same test — the seam a real driver would need, not just a read/write API in name.

**Persistent images and CLI.** Both backends serialize a versioned JSON image, written as [pool state is](#files-that-survive-a-crash): flushed, with a checksum, keeping the image it replaces. A write changes one block and saves the whole image, so `nucle_blockdev::update_image` holds the lock `<image>.lock` from loading it to saving it, and processes writing to one image take turns. Without the lock, 12 parallel writes reported 12 blocks written and left as few as one. A library user who loads, changes and saves separately is refused if the image is not byte for byte what was loaded, so that a save by an older release counts too. The image records backend kind, block dimensions/configuration, and written groups; the rewritable backend additionally persists `read_counter` and `write_generation`, so reopening cannot reuse a prior noise draw. `block read` therefore saves such an image too, whether or not the block could be read; if it cannot, it says so and still delivers the block. Reading a synthesis array changes and locks nothing. `nucle block create/info/write/read` detects the backend from the image header and performs real cross-process round trips. Synthesis-array overwrite attempts remain write-once failures without damaging the existing block; rewritable images permit overwrite.

**Honesty about the numbers.** Neither the Atlas/imec partnership announcement nor the Mizzou paper's public reporting states a per-write/per-read latency, array parallelism count, coverage/redundancy factor, or per-base error rate this crate could cite as confirmed. `write_latency`/`op_latency`/`array_parallelism`/`coverage_depth`, and the choice of which existing `nucle_synth::HardwareProfile` approximates each backend's error behavior, are all caller-configurable with an illustrative, clearly-documented default — the same honesty stance already established for `nucle_hardware`'s vendor adapters above, applied to a case where the "vendor" is a published research approach rather than a company with (partially) public API docs.

The devices still use the older simulated channel, `independent-copies`, which hardly ever loses a strand, so blocks come back more often than they would from a real pool ([channel.md](channel.md)); `nucle block info` says so.

**Verified:** 25 `nucle_blockdev` tests cover the device contract, write-once and rewritable behavior, corruption recovery, relative batch-latency savings, blob layout, versioned save/load, persistent Nanopore counters/generations, dimension validation, and malformed-image rejection. On 30 August 2026 the workspace inventory was 764 tests: 763 runnable and one intentionally expensive Nanopore test ignored. All runnable tests, including three doctests, passed in 161.5 seconds; `cargo audit` reported no known vulnerabilities across 279 locked dependencies.

## Cost, Density and Mass

`nucle_synth::cost::estimate` prices an archive from its real strand counts:
synthesis is nucleotides × price per nucleotide, reading is nucleotides ×
read coverage × price per sequenced base, density is payload bits over
stored nucleotides, and mass is every kept copy at 330 g/mol per nucleotide.
`nucle cost <file>` encodes the file for real in a throwaway in-memory pool
with the chosen codec and Reed-Solomon parity, so primers, padding and parity
count toward the price. On this repository's `LICENSE` with the defaults:

```
$ nucle cost LICENSE
DNA storage cost for 'LICENSE'
  encoding:     1073 bytes, ternary-rotating-cipher (44 data + 2 parity strands, 9296 nt)
  density:      0.923 payload bits per synthesized nucleotide
  write:        $1.39  ($1299.53/MB at $0.00015/nt)
  read:         $0.0009  ($0.8664/MB at 10x coverage, $10/Gbase)
  mass:         5.094e-17 g at 10 copies per strand (2.106e19 bytes per gram)
```

The codec changes the bill as much as the price does. The same file costs
$0.93 with `-c yin-yang` (1.39 bits/nt) and $2.14 with `-c fountain`
(0.60 bits/nt, 103 droplets for 1 KB).

Published prices disagree by more than an order of magnitude (the US GAO put
DNA storage at about $3,500 per MB in 2022; a 2026 Blocks & Files analysis
cites about $100 per MB), so the defaults, $0.00015 per synthesized
nucleotide, $10 per sequenced gigabase, 10× read coverage and 10 kept copies
per strand, are assumptions printed in every report and overridable with
`--synthesis-usd-per-nt`, `--sequencing-usd-per-gbase`, `--coverage` and
`--copies`.

Carbon comes in three figures with different scopes:

- **Writing** (`carbon, write`): no source reports CO2e per synthesized
  nucleotide, so it is built bottom-up. Antkowiak et al. ("Low cost DNA
  data storage using photolithographic synthesis and advanced information
  reconstruction and error correction", Nat. Commun. 11, 5345, 2020)
  list every reagent of one light-directed array synthesis run in
  Supplementary Table 2, and each is weighed at a cradle-to-gate emission
  factor:

  | Reagent (use) | Grams | kg CO2e per kg | Factor from | Share |
  |---|---:|---:|---|---:|
  | Acetonitrile, with the activator and cleavable-dT solutions (coupling) | 154.3 | 2.96 | Amelio et al. 2014 | 53.3% |
  | DMSO (exposure solvent) | 79.2 | 1.30 | ACS GCI PMI-LCA tool | 12.0% |
  | Ethanol (slide functionalization) | 71.0 | 1.19 | Amelio et al. 2014 | 9.9% |
  | Ethylenediamine (cleavage) | 18.0 | 4.70 | Procedure (below) | 9.9% |
  | Tetrahydrofuran (oxidizer) | 7.2 | 5.72 | ACS GCI | 4.8% |
  | Toluene (cleavage) | 17.3 | 1.50 | ACS GCI | 3.0% |
  | Bz-NPPOC phosphoramidites | 0.26 | 97.3 | ACS GCI, complex reagents | 3.0% |
  | Dichloromethane (β-carotene UV absorber) | 2.97 | 3.39 | ACS GCI | 1.2% |
  | Imidazole (exposure solvent) | 0.80 | 3.98 | Procedure | 0.4% |
  | Silanizing reagent | 0.66 | 4.56 | Idemat 2026, organosilicon | 0.4% |
  | Iodine and pyridine (oxidizer) | 0.075 | 14.8, 2.99 | Roche et al. 2023; procedure | 0.1% |
  | Light source, 0.135 kWh | | 0.137 per kWh | Hölz et al. 2017; Idemat 2026, Austria | 2.2% |

  Together that is 0.86 kg CO2e per run, against 0.54 for the
  acetonitrile and ethanol alone. Amelio et al. (Green Chem. 16, 3045,
  2014, Table 4; ranges 2.27–3.70 and 1.03–1.39) supply those two; the
  ACS GCI Pharmaceutical Roundtable's streamlined PMI-LCA tool (v07.2P,
  ecoinvent v2.2) the other named solvents; and Roche, Muhl and
  Finkbeiner (2023) the iodine. The 9 mL of oxidizer is split by the
  composition the same group gives in Sack et al. 2016.

  Ethylenediamine, pyridine and imidazole have no published factor, so
  `nucle_synth::procedural` builds one from each industrial route with
  the procedure Cespi's compendium collects ("Procedural life cycle
  inventory of chemical products at laboratory and pilot scale", Green
  Chem. 26, 9554, 2024): the route's stoichiometry at 95% yield (Hischier
  et al. 2005), each feedstock at its database factor, 1.2 MJ of
  electricity and 1.8 MJ of heat per kg (Althaus et al. 2007; Huber et
  al.) at the compendium's ecoinvent factors, and the unreacted feed
  burned. Ethylenediamine comes out at 4.70 kg CO2e per kg from ethylene
  dichloride, ammonia and NaOH, and the same from monoethanolamine and
  ammonia; pyridine at 2.99 from acetaldehyde, formaldehyde and ammonia;
  imidazole at 3.98 from glyoxal, formaldehyde and ammonia. The procedure
  was tested first on eleven chemicals one step makes from feedstocks
  with published factors and that have a published factor of their own
  (ethanol, acetic acid, the ethanolamines, ethylene glycol, formaldehyde,
  acetaldehyde, the methylamines, ethylene dichloride, ethylene oxide): it
  came out a median 1.21 times the published figure, ten of the eleven
  within a factor of 1.5, and the feedstocks alone a median 0.89 times, so
  the real figures lie between. The compendium's other energy option,
  average heating and cooling by carbon count (Parvatker and Eckelman
  2020, in its Table S3), ran a median 1.43 times and is not used. The
  class averages these replace were 2.84 for amines and 9.74 for
  pyridines; ethylenediamine, a tenth of the run, was the one that
  mattered. The silanizing reagent keeps Idemat's organosilicon average,
  since its aminopropyl triethoxysilane precursor has no factor either.

  No phosphoramidite has a published factor (Becker et al., ChemSusChem
  2023, used ATP and GTP in their place for that reason), and the
  procedure cannot reach one: the Bz-NPPOC amidites' route (Kretschy et
  al., Angew. Chem. 2015, citing Bühler 2004 and Stengele 2004 and 2013)
  starts from thymidine and the other protected nucleosides, which have no
  factor either. At the ACS tool's default for complex reagents with
  protecting groups they are 3% of the run, and they would reach half only
  above about 3,200 kg CO2e per kg. The light source is the LED system Hölz, Lietard and Somoza measured
  (40 W lit, 20 W dark), over 187 cycles of a 35 s exposure and about a
  minute of chemistry, on Austria's consumption mix, since the run was
  made in Vienna.

  The run made 16,383 sequences of 60 nt; the same chip held 196,596 for
  the authors' largest file, at a cost per megabyte that implies the same
  reagents per run. Spread over those designed nucleotides, writing costs
  0.073 to 0.87 mg CO2e per nucleotide, and `nucle cost` reports that
  range (`--synthesis-kg-co2e-per-nt` replaces it). It is still a floor:
  the synthesizer's fluidics, micromirror array and computer have no
  published power draw (Texas Instruments gives none for its micromirror
  chipsets, since draw depends on how they are driven). At an assumed 100
  to 500 W over the 4.9-hour run they would add 0.07 to 0.34 kg on the
  same grid, the largest uncertainty left, and only a power meter on the
  instrument can settle it. Twist Bioscience's own figure, 0.036 kg CO2e per gene
  (2023 ESG report), works out to about 0.35 g per oligo at the 1,000,000
  oligos to 9,600 genes per chip its FY2024 10-K gives, a few mg per
  nucleotide for oligos of a hundred-odd bases, the same order as the
  small-run end.
- **Reading** (`carbon, read`): bases sequenced × Illumina's kg CO2e per
  gigabase from its streamlined reagent-kit life-cycle assessments (2025
  Corporate Responsibility Report, p. 36): MiSeq 3.81, MiSeq i100 2.46,
  NovaSeq 6000 0.09, NovaSeq X 0.04 (the default; `--sequencer`). These are
  the vendor's own numbers, not third-party reviewed, and assume a full kit;
  a small archive alone on a run still uses the whole kit.
- **Keeping** (`carbon, kept`): payload size × the cradle-to-grave figure
  for one terabyte kept a year with 10% read, from Nguyen et al.
  ("Architecting Datacenters for Sustainability: Greener Data Storage using
  Synthetic DNA", Electronics Goes Green 2020). The paper gives its results
  only as a chart (Figure 5, in units of 0.1 kg CO2e/TB), so these are
  readings of it: 7.1 kg with phosphoramidite synthesis and fossil
  acetonitrile (error bar about 3.1 to 11.2, the default; `--chemistry`),
  6.2 with bio-acetonitrile, 1.6 with enzymatic synthesis, against about 42
  for hard disks and 5.0 for tape.

The first and last figures are far apart. On this repository's `LICENSE`
(about 10,000 nt), writing comes to 0.75 to 8.9 g CO2e while a year kept is
7.6 × 10⁻⁹ kg: per byte, today's lab-scale synthesis uses five to six orders
of magnitude more than the industrial-scale synthesis Nguyen et al. model.
Both are reported because they answer different questions: what writing
costs with today's research chips, and what a mature DNA archive would.

No later life-cycle assessment of DNA storage exists to check the chart
readings against (a 2026 workshop abstract, Robineau and Estevez-Torres,
says the same), so the check is on its baselines. Among later papers citing
Nguyen et al., only Lannelongue et al. (PLoS Comput. Biol. 2021) quote a
number, "of the order of" 10 kg CO2e per TB-year for hard drives. Johns'
2020 tape-versus-disk study (10 PB growing 35% a year for ten years,
operational energy, natural-gas power) finds 3,013 against 383 tons of
CO2, a ratio of 7.9; the chart's hard-disk-to-tape ratio is 8.4. Absolute
figures depend on scope: drive-only and media-only vendor assessments come
out 10 to 70 times lower per TB-year (Seagate's Exos 32TB report: 1.72 kg
on conventional power; LTO-9 media about 0.07), because they leave out the
servers, cooling, network and yearly reads the chart includes.

## `nucle doctor`

Environment sanity check, run from the workspace root, so a confusing bug
report can first be ruled out as "the environment isn't what we think it is."
Each check reports pass/fail/skipped independently rather than a single
opaque status:

- **Pinned source environment** — verifies the checkout has the committed
  Rust 1.96.1 toolchain declaration and `Cargo.lock`. The toolchain also pins
  Clippy, rustfmt, and the `wasm32-unknown-unknown` target; CI uses the same
  version for native builds, strict warning-free Clippy, docs, WASM, and editor
  tests.
- **Workspace crate versions** — reads every crate's `Cargo.toml` and checks
  it inherits `version.workspace = true` rather than a hardcoded override
  (the actual mechanism that keeps workspace versions consistent, not a
  runtime comparison of values Cargo already guarantees are equal).
- **Presets package manifest** — runs the same manifest validation
  `nucle package verify` uses (non-empty name/exports, known export kinds).
- **Standard fixtures present** — checks `docs/examples/fixtures/` has the
  expected text/binary/FASTA/image files and the `project_tree/` directory.
- **Example programs parse** — actually lexes and parses every `.nsl` file
  under `docs/examples/` (excluding `failures/`), not just checking they exist.
- **Failure-mode examples parse** — same, but for `docs/examples/failures/`:
  those programs are supposed to fail *type checking* by design, so this
  only asserts they're still syntactically valid NucleScript.
- **VFS write/read roundtrip** — runs a real `dna_write`/`dna_read`
  roundtrip against a scratch, ephemeral in-memory instance (`NucleOS::new`,
  deliberately not the real persistent pool) as the VFS pipeline's
  equivalent of a scratch read/write check, without touching or polluting
  real stored data with its probe file.

A check that can't run at all from the current directory (e.g. a directory
genuinely doesn't exist) is reported `skipped`, not `failed` — it degrades
gracefully rather than treating "couldn't check" the same as "checked and
it's broken."
