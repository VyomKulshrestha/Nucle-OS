# NucleScript 1.0 and What 1.x Keeps

NucleScript has a language version of its own: **1.0**. The Rust crates
that implement it (`nucle_lang`, `nucle-cli` and the rest) stay at 0.x and
can change their APIs between releases; the language does not. `nucle
--version` prints both (`nucle 0.1.0 (NucleScript 1.0)`), `nucle check
--json` reports `"language": "1.0"`, and code can read
`nucle_lang::LANGUAGE_VERSION`.

## What 1.0 is

- the syntax in [grammar.md](grammar.md), its EBNF and the sections after it;
- the type rules: pools typed by profile and error rate, `Result`, enums,
  functions, generics over a pool's profile, closures and their effect
  ceilings;
- the effect rules and which operations need which confirmation
  ([effects.md](effects.md), [soundness.md](soundness.md));
- the diagnostic codes and levels in [errors.md](errors.md);
- what each operation does when a program runs: `store`, `retrieve`,
  `delete`, pipelines, `retain` requirements and `decode reads`;
- the shape of `nucle check --json`.

## What every 1.x release keeps

- A program 1.0 accepts is still accepted: no new errors.
- It does the same thing when it runs, and each declaration has the same
  effect and needs the same confirmations.
- Each diagnostic code keeps its meaning and level.

## What 1.x may change

- **Additions:** new syntax, operations, options, standard-library
  functions, diagnostic codes, and warnings on programs 1.0 accepted. A
  program 1.0 rejected may become valid.
- **Soundness fixes:** if 1.0 accepts a program only because of a checker
  defect that lets an operation past its confirmation or effect ceiling
  (as the ones in [soundness.md](soundness.md) did), a 1.x release may
  reject it. That is the one exception to "no new errors", and each such
  fix is logged below.
- **Run-time fixes:** if 1.0 does something other than what the program
  says when it runs, such as reporting a file as stored that cannot be
  read back, a 1.x release may correct it. An operation that cannot do
  what it says then fails with a message where it used to report success.
  Each such fix is logged below.
- **Wording:** diagnostic messages, `nucle explain` prose and CLI text
  other than `--json` output.
- **Numbers that come from measurement:** the simulator's noise profiles,
  the error rate `consensus_vote` gives its result, and the recovery,
  decay and cost figures built on them, which follow new data.

Anything else needs NucleScript 2.0.

## How this is checked

`nucle_lang/tests/language_1_0.rs` holds the promise in CI.

- `tests/conformance/1.0/` is a frozen copy of the 33 example programs
  that shipped with 1.0; `docs/examples` can go on changing.
- For each program, `expected.txt` records whether it is accepted, its
  diagnostic codes, and the effect of each top-level declaration. Every
  release must check all 33 to the same record.
- A digest of the EBNF in [grammar.md](grammar.md) is pinned, so the
  syntax cannot change without the test being updated and the change
  logged here.

A change the rules above allow, such as a new warning on a corpus
program, is logged below and recorded by running the test with
`NSL_BLESS=1`.

## Log

- **24 December 2026, NucleOS v0.1.99:** run-time fixes to keeping a file.
  - A saved pool is flushed to the disk, holds its own checksum and keeps
    the save before it. A damaged pool opens from that one, with a warning
    that lists what the audit log says was lost. A system crash used to be
    able to leave the whole pool as zeros.
  - The audit log records a change once it is saved, or as not saved. It
    recorded success first, so a refused store was logged as written.
  - Two versions of a file stored in the same second get separate archive
    ids. Each used to list the other's strands as its own.
  - A read that fails goes on for about a minute, with at least eight
    retries. It could go on for hours.
