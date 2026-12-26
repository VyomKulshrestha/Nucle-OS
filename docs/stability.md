# NucleScript 1.0 and What 1.x Keeps

NucleScript has a language version of its own: **1.0**. The Rust crates
that implement it (`nucle_lang`, `nucle-cli` and the rest) stay at 0.x and
can change their APIs between releases; the language does not. `nucle
--version` prints the release and the language (`nucle 0.1.100 (NucleScript
1.0)`; releases up to v0.1.99 all said 0.1.0), `nucle check --json` reports
`"language": "1.0"`, and code can read `nucle_lang::LANGUAGE_VERSION`.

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

- **26 December 2026, NucleOS v0.1.100:** `nucle --version` says which release it
  is. It said 0.1.0 in every release up to v0.1.99.
- **25 December 2026, NucleOS v0.1.99:** HEDGES files from noisy reads.
  - **Run-time fix:** more files in HEDGES come back from noisy reads, and
    text as often as random bytes. Reads that start as no strand does were
    given to strands by stretches that they share, and strands that hold the
    same share more: from 10 nanopore reads 5.2% of the strands of a repeated
    line did not decode, 4.8% of JSON, 3.9% of README.md and 3.5% of random
    bytes. When strands are missing that the file needs, `dna_read` and
    `nucle restore` compare every read with the strands that did decode; 2.1
    to 2.5% are left, whatever the file holds. With 8 parity strands a stripe
    94 of 100 files of 6,000 random bytes came back so, and 74 of 80 of a
    repeated line. It can take one to three minutes to say that such a file is
    lost.
- **25 December 2026, NucleOS v0.1.99:** `restore` of noisy text, and of two
  pools that begin alike.
  - **Run-time fix:** `nucle restore` rebuilds text stored with
    `--codec yin-yang` from noisy reads. At 20 reads per strand with 3% of the
    bases wrong and 3% lost or gained none of 4 excerpts of a README came
    back, nor of 4 files of one repeated line, and random bytes always did;
    now all do. Reads go by the number they start with, whatever their length,
    and those with a misread number to the strand they are most like. For
    random bytes it takes longer: 27 seconds where it was 12 for 100 KB from
    20 such reads.
  - **Run-time fix:** two pools in one tube that both begin with the first
    primer pair give both files back from clean strands, in every pair of
    codecs but Fountain with Fountain. With the same codec in both, or
    `ternary` and `ternary-screened`, neither came back. `--in-tube` still
    avoids the question.
- **25 December 2026, NucleOS v0.1.99:** `restore` of text that repeats
  itself.
  - **Run-time fix:** `nucle restore` rebuilds text, logs, tables and source
    code that were stored with `--codec yin-yang`. Yin-Yang writes a line that
    comes again as the same bases, so the strands of such a file differ in
    their number alone, and `restore` sorted them by likeness first: of 31
    kinds of content 24 did not come back from their own clean export. Random
    bytes did, which is what the tests had. The exports were complete, and can
    be restored now. Releases up to v0.1.98 restore no Yin-Yang file.
