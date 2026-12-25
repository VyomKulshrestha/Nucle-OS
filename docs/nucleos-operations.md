# NucleOS Operations

This guide covers the durable NucleOS storage engine. NucleScript language and
editor documentation lives in the other files in this directory.

## Pool resolution and durability

Commands resolve a pool in this order: `--pool-dir`, `NUCLEOS_POOL_DIR`, then
the project-local `.nucleos/`. `--tenant` or `NUCLEOS_TENANT` adds an isolated
`tenants/<name>/` directory. Another spelling of an existing tenant's name, such
as `ALICE` for `alice`, is refused. Pool state is atomically replaced under a file
lock and guarded by an optimistic version counter, so a stale process refuses
to overwrite a newer state.

A pool is made by `store`, by `capacity` or `confirm-users --add` with something to
set, by `encrypt-pool`, and by a program that runs with `--pool-dir`. Any other
command says that there is no pool at that place, exits with 1 and makes nothing,
so that a mistyped `--pool-dir` is noticed. `serve` warns of it and serves the pool
once it is there.

A command that says a file is stored has flushed it to the disk. The state
before the last save is kept as `state.json.previous`. If a crash or a bad disk
leaves `state.json` missing or damaged, every command opens the previous
state and warns, naming the changes that are lost, until one that changes the pool
saves it; the damaged file is kept as `state.json.damaged` then, the next one as
`state.json.damaged.2`, and so on. A state that `jq` or another program has written
anew with nothing changed in it is not damaged. A file that was
stored again since is there as it was before. `retrieve` gives those bytes and
exits with 1, and so do `bootstrap export` and `scan`, also after the pool was
changed, until the file is stored again or deleted. A file that is gone altogether
is named by every command, by the two with exit code 1, and `delete` settles that
too. `migrate` and `extend-fountain` refuse a file that is older, because the new
version would pass for what was stored last. With `--json` the warning is
in the answer, as `recovery_notice`; a list is under `results` then. To start a pool over, delete the
pool directory: deleting `state.json` alone brings the previous state back.
With both copies gone, `list` and every other command says that the pool's
state is gone and exits with 1; to start an empty pool in the same directory,
move its `audit.log` away.

Pools of older releases open as before. The first command that saves one writes
it in a format that takes less than a tenth of the space, and releases up to
v0.1.98 refuse it from then on. To go back to one of those, rename
`state.json.previous` to `state.json` before a second save; what the first save
changed is then lost. After a `delete` as the first save there is no such copy.

```bash
nucle --pool-dir ./archive store report.bin -r 4 --codec ternary
nucle --pool-dir ./archive retrieve report.bin
nucle --pool-dir ./archive pool
```

Commands that change one pool at the same time take turns. Each waits up to 60
seconds (`--wait SECONDS`) and then exits with 1, having changed nothing. A
command that waited does not touch a file that another one changed in the
meantime: it says so and exits with 1, and you decide.

`retrieve` delivers the file's exact bytes or exits with 1. `--output FILE`
(`-o`) writes them to a file, refusing one that exists unless `--force` is
given, and always one of the files a pool or a block-device image is kept in,
such as `state.json`. Every command that writes such a file goes by that rule:
`restore`, `block read`, `encode`, `doc`, `bootstrap export`, `hardware order` and
`hardware export` as well. A command that reads a file refuses a device, such as
`CON` or `/dev/zero`, and a folder. One that reads a text, as `restore` reads
sequences, does not unpack a compressed file, and says that it is one.
Without `--output` they go to standard output: into a pipe or a redirect as
they are, on a terminal as text, and a file that is not text is an error there
that points to `--output`. The recovery manifest goes to standard error.
`--json` gives the content as text or hex, or with `--output` the path, and so it
does for `encode` and `decode`.
The pool keeps the manifest of a file's last read. In it, `observed_errors` says
how many strands correction changed, of how many, and the average share of
their bases: three numbers for a file of any size. Releases up to v0.1.98 kept
one for each strand; the next save turns those into the three.

A read that fails its hash is decoded again with other strands taken as lost,
up to a limit on the work, about a minute on one core. The error says how many
of the possible retries were made.