- **24 December 2026, NucleOS v0.1.99:** changes to the CLI, outside the
  language.
  - `nucle retrieve` gives back the exact bytes of any file, or fails, and
    `--output` writes them to a file. A binary file used to be described
    and not delivered, with exit code 0.
  - Block devices write blocks as HEDGES strands with a checksum and read
    each one back before reporting it. At the default settings 20 of 200
    blocks of 64 bytes could not be read from a rewritable-nanopore image.
    An image that holds such a block is a version 2 image, which v0.1.98
    and earlier refuse. A block they wrote has no checksum, and reading it
    prints a warning until it is written again.
  - Writes to one image by several processes at once are all kept. Most of
    twelve were lost, each reported as written.
  - `encrypt-pool` leaves no plain copy of the pool beside it, or fails.
- **24 December 2026, NucleOS v0.1.99:** run-time fixes to reading a file
  back. The strands a file is stored as are the same as before.
  - Parity restores a small file that has lost every full-length data
    strand. At parity 1 and 2, 198 of 2,541 ternary reads and 314 of 1,994
    Yin-Yang reads failed though no more strands were missing than the
    parity covers.
  - A Yin-Yang file without parity comes back from noisy reads. Its short
    last strand was stretched to the length of the others, so none of 20
    files of 1,000 bytes came back from 10 Illumina reads per strand.
  - Storing and reading take far less time: 1 MB with the ternary codec at
    16 parity strands is encoded in 1.1 s where it took 768 s.
- **23 December 2026, NucleOS v0.1.98:** run-time fixes to `store`,
  `retrieve` and pipelines. The checker gives the 33 programs of the 1.0
  corpus the same record as before.
  - A stored Fountain file always decodes, with any two of its droplets
    lost. Before, 227 of 1,000 files of 16 bytes were reported as stored
    and could not be read. A small file now takes more droplets: 8 where
    `fountain_roundtrip.nsl` took 5.
  - Every file is read back from its strands before `store` reports
    success. A file that does not come back is an error, and the pool is
    left as it was.
  - A file too large for its codec's strand numbers is refused, with the
    limit and a codec that takes it. Yin-Yang stored files past 2,326,524
    bytes that could not be read back; those files can be read now.
  - More than 255 parity strands per stripe is refused. It used to be
    stored, and every read of the file panicked. Such files are read from
    their data strands.
  - Yin-Yang files whose last strand holds two payload bases (32 bytes,
    103, 174 and so on) can be read without parity.
  - Ternary and Yin-Yang strands are placed by their numbers. A missing or
    disputed strand is an error; it used to shift what came after it, and
    other bytes were returned.
- **23 December 2026, NucleOS v0.1.98:** changes to the CLI, outside the
  language. `nucle decode` checks its result against checksums that
  `nucle encode` now writes, and gives back the encoded file or exits with
  an error. A strand file written by an older version still decodes, with
  a warning that it cannot be verified; for such a file a wrong `--size`
  is an error. `nucle restore` refuses header counts that no file could
  have. The archive header has a second format version, written only for
  pools with a version or strand count past 65,535.