- **25 December 2026, NucleOS v0.1.99:** files that another program has
  written, damage after damage, and small Fountain files.
  - **Run-time fix:** a pool's state, its primer count, its key or a block
    image that another program has written anew is held to its checksum: with
    other line ends or blanks, its fields in another order, or characters and
    numbers written in another way, as `jq`, Python's `json`, JavaScript and
    PowerShell do. If the values are what was saved, it is opened without a
    word; if not, it counts as damaged. Such a file was taken for one from
    before there were checksums and opened without a word, with a damaged
    strand in it too.
  - **Run-time fix:** a damaged file that a save keeps never takes the name of
    an earlier one: after `state.json.damaged` comes `state.json.damaged.2`,
    and so on. The second replaced the first, with what was only in that. The
    warning, `delete`, `encrypt-pool` and `decrypt-pool` name each. Block
    images do the same.
  - **Run-time fix:** a store of a small Fountain file, up to about 115 bytes,
    no longer fails for the primer pair it would get ("constraint screening
    produced only 1/9 droplets"), nor do those after it. A pair that does not
    suit the file is passed over, and a larger file or one in another codec
    gets it later. So a file's pair can be lower than that of the file before
    it. A sheet of `nucle hardware order` names the pair that the strands
    carry.
  - `nucle decode` of a strand list without checksums, as earlier releases
    wrote them, says "Decoded, not checked: this list has no checksum" where
    it said "✓ Decoded". The exit code is still 0, and `--json` has
    `"verified": false`, as before.
  - For programs that use the library: `nucle_durable::as_saved`,
    `load_rewritten`, `damaged_paths`, `next_damaged_path`, `unfinished` and
    `finish_damaged`; `leftovers` gives what is there, and `damaged_path` is
    gone. `DnaError` has the variant `TooFewWithinLimits`, `AuditEvent` a
    field `pair`.
- **25 December 2026, NucleOS v0.1.99:** plans for Fountain files.
  - **Run-time fix:** `nucle parity -c fountain`, and `store` and
    `migrate --codec fountain --channel`, planned Reed-Solomon parity for a
    Fountain file, which cannot use it once a droplet is lost. For 10 KB from
    10 Illumina reads they planned 16 parity strands a stripe and gave the
    default of 2 a 100% chance of losing the file; 20 of 20 files came back
    without any. They send the file through the channel now, up to 20 times,
    say how many came back and what share can still be lost with such a count,
    and plan no parity. Where files are lost they plan more droplets, which
    `store` and `migrate` write: of 40 files of 10 KB from 10 nanopore reads
    37 came back so, and 11 as they are stored otherwise. Where that does not
    help they name a codec that does and end with exit code 1. A file of more
    than about 100 KB at 10 reads is not counted. It is planned for only if
    all of the largest files came back that were counted before for the
    channel (50 KB, at 1,000 copies). Where none were, for `pristine`,
    `nanopore-sup`, the array pools or fewer copies, such a file is refused
    with `--channel` and stored without it as before. In JSON
    `failure_probability` and `default_failure_probability` are `null` for
    Fountain; `more_droplets`, `more_tried`, `files_tried`, `files_back`,
    `could_lose`, `target_shown`, `counted`, `counted_before`, `suits` and
    `codec_that_suits` are new.
  - **Run-time fix:** `migrate` without `--channel` keeps the droplets of a
    file that stays with Fountain. It wrote the usual number again, also after
    `extend-fountain`. With `--channel` it says if it writes fewer. It plans
    before it takes the pool, so other commands can use it meanwhile; if one
    of them changes the file, it says so and changes nothing.
  - `check` and `run` judge a store into a Fountain pool by files that were
    counted, at 2 to 20 reads per strand (`E-STORE-UNLIKELY-RECOVERY`), and
    name that depth. They said nothing of it without `expect recovery`, and
    with it that its parity could not make up for the strands without a read.
    A program can get this warning that had none.
  - `nucle bench` and the demo page read a Fountain file as `retrieve` does,
    which tells its wrong droplets, and the demo no longer counts parity for
    it. `nucle hardware order`, when a Fountain file's parity breaks a
    vendor's limits, also names `nucle migrate FILE --redundancy 0`.
  - `restore` says how many files are left to look at when one could not be
    rebuilt.
- **25 December 2026, NucleOS v0.1.99:** Fountain files from few reads.
  - **Run-time fix:** Fountain files come back from fewer reads. Where reads
    are few, dozens of droplets are read once and wrong, and any of them
    spoils the file. They are told by the others now, a portion at a time,
    in files up to 170 KB; it was up to 43 KB and some 120 wrong droplets.
    From 5 simulated Illumina reads per strand 40 of 40 files of 10 KB came
    back and 10 of 10 of 100 KB, where it was 14 and none. From 10 nanopore
    reads it was 167 of 200 of 1 KB and 27 of 100 of 10 KB, where it was 112
    and 1. Files of 50 KB still do not come back from those.
  - It takes longer to say that a Fountain file cannot be read: 10 seconds
    where it was 1 for 3 KB, 11 where it was 8 for 20 KB, and up to a minute
    for 170 KB with thousands of droplets of another file among its own.
  - The note on a loop over the files of a pool, in a plan, an export or an
    order, no longer advises `--pool-dir` as if none had been given when the
    one that was given holds no pool yet.
- **25 December 2026, NucleOS v0.1.99:** `plan`, `hardware export` and
  `hardware order` on a kept pool, and what a plan says of deletes.
  - **`plan`, `hardware export` and `hardware order` take `--pool-dir`,** as
    `run` does. They worked on empty pools in memory and did not say so: for a
    program that moves the files of a kept pool in
    `for g in files of p { ... }` the export was a batch of 0 requests and the
    plan was empty, though `run` stored and deleted every file. They read the
    pool now and leave it as it is. They ask for the key of an encrypted pool
    as `run` does. An order leaves out what the pool had before. Without
    `--pool-dir` a note names each such loop; `NUCLEOS_POOL_DIR` does not
    count.
  - An export for a pool that is named fails where a run would, at a `delete`
    of a file that is not in the pool. Without `--pool-dir` it asks for the
    file to be destroyed, as before, since the lab may hold it.
  - `delete "report.txt"` after `store "2025/report.txt"` is a delete of that
    file in a batch and in a plan, as it is in a run. The batch asked the lab
    to make that file, and to destroy one that is not there. If the name can
    mean more than one file, the export stops, as the run does.
  - After `let f: File = "a.txt"` and `store f into p` at the top level the
    export asked for a file called `p/f`. It works the program out first now,
    so the program's files must be readable.
  - A plan says `hardware_free=false` of a delete, and
    `"hardware_free": false` in JSON. It said true, where `explain` calls the
    delete Destructive.
  - A plan leaves out a `store` with `retain` into a pool without storage
    conditions, which the run refuses, and what comes after the point where
    the run ends. A note says so. The plan in JSON has `pool_dir`.
  - **Checker:** a pool of another profile that reaches a `Pool` parameter
    through a `Void` inside `for f in files of p { ... }` is refused
    (`E-ARG-TYPE-MISMATCH`), as it is outside of a loop. It was accepted. On a
    pool with files the run stopped at it, and on an empty one it ran, since
    the loop did nothing.
  - For programs that use the library: `compile_for_simulation_on`,
    `compile_simulation_on`, `hardware::requests_of_program_on`,
    `hardware::loops_not_read`, `RunTrace::loops` and `NucleOS::apart`.
    `RunTrace::attempts` names a deleted file as the pool does.
- **25 December 2026, NucleOS v0.1.99:** exports that cannot be read back,
  names with two spellings, and a log that cannot be written.
  - **Run-time fix:** `nucle bootstrap export` reads every file from its
    strands first. One that cannot be read is written as far as it is there
    and named (`unreadable` in `--json`), with exit code 1. It was exported
    with exit code 0, and `restore` of the export failed. An export takes as
    long as a `scan` now.
  - **Run-time fix:** `delete`, `rename`, `migrate` and `extend-fountain`, and
    the agent, ask for the exact name if the pool has no file that is called
    so and two under other spellings of the path, or one where the file that
    was called so is gone. In a pool of an older release with `in/a.txt` and
    `in//a.txt`, a `delete in/a.txt` given twice took both.
  - A command that changed a pool and could not write the audit log says so,
    with what later commands will say and how that is settled. `delete` takes
    the name of a file that only the log has.
  - `exported_file` in the answer of `hardware export` is null for `mock` and
    `mock-delayed`, which write no file.
  - For programs that use the library: `pool_name::to_change`,
    `NucleOS::not_logged`, `Updated::not_logged`, `audit::Trail::saved`, and
    `state_damaged`, `files_older` and `files_lost` in `PoolMetrics`.
- **25 December 2026, NucleOS v0.1.99:** less parity for the same safety.
  - `nucle parity`, `store --channel`, `benchmark`, `pipeline` and the warning
    of a store reckon with what the decoder needs: one parity strand for a
    strand that is wrong all along, and one more for all of them, where they
    took two for each. The plan for 1 KB in ternary from 10 nanopore reads per
    strand was 46 parity strands and is 20. At the planned parity none of
    12,000 files was lost in four cases, where at most 1 in 1,000 may be.
  - **Run-time fix:** a file is read back in which some strands are wrong all
    along and two others have an error in the same place. Of 700 files of 1 KB
    from 10 nanopore reads one was lost so at 16 parity strands, though 12
    were enough for the others.
- **25 December 2026, NucleOS v0.1.99:** what is said after damage, orders
  whose state is not known, and requests without end.
  - **Run-time fix:** a block-device image or a pool whose file is damaged is
    opened from the copy of the save before, and what is older in it is said
    as long as it is so. `nucle block read` gave the older bytes with exit
    code 0 and as `verified`, `retrieve` an older version of a file, and the
    read saved the copy for good, so that the next command said nothing. A
    command that only reads leaves the damaged file where it is.
    - `block read` of such an image writes the bytes and exits with 1
      (`may_be_old` in `--json`). After a write goes on from the copy, that is
      so for the blocks of a rewritable image that were not written since.
    - `retrieve`, `bootstrap export`, `scan` and the agent exit with 1 for a
      file that the audit log has a newer write of, until it is stored again
      or deleted.
    - A file that is gone altogether is named by every command, `audit`
      included, until it is stored again or deleted, which `delete` takes the
      name for. `bootstrap export` (`files_lost` in `--json`) and `scan` exit
      with 1 for it. The export had exit code 0 and a header without the file.
    - `migrate`, `extend-fountain` and the agent's migration refuse a file
      that is older than what was stored last. They made a new version of the
      older bytes, and `retrieve` gave that with exit code 0 from then on.
      `rename` keeps what is said of a file, and gives no other file the name
      of one that is missed.
    - The save that goes on from an older copy writes an entry `missed` into
      the audit log for each such file, so what the log of a release up to
      v0.1.98 says was lost is said after that save too. If the audit log is
      gone as well, nothing can tell which files are older: every file is
      taken for one that can be, and only until the next save.
    - `encrypt-pool` and `decrypt-pool` encrypt and decrypt
      `state.json.damaged` with the pool and name it. They removed it, though
      the warning says that it is kept.
    - `nucle serve` has the gauges `nucleos_pool_state_damaged`,
      `nucleos_pool_files_older` and `nucleos_pool_files_lost`.
    - With `--json` the warning is in the answer of every command, as
      `recovery_notice`; an answer that is a list is under `results` then.
  - **Run-time fix:** `nucle hardware status` reads what Twist and IDT say of
    an order as whole words, a failure first, and calls it Complete only if
    every word says so. "Incomplete", "not shipped" and "failed, not shipped"
    were Complete. What is not known, from Illumina and MinKNOW too, is
    Running with the vendor's words as `message`. Words for a failure are
    known by how they begin: "cancelling", "QCFailed".
  - **Run-time fix:** a job is Failed only if its vendor says so. When the
    vendor could not be asked, with no network, a time-out, a 401, a 500 or an
    answer that is no JSON, `hardware status` called the job Failed. It says
    that the state is not known, with the reason, and exits with 1; `--json`
    has `"status": "Unknown"`. `hardware export` that got no answer says that
    it is not known whether the batch was submitted, and to look for the order
    in the account at the vendor before sending it again.
  - **Run-time fix:** `nucle extend-fountain` refuses more droplets than a
    file can use, 16 for each segment or 1,024 for a small file, before it
    makes any. A large number ran without end.
  - `restore`, `decode` and the others that read a text say that a file is
    compressed, and with what.
  - `block create` refuses more than 4,194,304 blocks or 10,000 copies of a
    strand; a large capacity ended in an abort.
  - The playground's server answers a request of more than 1,048,576 bytes
    with 413.
  - For programs that use the library: `NucleOS::persist` refuses a directory
    other than the one the pool was opened from, and another pool in its
    place; an instance of one pool could replace another that was saved as
    often. `JobStatus` has the variants `RunningAs` and `Unknown`,
    `ImageDevice` a method `may_be_old`; `NucleOS::may_be_older`, `files_lost`
    and `state_is_damaged`, `audit::lost_writes`,
    `nucle_blockdev::check_dimensions`.
- **25 December 2026, NucleOS v0.1.99:** measured numbers. Simulated reads
  come from a new channel, `molecules-1`, fitted to real pools
  ([channel.md](channel.md)); the numbers a program's checker works with are
  the same. What `simulate store`, `nucle simulate`, `benchmark`, `bench`,
  `pipeline`, `parity`, `store --channel` and the playground give has changed.
  - Simulated reads are no longer labelled. The pool kept the number of the
    strand each read is of, and `retrieve` sorted by it, which no sequencer
    allows. It now sorts reads by primers and contents, with the code of
    `nucle restore`, says so, and still reads files stored before. What the
    pool says of its reads is only where it starts; the file's hash decides. A
    1 KB ternary file from 10 Nanopore reads per strand at 4 parity strands
    came back 33 times in 60 with labels and 17 without; at 16 parity strands
    every time both ways.
  - `nucle benchmark` and `nucle pipeline` plan the parity for the reads when
    `-r` is not given, and print it. They wrote 4 strands whatever the channel
    lost.
  - New warning `E-STORE-UNLIKELY-RECOVERY`: a store may not give its file
    back as often as it asks for, or 95% of the time if it does not ask. It
    goes by the file's own size, since a larger file is lost more often: at 10
    Illumina reads per strand and 4 parity strands about 1 in 5 files of 8 KB
    is. `check`, `plan` and the editor read the size of a file that lies in
    the program's folder; otherwise the warning says up to which size one
    comes back. It names the parity that would do. `nucle run` says it of the
    file it stores. None of the 33 programs of the 1.0 corpus gets it. Two get
    `E-STORE-UNSATISFIABLE-RECOVERY`, which they did not before, because
    strands are lost now: `simulate_store.nsl` and `wet_lab_run.nsl`, which
    ask for more than 99.5%.
  - `nucle restore` could say "perhaps another archive" of one archive that
    was read often, since a molecule that lacks a stretch gives many reads
    alike: in 7 of 40 simulated runs at 60 Illumina reads per strand. Such
    reads are taken for the strand they are a damaged copy of, and in 1,000
    runs it is not said.
  - `nucle parity` and `store --channel` take the share of strands without a
    read from 100,000 draws. They simulated 4,000 strands, which at 10 reads
    gave anything from 0.6 to 1.2% where it is 0.9%.
  - A file that is hard to read takes a third of the time it took: reads are
    compared 64 bases at a time and on every core, with the same clusters as
    before. `nucle pipeline` says how many files came back so far and how long
    the rest will take.
  - `nucle restore` and `dna_read` give back Fountain files of 50 KB and more
    from pools that lost strands. They were lost, since dozens of their
    droplets are read once and wrong. From 10 Nanopore reads per strand most
    still are: 8 of 20 files of 1 KB came back, and none of 10 KB, since a
    Fountain file cannot use its parity without labels once a droplet is lost.
  - The saved state has four new fields: the channel, its copies and whether
    the reads are as sequenced, for each simulated file, and how a read sorted
    them. A state without them still opens.
  - Strands are lost. At 10 reads per strand 0.9% of a Twist pool's strands
    have no read, at 5 reads 2.9%; before, none. A 1 KB ternary file from 4
    Illumina reads per strand at 4 parity strands, which came back every time,
    now does 79 times in 100. Without parity, from 10 reads, 59 times.
  - `--copies` sets the molecules of each strand taken from the tube, 1,000 by
    default. The output names them, and `nucle benchmark` gives a second row
    at 10.
  - `nanopore` has 5.8% errors per base where it had 7%. `--profile
    nanopore-sup` is new, for super-accurate base calls. A Nanopore pool's
    rate in NucleScript stays 5%.
  - Files say which channel they went through; for files stored earlier it is
    `independent-copies`. They read as before.
  - Data and parity strands go through one simulation. They used to share
    their random numbers, so in a HEDGES file a parity strand lost the reads
    its data strand lost.
  - The error rate `nucle retrieve` reports is counted from the reads. It was
    the sequencer's nominal rate, whatever the reads were like.
  - `nucle shelf-life` and `retain` count the strands that had no molecule to
    begin with, so a file without parity in 10 copies has no shelf life at
    99.9%.
  - The playground compares what it decoded with what was stored before it
    says "Recovered exactly".
- **25 December 2026, NucleOS v0.1.99:** headers of formats 1 and 2, written
  up to v0.1.98, are read from noisy reads much more often.
  - Header strands of files with names that are alike differ in as few as 15
    bases, and their reads were voted as one strand. A pool of 25 files at 12
    nanopore reads gave "sector one is incomplete: found 30 of 31 strands" and
    none of its files; all 25 come back. In simulated headers of 5 to 100
    files of which every strand was read, 39 of 40 are whole at 12 nanopore
    reads, where 13 of 20 were.
  - If a strand is lost for good, `restore` gives the files that the rest of
    the table lists for sure, says on standard error which bytes of the table
    are not known and how many files are not listed, and exits with 1.
    `--json` has the same text in the new field `header_gap`, which is null
    for a whole header. `bootstrap inspect` and `--in-tube` do not take such a
    header, as before.
- **25 December 2026, NucleOS v0.1.99:** names that lead out of a folder,
  commands that wait for a pool, places with no pool, and failures with
  `--json`.
  - **Run-time fix:** `nucle restore` writes every file it has rebuilt, inside
    the output directory, whatever its name is, and says which have another
    name than in the archive: `../data/report.bin` as `_up/data/report.bin`,
    `/abs.txt` as `_root/abs.txt`. It refused such a file, and there was no
    other way to its bytes.
  - **Run-time fix:** `store`, `rename` and the agent give a file at a path
    that leaves the folder, or starts at the root, the last part of it as its
    name: `../data/report.bin` is `report.bin`. `.`, `..` and `/` are refused
    as names. A file that an older release has under such a name is found by
    it, and new versions keep it. `delete ../data/report.bin` is not taken for
    `report.bin`; it says that the pool has that.
  - **Run-time fix:** a command that waits for the pool looks at it again when
    its turn comes. `--pool-key k store` could write a file in plain text and
    report it as stored when a `decrypt-pool` was in front of it.
  - **Run-time fix:** of several `confirm-users --add` at the same time all
    users are on the list; some were lost.
  - **Run-time fix:** `restore` exits with 1 when the reads hold a whole file
    that the archive header does not list (`unlisted_files` in `--json`): most
    of its strands were read three times or more, or it has 16 reads, or the
    listed files were read less than twice for each strand. It mentioned the
    reads and exited with 0, and did not mention a file of three strands or
    fewer read once.
  - **Run-time fix:** a command that looks at a pool, or changes what is in
    one, says that there is no pool where there is none, exits with 1 and
    makes nothing. `bootstrap export` with a mistyped `--pool-dir` wrote a
    header of no files, `list` said that nothing is stored, `retrieve` made
    the folder.
  - **Run-time fix:** `hardware export` replaces a file only with `--force`,
    as `hardware order` does.
  - **Addition:** with `--json` every command that fails prints one JSON
    value, with `"ok": false` and an `error` with a `message`; most printed
    nothing. An answer that is a list otherwise is under `results` then. The
    `error` of `nucle agent --json` has that form too.
  - **Run-time fix:** `package verify --json` exits with 1 when the check
    fails, as it did without `--json`.
  - **Run-time fix:** a device or a folder is refused where a file is to be
    read, by commands and programs. `nucle store CON` waited for the console,
    and `/dev/zero` never ends. A pipe is read.
  - For programs that use the library: `PoolAt` has a field `only_encrypted`,
    `Updated` one `encrypted`, `UpdateError` a variant `NotEncrypted`;
    `pool_name::for_store` and `named` are in the place of `find_or_new`;
    `nucle_vfs::input`, `pool_files::is_there`, `confirm_policy::change`,
    `OtherReads::a_file`.
- **25 December 2026, NucleOS v0.1.99:** `restore` with two archives in one
  tube.
  - A second archive with far fewer reads than the first is found: its files
    are listed and restored. If too few strands of its header were read,
    `restore` says that the header is incomplete and exits with 1. It used to
    list the first archive's files only and exit with 0. A script that checks
    the exit code can fail now where files were missing before.
  - If no strand of that header can be read, `restore` counts on standard
    error the reads that no listed archive accounts for ("212 reads carry
    primers that no listed file has: perhaps another archive, too few of its
    reads to list it") and exits with 0. `--json` has the same text in the new
    field `other_reads`.
  - Archives whose headers have as many rows are told apart by their parity
    when each was read about as often. No header or only one came back, and
    the error said that nothing tells them apart. A header that was read is
    also no longer lost when the reads give another of its size.
  - Files of two pools that both began with the first primer pair are told
    apart by their parity strands, for every codec but Fountain: their strands
    have the same primers and the same numbers. One that is not found names
    the other file, and `nucle hardware order --in-tube`, which gives an order
    primers that the tube does not have.
- **25 December 2026, NucleOS v0.1.99:** names of files and tenants, encrypted
  pools, and what a delete leaves.
  - **Run-time fix:** `nucle restore` gives every file a file of its own on
    the disk. Names that a disk takes for one (`a.txt` and `A.TXT` on Windows
    and macOS, a dot or space at the end on Windows) come back as `a.txt` and
    `a.txt-2`, with `--force` as without. With it the second was written over
    the first and both were reported. A name Windows cannot give a file is
    written as the nearest one it can, `ab_cd` for `ab:cd`.
  - **Run-time fix:** `--tenant` refuses a name that is another spelling of an
    existing tenant's: case, dots or spaces at the end, or the Unicode form of
    its letters, on every system. On Windows `--tenant ALICE` opened alice's
    pool and could delete from it. A new tenant's name has to be one every
    system can give a folder. Folders that are there go on working.
  - **Run-time fix:** a `state.json` that is not encrypted is refused in a
    pool that is. It was opened, and its files given out, with a warning. A
    pool whose `encrypt-pool` or `decrypt-pool` was cut off still opens with
    its key. If a release up to v0.1.98 was cut off there, `nucle encrypt-pool
    --finish` takes its state.
  - A pool whose state is encrypted and whose `key.json` and
    `key.json.previous` are both gone says that the key is missing.
  - **Run-time fix:** the spellings of one path are one name in a pool, for
    the commands and in a sentence for `nucle agent`: `sub/a.txt`,
    `./sub/a.txt`, and on Windows `sub\a.txt`. They were files of their own,
    and `retrieve` of one gave older content. A name means the file that is
    called exactly so, else the one in the usual spelling; names that older
    releases stored are found and stay. A path from the root or a drive is
    stored under its last part.
  - **Run-time fix:** `--pool-key` for a pool that is not encrypted is
    refused, before anything is read or written; it was ignored with a note.
    Someone may have put a plain pool in the place of the encrypted one, and
    what was stored after that went to the disk in plain text. Leave the
    option out, or run `nucle encrypt-pool` with it. For
    `NUCLEOS_POOL_PASSPHRASE` it is a warning.
  - **Run-time fix:** a file's name has at most 255 bytes, which is what the
    archive header has room for, for `store`, `rename`, `migrate`,
    `extend-fountain`, the agent and programs. With a longer one `bootstrap
    export` failed for the whole pool. For a pool that has one from an older
    release it leaves that file out, names it, writes the others and exits
    with 1 (`names_too_long` in `--json`).
  - The warning for a pool opened from its copy no longer says that something
    is lost where the audit log has nothing after that copy, as after a
    delete.
  - **Run-time fix:** after `nucle delete` no file of the pool has the strands
    of the deleted one. They stayed in `state.json.previous` until the next
    save. There is no going back to the state before a delete any more, and
    the refusal without `--confirm` says so. A `state.json.damaged` stays, and
    `delete` names it.
  - **Addition:** `encode`, `decode`, `fmt`, `doc`, `new`, `packages`, `tools`
    and `serve` print JSON with `--json`; they ignored it.
  - **Run-time fix:** a command that writes over `x` no longer deletes a file
    called `x.tmp`: `retrieve`, `encode`, `restore`, `doc`, `bootstrap
    export`, `block read`, `hardware order` and `export` and `decode` with an
    output file, `fmt --write` and `package lock`. `block create` starts no
    image, without `--force`, where another file has a name the image would
    use.
  - For programs that use the library: `nucle_durable::replace`,
    `NucleOS::finish_encryption`, `may_hold_deleted` and `dna_scan_files`,
    `crypto::key_is_gone`; `Updated` has a field `may_hold_deleted`,
    `PoolExport` one `names_too_long`; `nucle_vfs::pool_name`,
    `nucle_codec::bootstrap::MAX_NAME_BYTES`.
- **25 December 2026, NucleOS v0.1.99:** `nucle agent`, which could delete a
  file it was told not to delete.
  - **`nucle agent` does what the whole sentence says, or nothing.** In every
    release before, `agent "save one.txt with the data of the report"` stored
    the words "of the report" under that name and said Stored: no sentence had
    its file read. What was stored that way is in the pool as if it were the
    file; `nucle list` shows its size. `agent "don't delete readme.txt"`
    deleted it, with every version.
  - A sentence with a word the agent does not understand is refused, and the
    answer says what it did understand: two files, a second wish, "not" or
    "don't", an unquoted name with spaces, a pattern, a codec there is not.
    Some that used to pass are refused for it. A name has a dot or a slash in
    it, or stands in quotes.
  - A store reads the file it names, from the folder the command runs in, as
    `nucle store` does. A text is stored if it is in quotes and the sentence
    calls it one: `store the text "..." as note.txt`.
  - A retrieve shows a file only if it is text, and can write it: `retrieve
    photo.jpg to copy.jpg`. A file that exists is not replaced without "and
    replace it".
  - A delete needs `--confirm`, as `nucle delete` does. A sentence with a
    question mark ("delete readme.txt?") changes nothing and writes no file.
  - A step that failed ended with exit code 0. It ends with 1, says why on
    stderr, and leaves the pool as it was. `--json agent` prints one JSON
    value whatever happens; it printed text.
  - `pool status`, `list files` and a search do not wait for a command that is
    changing the pool, and make no pool where there is none. They took the
    pool's lock and saved it.
  - "search for text files" gives the text files; it gave every file as a
    match.
  - For programs that use `nucle_agent`: every name is kept. `Executor::run`
    refuses a sentence that deletes, which it did without asking;
    `Executor::run_with` does it when told to with `confirm`.
    `Executor::execute` stops at a step that failed and reports the rest as
    "not done, because step 2 failed". It went on, so a plan to store a file
    under a new name and delete the old one deleted it when the store had
    failed. `Planner::plan` refuses more, and no longer makes up `data` or the
    name `untitled.dat`. A `store_file` takes `path` (read from the folder the
    program runs in) or `data`, and `codec`; without both it is an error. A
    `retrieve_file` takes `output` and `replace`, and fails for a file that is
    not text and has no `output`. A `redundancy` or `top_k` that is no number
    is an error; it was the default. New: `Executor::execute_with` and
    `run_with`, `Plan::deletes`, the trait `Files`, `Folder`,
    `ToolName::changes_pool`, and `nucle_vfs::pool_files::stored_name`, which
    `nucle store` uses too.
- **25 December 2026, NucleOS v0.1.99:** soundness fixes for a `Void` that
  carries a pool, which refuse programs 1.0 accepted.
  - A `Void` that goes on as a pool it is not. In `fn f(hot: Void) returns
    Void { let d: Void = g(hot) }`, with a pool `hot` in the program and `g(p:
    Pool<Illumina>)`, 1.0 took `hot` for that pool, and its run went on with
    what was passed: `f(cold)` stored into a Twist pool by way of a
    `Pool<Illumina>`. The checker goes by what every call passes. A pool of
    the profile that is wanted, or nothing, goes on, with a warning
    (`E-POOL-NAME-VOID`). Anything else is `E-ARG-TYPE-MISMATCH`, or
    `E-CONSENSUS-INVALID-SOURCE` for a vote, and the message names the line
    that leads there and what it passes. Of the 75 programs of this kind in
    `tests/void_names.rs` that v0.1.98 ran, 21 run and 54 are refused. The
    reason for simulated pools is the error rate: the checker went by that of
    another profile.
  - An `if` or an `assert` on the error rate of a parameter that is a `Void`,
    called as a simulated pool of the program: 1.0 took the rate of that pool,
    whatever was passed. An `if` is decided when the program is checked,
    before any call (`E-CONDITION-UNDECLARED`).
  - A parameter of any other type, a `File` say, with the name of a pool,
    passed on as that pool: `E-ARG-TYPE-MISMATCH`; used there as a pool,
    `E-STORE-POOL-UNDECLARED` or `E-POOL-UNDECLARED`. The run had the file.
  - `C::Has(noisy)` in a function, with a simulated pool of another profile
    than the variant takes, or for a variant that takes no pool: 1.0 made
    nothing of it and said nothing. It is the only other way in which v0.1.98
    ran a program that gives a simulated pool another profile (1,379 programs,
    all types and places). The reason is the error rate that the payload would
    have had.
- **25 December 2026, NucleOS v0.1.99:** other changes to the checker, the
  plan and the editor.
  - `E-POOL-NAME-VOID` is given for `synthesise hot via Twist`, `sequence` and
    `simulate` too: an order through a `Void` is of the pool that was passed.
  - `f(synthesise typo via Twist confirm hardware)`, for a parameter that is a
    `Void`, warns that 'typo' is not declared (`E-POOL-UNDECLARED`).
  - An arm can use the pool that its pattern binds: `match o { Has(p) => store
    "a.txt" into p, ... }`, `delete`, `retrieve` and the rest. v0.1.98 refused
    it.
  - A run knows the profile of a simulated pool, and stops where the program
    says another, as it does for a declared one.
  - Where a `let` has taken the name of a pool, a `store` into it says that,
    and no longer that the pool is declared further down.
  - "Did you mean" gives the same name every time: the first by the alphabet
    of those equally close. The outline that the language server gives an
    editor is in the order of the source.
  - Every pass over a program fits in 1 MB of stack in a build without
    optimisations too: at most 640 KB, with the GNU toolchain on Windows, for
    the deepest program the parser takes, from 2,272. With optimisations, as
    in a browser, the parser went from 520 to 136 KB.
  - A plan follows no calls from more than 300 loops and expressions deep,
    over all the functions on the way. A function that called itself from
    within 120 loops over files ran out of stack in a plan. A note says what
    the calls left out may do.
  - At the top level, `let x: Void = simulate archive under Illumina` and then
    `store "c.txt" into x` fails, and names the pool. 1.0 passed over the
    store and ended well with nothing stored.
- **24 December 2026, NucleOS v0.1.99:** strands that a DNA company can make,
  and what else changed for orders.
  - **Addition:** two storage codecs, `yin-yang-screened` and
    `ternary-screened`, whose strands Twist and IDT take whatever the file
    holds: `nucle store --codec`, `migrate`, and `codec: YinYangScreened` or
    `TernaryScreened` in NucleScript, also spelled with hyphens. The EBNF
    gains the names, so the grammar digest changed. Nothing is stored in them
    unasked. Releases up to v0.1.98 cannot read such files, in a pool or in an
    archive header.
  - **Run-time fix:** `nucle hardware order` and `export` write the files of
    pools that say Yin-Yang or ternary in the screened form of the codec. A
    Yin-Yang file with long runs was refused, and a ternary one could be for
    its parity. The strands on a sheet differ from an earlier release's for
    the same program. The output, `--json` (`codec` under `primers`) and the
    header name the codec.
  - A refused order of a Fountain file says that its parity is the cause and
    what to change.
  - `nucle bootstrap export` names files with strands past a limit of Twist or
    IDT, and the `nucle migrate` command that writes each again in strands
    that are not (`hard_to_make` in `--json`).
  - **Run-time fix:** `nucle restore` gave ternary data strands the reads of
    parity strands that start like them, and the other way round. From 10
    simulated nanopore reads of 10 copies per strand, 86 of 200 files of 1,000
    bytes with 8 parity strands came back, and 156 do. Reads whose strand
    number was read wrong are placed by the rest of the strand.
  - A block-device image without a checksum that lacks a field is refused and
    left as it is, as a pool's state is.
  - `store` in a pool that has given out its 65,536 primer pairs says where to
    go on.
  - For programs that use the library: `CodecKind` and `nucle_lang::Codec`
    have two more variants, `OrderCheck::beyond_practice` holds the names of
    the oligos and not their number, `nucle_ecc::pipeline` has
    `retry_decode_written`, and `Place` and `ReedSolomon::data_per_stripe` are
    public.
- **24 December 2026, NucleOS v0.1.99:** a run holds itself to the promises of
  the checker.
  - `nucle run` and `nucle test` stop before a store, a delete, a `synthesise`
    or a `sequence` that lacks its own confirmation, that `nucle explain` does
    not report for the statement that is running, or that exceeds the ceiling
    of a closure in progress, and where a value is not of the type its place
    says. No program that the checker is right about sees any of this. The
    message says what was about to happen, that nothing of it was done, and
    that it is a fault of the checker to report; a `match` or a `?` cannot
    catch it.
  - What 1.0 finished with a harmless value in the wrong place still finishes:
    `retrieve` or a pool of another profile under a name of any type, any
    value but a closure for a `Void` parameter, and an enum value whose
    payload has no value (`Job::Named(typo)` with nothing called `typo`),
    which is not made. Every code that can be a warning has a program pinned
    with what v0.1.98 did in it.
- **24 December 2026, NucleOS v0.1.99:** soundness fixes, which refuse or stop
  programs 1.0 accepted.
  - A `let` whose value is of another type than its annotation is an error
    (`E-BINDING-TYPE-MISMATCH`) where 1.0 dropped the name without a word: a
    pool under any type but `Pool`, `Recovery` and `Void`, a strand, a
    sequence, or a pool of the program. Such a name could be returned as an
    enum, and a `match` on it ran no arm, which let a delete past `confirm
    hardware`. This also refuses a program that never uses the name. `let x: T
    = retrieve from p` stays a warning, but a function or closure can no
    longer return `x`.
  - `protect d for r` and `consensus_vote(p, coverage: 10x)` are the built-in
    functions to the checker too, as they were to every run, if the program
    declares its own `protect` or `consensus_vote`. A program that gave the
    result the type its own function returns is refused. New warning
    `E-FUNCTION-BUILT-IN`: nothing calls the program's own.
  - `E-FOR-TOO-LONG`: the loops over lists of a program write out at most
    250,000 statements and expressions. Three loops in one another with 60
    items each are within that for one `store`; with 120 each they are 1.7
    million.
  - A run stops after 10,000,000 calls, which take half a minute at most.
    Functions that each call the one before twice came to 2^64 within the
    depth limit.
- **24 December 2026, NucleOS v0.1.99:** new warnings on programs 1.0 accepted
  without one.
  - `let n: Pool<Illumina> = a` with `a` a declared pool, and another `let n`
    after it (`E-BINDING-DUPLICATE`, as a warning). The later one has the
    name.
  - `Job::Pooled(p)` with a pool `p` of another type than the variant takes,
    or with nothing called `p` (`E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH`, as a
    warning). Nothing is made of the value, as in 1.0.
  - `let x: Void = hot` with a pool `hot`, and a strand or a sequence for a
    `Void` (`E-BINDING-TYPE-MISMATCH`, as a warning).
- **24 December 2026, NucleOS v0.1.99:** other changes to the checker, the
  plan and the CLI's language commands.
  - After `for f in files of a { enum L { ... } }`, `L` means the enum in the
    loop to every part of the checker and to the run. A delete could pass a
    ceiling through it.
  - A `test` can call a function it declares in a loop over files. It ended
    the test in an internal error.
  - A pool of another profile, passed on to a closure in a generic function,
    is an error, as in 1.0.
  - A warning is said once for a line in a loop over a list, and not once for
    each item, unless it names the item.
  - `nucle plan` shows the arm that runs where a function gives back an enum
    value whose variant is called `Ok` or `Err`, and stops following calls
    after 250,000 steps, with a note.
  - `nucle hardware export` and `nucle hardware order` name what they leave
    out: a `synthesise` in a function, a closure, a loop over files or an
    expression, a `sequence` (in an order), what a `test` asks for, and a file
    that is stored and deleted again. The batch has the `verify roundtrip` of
    a pipeline in a function, once for each time it asks for the file to be
    made, and after that.
  - A `Void` that was given a file or a pool goes on naming it, as in v0.1.98,
    in a parameter, a `let`, a payload, an `Ok(...)` and an arm. The checker
    names what a `store`, a `delete`, a `retrieve`, a pipeline or a loop over
    files means by such a name, and up to ten of them where calls pass
    different things: `E-FILE-NAME-UNDECLARED` for a file, and the new warning
    `E-POOL-NAME-VOID` for a pool. `fn f(cold: Void) { store "a.txt" into cold
    }`, called with `hot`, has always stored into `hot`, whatever pool the
    program calls `cold`.
  - `E-FILE-NAME-UNDECLARED` is given for a name that holds nothing (`let x:
    Str = retrieve from p`).
  - A `}` missing at the end of a file is reported as that, with the line on
    which the block opens.
  - A pool that a `test` declares before the program's own of the same name no
    longer takes its place for the program's statements and functions.
  - `nucle plan` lists a delete in the program's own function when an `import`
    in an `if` names a package's function of that name, and no longer lists
    one in a closure that a `Void` function ends on.
  - `nucle explain` includes what is reported for the program once its `if`s
    and loops are resolved, so it never says less than a run is held to.
  - `store "a.txt" into p { tag: "a", tags: ["b"] }` gives the file both tags.
    Only the last option counted.
  - New warning `E-OPTION-REPEATED`: another option of a pool, a `store` or a
    `decode reads` is given twice with different values. The last counts, as
    before.
  - New warning `E-STORE-COVERAGE-HIGH`, and a simulated store makes at most
    300 reads of each strand. `coverage: 100000x` did not come to an end.
  - `run`, `plan` and `explain` have a JSON form with `--json`, with `ok`,
    `language` and `diagnostics`, for a failed run and a program that does not
    compile too. `test --json` gains `language`. The shape of `check --json`
    is unchanged.
  - A failure of a run, and of a `test`, names the line of the statement.
  - `let x = store ...` is told which type it needs. The EBNF had the type as
    optional, and one type, `Sequence`, as open to any value: both are
    corrections of the grammar to what the parser has always done, and its
    digest changes.
  - E-STORE-SYNTHESIS-WITHOUT-SIMULATE keeps its code and level and says what
    a store does here, what it is on hardware, and what `simulate store` is
    for.
  - What is missing at the end of a line is reported there, and the next
    statement is read as one. `1e999%` is an invalid percentage.
  - `nucle plan` shows a store's coverage only if the program gives one, or if
    the store is simulated.
- **24 December 2026, NucleOS v0.1.99:** run-time fixes to `restore`.
  - A HEDGES file of up to 16 bytes, or with blocks that repeat, such as
    zeros, comes back from nanopore reads. Its strands hold the same and were
    taken for one strand: of 20 files of one byte 7 came back at 30 reads per
    strand, and none of 100 zeros. A Yin-Yang file of 1,000 zeros, which was
    not restored even from its own strands, comes back from those and from
    Illumina reads. From nanopore reads, Yin-Yang files of zeros still fail
    often.
  - A ternary or Yin-Yang file that fits in one strand is restored from fewer
    reads: 200 of 200 ternary files of 16 bytes from 6 nanopore reads per
    strand, where 176 were.
  - A header whose strands were each read once is found among thousands of
    other reads with the header's primers.
  - A large pool with a header of an earlier release, which does not say which
    primers each file has, takes a fifth of the time: 125 files from 13,660
    nanopore reads took 429 seconds on four cores and take 85, and all 125
    come back where 119 did. `restore` says on standard error what it is
    trying; standard output and `--json` are as before.
- **24 December 2026, NucleOS v0.1.99:** larger files, faster and in less
  memory, and Fountain files that hold wrong droplets.
  - A Fountain file with wrong droplets is read as long as enough right ones
    are left and can be told from them, in files up to 43 KB without any
    parity. It took parity, or luck: of 3,000 damaged Fountain pools v0.1.98
    reads 1,529 and this release 2,934. `nucle restore` does the same, also
    when droplets were lost. A file of 20 KB that nothing can read takes over
    a minute to refuse, as before.
  - Storing a Fountain file uses all cores, up to 16 threads: 1 MB takes a
    minute or two, where it took over 20. The droplets are the same.
  - `nucle store --codec hedges` takes files up to 266,338,304 bytes at the
    default parity; it was 1,040,384. A file of more than 65,536 strands,
    parity included, numbers them with three bytes and has strands of 160
    bases, not 152. Smaller files are written as before. No earlier release
    can read one.
  - Reading a 10 MB ternary file back takes 10 to 12 seconds and 536 MB, where
    v0.1.98 took 8 to 10 minutes and 2,391 MB on the same machine; 1 MB takes
    1.4 seconds, where it took 53. Storing into a pool of 1,000 files takes
    270 ms, where it took 441.
  - A read no longer adds an entry for every strand to the pool's state, which
    made it larger for good. `nucle retrieve --json` has `observed_errors`,
    with the strands compared, the strands with errors and their average share
    of wrong bases, where it had `observed_error_distribution`. Pools with the
    old list open, and the next save drops it.
  - A pool's `state.json`, or a block-device image, that matches its checksum
    and does not read is refused with the reason, and left as it is. So is a
    pool's state without a checksum that lacks a field. It was taken for
    damaged: the copy of the save before was opened, and the next save dropped
    the newer one. It takes another build of nucle to write such a file. Torn
    and damaged files are handled as before.
  - A number in `state.json` that cannot be right costs the file it is about,
    which the error names, and not the pool. A strand count of 4,000,000,000
    ended the program with an allocation of 96 GB, and some other numbers did
    too or cost the whole pool.
  - A pool gives out at most 65,536 primer pairs, one for each store and never
    again. Past that `store` is refused, and the files can still be read.
  - For programs that use the library: `HedgesConfig` has `index_bytes`,
    strand numbers are `u32`, `retry_decode_within` tells its check whether
    many sets are being tried, and `Recovered` and `Retried` borrow the strands
    that needed no correction. `HedgesCodec::new` refuses numbers of other than
    2 or 3 bytes.
- **24 December 2026, NucleOS v0.1.99:** less memory for HEDGES files. What a
  read decodes to is the same as before.
  - Restoring a 10 KB file with 40 parity strands from 4 nanopore reads of
    each strand took 1,721 MB and takes 437; from 10 reads, 1,085 MB and 465.
    `nucle parity` for it at 3 reads took 1,802 MB and takes 410.
  - For programs that use the library: `HedgesCodec::new` refuses more than 30
    context bits or 4,092 bytes in a strand.
- **24 December 2026, NucleOS v0.1.99:** run-time fixes to reading a pool
  back from a sequencer's reads. The checker's record of the 33 programs in
  the 1.0 corpus is unchanged.
  - The archive header has parity, primers and an error-correcting code of
    its own. Through the measured low-fidelity array channel at 10 reads per
    strand it could be read in 87 of 200 simulated runs, and now in 200 of
    200. Headers in the formats of earlier releases still read. The other
    way round they do not: earlier releases cannot read an export or order
    sheet of this one. Their `restore` and `bootstrap inspect` end with "no
    intact sector-zero strand found", and `restore` may search for minutes
    before it says so: v0.1.98 took 2 seconds for 195 strands and 274 for
    18,904. Read it with this release or a later one.
  - `nucle restore` rebuilds files of every codec. It used to rebuild HEDGES
    files only, and it lost some of a pool that had stored more than 10
    files and had stored one again or deleted one.
  - `restore`, `bootstrap inspect` and `decode reads` take reads that run
    either way, have adapters on, have lost one primer or hold two strands.
    A read had to start within 4 bases of its primer and have both.
  - When one Reed-Solomon stripe of a HEDGES file or a block cannot be
    corrected, the others are. The error of any file that cannot be read
    names the stripes and their missing strands.
  - The consensus no longer lets 4 reads that share an extra base outvote 6
    without it. `decode reads` recovers 94.48% of the 9,984 MinION strands
    exactly, where it recovered 94.10%; the 95% interval of the gain is 0.17
    to 0.59 points.
- **24 December 2026, NucleOS v0.1.99:** measured numbers. The share of its
  error a pool keeps through `consensus_vote` was measured again with that
  consensus: 0.87 instead of 0.93 at 2 reads, 0.22 instead of 0.25 at 3,
  0.14 instead of 0.15 at 4 and 0.060 instead of 0.079 at 5. At 10 reads it
  is still 0.037. A program that wrote the old rate into a pool's type can
  get `E-BINDING-ERROR-RATE-MISMATCH`, with the new rate in the message.
- **24 December 2026, NucleOS v0.1.99:** changes to the CLI, outside the
  language.
  - `nucle benchmark` with no file runs on the four fixtures of
    `docs/examples` wherever it is started. Outside the repository it ran on
    19 bytes of placeholder text under their names.
  - An export or order sheet has more header strands: 5 or 6 for one file,
    where it had 2 or 3, all as long as a HEDGES strand. Many small files
    with long names can have a header larger than themselves. `--in-tube`
    still takes older sheets.
  - `restore` writes a second file of one name and version as `name-2`, and
    `restore` and `bootstrap inspect` say when the reads hold a header they
    cannot read.
- **24 December 2026, NucleOS v0.1.99:** closures that go through values, and
  what a plan leaves out.
  - Programs 1.0 refused are accepted: a closure that a call, a `?` or a
    `match` gives, as an argument or an enum's payload; a closure in an
    `Ok(...)`; an `Ok`, an `Err` or a `match` of them as an argument, typed by
    its parameter; closures in a generic function whose types name its
    `Pool<P>`; and, at the top level as in a function, a `Pool<Recovered>` for
    a `Recovery` in an `Ok(...)`, in an enum's variant and in a `let` of a
    `match`. A closure is held to a ceiling by its body if it is written there
    or named, and otherwise by the ceiling on the type it comes through, which
    fits nothing if it names none.
  - `nucle plan` lists operations it left out, a `delete` among them: those of
    a function called by a closure of the same name from an arm that may not
    run, and those of a closure taken for another that a function made from
    the same literal. A plan that does not follow a call names what the part
    left out may do: `the plan shows a call of 'maybe' that can repeat itself
    only once; what it leaves out may delete and store`.
  - New warning on programs 1.0 accepted: a call of a generic function that
    passes a pool of one profile to a closure whose type says `Pool<P>`, where
    `P` is another profile in that call (`E-ARG-TYPE-MISMATCH`, as a warning).
- **24 December 2026, NucleOS v0.1.99:** fixes to error rates, plans, limits
  and simulated stores, programs that are accepted now, and new warnings.
  - Limits. Expressions, blocks and types can be nested 128 deep in one
    another. A closure takes two of those levels, one for itself and one for the
    statement in it, so about 64 fit in one another. `!` and `?` are counted
    apart, up to 256 on one expression. Past that the program is refused with
    `E-PARSE-ERROR`. Before, a few thousand levels ended the compiler or the
    language server, and a few hundred did so in a browser. This is a new error
    for a program nested deeper than that, which 1.0 took if it had the stack for
    it. The terms of `a && b && c` are a list and not counted: a chain can have
    any number of them, where some thousands ended the compiler.
  - A `match` on a `match` on a `match` is checked in time proportional to its
    size. Each level took twice as long as the one before: 20 of them took ten
    seconds.
  - A size in a query past the largest number of 64 bits
    (`size > 18446744073709551615mb`) counts as that number. It ended a debug
    build, and wrapped around to a smaller one in a release build.
  - A program that calls itself without end from inside an
    expression stops with "exceeded the maximum call depth" however deep the
    expression is. It could end the process first.
  - Error rates hold across calls. A `Pool<Nanopore>` parameter or return type
    without a rate has its profile's, 5%, and a call's result has the rate the
    function's body comes to. The same holds of a closure bound by a `let` and of
    a pool in a `Result`. What a closure gives back that is a parameter, or that a
    call returned, has its profile's rate or an unknown one, whatever its type
    says. 1.0 took every rate that was left out for 0% and believed every one that
    was written.
    - run-time fix: an `if` on such a parameter takes the branch for the pool it
      has. In

          fn plan_for(noisy: Pool<Nanopore>) returns Void {
              if noisy > 1.0 { store "a.txt" into deep } else { store "a.txt" into shallow }
          }

      1.0 took the rate for 0% and stored into `shallow`; the file goes into
      `deep` now. A program that means `shallow` says so in the comparison, as in
      `if noisy > 10.0`. What is wrong in the branch that is taken now is an
      error. 1.0 warned of it, with `E-IF-UNTAKEN-BRANCH`. What the branch does
      counts too: a function whose `if` now takes the branch that deletes fits no
      `confirm hardware` ceiling, and a call of it is refused
      (`E-FN-EFFECT-ARG-MISMATCH`), as one is where the branch lacks a
      confirmation.
    - new warnings: `E-ARG-RATE-MISMATCH`, a pool passed where the type allows
      fewer errors; `E-RETURN-RATE-MISMATCH`, a body that gives back more than
      its type says; `E-RATE-UNKNOWN`, a condition, assertion or type that needs
      a rate nothing gives. An `assert` or an annotated rate that held only
      because of the 0% is a warning in `nucle check` and `nucle run`. Such an
      `assert` in a `test` fails that test.
    - of the 33 programs of the 1.0 corpus one gets a new warning:
      generic_pool_recovery passes a pool at 5% to a parameter of 0.35%.
  - Programs that 1.0 refused are accepted: a `let` can be used by its type
    wherever its value comes from. An enum, a `Result` or a pool from a `?` or a
    `match` could not be matched, unwrapped or voted on; another name for a pool
    was no pool, and one for a declared pool was dropped; a function could not
    use a top-level name for a `let` of its own; `Err(why)` in an inner `match`
    did not know its `Result`; a quoted path was no `File` in `Ok(...)`, an
    enum's variant or an arm; `retain` was refused for a pool parameter; a
    function could not give back a `seq` it writes.
  - New warnings for what 1.0 dropped or ignored without a word:
    `E-ENUM-UNKNOWN`, a type nothing declares (`name: Flie`), which the parser
    takes for an enum's name; `E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH` for a payload
    nothing declares (`Job::Named(nmae)`), after which the binding was gone;
    `E-BINDING-TYPE-MISMATCH` for `let p: Pool<Nanopore> = a` where `a` is
    declared with another profile, and for `let hit: Strand = retrieve ...`;
    `E-ARG-TYPE-MISMATCH` for a value given to a `Void` parameter, which carries
    nothing.
  - Two more kinds of program that always failed are rejected: a `delete` from a
    pool that exists only while checking (`E-DELETE-POOL-SIMULATED`), and a store
    into or a delete from a pool declared in the body of a function or a closure,
    which does not exist when the program runs. Declaring one there is the new
    warning `E-POOL-NESTED`.
  - `nucle plan` lists what `nucle run` does, in the order it does it. It gave
    the statements first and then everything reached through a `let`, named a
    parameter where a run uses the file and the pool passed for it, and left out
    an operation written as an argument, a statement in a function, a second
    name for a pool and a loop over a pool's files. The arms of a `match` on
    something only the run knows are listed as alternatives, as in
    ``if `store a.txt into hot` fails: store b.txt into cold``.
  - `nucle test` refuses a program with a false `assert` outside of its tests, as
    `nucle check` does. It said that every test had passed.
  - `consensus_vote` of a pool that is a consensus already leaves its error rate
    as it is, with the new warning `E-CONSENSUS-REPEATED`. Each vote took the
    rate down again, as if it had new reads: three votes at 10x turned 5% into
    0.0002%. An `assert` that held only because of it is a warning, and an `if`
    goes by the rate the pool has.
  - `simulate` of a pool under a profile with fewer errors than the pool has draws
    the new warning `E-SIMULATE-CLEANER`, which names both rates. The result has
    the profile's, as before.
  - `expect recovery > P%` on a store is compared with what the store can reach:
    the share of strands the simulator leaves without a read at its `coverage`,
    and its parity. `E-STORE-UNSATISFIABLE-RECOVERY` was given for Nanopore at 1x
    above 99.5% alone, and is now given wherever a file that fills one stripe
    falls short, and for a target of 100% or more, which nothing exceeds. Only
    strands without a read are counted, and not errors in the reads.
    `nucle run` says so for a file too large for its target. It is still stored.
  - New warning `E-PROTECT-UNMET`: a file protected for a guarantee is stored with
    a `coverage` that leaves more errors than the guarantee has.
  - `nucle explain` and `nucle doc` say `NO CONFIRMATION NEEDED` of a store, where
    they said `CONFIRMED` of one nobody had confirmed.
  - The file of a `simulate store` is never in the pool, in memory or
    kept with `--pool-dir`. It became the file's current version there, so a file
    the pool really held was read from noisy strands afterwards, or not at all,
    and a kept pool was saved like that. The program still finds the simulated
    file, copies it and deletes it. A real file of the same name stays, and is the
    one `retrieve` and `files of` find; the `DnaFile` the simulated store gave, and
    the name if the program has not really stored the file itself, stand for the
    simulated one. After each simulated store the run says whether the file came
    back, and from how many reads per strand, and its last lines name the files
    that were only simulated. The pool status counts them no longer.
  - A run on a kept pool that neither stores nor deletes does not save the pool.
  - `nucle check`, the language server and the playground report every statement
    that does not parse, up to 20, where they stopped at the first. Some errors
    that only followed from another in the same `let` are gone, such as
    `E-RETURN-TYPE-NOT-RESULT` for a last `let` that is wrong itself; the program
    is refused as before.
- **24 December 2026, NucleOS v0.1.99:** run-time fixes to `retrieve` and
  to where a program's files go.
  - `retrieve ... where` lists the files that meet every condition.
    Conditions on `size`, `date` and `tag` used to list every file,
    `name = "x"` used to match parts of names, and lists ended at ten
    files without saying so. Files are listed by name.
  - `nucle run --pool-dir DIR` runs the program on that pool and saves
    it as one change, or not at all if the run fails. It used to ignore
    the directory. Without it, the last line says that the files were in
    memory only.
  - New warning `E-RETRIEVE-CONDITION`: a condition that can hold for no
    file, such as `size > "big"`.
- **24 December 2026, NucleOS v0.1.99:** changes to pools and the CLI,
  outside the language.
  - The pool's `state.json` is in a new format, a tenth of the size or
    less. Pools of every release open. After the first save, v0.1.98 and
    earlier refuse the pool, print that nucle must be updated, and
    change nothing; the old file stays as `state.json.previous` until
    the second save.
  - Commands that change one pool take turns, waiting up to 60 seconds
    (`--wait SECONDS`). They no longer fail because another command
    saved first. A command that waited does not change a file that was
    changed meanwhile.
  - `nucle retrieve` and `nucle scan` do not wait for the pool and no
    longer fail when it is being changed.
  - A pool whose state files are both gone is an error, not an empty
    pool.
  - After a pool was opened from the copy of an earlier save, the primer
    pairs of the files that were lost are not given out again. The pool
    directory has a new file, `primers.json`, with the number of pairs
    given out.
  - `nucle encode`, `doc`, `bootstrap export`, `hardware order`,
    `restore` and `block read` do not replace an existing file without
    `--force`. No command writes its output over a file that a pool or a
    block-device image is kept in, `hardware export` and `decode`
    included, which otherwise replace files as before.
  - `nucle restore` leaves out a file whose name leaves the output
    directory and writes the others.
  - `nucle block read` saves the read counter of a rewritable nanopore
    image. Images with blocks written by this release take a hundredth
    of the space or so; v0.1.98 and earlier refuse them, as they did any
    image with such a block.
  - Reads: a stripe with up to one wrong strand less than its parity is
    mostly corrected; it was half the parity. A failed read retries only
    the stripes that failed. A Fountain file is also tried without the
    droplets that seem wrong, and most damaged files of up to 1,000
    bytes that failed before are read.
  - `nucle agent` exits with 1 when it cannot plan the command.
- **24 December 2026, NucleOS v0.1.99:** changes to `nucle hardware` and
  `nucle bootstrap`, outside the language. What the checker accepts and what
  a program does when it runs are the same.
  - `nucle hardware order` runs the program and orders the files it leaves
    stored. It read the top-level statements, so files stored by a `let`, a
    function, a closure or a loop were missing from the sheet without a
    warning, and files the program deletes were ordered. A program that
    stops with an error writes no sheet. The files come in the order the
    program stored them; two runs used to give two orders.
  - Two sheets for one tube used the same primer pairs, and `nucle restore`
    gave back one file of the mixture, or none. `--in-tube` and
    `--first-primer` give the second sheet other pairs, and an archive
    header that is told apart from the first. A sheet for `--in-tube` that
    has lost its header is refused. A sheet written without the two options
    starts with the same pair as before.
  - An oligo past what the vendor says it can make well (GC content, runs of
    one base) stops the sheet, with the oligos listed. `--allow-difficult`
    writes it with those oligos named `..._over-limits`. Oligos that fold
    back on themselves over 20 bases or more are listed in a note.
  - `nucle hardware export` gives a batch that ends, carried out in order,
    with the files the program ends with. A file stored, deleted and stored
    again was destroyed and not made, and files stored in functions, `let`s
    and loops were missing. A request names its file as `pool/file`.
  - A synthesis request holds the sequences to make. It named the file and
    nothing else. No vendor publishes a request for ordering a pool, so
    nothing is sent to the hosts of Twist, IDT or Illumina unless the config
    says `"order_format_confirmed": true`. MinKNOW gets the names as the
    run's `sample_id`; they were passed to its script as arguments. A
    redirect is an error, and an order counts only with the vendor's id for
    it: one that was redirected arrived empty and was reported as submitted.
  - Job files are version 2 and record the oligo count and a SHA-256 of the
    order. Version 1 is read as before; earlier releases refuse version 2.
  - `nucle bootstrap export` holds the current version of each file, by
    name, version and strand, and its header lists exactly those;
    `--all-versions` adds the older ones, which `nucle restore` writes as
    `<name>.v<version>`. The order was random, and older versions were in it
    that the header did not list. A FASTA record is named after its strand's
    file, version and place (`>strand_4 data notes.txt v2 d0`).
  - `nucle list`, `pool`, `scan`, `search` and the log of `nucle run` name
    files in alphabetical order. The order was random, and a search that
    matched more files than it shows gave different ones each time.
- **24 December 2026, NucleOS v0.1.99:** soundness fixes, which may reject
  a program 1.0 accepted.
  - An operation written inside an expression is held to the
    rules it has as a statement. `note(delete "a.txt" from a)` was accepted
    without `confirm physical_key`, reported Pure and ran; it is now
    `E-DELETE-UNCONFIRMED`, and with the confirmation it is reported
    Destructive and fits no `confirm hardware` ceiling. A store, synthesis or
    call in an argument counts too, and a pool it names has to exist.
  - Everything in an argument for a `Void` parameter is
    checked, the closures in a call there included: `note(apply(fn() -> Void {
    delete "a.txt" from a }))` deleted without a confirmation. A closure passed
    as the argument itself, or to an enum variant that carries something else,
    is rejected.
  - The items of a `for` over a list mean what they mean where
    the list is written. In 1.0 a call through the variable of a loop over
    closures was refused or went to a function of that name; it runs the item
    now, held to every ceiling around the call as the closure it is.
  - A name used twice means its innermost binding everywhere. A
    function or closure answered for a closure of the same name bound inside
    it, so a delete could be reported Pure or pass a `confirm hardware` or
    `confirm sequencing` ceiling; such programs are now reported as they are,
    or rejected. A parameter, pattern or loop file hides a closure or a
    constant pool of its name, so a program that went on using the outer one
    through that name may be rejected. Programs 1.0 rejected are accepted: a
    pattern's name as an argument or in an inner `match`, a closure bound from
    `?` or a `match` and then called, and `consensus_vote` or `protect` in a
    closure under a ceiling.
  - A `let` whose type is a `Fn(...)` needs an expression that
    gives a closure (`E-BINDING-TYPE-MISMATCH`). A pool there was accepted, and
    a call through the name then failed, or ran a function of that name.
  - A function declared in an `if` or a loop at top level no
    longer replaces the program's function of the same name. One that did was
    not checked, so an unconfirmed `delete` in it ran and was reported Pure.
    Nothing can call one now. Declaring it is the warning `E-FUNCTION-NESTED`,
    and so is each error in its body, as in a branch an `if` does not take: no
    program 1.0 accepted is rejected for it.
  - An enum is its declaration, not its name. Two functions can
    each declare an `enum L` in the body, and a value of one `L` can be passed
    to the other. A closure in it was then believed to have the ceiling the
    second one names: a delete ran under `confirm hardware` and
    `confirm sequencing`, reported as less. It now counts as every effect unless
    every `L` it can be of names the ceiling. The checker cannot see which
    closure the value holds, so it also rejects some programs that stayed
    within their ceilings: of the programs `nucle_lang/tests/name_rules.rs`
    writes with two such enums, 3,745 were accepted before and did nothing
    wrong, and 158 of those are rejected. This is one, where `keep` takes a
    closure `confirm hardware`:

        fn make() returns L {
            enum L { Run(Fn() -> Void), Skip }
            let made: L = L::Run(fn() -> Void { store "a.txt" into archive })
        }
        fn use(job: L) returns Void {
            enum L { Run(Fn() -> Void confirm hardware), Skip }
            let done: Void = match job { Run(step) => keep(step), Skip => note("nothing") }
        }

    To fix it, declare the enum once, at the top level:
    `enum L { Run(Fn() -> Void confirm hardware), Skip }`.
- **24 December 2026, NucleOS v0.1.99:** run-time fixes to what a program
  does. For all of them together: the checker's record of the 33 programs
  in the 1.0 corpus is unchanged, that is, which it accepts, the codes it
  reports and the effect of each declaration. What six of them do when
  they run is not: they write 4 parity strands where they wrote 2 or 3
  (the entry on parity below): closure_retry,
  explicit_type_args_and_file_param, match_result_fallback, recovery_plan,
  result_fallback_store and tiered_archive.
  - A `match` that gets a value of another enum with the name of
    its own stops the run if no arm takes the variant, or if the arm uses what
    the variant carries and that is of another kind. The error names both enums
    and the lines they are declared on. A run took a closure for a string, or
    went on in the caller of a function returning a `Result`. An arm that does
    not use what the variant carries runs as it did. The checker warns of every
    such `match` (`E-ENUM-NAME-CLASH`).
  - An `if` or a `for` over a list inside a closure runs. It
    was checked and then skipped.
  - A closure called through a parameter or a second name keeps
    its own names. One that called the `action` around it, passed to a
    function whose parameter is also `action`, called itself until the call
    depth ran out. A closure that calls itself can be passed on or given a
    second name.
  - Names bound in a `for f in files of pool` body end with each
    pass, and what they stood for outside is there again after the loop, where
    the checker used to forget it.
  - The items of a `for` over a list keep their meaning in the
    body. A closure in it whose parameter had an item's name, or another loop
    whose variable had, got that in place of the item.
  - `nucle test` runs a test with the names it has where it is
    written. A closure bound further down answered for a function the test
    called.
  - A top-level `let` runs what it calls whatever that returns.
    A function returning a File, a pool, a strand, a sequence or a recovery
    profile was never called, so its stores and deletes were lost; nor was a
    closure with the name of such a function.
  - A quoted file name is never a variable. `store "genome"`
    stored what a variable `genome` held, and `delete "keep"` in a loop over
    `keep` deleted the loop's item. A closure parameter, a `match` pattern or
    a `let` that takes a loop variable's name now hides it.
  - Statements after a pipeline without a store run in the
    order they are written; each did the operation of the one after it.
  - A pipeline runs every `store into` step, in order, where it
    kept only the last, and `verify roundtrip` checks each. A pipeline inside
    a function or closure runs, and one can store into a pool parameter or
    variable, which 1.0 rejected.
  - A `File` variable at top level and a `DnaFile` variable
    anywhere can be stored and deleted: they stand for the file they hold,
    not a file called like the variable. A `DnaFile`, and the variable of
    `for f in files of pool`, is copied out of its pool and no longer read
    from disk by its name.
  - `simulate store` puts noise on its own strands only; it
    left the noise on for every store after it.
  - A store writes the same parity as a statement, in a `let`,
    in a function and in a pipeline: what it asks for, raised to the least
    its profile and coverage need. Only top-level statements were raised. Six
    programs of the 1.0 corpus write 4 parity strands now where they wrote 2 or
    3.
  - A pool keeps a stored file's folders in its name, so
    `2025/report.txt` and `2026/report.txt` are two files and not two
    versions of `report.txt`. A path that leaves the program's folder is kept
    under `_up`, `_root`, `_drive`, `_cwd` or `_unc`. `delete` with a file
    name alone still finds the one file that ends in it. A file already in a
    pool is still there under the file name alone, `report.txt`, and
    only that name finds it: storing `2025/report.txt` again adds a new file
    beside it instead of a new version, and `delete "2025/report.txt"` fails
    with an error that says what the old one is called.
- **24 December 2026, NucleOS v0.1.99:** checks that changed, with no
  program rejected that ran before.
  - A function or closure is held to its confirmations and ceilings by the
    branch each `if` in it takes, since the other never runs. A closure whose
    other branch deletes now fits a `confirm hardware` ceiling; what is wrong
    in that branch is still an `E-IF-UNTAKEN-BRANCH` warning.
  - A `let` in an `if` or a loop inside a loop's body can bind its name every
    time round, as one in the body itself can. It was `E-BINDING-DUPLICATE`.
  - `nucle check` prints the warnings of a program it accepts. It said "OK (no
    errors or warnings)" whatever they were. The exit code and `--json` are
    the same.
  - `E-SYNTHESIS-UNCONFIRMED` says which confirmation is missing, and names
    `confirm physical_key` for a delete. The code is the same.
  - Checking takes time in proportion to the calls and closures in a program,
    not the paths through the calls or the depth of the closures. A complaint
    about a generic body that several paths of calls lead to is made once for
    each call in the program, not once per path.
  - Two kinds of program that always failed are rejected: a store into a pool
    that `simulate`, `synthesise`, `sequence` or `consensus_vote` gave back,
    also through a call certain to store into it (`E-STORE-POOL-SIMULATED`),
    and a call to a function declared inside another
    (`E-FUNCTION-UNDECLARED`).
  - New warnings. `E-FILE-NAME-UNDECLARED`: an unquoted file name that is no
    variable, which still means the file of that name.
    `E-FUNCTION-NESTED`: a function declared where nothing can call it.
    `E-ENUM-NAME-CLASH`: a `match` on a value that may be of either of two
    different enums with one name.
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