Supported storage codecs are `ternary` (alias
`ternary-rotating-cipher`, the default), `fountain` (canonical persisted name
`dna-fountain`), `yin-yang` (alias `yinyang`), `hedges`, `yin-yang-screened` and
`ternary-screened`. The last two write every strand within what vendors make
well, whatever the file holds, so a file that is to be synthesized from the pool
is stored in one of them, or turned into one with `nucle migrate FILE --codec
yin-yang-screened` ([which to take](hardware-providers.md#which-codec-to-order-in)).
Releases up to v0.1.98 cannot read them and say so. The selected codec is
persisted with each version and returned in JSON write results; reads select
the decoder from that version's metadata. NucleScript uses the same path:
`codec: Fountain` on a pool drives direct stores, and
`encode "..." using Fountain` drives pipeline stores and roundtrip checks.

Before a write touches the pool, the strands as encoded are decoded again and
compared with the file, and a write whose strands do not give it back is
refused. A pool with simulated noise adds the noise after that check, so what
it holds can still be past recovery, as strands from a real channel can. A
file with more
strands than its codec can number is refused with the limit: 13,286,021
bytes for ternary, 2,326,524 for Yin-Yang, 2,210,812 for
`yin-yang-screened` and 266,338,304 for HEDGES at the
default parity (the table is in
[architecture.md](architecture.md#largest-file-per-codec)). Reed-Solomon
parity goes up to 255 strands per stripe.

An empty file is refused ("empty input data"), except with `--codec hedges`, which
stores its name and nothing else. A NucleScript program that stores one stops there
and keeps nothing, so leave empty files out or give that pool `codec: Hedges`.

Every version of every file takes a primer pair of its own, and a pool has
65,536 of them to give out. A pair is not used again when its file is deleted,
since the strands may still be in the tube. After the last one the pool can be
read, and `store`, `migrate` and `extend-fountain` are refused. Go on in a new
pool: another directory, given with `--pool-dir`. A file gets there with
`nucle retrieve` from the old pool and `nucle store` into the new one.

Fountain uses screened, deterministic rateless batches. Seed and payload
whitening prevent binary headers or low-entropy content from defeating the DNA
constraints; candidates must pass the persisted GC, local-GC, homopolymer,
palindrome, and length profile both before and after primer tagging. Screening
budget exhaustion and empty input are errors, never zero/partial-strand files.
Peeling decode falls back to GF(2) elimination for any full-rank survivor set,
and droplets that contradict the others are left aside, in files up to 170 KB.

Use `nucle extend-fountain report.bin --droplets 20` to materialize a larger
batch. Extension is a new immutable version with freshly computed parity; the
older physical representation stays readable. A file has at most 16 droplets for each
of its segments, or 1,024 if it is small, and more are refused before any is made. The software checks demonstrate
constraint compliance, not successful physical synthesis. A stored Fountain
file decodes with any two of its droplets lost, parity or not: the encoder
checks the droplets it chose and adds more until that holds. Recovery from a
rank-deficient subset is impossible. `-r/--redundancy` Reed-Solomon parity
corrects any `2*errors + erasures <= parity_count` strands of a stripe after
consensus. Strands that are wrong throughout, each in its own way, are mostly
corrected up to one less than the parity. The default, 2 parity
strands per stripe, is sized for clean reads. To size it for the reads a file
will actually get, give `store` or `migrate` the channel:

```bash
nucle store report.bin --codec hedges --channel array-lofi --coverage 3
nucle migrate report.bin --channel nanopore --coverage 6
```

Both send the file's own strands through the simulated reads and decoder and
write the parity that keeps the chance of losing it under 0.1% (`--max-failure`
changes the target). An explicit `-r` still wins, with a warning when it falls
short of the plan, and a codec that needs more parity than data on that channel
gets a warning naming what HEDGES would need instead. `nucle parity
report.bin --codec hedges -p array-lofi --coverage 3` prints the same plan
without storing anything.

Fountain gets no parity planned, since a file cannot use it once a droplet is
lost. The file is sent through the channel several times and counted, and if it
is lost, again with more droplets. `store` and `migrate` write as many droplets
as brought all of them back, and say how many files that were and what so few do
not show. Where that does not help they name a codec that suits, and end with
exit code 1, as `nucle parity` does. A file of more than about 100 KB at 10
reads per strand is not counted. It is stored if all of the largest files came
back that were counted before for the channel, and the plan says so; if some
were lost or none counted, nothing is stored. While `migrate` plans, other
commands can use the pool; if one changes the file, it says so and changes
nothing. A `migrate` without `--channel` keeps the droplets that a Fountain file
has.

With `--json`, `failure_probability` is `null` for Fountain. `files_back` of
`files_tried` came back, and `could_lose` is the largest share of files that can
be lost with such a count. `target_shown` says whether that is within
`--max-failure`; `suits` only says that no more were lost than that of those
counted, and is `null` for a file that was not. `parity` is `null` where there
is no plan. `more_droplets` are those beyond what a store writes by itself.

## Programs on a pool

`nucle run program.nsl` keeps the program's pools in memory. They are gone when
the run ends, and its last line says so if there were files in them. With
`--pool-dir` the program works on the pool in that directory:

```bash
nucle --pool-dir ./archive run nightly.nsl
nucle --pool-dir ./archive list hot/
nucle --pool-dir ./archive retrieve hot/report.csv --output report.csv
```

A pool `hot` of the program is the folder `hot/` there. The program finds what
earlier runs and commands stored, and a file stored again becomes its next
version. `NUCLEOS_POOL_DIR` and the default `.nucleos/` do not count: a run is
kept only if the command says where.

To see first what a run would do there, name the pool for `nucle plan`,
`nucle hardware export` and `nucle hardware order` too. They read it and leave it as it
is. Without `--pool-dir` they go by empty pools, and a note names each loop over the
files of one.

What a program only simulates (`simulate store`) is not kept: no strand, no
version, no primer pair and no line in the audit log. The run's last lines name
those files. A program that neither stores nor deletes for real leaves the pool
unsaved, and `state.json` as it was.

A run is one change to the pool. It waits its turn like a `store`, holds the
pool until it ends, and is saved as a whole at the end. If a statement fails,
the run stops there and nothing it did is saved, deletes included: the pool is
as it was before the run. The audit log has its stores and deletes as not
saved. The same holds if another process changed one of the program's files
while the run waited.

## Strand files

`nucle encode` and `nucle decode` turn a file into a text list of ternary
strands and back, without a pool.

```bash
nucle encode report.bin -o report.dna
nucle decode report.dna -o report.bin -s 1024
```

`decode --output` replaces a file that is there, as in this round trip;
`encode` needs `--force` for it.

The strand file has no parity. It carries the file's SHA-256 and, in each
strand's label, the first eight digits of that, which name the file, and four
bytes of the SHA-256 of the name and the strand:

```
# SHA-256: 340e085b1d8c...
>0000 file=340e085b sha256=52c1d0aa
```

For a strand file with the `# SHA-256:` line, `decode` returns exactly the
file that was encoded or exits with 1. What it does with damage:

| Damage | Result |
|---|---|
| Strands out of order, or in several copies | the file |
| One wrong, missing or extra base in a strand | the file, and a warning naming the strand; the checksum finds the edit |
| A strand past repair, or of another file, beside all of this file's | the file, and a warning |
| A strand missing, past repair, or replaced by another file's | exit 1, naming the strands |
| Bytes that do not match the SHA-256 | exit 1 |
| Labelled strands without the `# SHA-256:` line, or the lines of two files | exit 1 |

A strand file written before there were checksums has no such line and no
such labels. It still decodes, with a warning that the result cannot be
verified: a wrong base or another file's strand that spells a valid file is
not caught, so here `decode` can return bytes that are not the file. It says
"Decoded, not checked: this list has no checksum", and `"verified": false` with
`--json`. The exit code is 0 all the same, since scripts read such lists: one that
has to know goes by `verified`.
Missing strands, copies that disagree and bases no byte could have been
written as are errors there too.

`--size` is compared with the result. Where the SHA-256 has already settled
what the file is, a different size is only a warning. Where there is no
checksum the size is all the result can be held to, so a different one is an
error that gives the size found.

## Version lifecycle

Writing an existing name creates a new immutable content version. Each version
has its own archive ID (unique in its pool, also for two versions with the same
content), primer, strands, codec, parity, and
recovery manifest.

```bash
nucle store report.bin --codec yin-yang
nucle migrate report.bin --codec fountain
nucle extend-fountain report.bin --droplets 20
nucle migrate report.bin --codec ternary -r 6
nucle history report.bin
nucle retrieve report.bin --version 1
nucle rename report.bin archive/2026/report.bin
nucle delete archive/2026/report.bin --confirm
```

`store` keeps a file under the path it is given, or under the last part of one
that is absolute or leaves the folder: `../data/report.bin` is `report.bin`. So
does `rename` with the new name, and `.` and `..` are no names. `./docs/a.txt` and `docs//a.txt` are `docs/a.txt`, and so is
`docs\a.txt` on Windows, for every command that takes a name and in a sentence for
`nucle agent`. Older releases kept a path as it was typed. Such a file is found by any spelling of its path and keeps
its name. If a pool has two that differ in the spelling only, a name means the one
that is called exactly so, else the one in the usual spelling, for every command;
a note mentions the other, and `rename` tells them apart. `delete`, `rename`,
`migrate` and `extend-fountain` do not choose: if no file is called exactly so and
two can be meant, or the one that was called so was deleted or renamed, they ask for
the exact name. Upper and lower case are
two names on every system. A name has at most 255 bytes, which is what the archive
header has room for, with the pool's name in front for a file that a program
stores. `bootstrap export` leaves out a file whose name an older release took and
that is longer, says so, writes the others and exits with 1. It reads every file from
its strands first: one that cannot be read is written as far as it is there and named
(`unreadable` in `--json`), with exit code 1, since it could not be restored.

A deleted file's strands are in none of the pool's files afterwards: the state
from before, which is kept as `state.json.previous` after any other command, is
replaced by the new one too, so there is no way back. If a damaged state was kept
as `state.json.damaged`, or more than one with a number after that, it stays, since it can be all that is left of other
files, and `delete` names it. So do `encrypt-pool` and `decrypt-pool`, which encrypt
and decrypt it with the pool. The audit log keeps the name.

Rename is metadata-only and moves the complete version chain; archive IDs,
primers, and DNA strands do not change. Rename refuses collisions. Delete
requires `--confirm` and removes the current record plus every historical
version. Migration is additive too: it reads the current content and writes a
new encoded version, preserving every earlier version.

Primer allocation is a lifetime address counter, not a file-count ceiling.
The deterministic library expands when full and regenerates enough addresses
to open an existing pool even if the caller supplies a smaller capacity hint.
Refused writes do not consume an address. A pair that does not suit a small Fountain
file is passed over, and is there for a later file that it does suit.

## Capacity, integrity, encryption, and observability

```bash
nucle capacity 1000000
nucle scan
nucle audit --tail 20
nucle --pool-key "passphrase" encrypt-pool
nucle --pool-key "passphrase" retrieve archive/2026/report.bin
nucle serve --port 9898
```

Capacity is measured from the final encoded and parity-protected nucleotide
footprint. Scans execute the real recovery pipeline and persist recovery
manifests. Encryption protects `state.json` with a random ChaCha20-Poly1305
data key wrapped by an Argon2id-derived passphrase key; audit/config metadata
remains plaintext. The audit log records a store, rename or delete once the
pool is saved, with the pool version it is in, and as failed when saving was
refused. If it cannot be written, on a full disk for one, a command that changed the
pool says so. A file that it deleted is said to be missing then, until `delete` is
given again and can be logged. The metrics exporter binds to localhost by default and
reopens the pool on every scrape. `nucleos_pool_state_damaged`,
`nucleos_pool_files_older` and `nucleos_pool_files_lost` are 0 for a pool that has
what was stored in it.

`--pool-key` is for a pool that is encrypted. For any other it is refused before
anything is read or written, since someone may have put a plain pool in the place
of the encrypted one. `encrypt-pool` takes it. A passphrase in
`NUCLEOS_POOL_PASSPHRASE`, which may be there for several pools, is a warning on
standard error for one that is not encrypted.

A `state.json` that is not encrypted, in a pool that is, is refused: it was not
written with the pool's key. An `encrypt-pool` or `decrypt-pool` that was cut off
is the exception. The pool opens with its key then, and the next save encrypts
it. If a release up to v0.1.98 was cut off there, nothing in the pool says so;
if you know that it was, `nucle encrypt-pool --finish` takes the plain state for
the pool's own. Keep a backup of `key.json`: without it and its copy,
`key.json.previous`, the passphrase opens nothing.

Encryption does not reach the DNA: the strands `bootstrap export` writes, and
any made from them, hold the files in plain form. The command says so for an
encrypted pool.

## Persistent molecular block-device images

The block-device API is parallel to the file VFS: it exposes fixed-size logical
block addresses rather than named, versioned blobs.

```bash
nucle block create synth.dnaimg --backend synthesis-array --block-size 256 --capacity-blocks 64
nucle block write synth.dnaimg 0 input.bin
nucle block read synth.dnaimg 0 --output output.bin
nucle block info synth.dnaimg

nucle block create rewrite.dnaimg --backend rewritable-nanopore --block-size 256 --capacity-blocks 64
nucle block write rewrite.dnaimg 0 first.bin
nucle block write rewrite.dnaimg 0 replacement.bin
```

Images use a versioned JSON envelope, are flushed and checksummed like pool
state, and keep the image before the last write as `<image>.previous`, which is
opened with a warning if the image is missing or damaged. Which block the lost
write was to is not known, so `block read` gives a block of that copy and exits
with 1 (`may_be_old` in `--json`), and leaves the damaged image where it is. A write
goes on from the copy, and keeps the damaged image as `<image>.damaged`, the next one as
`<image>.damaged.2`, and so on. The blocks
of a rewritable image that were not written since are still read with exit code 1
then, until they are; what an array holds cannot be rewritten, and is not old.
An image has at most 4,194,304 blocks and 10,000 copies of a strand. `block create` starts no
image, without `--force`, where another file has a name the image would use:
`<image>.previous`, `<image>.damaged` with a number or without, or one of them with
`.tmp`. Processes writing to
one image take turns. A write reads its block back and fails, leaving the block
as it was, if it cannot. Releases up to v0.1.98 refuse an image once this one
has written a block to it. A block they wrote is read with a warning that it
has no checksum and cannot be verified; writing it again gives it one. `block read`
does not replace an existing output file without `--force`. Backend detection
comes from the image header. Synthesis-array images are permanently write-once
per LBA; rewritable-Nanopore images permit overwrite and persist both the read
counter and per-block write generation so noise seeds never rewind after a
reopen. `--force` on `block create` replaces an existing image; ordinary
create refuses to overwrite one.

## Hardware provider boundary

`nucle hardware export` supports `file-export`, `mock`, `mock-delayed`,
`twist`, `idt`, `illumina`, and `nanopore`. Vendor providers require
`--config`; the strict JSON config names environment variables for secrets and
never embeds credentials in the generated job record. Successful submission
writes an append-only `--job-file` and reports `Submitted`. Poll it from a new
process with `nucle hardware status JOB --config CONFIG`.

`nucle hardware capabilities [provider]` exposes each adapter's static
request/profile contract before credentials are loaded. The provider boundary
rejects a mismatched profile (for example, a `Twist` synthesis batch sent to
IDT) before job-file creation or network access. Library callers that block on
a handle can use `wait_timeout`; expiry leaves the remote job and resume token
intact for a later status check.

The compiler confirmation, operator `--confirm`, and optional `confirm-users`
checks all run before the first vendor request. Unknown providers, missing or
unknown config fields, provider/config mismatches, insecure non-loopback HTTP,
missing credentials, malformed resume records, and attempts to overwrite a job
file fail closed. See [Hardware provider CLI](hardware-providers.md) for each
vendor's schema and operational boundary.

## Verification snapshot

Measured locally on 30 August 2026:

- The current inventory is 764 discovered tests: 763 runnable and one
  intentionally expensive Nanopore test ignored.
- All 763 runnable tests, including three doctests, passed with
  `cargo test --workspace --no-fail-fast -q` in 161.5 seconds.
- Workspace Clippy (`cargo clippy --workspace --all-targets -- -D warnings`):
  pass for every workspace crate and target.
- `cargo audit`: no known vulnerabilities across 279 locked dependencies.
- The 21 August 2026 Pristine, Illumina `-r 4`, and Nanopore `-r 12`
  full-pipeline benchmarks remain the latest codec/recovery measurements;
  all four standard fixtures recovered exactly in each run.

Benchmark details and current figures are recorded in the root README.