- **26 November 2026, NucleOS v0.1.94:** fix. A parameter of enum type
  can be given a second name (`let again: Job = job`); it was reported as
  an undeclared variable. Programs 1.0 rejected for this are now
  accepted. None of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.93:** fix. A `let` in a generic
  function annotated with the function's type parameter (`let held:
  Pool<P> = source`) checks at every call. The check that runs the body
  again with each call's profile compared the profile with the
  annotation as written, so every call was rejected with
  `E-BINDING-TYPE-MISMATCH`; programs 1.0 rejected for this are now
  accepted. None of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.87:** soundness fix. A closure bound
  by `let` that calls one of its own arguments no longer fits an effect
  ceiling, as a closure literal that does already did not; a program 1.0
  accepted that passed one into a `confirm ...` slot is now rejected. A
  call through a parameter or closure held to a ceiling no longer counts
  the closures passed to it, which v0.1.86 began counting: what it holds
  cannot call them. None of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.86:** soundness fix. A call through a
  `Fn` parameter, or through a closure the checker cannot see into, now
  counts the effects of every closure passed to it, since the closure it
  calls may call them. A program 1.0 accepted that handed a closure to a
  parameter this way, from inside a closure under a `confirm` ceiling the
  handed-on closure breaks, is now rejected, and `nucle explain` reports
  such calls with the effects they have. None of the 33 programs in the
  1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.81:** measured numbers. The error rate
  `consensus_vote` gives its result is now the source's rate times the
  share of error the consensus decoder left on real reads at that
  coverage. It was the source's rate divided by the coverage squared,
  which promised less error than real reads leave: at 10x a Nanopore
  pool's 5% became 0.05%, where the MinION reads kept 3.7% of their
  error (0.18% of 5%). A program that wrote the old rate into a pool's
  type (`Pool<Recovered, 0.05%>`) now gets
  `E-BINDING-ERROR-RATE-MISMATCH`. None of the 33 programs in the 1.0
  corpus changed.
- **26 November 2026, NucleOS v0.1.79:** addition. `for f in files of
  pool { ... }` runs its body once for each file a pool holds while the
  program runs. The EBNF gains it, so the grammar digest changed. A loop
  over a pool that happens to be called `files` still unrolls, and none
  of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.78:** two programs 1.0 rejected are
  accepted. A `Fn` parameter can be given a second name (`let again:
  Fn() -> Void = action`), which must repeat its type; and a second name
  declared with a ceiling stands for exactly the closure it names, so it
  fits a narrower ceiling the closure fits. Both were found by checking
  the Rust checker against the Lean rules. No program 1.0 accepted is
  rejected, and none of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.77:** addition. `confirm synthesis`
  and `confirm sequencing` are narrower ceilings beside `confirm hardware`
  on `Fn` types, and confirmations of `synthesise` and `sequence`
  respectively. The EBNF gains them, so the grammar digest changed. A
  call through a `confirm hardware` parameter now counts as synthesis and
  sequencing together (before, as synthesis alone), which matters only
  under the new ceilings: no program 1.0 accepted is rejected, and none
  of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.76:** a closure can be stored in an
  enum (`Run(Fn() -> Void)`) and called from the arm that takes it out;
  1.0 rejected the `match` because the payload never type-checked. The
  closure is now checked where the enum value is built, against the
  payload type's ceiling if it names one, so a program 1.0 accepted whose
  closure payload broke a confirmation or that ceiling is now rejected.
  None of the 33 programs in the 1.0 corpus changed.
- **26 November 2026, NucleOS v0.1.75:** new warning. An error in the
  branch an `if` does not take is reported as an `E-IF-UNTAKEN-BRANCH`
  warning; it was silently ignored before. No program 1.0 accepted is
  rejected, and none of the 33 programs in the 1.0 corpus changed. A
  comment inside the EBNF block was corrected to match, so the grammar
  digest changed with no change to the syntax.
- **8 November 2026, NucleOS v0.1.67:** soundness fix. A `Fn` parameter
  without a ceiling no longer fits one: a function that passes it on to a
  `confirm ...` parameter, or calls it inside a closure it passes there, is
  now rejected, since its caller may hand it any closure. None of the 33
  programs in the 1.0 corpus changed.
- **8 November 2026, NucleOS v0.1.66:** soundness fix. A closure returned
  from a function, or bound to one through an unannotated `Fn` type, no
  longer fits an effect ceiling, since the checker cannot see what it
  does; programs that passed one into a `confirm ...` slot are now
  rejected. `nucle explain` reports calls through such a closure with every
  effect. None of the 33 programs in the 1.0 corpus changed.
- **1.0** (7 November 2026): declared at NucleOS v0.1.61, with `decode
  reads`, per-instantiation checks of generic bodies, effect ceilings held
  to every kind of effect, and the effect rules in
  [soundness.md](soundness.md).
