# Nucle-OS — DNA Storage Engine

[![Release](https://img.shields.io/github/v/release/VyomKulshrestha/Nucle-OS)](https://github.com/VyomKulshrestha/Nucle-OS/releases)
[![CI](https://github.com/VyomKulshrestha/Nucle-OS/actions/workflows/ci.yml/badge.svg)](https://github.com/VyomKulshrestha/Nucle-OS/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![DOI](https://zenodo.org/badge/DOI/10.5281/zenodo.24552558.svg)](https://doi.org/10.5281/zenodo.24552558)

**A complete software-defined DNA storage operating system.**

The same way software-defined networking abstracts physical switches, Nucle-OS abstracts physical DNA synthesizers. It is the driver layer that molecular data storage plugs into.

---

## 15 lines, one command

This is the whole pitch: a pool schema with real biological constraints, a
noise-aware probabilistic recovery type, and a pipeline that encodes,
protects, stores, and cryptographically verifies a real file — end to end,
against the actual engine, not a mock.

```nuclescript
pool medical_archive: DnaPool {
    codec: YinYang,
    redundancy: 4x,
    profile: Illumina
}

let noisy: Pool<Illumina, 0.35%> = simulate medical_archive under Illumina
let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)

pipeline archive_patient_records {
    encode "patient_records_2026.csv" using YinYang,
    protect with redundancy 4x,
    store into medical_archive,
    verify roundtrip
}
```

```
$ nucle run docs/examples/hero.nsl
✓ store into medical_archive: Stored 'medical_archive/patient_records_2026.csv' (109 bytes → 4 data + 4 parity = 8 strands, 2.00× redundancy, primer=P0000, version=1)
✓ verify roundtrip: 'medical_archive/patient_records_2026.csv' recovered exactly

╔══════════════════════════════════════╗
║         NucleOS Pool Status          ║
╠══════════════════════════════════════╣
║ Files:               1               ║
║ Total strands:       8               ║
║ Data strands:        4               ║
║ Parity strands:      4               ║
║ Nucleotides:      1412               ║
║ Avg strand len:    176 nt            ║
║ Redundancy:      2.00×              ║
║ Encrypted:          no               ║
╟──────────────────────────────────────╢
║ Files:                               ║
║   medical_archive/patient_records_2026.csv (ID: archive-7098, 109 B, 4d+4p strands, 2.0×)
╚══════════════════════════════════════╝

--- Recovery Manifest: medical_archive/patient_records_2026.csv ---
Observed Error Rate: 0.0000%
Consensus Method:    majority-vote
Sequencing Profile:  pristine
Recovered Strands:   4
ECC Success:         true
Positions w/ errors: 0 of 4

The pools of this run were in memory only, and the 1 file(s) in them are gone. `nucle --pool-dir DIR run docs/examples/hero.nsl` keeps them.
```

The `Pool<Illumina, 0.35%>` type carries the sequencer's error rate, and
`consensus_vote` gives back a pool with a lower one, so the checker can
compare the two before anything runs. DNA written in a program (`strand` and
`seq` literals) is screened for GC balance and homopolymers at compile time.
`redundancy: 4x` asks for four Reed–Solomon parity strands per stripe of up to
256 strands, not for four copies. `verify roundtrip` reads the file back
through the full encode → protect → store → decode path and compares every
byte. Try it yourself:

```bash
nucle run docs/examples/hero.nsl
```

---

## Architecture

```
┌─────────────────────────────────────────┐
│           Agent Interface Layer          │  ← file operations from a sentence
├─────────────────────────────────────────┤
│         Hardware Bridge / Provider       │  ← typed requests → mock/file-export/vendor
├─────────────────────────────────────────┤
│              VFS / File API              │  ← read(), write(), query() abstractions
├─────────────────────────────────────────┤
│          Retrieval & Index Layer         │  ← vector index, CRISPR-sim random access
├─────────────────────────────────────────┤
│         Error Correction Layer           │  ← codec, noise model, repair pipeline
├─────────────────────────────────────────┤
│          Encoding / Decoding Layer       │  ← binary ↔ ATCG with constraints
├─────────────────────────────────────────┤
│           Synthesis Simulator            │  ← inject realistic DNA errors
└─────────────────────────────────────────┘
```

Each layer is a real engineering problem. This project owns the whole stack.

---

## Layers

### Layer 1 — Synthesis Simulator (`nucle_synth`)

Simulates what a sequencer gives back of a pool, in the order it happens: synthesis makes each strand in its own amount, some hardly at all; what is taken from the tube holds a random number of its molecules; PCR copies them unequally; the sequencer draws reads and misreads them. A strand is lost because the tube held no molecule of it or the sequencer drew no read, and an error made in synthesis is in every read of that molecule. Profiles: Illumina, Oxford Nanopore (fast or early calls, and `nanopore-sup` for super-accurate ones), Twist, IDT, column synthesis and two array pools. A seed gives the same reads on any version of the `rand` crate.

The numbers are fitted to public reads. How unevenly strands are made comes from the undiluted pools and four of the eight diluted ones of one study (25 and 5 copies of each strand, and 50 and 5 of a second pool). The other four took no part in that: of 10, 2, 25 and 10 copies, 3.2, 13.1, 4.5 and 9.5% of the strands have no read, and in the simulation 3.5, 13.1, 4.0 and 9.1%. How many molecules a run began with is counted from its own reads, for all eight. [docs/channel.md](docs/channel.md) has the comparison, with what still differs: from two pools of fast Nanopore calls it rebuilds 6 to 15 and 8 to 10 points too many strands at 3 and 5 reads each, from DNAformer's MinION pool 7 to 28 points too few, and with `--copies` set to what a tube was diluted to it lacks 0.4 to 1.7 times the strands the real pool does. IDT and column synthesis are assumptions, since no reads of such pools are public that we know of.

```bash
nucle simulate myfile.txt -p array-lofi -c 30
```

It also models time in storage. `nucle_synth::decay` breaks strands at the Arrhenius rate for a storage medium and temperature, using published kinetics: dry anoxic encapsulation from Coudy et al. 2021 (Ea 197 kJ/mol), DNA in bone from Allentoft et al. 2012 (5.5 × 10⁻⁶ breaks per nucleotide per year at 13.1 °C), and silica particles from Grass et al. 2015 (Ea 155 kJ/mol; their week at 70 °C was four strand half-lives, 2.9 × 10⁻⁸ breaks per nucleotide per second). Its tests reproduce Allentoft's published temperature table, Coudy's 38,000-year half-life for a 150 nt strand at 25 °C, and Grass's week at 70 °C standing for about 2,000 years at 9.4 °C. `nucle shelf-life` turns that into an answer for an archive:

```
$ nucle shelf-life --medium encapsulated --celsius 25
  strand half-life:  38.3 thousand years
  readable until:    68.6 thousand years (≥99.9% chance the whole file decodes)

       °C    strand half-life      readable until
      4.0  15.8 million years  28.3 million years
     25.0  38.3 thousand years  68.6 thousand years
```

### Layer 2 — Encoding Engine (`nucle_codec`)

Converts arbitrary binary files into DNA sequences. Fountain whitens its seed
and payload before mapping, then screens both the droplet core and the final
primer-tagged pool strand against the persisted constraint profile:
- GC content balance (40–60%)
- No homopolymer runs longer than 3 bases
- No secondary structure formation (hairpins/palindromes)

Implements multiple codec strategies:
- **Ternary Rotating Cipher** (Goldman et al.) — at most 1.33 bits/nt, zero homopolymers by construction
- **DNA Fountain** (Erlich & Zielinski) — screened, continuable seeded LT droplet batches with persisted parameters. A droplet's segments and whitening mask are rebuilt from its seed when a file is read, so they come from `nucle_codec::stable_rng`, a fixed copy of the rand 0.8 generator the existing archives were written with; the workspace now builds on rand 0.10 and those archives still decode
- **HEDGES** (Press et al., PNAS 2020) — decodes a strand from one noisy read, insertions and deletions included, by searching for the most likely bit sequence; 1 bit/nt, no homopolymers. On the measured low-fidelity channel it decodes 99.2% of single reads (`cargo run --release -p nucle_codec --example hedges_channel`). `--codec hedges` stores files with it: reads are decoded one at a time and the strand they agree on is rebuilt exactly, and the Reed-Solomon parity is computed over the data bytes and written as HEDGES strands too, so parity survives insertions and deletions like data does. Through the measured low-fidelity channel at 6 reads per strand, 98 of 100 files of 1 KB with 16 parity strands came back, against 76 for the ternary codec. Nanopore reads are too noisy to decode one at a time, so the strands' length-aware consensus is decoded with soft decisions (each base's edit cost set by how strongly the reads agreed) on every core: 100 of 100 files at 6 reads per strand, against 66 for ternary, and 37 against none at 3. Where few strands are read wrong ternary does better, since it has fewer data strands for the same parity: 100 of 100 against 96 on the high-fidelity array at 3 reads. At 3 reads per strand the low-fidelity channel leaves 23% of strands with no read, more than 16 parity strands can replace (34 of 100 files); `nucle parity` measures what a file loses on a channel (strands unread, read but not decoded, decoded wrong) and plans the parity from it, and with 46 parity strands per stripe on average, planned for each file, all 100 came back ([parity planning](docs/architecture.md#parity-planning))
- **Screened Yin-Yang and ternary** (`yin-yang-screened`, `ternary-screened`) — the same layouts in strands both Twist and IDT take, whatever the file holds. All strands of `yin-yang-screened`, and the parity strands of `ternary-screened`, are written in the best of 16 ways: 40 to 60% G and C with their primers and no base more than 4 times in a row. For one strand in 10 million no way is, and `nucle store` names it. The data strands of `ternary-screened` are those of `ternary`: no base twice in a row, and 38.6 to 60.4% G and C in 755,712 strands. `nucle hardware order` writes these codecs for pools that say Yin-Yang or ternary.

A pool also holds a **self-describing header**: the file table (names, codecs, sizes, versions, strand counts, primer pairs, hash prefixes) as strands, so a reader holding only the DNA can find out how the rest was written. The header has Reed-Solomon parity, primers and a HEDGES code of its own (`nucle_vfs::header`): a header for one file is 5 or 6 strands, more if its name is longer than about 20 letters, and any 3 can be lost. Names take most of a header: 120 small files with names of 60 letters have 773 header strands for 480 of their own. Headers of earlier releases, which follow the two-sector layout of the DNA Data Storage Alliance's 2024 specifications without claiming conformance to its byte format, still read (`nucle_codec::bootstrap`).

### Layer 3 — Error Correction (`nucle_ecc`)

DNA is a noisy channel with insertion/deletion-heavy error profiles — unlike disk or network. This layer provides:
- **Reed-Solomon outer code** — combined strand-level error and erasure recovery
- **Fountain/LT erasure codes** — peeling plus GF(2) elimination recovers any full-rank surviving equation set
- **Consensus sequencing** — majority voting across multiple strand copies
- **Length-aware median polishing** — repairs the homopolymer-length and end-junk errors most reads share, using the fixed strand length every codec writes
- **Read clustering** — `nucle_ecc::cluster` groups unlabeled, shuffled reads by source strand (MinHash/LSH candidates confirmed by banded edit distance, with a merge threshold fitted to the reads' own noise), so decoding does not depend on knowing which strand each read came from
- **Real-read scoring** — `nucle_ecc::realdata` loads clustered reads from real sequencing runs and scores any consensus strategy against the true references; `nucle reads` runs it from the CLI
- **Full repair pipeline** — orchestrated multi-stage error correction

### Layer 4 — Retrieval & Index (`nucle_index`)

The hardest unsolved software problem in the field. When millions of DNA strands exist in a pool, how do you retrieve one file without reading everything?
- **Primer-based addressing** — unique address primers per file
- **CRISPR random access simulation** — selective strand amplification
- **Vector similarity index** — content-addressable lookup
- **Metadata similarity search** — ranks files by structural resemblance
  (filename, size, type, content hash), not full-text meaning — an
  honest description of hand-engineered feature vectors, not a learned
  embedding model

### Layer 5 — VFS / File API (`nucle_vfs`)

Abstracts all layers behind clean syscall-style interfaces:
- `dna_write(name, data, redundancy)` — encode → ECC → tag → store
- `dna_read(query)` — search → retrieve → decode → return
- `dna_stat(pool)` — pool statistics, health metrics
- `dna_delete(name)` — mark strands for removal
- `archive_header()` / `strands_with_header()` — the pool's catalog as self-describing header strands, ahead of every stored strand, for export

DNA storage needs a proper ABI. This layer provides it. `NucleOS::open(pool_dir, max_files)`/`persist(pool_dir)` make a pool durable across separate CLI invocations (not just one process's own memory) — see [Pool storage location](#pool-storage-location) below. `NucleOS::open_encrypted`/`enable_encryption`/`disable_encryption` add optional, passphrase-protected encryption at rest for that same durable state — see `nucle encrypt-pool`/`decrypt-pool` above.

**Rewrite/versioning.** `dna_write`ing a filename that already exists no longer rejects it as a duplicate — it stores the new content as the next version (`WriteResult::version`) and archives the previous version rather than deleting it (old strands, old primer — nothing physically removed). `dna_read`/`dna_list`/`dna_stat` always resolve to the current version; `dna_history` and `dna_read_version` expose immutable history; migration writes a new representation without destroying older versions; `dna_rename` moves the complete logical chain without rewriting strands; and confirmed delete removes the complete chain. Primer addressing grows deterministically beyond the initial capacity without reusing old addresses. See [docs/architecture.md](docs/architecture.md#rewrite-and-versioning) and [docs/nucleos-operations.md](docs/nucleos-operations.md).

**Fountain pools.** `nucle store --codec fountain` and `nucle migrate --codec fountain` use the same durable VFS, manifest, and immutable-version path as Ternary and Yin-Yang. Every version persists `dna-fountain` plus its exact `FountainConfig`; current and historical reads therefore use the parameters that produced that representation. The encoder uses reversible whitening, rejects candidates that fail GC, homopolymer, palindrome, length, or local-GC checks, rechecks the complete primer-tagged molecule, and fails atomically if it cannot fill the requested batch. `nucle extend-fountain NAME --droplets N` creates a larger screened representation as the next immutable version while retaining every prior version. Peeling now falls back to GF(2) elimination, so every full-rank surviving droplet set is recoverable, and a stored file survives any two lost droplets. This is a real software/in-silico constraint guarantee, not evidence of successful wet-lab synthesis or sequencing. Arbitrary loss is guaranteed only within the separate outer Reed-Solomon bound `2*errors + erasures <= parity_count`; beyond it, Fountain recovery is rank-dependent. Empty inputs are rejected.

### Layer 6 — Agent Interface (`nucle_agent`)

A rule-based agent that takes one command in a sentence and does what the whole sentence says, or nothing. "Store records.csv with 3x redundancy" reads records.csv from the folder the command runs in and stores it with 3 Reed-Solomon parity strands per stripe. It stores, retrieves, searches for, migrates ("migrate readme.txt to codec yin-yang with 4x redundancy") and deletes one file at a time, and shows the pool's status, its files and the tools. A word it does not understand ends the command, with what it did understand; a delete needs `--confirm`. There is no language model in it. See [what a sentence can say](docs/architecture.md#agent).

### Layer 7 — Hardware Bridge (`nucle_hardware`)

The execution boundary between compiled NucleScript plans and real lab hardware. `nucle_lang::hardware` only ever collects typed `HardwareRequest`s (Synthesis, Sequencing, Destructive) from an effect-checked program; `nucle_hardware::Provider` is the one trait that advertises static capabilities, validates exact request/profile compatibility, and submits them via `submit(&self, batch) -> Box<dyn JobHandle>` (returns immediately; poll `status()`, block on `wait()`, or bound the local wait with `wait_timeout()`) — via `MockProvider` (instant dry run), `DelayedMockProvider` (dry run simulating real hardware latency on a `std::thread`), `FileExportProvider` (writes a JSON batch for lab submission), or four real vendor adapters: `TwistProvider`/`IdtProvider`/`IlluminaProvider` (genuine HTTP clients against each vendor's actual public API) and `NanoporeProvider` (a genuine gRPC client compiled against Oxford Nanopore's real, vendored MinKNOW `.proto` files, since ONT's public API controls a local instrument rather than exposing a cloud REST endpoint like the other three). The CLI exposes all four through inspectable capability contracts, strict vendor config files, environment-only credential loading, and append-only resumable job records while preserving both confirmation gates. No adapter has been exercised here with live credentials or hardware; see [docs/hardware-providers.md](docs/hardware-providers.md) and [docs/architecture.md](docs/architecture.md#hardware-bridge-and-provider-boundaries) for the exact operational and evidence boundaries.

### Layer 8 — Block-Device Abstraction (`nucle_blockdev`)

A fixed-size, address-addressed block device sitting parallel to (not underneath) `nucle_vfs`'s whole-file syscall API — the seam a real filesystem driver actually needs (`read_block(lba)`/`write_block(lba, data)`), so the OS layer is ready when real DNA drives ship. Two backends model two real, structurally different DNA storage approaches: `SynthesisArrayBlockDevice` (Atlas/imec — a dense electrochemical synthesis array on a CMOS ASIC; write-once, real array parallelism across blocks) and `RewritableNanoporeBlockDevice` (University of Missouri/Mizzou — synthesis-free frameshift encoding + nanopore duplex-interruption decoding; genuinely rewritable in place, but every read/write goes through one serial sensor). Both compose the same real `nucle_codec` encode/decode and `nucle_ecc` consensus + Reed-Solomon layers `nucle_vfs` already uses at the file level, and `nucle_blockdev::blob` demonstrates a minimal filesystem-like consumer built generically against the trait. Blocks are written as HEDGES strands with a checksum, and every write is read back before it is reported. See [docs/architecture.md](docs/architecture.md#block-device-abstraction) for exactly what's confirmed real per approach (the write-once/rewritable distinction, which noise profile approximates each) versus illustrative-but-unconfirmed (the specific latency and parallelism figures — neither public source states one).

---

## Building

```bash
# Build the entire workspace
cargo build --workspace

# Run all tests
cargo test --workspace

# Enforce the same warning-free lint gate as CI
cargo clippy --workspace --all-targets -- -D warnings

# Verify the browser compiler target
cargo build -p nucle_wasm --target wasm32-unknown-unknown --release

# Run the CLI
cargo run --bin nucle-cli -- --help
```

---

## Demo — It Actually Works

### Codec Benchmark

```
$ nucle bench
Benchmarking codecs on 89 bytes of data (profile: illumina)...
Recovery is without parity, from 10 reads per strand of 1000 copies of each.

╔══════════════════════════════════════════════════════════════════╗
║               DNA Codec Benchmark Comparison                    ║
╠══════════════════════════════════════════════════════════════════╣
║ Codec                │  bits/nt │   GC % │ Hpol │ Bio │  R/T ║
╟──────────────────────┼──────────┼────────┼──────┼─────┼──────╢
║ ternary-rotating-cipher │    1.099 │  48.6% │    1 │  ✗  │  ✓   ║
║ ternary-rotating-cipher │    0.628 │  48.9% │    2 │  ✗  │  ✓   ║
║ yin-yang             │    1.798 │  37.8% │    4 │  ✗  │  ✓   ║
║ yin-yang-screened    │    1.604 │  53.4% │    3 │  ✗  │  ✓   ║
║ dna-fountain         │    0.824 │  49.8% │    3 │  ✓  │  ✓   ║
║ dna-fountain         │    0.824 │  47.2% │    6 │  ✗  │  ✓   ║
╚══════════════════════════════════════════════════════════════════╝
  Best density:    yin-yang (1.798 bits/nt)
  Fastest encode:  yin-yang (8 μs)

  Bio = all strands pass biological constraints (GC 40–60%, homopolymer ≤ 3)
  R/T = encode → decode roundtrip produces identical data
```

> **Yin-Yang leads in density at 1.798 bits/nt**, 1.6 times the ternary codec without overlap. The
> Yang rule maps each bit to an AT/GC partition, guaranteeing ~50% GC on balanced data.
> The Yin rule uses the previous nucleotide as context to reduce homopolymer formation.
> See [docs/references.md](docs/references.md) for the full algorithm (Ping et al. 2022).
>
> The two `ternary-rotating-cipher` rows are the same codec run in its two configurations
> (no overlap, and default overlap) — same name, different density/GC/homopolymer profile.
>
> **Why does only one row show `✓` for Bio?** The overall GC% and homopolymer columns look
> fine, but `Bio` asks it of every strand, and it also looks at the GC content in a
> sliding window and for palindromes long enough to form a hairpin. Of the codecs here
> only `dna-fountain` with screening makes its strands by that rule, and it passes for
> files of any size. The others have a strand here and there that does not. What a DNA
> company refuses is less strict: the two screened codecs, `yin-yang-screened` and
> `ternary-screened`, are made for that, and `nucle hardware order` checks each strand by
> the vendor's limits.

### Full-Pipeline Benchmark

`nucle bench` benchmarks codecs in isolation; `nucle benchmark` runs the real
write → simulate-noise → read pipeline against the standard fixtures in
`docs/examples/fixtures/`, reporting GC distribution, homopolymer violations,
the observed recovery result, and a profile-based synthesis-cost estimate —
not placeholders. (`nucle bench` and the playground's Benchmark Explorer are
the commands that run the 20-trial Monte-Carlo recovery estimate.)

The figures below were measured on 25 December 2026 with
`scripts/channel/published_figures.py`. Encoding timings are machine-dependent; density, GC,
homopolymer, error-rate, recovery, strand-count, and cost fields are the
reproducible comparison values.

```
$ nucle benchmark --profile pristine -r 4
Reads per strand: 10. Copies: molecules of each strand taken from the tube, on average.
Parity: Reed-Solomon strands per stripe, as given; without -r it is planned for the reads.
╔═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╗
║                                        NucleOS Full-Pipeline Benchmark                                              ║
╠═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╣
║ File               │ Size(B) │ Strands │ Parity │  Copies │ Error Rate │ Recover │ Cost(USD) │    GC% │  HpolV ║
╟────────────────────┼─────────┼─────────┼────────┼─────────┼────────────┼─────────┼───────────┼────────┼────────╢
║ small_text.txt     │      96 │       8 │      4 │    1000 │      0.00% │    PASS │ $  0.0130 │  47.5% │      0 ║
║ archive.bin        │     327 │      18 │      4 │    1000 │      0.00% │    PASS │ $  0.0292 │  46.2% │      0 ║
║ sample.fasta       │     176 │      12 │      4 │    1000 │      0.00% │    PASS │ $  0.0194 │  45.3% │      0 ║
║ image.png          │     294 │      16 │      4 │    1000 │      0.00% │    PASS │ $  0.0259 │  47.0% │      0 ║
╚═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╝
```

Under a noisy channel like Illumina, this used to fail recovery: the ternary
decoder is strict and rejects substitution-corrupted strands rather than
soft-decoding them, and the Reed-Solomon implementation at that point was
erasure-only. The first fix was consensus
voting across coverage copies — sequencing each strand multiple times and
majority-voting corrects substitution errors regardless of which copy has
them — and it's now wired into the real `dna_read` path (`nucle_ecc::consensus`
→ `nucle_vfs::syscall::dna_read`), not just implemented in isolation:

```
$ nucle benchmark -p illumina
Reads per strand: 10. Copies: molecules of each strand taken from the tube, on average.
Parity: Reed-Solomon strands per stripe, planned so that a file is lost at most once in 1000 times.
╔═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╗
║                                        NucleOS Full-Pipeline Benchmark                                              ║
╠═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╣
║ File               │ Size(B) │ Strands │ Parity │  Copies │ Error Rate │ Recover │ Cost(USD) │    GC% │  HpolV ║
╟────────────────────┼─────────┼─────────┼────────┼─────────┼────────────┼─────────┼───────────┼────────┼────────╢
║ small_text.txt     │      96 │       7 │      3 │    1000 │      0.15% │    PASS │ $  0.1134 │  47.5% │      0 ║
║ small_text.txt     │      96 │       8 │      4 │      10 │      0.18% │    PASS │ $  0.1296 │  47.5% │      0 ║
║ archive.bin        │     327 │      19 │      5 │    1000 │      0.09% │    PASS │ $  0.3078 │  46.2% │      0 ║
║ archive.bin        │     327 │      20 │      6 │      10 │      0.15% │    PASS │ $  0.3240 │  46.2% │      0 ║
║ sample.fasta       │     176 │      12 │      4 │    1000 │      0.10% │    PASS │ $  0.1944 │  45.3% │      0 ║
║ sample.fasta       │     176 │      12 │      4 │      10 │      0.18% │    PASS │ $  0.1944 │  45.3% │      0 ║
║ image.png          │     294 │      17 │      5 │    1000 │      0.08% │    PASS │ $  0.2754 │  47.0% │      0 ║
║ image.png          │     294 │      17 │      5 │      10 │      0.15% │    PASS │ $  0.2754 │  47.0% │      0 ║
╚═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╝
```

Each file is stored twice, with 1,000 and with 10 copies of each strand. The
pool holds the reads as a sequencer gives them: either way round, between
adapters, some cut short, in no order. `dna_read` finds a file's reads by its
primers and sorts them by what they hold, as `nucle restore` does with real
ones. Without `-r` the parity is planned for the reads, and printed.

Illumina was fixed first. Nanopore took several more investigation rounds
before it also passed. Fix one: consensus voting now aligns each read to the group's
reference before voting instead of comparing raw positions, so it tolerates
indels, not just substitutions. Fix two, bigger: primer matching
(`nucle_index::primer::PrimerPair`) required an exact-position match, so a
single indel inside a primer — routine at Nanopore's error rate — made
retrieval drop the whole strand *before it ever reached consensus*, the
real dominant blocker. Fix three: pairwise realignment against one
arbitrarily-picked noisy reference read has a hard ceiling once a read
carries several simultaneous indels at once (the real Nanopore regime),
so `nucle_ecc::consensus` is now genuine partial-order alignment (POA) —
every read folds into one shared graph with edge-weighted voting, so a
majority correctly outvotes a minority stray insertion at any position,
including the very first or last base (previously it couldn't). Consensus
now also polishes over multiple rounds (reseed from the previous round's
own result, re-fold every read, repeat to a fixed point — what Racon/Medaka
do), verified not to regress Illumina this time after an earlier attempt's
double-counted vote weight briefly did. A synthetic worst-case test still
landed 1 base off out of 43 even after polishing converged, and the first
diagnosis for that ("column identity fragmenting") turned out to be wrong
once tested further — the real cause is that sequential graph construction
is fold-order dependent (folding the exact same reads in reverse order
gave the exactly correct answer, no other change), and polishing can't fix
that since every round reuses the same fold order. `build_consensus` now
re-runs the pipeline with a second and, if needed, third fold order and
takes whichever result a majority agree on, which resolves that test
exactly — gated on the first pass's own confidence so realistic
(non-adversarial) cases don't pay the extra cost.

Fix four, and this one wasn't in the consensus algorithm at all: the
ternary codec's own padding used a *constant* trit, and its 4-byte length
header has leading zero bytes for any file under 16MB — a constant trit
run degenerates, through the rotating cipher, into a literal
`TATATATATATATATAT...` repeat dozens of bases long at the start of
essentially every encoded file. That self-inflicted tandem repeat, not
the noise or the aligner, was the actual cause of several residual errors
that looked like a fundamental POA limit — tandem repeats are famously
hard to align under indel noise for reasons that have nothing to do with
how good the aligner is. Fixed by whitening every strand's trits with a
deterministic, position-addressable pseudo-random stream before the
cipher sees them, reversed per-strand at decode
(`TernaryCodec::whiten_segment`). Verified: the pathological repeats are
completely gone from the encoded output, and residual consensus errors
under real Nanopore noise are now small, localized 1-2-base insertions,
not sprawling corruption.

All four fixes are covered by dedicated regression tests, including a
crash found by fuzzing realistic-rate Nanopore noise at 50x coverage.

Fix five: Reed-Solomon itself turned out to have two real bugs, both
silent. First, parity symbols are arbitrary GF(256) values (0-255), but
they were being packed into DNA one base per byte via the same 2-bit
`Nucleotide::from_bits` used for already-restricted data values — any
parity byte above 3 (the overwhelming majority of them) was silently
dropped, destroying nearly every parity strand ever written. Second, a
parity strand that failed to arrive was dropped from its array via
`filter_map` instead of leaving a gap, which shifted every *later*
parity strand onto the wrong evaluation point and corrupted the whole
stripe's math. Fixed by packing each parity byte into 4 bases
(`DnaStrand::from_packed_bytes`/`unpack_bytes`) and keeping erasures as
`Option`-per-slot everywhere so a missing strand's true codeword
position is never lost. On top of that, Reed-Solomon itself was
erasure-only (could rebuild a strand marked missing, but could never
correct one that survived consensus wrong-but-present); it's now a real
combined error-and-erasure decoder (Berlekamp-Welch), so a strand that
comes back from consensus with a residual wrong base gets corrected
automatically, without knowing in advance which strand that was.
Verified directly: dedicated unit tests confirm blind single-strand
correction and correct decode across a parity gap in the middle of the
list; the full workspace suite (all crates, all doctests, the 50x-coverage
Nanopore fuzz test) passes with zero regressions.

That decoder still had a bug, found while chasing why the ternary codec lost
files through noisy reads: once it had narrowed its guess at the error count
down to the real one, it read its equations from only the first `2e + k`
strands, so a wrong strand past them, typically a parity strand, made the
whole stripe fail however much parity was left. More parity meant more
places for that to happen: a 1 KB ternary file through Illumina reads at 3
per strand came back 8, 7 and 6 times in 10 at 16, 32 and 48 parity strands
(through the simulator of that day, which lost no strands).
Gao's decoder, which uses every strand, replaced it, and corrects up to half the
parity in wrong strands wherever they sit: 10 of 10 at all three. Through the
present channel, which loses strands, 100 of 100 come back at all three. Up to half
the parity today's decoder gives the same answers from syndromes, and it finds
strands that are wrong throughout up to one less than the parity. It passes
over undamaged stripes and works from tables: a 1 MB ternary file at 16 parity strands is encoded in
1.1 s where it took 768 s, and read in 1.4 s where it took 42 s. Parity
strands are also the data strands' length now (each Reed-Solomon symbol is
four bases of a strand, not one, so a parity row writes back as many bases
as a data strand has); at one base per symbol they were four times longer
and came out of low-fidelity reads wrong half the time. Files written before
keep their layout and read as before.

`nucle benchmark -p nanopore` plans the parity for files lost at most once in
1,000 times: 6 to 10 strands a stripe for these four at 1,000 copies of each
strand, and 8 to 13 at 10:

```
$ nucle benchmark -p nanopore
Note: the profile 'nanopore' is fitted to one MinION pool with 5.8% errors; pools read with fast base calls have 6.4 to 7.0%, and one of them gives back up to 15 strands in 100 fewer than this profile.
Reads per strand: 10. Copies: molecules of each strand taken from the tube, on average.
Parity: Reed-Solomon strands per stripe, planned so that a file is lost at most once in 1000 times.
╔═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╗
║                                        NucleOS Full-Pipeline Benchmark                                              ║
╠═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╣
║ File               │ Size(B) │ Strands │ Parity │  Copies │ Error Rate │ Recover │ Cost(USD) │    GC% │  HpolV ║
╟────────────────────┼─────────┼─────────┼────────┼─────────┼────────────┼─────────┼───────────┼────────┼────────╢
║ small_text.txt     │      96 │      10 │      6 │    1000 │      5.94% │    PASS │ $  0.0810 │  47.5% │      0 ║
║ small_text.txt     │      96 │      12 │      8 │      10 │      5.17% │    PASS │ $  0.0972 │  47.5% │      0 ║
║ archive.bin        │     327 │      24 │     10 │    1000 │      5.25% │    PASS │ $  0.1944 │  46.2% │      0 ║
║ archive.bin        │     327 │      27 │     13 │      10 │      4.84% │    PASS │ $  0.2187 │  46.2% │      0 ║
║ sample.fasta       │     176 │      17 │      9 │    1000 │      5.90% │    PASS │ $  0.1377 │  45.3% │      0 ║
║ sample.fasta       │     176 │      18 │     10 │      10 │      5.09% │    PASS │ $  0.1458 │  45.3% │      0 ║
║ image.png          │     294 │      22 │     10 │    1000 │      5.65% │    PASS │ $  0.1782 │  47.0% │      0 ║
║ image.png          │     294 │      24 │     12 │      10 │      5.47% │    PASS │ $  0.1944 │  47.0% │      0 ║
╚═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╝
```

A 1 KB file gets 19 there, and none of 3,000 was lost at 20. With 12, which an
earlier version of this page showed as enough, 700 of 700 came back, which is too
few files to promise one loss in 1,000. The error rate there was
7% and is now 5.8%, as in the MinION pool the profile was fitted to; what
makes files harder to read is that strands are lost and that reads of a strand
share errors. [docs/architecture.md](docs/architecture.md#current-status) has
the story of the Nanopore failure that came before.

### Codec Roundtrip and Noise Simulation

```
$ nucle encode docs/examples/fixtures/small_text.txt -o small_text.dna
✓ Encoded docs/examples/fixtures/small_text.txt → small_text.dna (4 strands)

$ nucle simulate docs/examples/fixtures/small_text.txt -p illumina
╔══════════════════════════════════════╗
║     Synthesis Simulation Results     ║
╠══════════════════════════════════════╣
║ Profile:                    illumina ║
║ Coverage:                          1×║
║ Copies:              1000 per strand ║
║ Input:                         4 strands ║
║ Output:                          4 reads ║
║ Error rate:                  0.0000% ║
║ Read:                 75.0% of strands ║
╚══════════════════════════════════════╝

$ nucle decode small_text.dna -o recovered.txt -s 96
✓ Decoded small_text.dna → recovered.txt (96 bytes)
```

`encode`/`decode` above prove the codec-only roundtrip. `simulate` separately
reports a deterministic sample from the selected channel; it does not write a
noisy `.dna` file for the following `decode` command. The `.dna` file holds the
file's SHA-256 and a checksum for every strand, so `decode` puts one wrong base
in a strand right, names strands that are missing, damaged or from another
file, and exits with an error when it cannot give back the file that was
encoded. Use `nucle benchmark`
(shown above) or `nucle pipeline` for an actual noise → ECC → recovery result.

### Realistic Sequencing: 10× Coverage with Consensus

Real sequencing runs at 10–50× coverage — you sequence the pool many times and consensus-vote across copies. This is the realistic scenario:

```
$ nucle simulate docs/examples/fixtures/small_text.txt -p illumina -c 10
╔══════════════════════════════════════╗
║     Synthesis Simulation Results     ║
╠══════════════════════════════════════╣
║ Profile:                    illumina ║
║ Coverage:                         10×║
║ Copies:              1000 per strand ║
║ Input:                         4 strands ║
║ Output:                         42 reads ║
║ Error rate:                  0.1470% ║
║ Read:                100.0% of strands ║
╚══════════════════════════════════════╝
```

**Ten reads per strand is an average. About one strand in a hundred of a pool from Twist gets none, and Reed-Solomon parity rebuilds those; the vote removes the errors of single reads, but not the ones a molecule was made with. `--copies` says how many molecules of each strand are taken from the tube (1,000 unless given); at 10 copies more strands are lost, at any depth.**

### Real Nanopore Reads

The simulator is not the only test. `nucle_ecc` is also scored on real
instrument noise: Microsoft's [Clustered Nanopore Reads dataset](https://github.com/microsoft/clustered-nanopore-reads-dataset)
(Srinivasavaradhan et al., ISIT 2021), 10,000 Twist-synthesized 110 nt strands
and 269,709 Oxford Nanopore MinION reads of them. On the first 2,000 clusters
(54,601 reads, 5.77% raw per-base error):

| Decoder | Strands recovered exactly | Residual per-base error |
|---|---:|---:|
| Partial-order vote | 84.3% | 0.213% |
| Vote + median polish, length unknown | 80.3% | 0.230% |
| Vote + length-aware median polish | **95.0%** | **0.093%** |
| Labels discarded: cluster the shuffled reads, then length-aware polish | **95.0%** | — |

Nearly every strand the vote got wrong was a homopolymer called one base short
or long, or a few junk bases on one end, errors most reads of that strand share.
The length-aware polisher fixes them because every codec here writes a known,
fixed strand length. The last row throws the dataset's cluster labels away,
pools and shuffles all 54,601 reads, and decodes from the reads alone:
clustering is 100% pure and recovers one strand fewer than decoding with the
true labels. On all 9,984 strands that have reads, the length-aware polish
gets 94.48% exact, where v0.1.98 got 94.10%, and 94.35% with the labels
discarded. With 41 or more reads it gets 98.5%. On the same reads BBS gets
95.96%, a clear lead, and ACOR 94.33%, which is level. CPL gets 94.88% from at
most 32 reads per strand, marginally more than ours
([how they compare](#against-other-decoders)). `dna_read` knows each strand's
length from the codec and the file's size, so it gets the improvement with no
configuration.

The strands of this set are not independent. All 10,000 are windows of one
cyclic sequence of 262,144 bases, 26 bases apart on average, and a quarter of
that cycle determines the rest. A decoder that shares data between strands
could read parts of one from its neighbours; none of those named here does.

A 50-cluster sample of the dataset ships with the tests
(`nucle_ecc/tests/fixtures/cnr/`, MIT-licensed). To score the full set:

```bash
nucle reads Centers.txt Clusters.txt --blind
```

A NucleScript program can do the same, and stop if the reads fall short:

```nuclescript
decode reads "Clusters.txt" against "Centers.txt" {
    blind,
    expect recovery > 90%
}
```

`decode reads` scores with the same functions as `nucle reads`, so the two
report the same numbers. On the shipped 50-cluster sample
([docs/examples/real_reads.nsl](docs/examples/real_reads.nsl)) both give 46
of 50 strands exact with the labels, 0.164% error left, and 46 of 50 with
the labels discarded (52 clusters, 100% pure). It also takes unlabelled
FASTQ or FASTA reads, as a sequencer writes them, and decodes those blind.

### Real Illumina Reads

The second real test is Illumina: the high- and low-fidelity oligo pools of
Gimpel et al. 2026 (ENA ERP173549), 11,293 strands of 129 nt with up to 30
reads each, about 300,000 reads per pool. These two runs are the easiest of
the study's ten, with about 1,000 copies of every strand. With 2 copies the
high-fidelity pool gives back 96.12% of the strands that have a read, 83.51%
of all of them; with 5 copies the low-fidelity pool gives back 80.30% and
69.94%.

| Decoder | High fidelity (0.16% raw error) | Low fidelity (1.70%) |
|---|---:|---:|
| Partial-order vote | 99.74% | 95.41% |
| Vote + length-aware median polish | **99.76%** | **96.81%** |
| Labels discarded, nanopore merge threshold (0.15) | 93.93% | 92.16% |
| Labels discarded, threshold fitted to the reads | **99.71%** | **95.79%** |

Blind decoding at the threshold tuned for MinION reads lost five points here.
The misses were near-identical strands, mostly tandem repeats a few bases
apart, merged into one cluster: 15% edit distance is room for nanopore noise
but joins distinct strands when the reads are 99.8% accurate. Clustering now
measures the noise first, from the distance between each sampled read and its
nearest look-alike, and sets the threshold from that: 0.03 for the clean pool,
0.05 for the noisy one, 0.15 for MinION. Blind decoding now comes within
0.05 points of the true labels on the clean pool and one point on the noisy
one. The pools'
reference sequences are GPL-3.0, so no sample ships with the tests; the
dataset and how the reads were prepared are described in
[docs/architecture.md](docs/architecture.md#measured-on-real-illumina-reads).

A NucleScript program gets the same numbers.
`scripts/erp173549/prepare.py` downloads the reads from ENA and prepares
both pools, and `scripts/erp173549/decode.nsl` decodes them with `decode
reads`: 99.74% and 96.99% of strands exact with the labels, 99.73% and
95.77% without. The table above was made in November with an earlier
consensus, from reads prepared differently.

### Against Other Decoders

[docs/benchmark.md](docs/benchmark.md) scores the length-aware decoder on 43
pools of six public datasets, 44.5 million reads, next to published decoders
built from their authors' code. BBS ran on all 43 pools, CPL and ACOR on 15 of
them. Strands recovered exactly, in % of those with a read, all reads used:

| Pool | NucleOS | BBS | CPL | ACOR |
|---|---:|---:|---:|---:|
| GenScript pool aged 7 days, Illumina | **96.21** | 95.15 | 93.92 | 94.20 |
| ERP173549, low fidelity, 5 copies per strand, Illumina | 80.30 | 78.81 | 79.85 | 76.69 |
| DNA-MGC+, PromethION R10.4.1, super-accurate calls | 99.10 | 98.91 | 98.89 | 98.88 |
| Clustered Nanopore Reads, MinION | 94.48 | **95.96** | 94.88 | 94.33 |
| DNAformer, MinION R9.4.1 | 98.32 | **98.90** | 98.43 | 98.75 |
| LCRC, MinION, fast calls | 71.65 | **75.13** | 70.59 | 72.91 |

All get the same reads, except that CPL uses at most 32 per strand, drawn at
random. Bold means a lead on each of the others that a 99.9% interval over the
strands confirms. With some 400 comparisons on the page, a 95% interval would
show about 20 differences that are chance.

With all reads NucleOS leads BBS on 21 of the 43 pools and BBS leads on 7; for
the other 15 the difference is too small to tell. 18 of the 21 are the ageing
series, which is 20 of the 43 pools. NucleOS leads where synthesis left many
deletions. On all ten GenScript pools of the ageing series, whose reads lack
1.6 to 2.0 bases in 100, it recovers 0.47 to 1.06 points more than BBS with
all reads and 6.76 to 10.67 points more at three reads per strand. BBS is the
better decoder on noisy nanopore reads: at three reads per strand it recovers
9.25 points more on DNAformer's. With only one read per strand it leads on 20
pools and trails on none. Trellis BMA, slow enough that it ran on 1,000
strands only, recovers 70.6% of them where NucleOS recovers 94.5%.

The consensus was worked out with some of these datasets at hand: of the rows
above, Clustered Nanopore Reads, ERP173549, DNA-MGC+ and LCRC. The ageing
series (the GenScript row) and DNAformer were not used. The data are fetched
by checksum, and `python scripts/benchmark/run.py` scores everything again.

### Full Stack: Store with ECC + CRISPR

```
$ nucle store docs/examples/fixtures/small_text.txt -r 4
✓ Stored 'docs/examples/fixtures/small_text.txt' (96 bytes → 4 data + 4 parity = 8 strands,
  2.00× redundancy, primer=P0000, version=1)

╔══════════════════════════════════════╗
║         NucleOS Pool Status          ║
╠══════════════════════════════════════╣
║ Files:               1               ║
║ Total strands:       8               ║
║ Data strands:        4               ║
║ Parity strands:      4               ║
║ Nucleotides:      1624               ║
║ Avg strand len:    203 nt            ║
║ Redundancy:      2.00×              ║
║ Encrypted:          no               ║
╟──────────────────────────────────────╢
║ Files:                               ║
║   docs/examples/fixtures/small_text.txt (ID: archive-495f, 96 B, 4d+4p strands, 2.0×)║
╚══════════════════════════════════════╝
```

---

## NucleScript — Declarative DNA Operations Language

> [!NOTE]
> **Official Language & Preset Ecosystem:** Visit the [**Nuclescript Organization**](https://github.com/Nuclescript) — official packages live in the [**Packages Registry**](https://github.com/orgs/Nuclescript/packages), and the interactive web playground is [**live in your browser**](https://nuclescript.github.io/playground/) or published standalone at [**Nuclescript/playground**](https://github.com/Nuclescript/playground).

NucleScript is a domain-specific programming language for DNA storage
operations. NucleScript source files use the `.nsl` extension. A program
describes pools, storage operations, retrieval queries, simulations, and
pipelines; the compiler validates syntax, pool schemas, and hardcoded DNA strand
constraints before lowering operations to NucleOS VFS calls.

The language is at version **1.0**, versioned apart from the 0.x Rust
crates: every 1.x release accepts and runs what 1.0 does, and a frozen
copy of the 1.0 example programs checks that in CI. What 1.x may still
change is in [docs/stability.md](docs/stability.md). How it compares with
the languages for designing DNA (Cello, Eugene, GSL), lab systems such as
Puddle, and DNA-storage toolkits such as Chamaeleo and DNA-Storalator, what
it adds and where it falls short, is in
[docs/related-work.md](docs/related-work.md).

```nuclescript
pool archive: DnaPool {
    codec: Ternary,
    redundancy: 3x,
    profile: Illumina
}

store "sample_a.txt" into archive {
    redundancy: 4x,
    tag: ["docs", "demo", "nuclescript"]
}
```

Run it with:

```bash
$ nucle run docs/examples/store.nsl
NucleScript diagnostics:
8:1: warning [E-STORE-SYNTHESIS-WITHOUT-SIMULATE]: store 'sample_a.txt' puts the file's strands into the pool, in software. On hardware that is DNA synthesis (`nucle hardware export` writes the order). `simulate store` tries the file at the pool's error rate and keeps nothing

✓ store into archive: Stored 'archive/sample_a.txt' (30 bytes → 2 data + 4 parity = 6 strands, 3.00× redundancy, primer=P0000, version=1)

╔══════════════════════════════════════╗
║         NucleOS Pool Status          ║
╠══════════════════════════════════════╣
║ Files:               1               ║
║ Total strands:       6               ║
║ Data strands:        2               ║
║ Parity strands:      4               ║
║ Nucleotides:      1220               ║
║ Avg strand len:    203 nt            ║
║ Redundancy:      3.00×              ║
║ Encrypted:          no               ║
╟──────────────────────────────────────╢
║ Files:                               ║
║   archive/sample_a.txt (ID: archive-38d0, 30 B, 2d+4p strands, 3.0×)
╚══════════════════════════════════════╝
...
The pools of this run were in memory only, and the 1 file(s) in them are gone. `nucle --pool-dir DIR run docs/examples/store.nsl` keeps them.
```

NucleScript pipeline programs can also verify a full roundtrip:

```bash
$ nucle run docs/examples/pipeline_backup.nsl
✓ store into archive: Stored 'archive/sample_a.txt' (30 bytes → 2 data + 4 parity = 6 strands, 3.00× redundancy, primer=P0000, version=1)
✓ verify roundtrip: 'archive/sample_a.txt' recovered exactly
...
The pools of this run were in memory only, and the 1 file(s) in them are gone. `nucle --pool-dir DIR run docs/examples/pipeline_backup.nsl` keeps them.
```

Fountain is available through those same NucleScript store and pipeline paths,
not only through the lower-level storage CLI:

```bash
$ nucle run docs/examples/fountain_roundtrip.nsl
✓ store into fountain_archive: Stored 'fountain_archive/sample_a.txt' (30 bytes → 8 data + 4 parity = 12 strands, 1.50× redundancy, primer=P0000, version=1)
✓ store into fountain_archive: Stored 'fountain_archive/sample_b.txt' (30 bytes → 8 data + 4 parity = 12 strands, 1.50× redundancy, primer=P0001, version=1)
✓ verify roundtrip: 'fountain_archive/sample_b.txt' recovered exactly
...
The pools of this run were in memory only, and the 2 file(s) in them are gone. `nucle --pool-dir DIR run docs/examples/fountain_roundtrip.nsl` keeps them.
```

Each write records `dna-fountain` and its exact `FountainConfig`, so the read
uses the parameters that produced that representation. `verify roundtrip`
proves an exact software encode/store/read/decode result for the intact stored
set; it is not a guarantee against every possible strand-loss pattern. A stored
Fountain file decodes with any two of its droplets lost, without help from
parity: `store` checks the droplets' equations and adds more until that holds.
Outer Reed–Solomon parity always corrects `2*errors + erasures <= parity_count`
strands of a stripe. Strands that are wrong throughout, each in its own way,
are mostly corrected up to one less than the parity. Droplets beyond those a
file needs are checks on the others, so in files up to 170 KB the decoder finds
wrong ones by itself, without parity. What that misses is tried by leaving
droplets out. The file comes back if the ones that are right have full rank and
one of these ways finds them. No decoder can recover a rank-deficient set.

DNA-native `Sequence` literals are also part of the language and are validated at
compile time:

```nuclescript
seq primer_p0: Sequence = "ATCGATCGGCTAGCTA"
let primer_p1 = seq"ATCGATCG-GCTAGCTA"
```

NucleScript also tracks probabilistic pool types through simulation and
consensus recovery. `Pool<P, E>` carries the hardware profile or recovery state
plus an optional compiler-checked error budget:

```nuclescript
pool archive: DnaPool {
    codec: Ternary,
    redundancy: 3x,
    profile: Illumina
}

let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
```

`consensus_vote` (and `protect`) are NucleScript's two built-in functions —
ordinary `FunctionTable` entries resolved through the exact same lookup a
call to your own `fn` goes through (arity checking, effect propagation,
"did you mean X?" suggestions), not a separate hardcoded case per
built-in. See [docs/stdlib.md](docs/stdlib.md) for both signatures.

Each pool is its own namespace, and a pool can state where its DNA is kept.
A store can then demand a retention period, checked when it runs against the
strands actually written and published decay kinetics for that medium and
temperature:

```nuclescript
pool shelf: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist, storage: bone at 25C }
pool capsule: DnaPool { codec: YinYang, redundancy: 3x, profile: Twist, storage: encapsulated at -20C }

fn archive_for(target: File) returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store target into shelf { retain: 10000y }
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => (store target into capsule { retain: 10000y })?
    }
}
```

```
✗ retain 10000y: 'shelf/patient_records_2026.csv' is readable for only ~119 years in bone at 25C, short of the required 10000y; store it with more redundancy or colder storage
✓ retain 10000y: 'capsule/patient_records_2026.csv' stays readable for ~71.6 billion years in encapsulated at -20C
```

An unmet requirement is an `Err` the program can handle, as above. The
capsule figure is the Arrhenius extrapolation taken at face value, far
outside anything measured. See
[`retention_policy.nsl`](docs/examples/retention_policy.nsl).

Effectful biological operations are explicit in the type system. Hardware-backed
synthesis and sequencing require `confirm hardware`; destructive operations
require `confirm physical_key`. The compiler lowers programs through a
bio-aware MIR, optimizes redundancy for the selected profile and coverage, and
can emit a no-hardware simulation plan:

```nuclescript
let strands: Pool<Twist, 0.03%> = synthesise archive via Twist confirm hardware
let reads: Pool<Illumina, 0.35%> = sequence strands via Illumina confirm hardware
delete "old_archive.bin" from archive confirm physical_key
```

`if`/`for` and comparison/boolean operators (`==`, `!=`, `<`, `>`, `<=`, `>=`,
`&&`, `||`, `!`) let a program branch on a pool's inferred error rate or repeat
an operation over a list of pool names, without hand-duplicating blocks. Both
are resolved entirely at **compile time** — the type checker evaluates the
condition once and keeps only the taken branch, and unrolls a `for` by
substitution — so the compiled plan itself never contains a branch or loop:

```nuclescript
let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina

if noisy > 0.1 {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
} else {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
}

for target in [archive] {
    store "sample_a.txt" into target { redundancy: 4x }
}
```

`Result<T, E>` and `?` make VFS failures genuinely catchable — the first
real runtime behavior in the language. Before this, `store`/`retrieve`/
`delete` either succeeded or aborted the entire program; there was no way
for a NucleScript program to observe, inspect, or recover from an
operation failure. `store`/`delete` can now also appear in *expression*
position, producing a `Result<T, Str>` a `?` can unwrap or propagate to
the enclosing function's own `Result` return type:

```nuclescript
pool primary: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool backup: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }

fn archive_with_fallback() returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
    let saved: DnaFile = attempt?
}
```

This is the one place NucleScript's execution model stopped being "compile
a static plan, then replay it as-is": a `Result`-returning function's body
now actually executes, statement by statement, when called — everything
else in the language (including `if`/`for` above) still resolves entirely
at compile time. A bare statement-form `store`/`retrieve`/`delete` inside
a function body executes for real too (not just at the top level), and a
`File`/`Str`-typed parameter carries its real argument value at runtime —
`Ok(<expr>)`/`Err(<str-expression>)` construct a `Result` directly, and compose with
`match`/`?` (nested `match`, `?` applied straight to a `match`
expression, `Ok`/`Err` as match-arm bodies). See the ["Result / Error
Propagation"](docs/grammar.md) section of the grammar reference for the
full semantics and
[docs/examples/result_fallback_store.nsl](docs/examples/result_fallback_store.nsl)
for a complete, runnable example.

A function can be generic over `Pool<T>`'s profile — one function
instead of a hardcoded copy per `Illumina`/`Nanopore`/`Twist`/`IDT`:

```nuclescript
pool illumina_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool nanopore_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }

fn recover_from<P>(source: Pool<P>) returns Pool<Recovered> {
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered_a: Pool<Recovered> = recover_from(noisy_illumina)

let noisy_nanopore: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let recovered_b: Pool<Recovered> = recover_from(noisy_nanopore)
```

`recover_from` is type-checked once, treating `P` as an opaque
placeholder; each call site unifies `P` against its own argument's real
profile, with no runtime representation. A call that fixes `P` to a real
profile checks the body again with it, so a Nanopore-only warning inside a
generic function fires where the function is called with a Nanopore pool
(`in archive<P = Nanopore>, line 4: ...`) and stays quiet for Illumina. An explicit `name::<Illumina>(...)` type argument resolves the
one case inference alone can't: a type parameter that appears only inside
a `Fn(...)`-typed parameter's own signature, never as a directly
`Pool<P>`-shaped argument. See the ["Generics"](docs/grammar.md) section
of the grammar reference for the full semantics and
[docs/examples/generic_pool_recovery.nsl](docs/examples/generic_pool_recovery.nsl)/
[docs/examples/explicit_type_args_and_file_param.nsl](docs/examples/explicit_type_args_and_file_param.nsl)
for complete, runnable examples.

A caught `Result` can now be branched on directly with `match`, instead
of needing a second, independent function call from the caller:

```nuclescript
pool primary: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }
pool secondary: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }

fn archive_with_fallback() returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => (store "sample_b.txt" into secondary)?
    }
}
```

`Result` used to be the only sum type in the language, closed to exactly
two variants with a fixed `Ok`-then-`Err` arm order. NucleScript now also
has real user-defined enums, and `match` is one general engine that
handles both:

```nuclescript
enum RecoveryPlan {
    Retry,
    Fallback,
    GiveUp(Str),
}

let plan: RecoveryPlan = RecoveryPlan::Fallback

fn archive_with_plan(plan: RecoveryPlan) returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => match plan {
            Retry => (store "sample_a.txt" into primary)?,
            _ => (store "sample_b.txt" into secondary)?,
        }
    }
}
```

Arm order is now free (checked by variant name, not position), and
exhaustiveness is enforced — every declared variant needs an arm, or a
trailing wildcard `_` covers the rest. `Result`'s own `Ok`/`Err`
construction syntax and runtime representation stay untouched and
distinct from a user `enum`'s — the unification lives entirely at the
matching layer, not construction or storage. See the
["Enums"/"Pattern Matching"](docs/grammar.md) sections of the grammar
reference for the full semantics, including scalar literals and bound
`Str` values in constructors and match arms, and
[docs/examples/match_result_fallback.nsl](docs/examples/match_result_fallback.nsl)/
[docs/examples/recovery_plan.nsl](docs/examples/recovery_plan.nsl) for
complete, runnable examples.

Functions can now be anonymous, bound to a variable, and passed as
arguments — real closures, with real lexical capture:

```nuclescript
fn retry_once(attempt_fn: Fn() -> Result<DnaFile, Str>) returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = attempt_fn()
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => attempt_fn()?
    }
}
```

Capture is by snapshot, and that's simply correct here, not a design
compromise: every `let` binding in NucleScript is single-assignment, so
there's no "later mutation" a by-value/by-reference distinction could
ever observe. Closures can now be generic (`fn<T>(...)`, when nested
inside an already-generic enclosing scope) and self-recursive (a
`let`-bound closure can call itself by its own bound name), and `nucle
plan`/`nucle explain` now narrate through a `let`-bound closure's own
call. See the ["Closures"](docs/grammar.md) section of the grammar
reference for the full semantics (including the honest limits still
standing: no mutual recursion between two independently-`let`-bound
closures) and
[docs/examples/closure_retry.nsl](docs/examples/closure_retry.nsl) for a
complete, runnable example.

A `Fn(...)`-typed parameter can now declare the effect ceiling its call
is trusted to have, closing the one real gap closures left open: calling
a parameter (as opposed to a `let`-bound closure) couldn't have its
effect analyzed at all before, since the concrete closure a caller
passes isn't knowable until runtime — silently treated as `Pure` even if
it turned out to be genuinely destructive. Unannotated parameters are
covered at the call site too: a call carries the real effect of the
closure it passes, and `nucle plan` narrates that closure's operations
wherever the function calls its parameter.

```nuclescript
fn archive_with_cleanup_policy(cleanup: Fn() -> Void confirm physical_key) returns Void {
    let x: Void = cleanup()
}
```

No annotation (every `Fn(...)` type written before this, and any written
without one going forward) means exactly the pre-existing behavior —
this is purely additive, opt-in syntax. Soundness comes from checking
every concrete closure at the point it's bound into an annotated slot
(an argument, or a `let`), not at the parameter's own call site — which
is what makes trusting the declared ceiling there sound, including
through a captured outer parameter or a parameter forwarded straight
through to another compatibly-annotated one. Every kind of effect the
closure may have must fit, so one that both stores and deletes fits
neither ceiling. Besides `confirm hardware` (synthesis and sequencing) and
`confirm physical_key` (deletion), `confirm synthesis` and `confirm
sequencing` allow one of the two hardware effects each. See the
["Effect-Annotated Function Types"](docs/grammar.md) section of the
grammar reference for the full semantics and
[docs/examples/effect_annotated_closure.nsl](docs/examples/effect_annotated_closure.nsl)
for a complete, runnable example.

For ecosystem growth, the compiler also exposes stable integration surfaces:
built-in preset imports, a serializable playground analysis API, and hardware
bridge request extraction for effectful plans.

```nuclescript
import {
    medical_archive,
    reliable_store as store_recipe,
    illumina_recovery
} from "nuclescript/presets"
```

Five official packages ship with this repository and are published to the
[Nuclescript org's package registry](https://github.com/orgs/Nuclescript/packages),
each versioned independently from NucleOS releases:

| Package | Import source | Purpose |
|---|---|---|
| `@nuclescript/presets` | `nuclescript/presets` | Baseline archive pool schemas, a reliable-store pipeline, and an `archive_with_guarantee` function |
| `@nuclescript/profiles` | `nuclescript/profiles` | Illumina/Nanopore/Twist/IDT pool presets at optimizer-recommended redundancy, plus per-profile simulate functions |
| `@nuclescript/benchmarks` | `nuclescript/benchmarks` | Pool schemas and pipelines matching the `docs/examples/fixtures/` workload set |
| `@nuclescript/recovery` | `nuclescript/recovery` | Consensus/recovery pool bindings and a `recover_with_consensus` function |
| `@nuclescript/std` | `nuclescript/std` | The standard library, written in NucleScript: `clear`, `each_file` and `prune`, generic over the pool's profile and looping over the files a pool holds |

Each package's manifest, source, README, and changelog live under
`packages/nuclescript-<name>/`, with a registry index at
`packages/registry.json` — the CLI resolves packages by reading that file
directly, so adding an entry there is what makes a new package discoverable.
List or inspect bundled packages with:

```bash
nucle packages                          # quick listing of the bundled presets package
nucle package list                      # full registry.json index
nucle package inspect "@nuclescript/profiles"
```

Install and verify packages by name (resolved against `packages/registry.json`,
not a filesystem path):

```bash
nucle package install "@nuclescript/presets"
nucle package lock                      # write/update nucle.lock with manifest + source checksums
nucle package verify "@nuclescript/presets"   # checks manifest shape + checksum against nucle.lock
```

Current NucleScript result summary:

| Program | Payload | Data strands | Parity strands | Total strands | Nucleotides | Avg strand | Redundancy | Result |
|---------|--------:|-------------:|---------------:|--------------:|------------:|-----------:|-----------:|--------|
| `docs/examples/store.nsl` | 30 B | 2 | 4 | 6 | 1220 nt | 203 nt | 3.00× | Stored via VFS |
| `docs/examples/pipeline_backup.nsl` | 30 B | 2 | 4 | 6 | 1220 nt | 203 nt | 3.00× | Exact roundtrip |
| `docs/examples/fountain_roundtrip.nsl` | 30 B ×2 | 16 | 8 | 24 | 3264 nt | 136 nt | 1.50× | Direct Fountain store plus Fountain pipeline with exact roundtrip verification; recovery beyond the outer RS bound remains rank-dependent |
| `docs/examples/sequence_literals.nsl` | — | — | — | — | — | — | — | Compile-time DNA validation |
| `docs/examples/probabilistic_recovery.nsl` | - | - | - | - | - | - | - | Compile-time error-budget propagation |
| `docs/examples/effect_confirmations.nsl` | - | - | - | - | - | - | - | Effect confirmation and planning |
| `docs/examples/preset_imports.nsl` | - | - | - | - | - | - | - | Preset imports expanded into real pool and recovery declarations |
| `docs/examples/control_flow.nsl` | 30 B | 2 | 4 | 6 | 1220 nt | 203 nt | 3.00× | Compile-time `if`/`for` desugaring, then stored via VFS |
| `docs/examples/result_fallback_store.nsl` | 30 B ×2 | 4 | 8 | 12 | 2440 nt | 203 nt | 3.00× | `Result<T, E>`/`?`: a real VFS failure caught inside a function instead of aborting the run; `Ok(...)`/`Err(...)` constructors |
| `docs/examples/generic_pool_recovery.nsl` | - | - | - | - | - | - | - | Generics: `fn recover_from<P>(...)` called with both `Pool<Illumina>` and `Pool<Nanopore>`, an explicit `::<Illumina>()` type argument, and a generic closure nested inside a generic function |
| `docs/examples/match_result_fallback.nsl` | 30 B ×4 | 8 | 16 | 24 | 4880 nt | 203 nt | 3.00× | Pattern matching: `match`'s `Ok` arm stores directly, its `Err` arm's fallback store lands on the second call; nested `match` and `?` on a `match` expression |
| `docs/examples/closure_retry.nsl` | 30 B ×3 + 39 B | 8 | 16 | 24 | 4880 nt | 203 nt | 3.00× | Closures: a higher-order `retry_once` genuinely calls its closure argument twice on a caught failure; a captured-binding closure's fallback lands; a self-recursive closure retries into a different fallback target and terminates |
| `docs/examples/explicit_type_args_and_file_param.nsl` | 30 B ×2 | 4 | 8 | 12 | 2440 nt | 203 nt | 3.00× | `recover_generically::<Illumina>(...)` resolves a type parameter inference alone can't, and a `File`-typed parameter's real filename flows into a statement-form `store` |
| `docs/examples/recovery_plan.nsl` | 30 B ×2 | 4 | 8 | 12 | 2440 nt | 203 nt | 3.00× | A user-defined `enum RecoveryPlan`, a nested match (a user-enum match inside a `Result` match's `Err` arm), and exhaustiveness via a trailing wildcard `_` |
| `docs/examples/effect_annotated_closure.nsl` | - | - | - | - | - | - | - | Effect-annotated `Fn(...) -> Void confirm physical_key`: a confirmed destructive closure passed through two layers of function calls actually stores then deletes `sample_a.txt` for real, and `nucle doc` correctly reports `Destructive (confirmed)` instead of the previous, silently wrong `Pure` |

Compiler diagnostics are surfaced before execution. For example,
`docs/examples/critical_redundancy_warning.nsl` warns when critical data uses
only `1x` redundancy.

`nucle check` runs lex → parse → typecheck without touching hardware or
executing anything — the fast path for CI or an editor integration. Every
diagnostic carries a real `file:line:column` (threaded from the lexer's
token positions through the parser's AST and into the type checker), a
stable error code, and a rustc-style source snippet — not just a message
with no source location to jump to. See [docs/errors.md](docs/errors.md)
for the full list of codes:

```bash
$ nucle check docs/examples/failures/missing_confirmation.nsl
docs/examples/failures/missing_confirmation.nsl:11:1: error [E-DELETE-UNCONFIRMED]: delete 'old_archive.bin' from 'archive' has Destructive effect and requires explicit physical key confirmation
   |
11 | delete "old_archive.bin" from archive
   | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
```

`nucle explain` goes further, turning MIR optimizer notes and the program's
full effect summary (including effects propagated through function calls —
calling a function that deletes something isn't automatically safe just
because it's wrapped in a function) into plain-language explanations. See
[docs/effects.md](docs/effects.md) for the full effect model.

These promises are checked by running programs, not only by reading them.
While a program runs, the interpreter records every store and delete with
the declaration that caused it, holds each closure to the ceilings of the
slots it was bound into, and checks every bound, passed and returned value
against its declared type. `nucle_lang/tests/soundness.rs` runs the shipped
examples and 300 generated programs (functions, closures, higher-order
calls with and without ceilings, closures returned from functions,
generics, recursion, `Result` and `match`, enums, a closure carried in an
enum, a function imported from a package, `test` blocks, loops over lists
and over a pool's files, pipelines)
under that monitor. It has found eight defects: `nucle explain` called pipelines Pure,
missed closures bound inside a function, a delete could pass a `confirm
hardware` ceiling and a store a `confirm physical_key` one, a `Void`
function returned its last binding, a closure returned from a function
counted as Pure and so fit any ceiling, a closure under a second name was
missing at run time, and a function could pass a parameter without a
ceiling into one. Thirteen more were in what neither generator wrote:
operations inside expressions, names used twice, two enums of one name, and
names bound in an `if` or a loop. A `delete` written as a call's argument
needed no confirmation and was called Pure, a `Void` parameter took a closure
nothing had checked, a function answered for a closure of the same name, a run
passed over a `let` the checker went by, a loop's item was looked up where
another loop had its name, and a closure taken out of an enum was believed to
have the ceiling another enum of that name gives. The generators write such
programs now, and all twenty-one are fixed. A proof in
[proofs/NucleScriptCore.lean](proofs/NucleScriptCore.lean), checked by Lean
in CI, shows that the rules keep all four promises for a core of the
language: functions and closures that take and return the types the
core has, closures that call themselves, pools of a profile or generic over
it, `Result`s and enums that may hold closures under a ceiling, `?`, `match`,
and loops over a pool's files. Generic closures and a second enum of one name
are outside it. The proof covers runs that never end and functions that fail
on the way: at any point, every operation performed so far was confirmed,
reported and within its ceilings, and what a function returns is of the type
it is declared to return. An interpreter written in Lean shows that the list
of ways a run of the core can fail is complete. Writing the
rules found that a closure handed to a
parameter was dropped from the effect report, so a delete passed that way
was called Pure and ran under `confirm hardware`. A checker Lean can run,
proved to follow the rules, is compared with the Rust checker on generated
programs in CI; the comparison found four places where the Rust type
checker had drifted from the rules, one of them unsound (a closure bound
by `let` that called its argument fit a ceiling), and writing the rules
for generic pools found a fifth (a `let` annotated with a type parameter
made every call to its function fail), all now fixed.
A run holds every operation and value to the same rules, so a mistake of the
checker ends the run before it touches a file.
[docs/soundness.md](docs/soundness.md) states the rules, what the proof
covers, and what neither the proof nor the testing establishes:

```bash
$ nucle explain docs/examples/critical_redundancy_warning.nsl
--- Execution & Safety Explanation ---

### Optimization Decisions:
- optimiser raised redundancy for 'sample_a.txt' from 1x to 4x under Illumina. That is the least parity a store into such a pool gets, and not always enough: `nucle parity` plans it for a file and its reads.

### Safety & Confirmation Summary:
- pool 'archive' (Pure): Pure effect. [SAFE (Pure)]
- store 'sample_a.txt' (Synthesis): Synthesis effect. [NO CONFIRMATION NEEDED]
```

### Editor Support

A VS Code extension lives at
[`editors/vscode/nuclescript/`](editors/vscode/nuclescript/) — syntax
highlighting for `.nsl` files (keywords, types, profile/codec constants,
strings, and the `3x`/`99.5%`/date/size-in-bytes number forms `lexer.rs`
actually recognizes), derived directly from the real grammar so it can't
highlight a token the compiler would reject. A snapshot test (`npm test`
inside that directory) tokenizes every file in `docs/examples/` and diffs
against committed snapshots, so a compiler keyword change that isn't
mirrored in the grammar shows up as a CI-visible diff instead of silently
going stale.

The extension also spawns a real language server —
[`nucle_lsp`](nucle_lsp/) — over stdio, so `.nsl` files get live
diagnostics (the same errors/warnings and error codes `nucle check`
reports, as you type), hover (pool/function/strand/sequence/binding
signatures), go-to-definition, context-aware completion, find references,
safe prepare/rename, semantic tokens, and a document outline. `nucle_lsp` is a
thin protocol adapter over `nucle_lang::analyze` — it never duplicates
compiler logic, verified by an integration test that speaks the real
Content-Length-framed JSON-RPC protocol over an in-memory pipe and
cross-checks published diagnostics against `nucle check`'s own output for
the same source. Build it with `cargo build -p nucle_lsp --release`.
Beyond editing, the extension can format (`Format Document`/format on
save, via `nucle-cli fmt`) and actually run a program (`NucleScript: Run
File` — a ▷ button, `Ctrl+F5`/`Cmd+F5`, or the Explorer context menu —
via `nucle-cli run`, with output in an integrated terminal). Neither
needs a local Rust toolchain: `nucle-lsp` and `nucle-cli` are each
resolved on `PATH` first, then downloaded once from GitHub Releases and
cached (`src/serverDownload.ts`, `src/cliDownload.ts`) if not found —
installing the extension is enough to write, check, format, and run a
`.nsl` file. Native Test Explorer integration discovers top-level
`test "..." { ... }` blocks, runs them through `nucle test --json`, maps
failures back to source, supports cancellation, and saves dirty files
before execution.

The extension is [**published on the VS Code
Marketplace**](https://marketplace.visualstudio.com/items?itemName=nuclescript.nuclescript)
— icon, changelog, license, a
`.github/workflows/release-vscode-extension.yml` that builds `nucle-lsp`
for Windows/Linux/macOS (x64 + arm64) and attaches them to a GitHub
Release, and an in-extension downloader so a marketplace install works
without a local Rust toolchain. See the extension's own
[CONTRIBUTING.md](editors/vscode/nuclescript/CONTRIBUTING.md#publishing-an-update-to-the-marketplace)
for how to ship an update.

### Playground

**🧪 [Try it live in your browser](https://nuclescript.github.io/playground/)**
— no install, no download. `nucle_wasm` compiles the same compiler/codec/ECC
engine to WebAssembly and runs it entirely client-side; a GitHub Actions
workflow (`Nuclescript/playground`'s `.github/workflows/pages.yml`) rebuilds
and redeploys it on every push, so it's always current.

The playground has four tabs, each backed by the real engine (no
reimplemented math, no mocked data):

- **Write & Run** — the same `analyze_source` API `nucle check --json` uses
  internally. Paste a `.nsl` program, get diagnostics, simulation steps, and
  optimizer notes.
- **Benchmark Explorer** — pick a codec/profile, drag the redundancy slider,
  and density/GC%/cost/recovery-probability update live — computed by
  `nucle_codec::benchmark` plus a real Reed-Solomon-aware Monte-Carlo
  recovery estimate, not a lookup table.
- **Pipeline Visualizer** — encodes real input through the actual
  codec/ECC/noise engine and animates each strand through
  encode → synthesize/sequence (noise) → recover. Each strand is read 10
  times, voted to a consensus and then Reed-Solomon decoded, as `dna_read`
  does, and the result says how many strands the vote fixed and how many
  parity rebuilt. Failures are real ones, when redundancy/profile can't
  reconstruct the data.
- **Shelf Life** — pick a storage medium, temperature, parity and copies per
  sequence; the published Arrhenius kinetics behind `nucle shelf-life` give
  the strand half-life, how long the whole file stays readable, a
  recovery-versus-age curve, and a freezer/fridge/cellar/room comparison.

Prefer a native server over the browser build? `nucle_playground` is the
same four tabs as a self-contained `tiny_http` server:

```bash
cargo run -p nucle_playground
# open http://127.0.0.1:8080
```

It's also published standalone at
[**Nuclescript/playground**](https://github.com/Nuclescript/playground) — a
self-contained snapshot of this workspace (verified to build independently
from a fresh clone) for anyone who wants to run the playground without
cloning this repo directly. For zero setup at all (no `cargo`, no cloning),
grab a prebuilt binary from its
[**Releases**](https://github.com/Nuclescript/playground/releases) —
Linux/Windows/macOS builds with the frontend embedded, so downloading and
running the single file is enough.

---

## CLI Usage

Every command also accepts a global `--json` flag (e.g. `nucle --json pool`)
for machine-readable output. A command that fails prints JSON too, with
`"ok": false` and the reason, and exits with 1.

### Pool storage location

`nucle store`/`retrieve`/`migrate`/`search`/`pool`/`list`/`capacity`/`audit`/
`confirm-users`/`encrypt-pool`/`decrypt-pool`/`scan`/`agent` persist to a real
pool directory, so `nucle store` followed by a *separate* `nucle retrieve`
invocation genuinely works — not just within one process's own memory.
Resolved in priority order: an explicit `--pool-dir <path>` flag, then the
`NUCLEOS_POOL_DIR` environment variable, then a project-local `.nucleos/`
directory next to wherever the command runs (created on first use, like
`.git/` — already in this repo's own `.gitignore`). `nucle run` keeps its pools
only with `--pool-dir`. A save writes a new file,
flushes it to the disk and renames it over the old one, which is kept as
`state.json.previous`. The state holds its own checksum. If it is damaged, the
save before it is opened, with a warning that names what was lost with it. In
a test that killed 81 of 129 stores at random moments, every file reported as
stored was still there; a real power cut has not been tested. Commands that
change one pool take turns, and an output file is not replaced without
`--force`, but for `nucle decode -o`, which replaces it.

See [NucleOS operations](docs/nucleos-operations.md) for the complete durable
file, version, provider, and block-image lifecycle.

A global `--tenant <name>` flag (or `NUCLEOS_TENANT`) scopes any command to
that tenant's own, fully isolated pool — a `tenants/<name>/` subdirectory of
whatever the above resolves to, with its own independent `state.json`/
`audit.log`/`key.json`/`config.json`. Omit it and everything behaves exactly
as before tenancy existed. See the usage examples below and
`nucle tenants` to list which tenants already have data.

```bash
# Encode a file to DNA strands
nucle encode myfile.txt -o myfile.dna

# Decode DNA strands back to binary
nucle decode myfile.dna -o recovered.txt -s 1024

# Store a file with error correction (4 parity strands)
nucle store myfile.txt -r 4

# Select any end-to-end storage codec (ternary is the default)
nucle store myfile.txt -r 4 --codec yin-yang
# A file to be synthesized from the pool: strands that Twist and IDT take
nucle store myfile.txt -r 16 --codec yin-yang-screened
nucle migrate old.bin --codec yin-yang-screened
nucle store archive.bin -r 4 --codec fountain

# HEDGES: each read decodes on its own, insertions and deletions included
nucle store scans.tar -r 16 --codec hedges

# Plan the parity for the reads the file will get instead of guessing it:
# without --channel, store and migrate use 2 parity strands, sized for clean
# reads. With it, a codec that can't hold up gets a warning naming HEDGES.
nucle store scans.tar --codec hedges --channel array-lofi --coverage 3
nucle migrate scans.tar --channel nanopore --coverage 6

# Retrieve a stored file
nucle retrieve myfile.txt

# Inspect and retrieve immutable historical versions
nucle history myfile.txt
nucle retrieve myfile.txt --version 1

# Write the exact bytes to a file; an existing file needs --force
nucle retrieve scans.tar --output scans-restored.tar

# Rename the logical file and its complete version chain without rewriting DNA
nucle rename myfile.txt archive/myfile.txt

# Delete the current file and every historical version (explicit acknowledgement)
nucle delete archive/myfile.txt --confirm

# Migrate a stored file to new parameters (redundancy and/or codec)
nucle migrate myfile.txt -r 6
nucle migrate myfile.txt --codec fountain
nucle migrate myfile.txt --codec ternary

# Add more screened Fountain droplets as a new immutable version
nucle extend-fountain archive.bin --droplets 20

# Search for files
nucle search "name:readme type:txt"

# Pool statistics
nucle pool

# Store under a path-like name and list by prefix -- "docs/readme.txt" and
# "downloads/readme.txt" don't collide, since a relative source path keeps
# its directory prefix as part of the pool's own (still flat) namespace
nucle store docs/readme.txt
nucle list docs/

# Show the pool's capacity limit and current usage (omit both args to just report)
nucle capacity

# Set a capacity limit (in total nucleotides) -- writes past it are refused
# up front with a clear "pool capacity exceeded" error, before touching the
# codec/ECC pipeline; the limit persists and is enforced by later invocations
nucle capacity 1000000

# Clear the limit (unlimited growth, today's default behavior)
nucle capacity --unlimited

# Show the pool's audit log -- every store/retrieve/delete event, oldest
# first, including failed ones (e.g. a retrieve for a file that isn't there)
nucle audit

# Only the most recent 20 events
nucle audit --tail 20

# Simulate synthesis noise (Illumina profile)
nucle simulate myfile.txt -p illumina

# ...after 2,000 years in bone at 25 °C: broken molecules never reach the sequencer
nucle simulate myfile.txt -p illumina -c 20 --years 2000 --celsius 25 --medium bone

# Score decoding on real clustered sequencing reads (e.g. Microsoft's Clustered
# Nanopore Reads dataset); --blind also decodes after discarding the labels
nucle reads Centers.txt Clusters.txt --limit 2000 --blind

# How long an archive stays readable: Reed-Solomon stripe, copies per sequence,
# storage medium and temperature (or --stored <file> to use a pooled file's strands)
nucle shelf-life --medium encapsulated --celsius 4 --data 100 --parity 20 --copies 10
nucle shelf-life --medium silica --celsius 4

# What a file costs to write and read in DNA, its density and its mass, from the
# strands the codec and parity really produce (prices are overridable assumptions)
nucle cost myfile.txt -c ternary -r 2 --synthesis-usd-per-nt 0.0001

# ...with the carbon of writing it (synthesis reagents and light, bottom-up), reading it on a
# MiSeq and keeping it, written enzymatically
nucle cost myfile.txt --sequencer miseq --chemistry enzymatic

# How much Reed-Solomon parity a file needs to come back through a channel: its
# strands go through the simulated reads and decoder, and the plan keeps the
# chance of losing the file under --max-failure (0.1% by default). A Fountain file
# has no use of parity once a droplet is lost, so for `-c fountain` whole files
# are counted, with more droplets if some do not come back
nucle parity myfile.txt -c hedges -p array-lofi --coverage 3

# Export the pool as FASTA with self-describing header strands first, then recover
# the file table from any read dump with no pool or state.json at hand
nucle bootstrap export archive.fasta          # --all-versions adds older versions
nucle bootstrap inspect archive.fasta
# Or rebuild the files themselves from a sequencer's reads: any codec, reads in
# either direction, adapters left on
nucle restore reads.fastq --out restored

# Benchmark all codecs in isolation (density, GC, homopolymers, recovery probability, cost)
nucle bench --profile nanopore

# Full-pipeline benchmark against standard fixtures (write → simulate → read)
nucle benchmark -p illumina

# Stress test: sweep all codecs across data distributions
nucle stress -s 256

# Full-pipeline stress test: encode → noise → ECC → recover across N files
nucle pipeline -f 100 -s 1024 -p illumina -c 10

# Run a NucleScript source file; its pools are gone when it ends...
nucle run docs/examples/store.nsl
# ...unless it runs on a pool directory
nucle --pool-dir my-pool run docs/examples/store.nsl

# Compile-only validation: lex -> parse -> typecheck, no hardware, no execution
nucle check docs/examples/store.nsl
nucle check docs/examples/store.nsl --json

# Explain effect summary and optimizer decisions in plain language
nucle explain docs/examples/critical_redundancy_warning.nsl

# Format a NucleScript source file in its one canonical style (gofmt-style,
# zero configuration). Prints to stdout by default.
nucle fmt docs/examples/store.nsl
nucle fmt docs/examples/store.nsl --write     # rewrite the file in place
nucle fmt docs/examples/store.nsl --check     # exit non-zero if not already formatted (for CI)

# Run test { ... } blocks (assert reuses if's comparison/boolean operators,
# evaluated at compile time -- see docs/grammar.md#testing-test--assert)
nucle test docs/examples/archive_fn.nsl
nucle test docs/examples/archive_fn.nsl --json

# Generate Markdown docs from /// doc comments on pool/strand/seq/fn/pipeline
nucle doc docs/examples/archive_fn.nsl
nucle doc docs/examples/archive_fn.nsl --output archive_fn.md

# Scaffold a new NucleScript project (nucle check/run succeed against it unmodified)
nucle new my-project
cd my-project && nucle run main.nsl

# Show an optimized no-hardware NucleScript plan
nucle plan docs/examples/probabilistic_recovery.nsl

# List released NucleScript packages / inspect the full registry
nucle packages
nucle package list

# Install, lock, and verify packages by name against packages/registry.json
nucle package install "@nuclescript/presets"
nucle package lock
nucle package verify "@nuclescript/presets"

# Export a compiled program's synthesis/sequencing/destructive requests.
# Requires --confirm whenever the batch is cost-bearing or destructive. What the
# program asks for and the batch does not hold is named on stderr.
nucle hardware export docs/examples/effect_confirmations.nsl --confirm -o batch.json
nucle hardware export docs/examples/effect_confirmations.nsl --confirm --provider mock

# Inspect static adapter contracts without credentials or network access
nucle hardware capabilities
nucle --json hardware capabilities idt

# Multiple sources submit concurrently instead of one at a time
nucle hardware export a.nsl b.nsl c.nsl --confirm --provider mock-delayed --simulated-delay-ms 300

# Vendor submissions persist a non-secret resume token and return.
# Secrets come from environment variables named by the strict JSON config.
nucle hardware export archive.nsl --provider twist --config twist.json --job-file twist-job.jsonl --confirm
nucle hardware status twist-job.jsonl --config twist.json
# See docs/hardware-providers.md for all four vendor schemas and safety rules.
# No vendor publishes a request for ordering a pool, so nothing is sent to a
# real vendor's host unless the config says the format is confirmed.

# Or write the strands of the files a program leaves stored as an order
# sheet to upload by hand: FASTA or CSV for Twist, CSV for IDT's oPools
# template. Checked against the vendor's published limits; nothing is ordered.
nucle hardware order archive.nsl --vendor twist --out order.fasta
nucle hardware order archive.nsl --vendor idt --out order.csv
# A second order for the same tube: other primers, and a header of its own
nucle hardware order more.nsl --vendor twist --in-tube order.fasta --out more.fasta
# One primer pair on every oligo, so the whole pool amplifies in one PCR;
# scripts/pilot/README.md is a full pilot run built on it (not ordered).
nucle hardware order archive.nsl --vendor twist --flank ACGTCAGTGCATGACTGACT,TGCATCAGTCAGACTGCATG --out order.fasta

# Optionally restrict which OS users may pass --confirm for this pool's
# hardware exports -- an allowlist check on top of --confirm itself.
# Unconfigured (the default) means unrestricted, matching today's behavior.
nucle confirm-users                    # show the current allowlist
nucle confirm-users --add alice        # add a user
nucle confirm-users --remove alice     # remove a user

# Encrypt a pool's stored state at rest, protected by a passphrase --
# --pool-key (or NUCLEOS_POOL_PASSPHRASE) is required for both enabling
# it and for every later command against an encrypted pool
nucle --pool-key "correct horse battery staple" encrypt-pool
nucle --pool-key "correct horse battery staple" retrieve readme.txt
nucle --pool-key "correct horse battery staple" pool         # shows "Encrypted: yes"

# Decrypt it back to plaintext (needs the pool's current passphrase)
nucle --pool-key "correct horse battery staple" decrypt-pool

# Proactively scan for silent corruption, instead of only discovering it
# passively the next time something happens to retrieve a given file --
# attempts a real recovery of every file and reports which ones failed;
# exits non-zero if anything's corrupted, for scripting/CI
nucle scan
nucle scan docs/          # only files under a given prefix

# Serve this pool's current state as Prometheus metrics over HTTP --
# re-read fresh on every scrape at GET /metrics, so a real Prometheus
# server can track it over time. A small, separate exporter process; it
# never handles store/retrieve/etc. itself -- those still only ever run
# as direct CLI invocations against the same pool_dir. Runs until killed.
nucle serve                              # http://127.0.0.1:9898/metrics
nucle serve --port 9100 --bind 0.0.0.0   # a different port, exposed beyond localhost

# Scope any command to a named tenant's own, fully isolated pool -- a
# tenants/<name>/ subdirectory with its own independent state, never
# sharing storage with the base pool or any other tenant
nucle --tenant acme store readme.txt
nucle --tenant acme retrieve readme.txt
nucle --tenant globex list                 # says that globex has no pool yet; it never sees acme's files
nucle tenants                              # list every tenant with existing data

# Create and use a persistent simulated molecular block-device image
nucle block create dna.img --backend synthesis-array --block-size 256 --capacity-blocks 64
nucle block write dna.img 0 block.bin
nucle block read dna.img 0 --output recovered-block.bin
nucle block info dna.img

# Rewritable Nanopore images persist overwrite generation and read counters too
nucle block create rw.img --backend rewritable-nanopore --block-size 256 --capacity-blocks 64

# Environment and integrity diagnostics
nucle doctor

# A command in a sentence: all of it is understood and done, or nothing is
nucle agent "store readme.txt with 3x redundancy"
nucle agent "store the text 'Call the lab' as todo.txt"
nucle agent "retrieve readme.txt to copy.txt"
nucle agent "search for text files"
nucle agent "pool status"
```

---

## Test Coverage

| Crate | Tests | What's Tested |
|-------|------:|---------------|
| `nucle_codec` | 146 (+3 doctests) | Nucleotide types, constraints, ternary codec (incl. a regression test proving the fixed strand-index header roundtrips past its old 81-strand capacity, and a test confirming encoding fails loudly instead of silently corrupting once truly past the new, much larger capacity), screened/whitened Fountain roundtrip, continuation batches, full-rank loss recovery and legacy raw decode, yin-yang codec, byte↔4-base packing roundtrip, benchmarks incl. GC distribution and homopolymer violation counts, and the self-describing archive header (round trip, no homopolymers and GC within 30-70%, recovery from shuffled data strands behind primers among damaged copies, missing-sector and empty-archive cases, the documented whitening and CRC-16), and HEDGES (homopolymer-free round trip, single reads through a 1%/1%/1% indel channel, wrong decodes rejected, the majority payload winning when reads disagree, missing strands reported, the CRC-8 check value); HEDGES strands rebuilt exactly from noisy reads (other positions' decodes ignored, undecodable reads given up on); soft-decision decoding of a consensus finishing within a budget the plain search runs out of; a fixed copy of rand 0.8's seeded streams and float ranges, pinned by digests recorded while it matched rand 0.8 draw for draw, and Fountain encodings pinned to what existing archives hold, and Fountain files that decode with any one or two droplets lost (the rank check compared with removing every pair), ternary and Yin-Yang strands placed by their numbers with duplicates, gaps and disputed copies told apart, Yin-Yang's 65,536-strand limit refused before anything is encoded and its two-base last strand read, strand counts past 65,535 in the archive header with older headers byte for byte the same, header counts and sizes no file could have refused before anything is allocated, and the fast constraint check agreeing with the full one on 20,000 strands, and the length of every strand known from the codec and the file's size, and the headers of several orders in one tube read apart, and what a HEDGES search holds in memory and decodes noisy reads to, and wrong Fountain droplets told by the others, and the screened codecs, every strand within 40 to 60% GC and runs of 4 for five kinds of file |
| `nucle_synth` | 82 | Error models, noise engine, hardware profiles, encode→noise→decode e2e, the shared realistic synthesis/sequencing pairing (sequencer pools written by Twist, roughly half the doubled Nanopore rate), and Arrhenius storage decay checked against Allentoft et al.'s published temperature table and Coudy et al.'s 150 nt half-life, with binomial whole-file recovery, shelf-life bisection, and simulated molecule loss matching the analytic rate; plus the measured array-pool channels from ERP173549 (per-base rates of both pools, the transition share and G>T share of substitutions, the homopolymer deletion ratio, log-normal coverage spread, end-to-end profiles that add no second sequencing stage, and the recalibrated Illumina indels); and the cost, density and mass estimate (costs scale with nucleotides and coverage, density and mass follow from the encoding, an empty payload divides by nothing); silica kinetics reproducing Grass et al.'s four half-lives in a week at 70 °C, its 2,000-year equivalence at 9.4 °C, and the independent 25 °C and 10 °C readings; carbon from bases read (Illumina's per-gigabase figures) and bytes kept (Nguyen et al.'s terabyte-year); write-side carbon from one light-directed array run's reagents and light source spread over its designed nucleotides (acetonitrile and ethanol still nearly two thirds of it), or a given per-nucleotide figure; Cespi's procedural factor for a chemical with none, landing a median 1.21 times the published figure on eleven that have one, and its ethylenediamine, pyridine and imidazole figures; parity planning (the low-fidelity pool leaving a fifth of strands unread at 3 reads per strand, the smallest parity that meets a failure target, a wrong strand costing two parity and a missing one one, Wilson bounds on a clean decode trial, stripes cut as Reed-Solomon cuts them), and a pool simulated by its molecules held to numbers of real pools |
| `nucle_ecc` | 110 | Reed-Solomon (incl. combined error-and-erasure decoding with Gao's algorithm, blind single-strand correction, wrong strands corrected wherever they sit in the codeword at any parity, parity-reindexing regression, parity strands the data strands' length with four bases to a symbol), fountain erasure, repair pipeline, per-position observed error distribution, partial-order-alignment consensus (frame-shifting indels, boundary insertions outvoted by majority, fold-order-independence, realistic-noise fuzz crash safety), length-aware median polishing (forward/backward edit scores checked against brute-force realignment, homopolymer under-calls, junk tails, no-op on correct input), the real-read dataset loader and scorer, and real Oxford Nanopore MinION reads from the Clustered Nanopore Reads dataset (length-aware polishing must beat plain voting, and pipeline voting must infer the strand length on its own), read clustering (banded edit distance against the full distance, shuffled noisy clusters recovered without mixing strands, unrelated reads kept apart), and blind decoding of the real reads with their labels discarded; noise-fitted merge thresholds (tight for clean reads so near-identical strands stay apart, the MinION default for nanopore noise); erasure-layer Fountain droplets pinned to their seeds; reads parsed from FASTA (wrapped lines), FASTQ (a quality line starting with '@' still a quality line) and plain lines, with N calls skipped or refused, and unlabelled reads decoded to the references their clusters reproduce, each cluster polished to the reference length nearest its reads when the references come in several, and a parity of 256 or more refused, since a stripe has at most 255 parity strands, with the earlier Reed-Solomon code kept as a reference: the same parity for every stripe size and the same answer on random damage, parity for every byte of strands of unequal length, votes on several threads that do not depend on how many, the budgeted alignment equal to the full table, and reads without bases left out of the vote, and retries of a failed read bounded by the work they cost, with at least eight for a file of any size, and strands that are wrong throughout found up to one less than the parity, a failed read retried stripe by stripe, and whatever the retry before could read still read, over random damage to every codec; and the read benchmark (recovery over the strands with a read and over all strands, seeded caps that nest, counts that do not depend on the number of threads or on the other caps, strands streamed as whole files are read, another program's answers scored as our own are, 16-mers shared between strands, the shipped sample at 46 of 50) |
| `nucle_index` | 41 | Primers (incl. edit-distance-tolerant boundary matching under indel noise), CRISPR sim, vector index, metadata-similarity search; the primer library a seed makes, which pools rebuild on open, pinned |
| `nucle_durable` | 17 | Files written, flushed and renamed with the previous one kept, checksums inside JSON documents, the last good copy found when the current one is damaged or missing, and lock files between processes, and documents that another program has written anew |
| `nucle_vfs` | 295 (291 runnable, 4 ignored) | Pool, file, catalog, storage manifests, content-addressed archive IDs, rewrite/versioning, historical reads, complete-chain deletion, metadata-only complete-chain rename, Ternary/Fountain/Yin-Yang migration with per-version codec metadata and readable history, primer-tagged Fountain screening, persisted configuration, RS-backed arbitrary erasure recovery, versioned droplet extension, rejected empty input without pool mutation, automatically growing deterministic primer addressing (including reopen with a smaller capacity hint and no address consumption on a refused write), per-object recovery manifests, fixture/Illumina/Nanopore roundtrips, durable atomic persistence, namespace prefixes, optimistic concurrency and file locking, capacity limits, audit logging, confirm-user policy, encryption at rest, integrity scanning, tenancy, and Prometheus metrics, and the self-describing archive header built from the catalog and recovered from shuffled exported strands, and HEDGES files: stored, read, migrated to, and recovered through the measured low-fidelity channel with their parity written as HEDGES strands, and through Nanopore noise at three reads per strand, and parity planned from the channel bringing a HEDGES file back through low-fidelity reads at three per strand (no parity without noise, failure targets outside 0 to 1 refused), and a ternary file back through low-fidelity reads at six per strand, with pools saved before parity strands were shortened still reading them with one base per symbol; files rebuilt from simulated reads alone, with no pool directory (a HEDGES file through Illumina reads, two flanked files through Nanopore reads each found by its own primer pair, a ternary file listed but not rebuilt), and every file read back before it is stored, for every codec at parity 0, 2 and 8 over every size to 160 bytes, both sides of a full stripe and random sizes to 5,000 bytes, with files too large for a codec's strand numbers refused and forged header counts named by `restore`, and small files read back after losing every set of strands their parity covers, full-length ones included, and pools whose state is zeroed, truncated, half zeroed, changed by a character or missing opening from the save before, with what was lost named from the audit log, versions stored in the same second given separate archive ids, the audit log recording a change once it is saved, keys restored from their copy, and pools encrypted, decrypted or saved by an older release, and exports that hold the strands their header lists, in one order, and pools of every earlier format upgraded strand for strand, a pool whose state is gone told apart from an empty one, the primer pairs of lost files never given out again, and searches by size, date, tag and name, and files of every codec restored from reads that run either way, carry adapters, are cut or joined, under headers of this and of earlier releases, and HEDGES files of more than 65,536 strands, and the screened codecs through every storage test, and an encryption cut off between every two writes, and two archives read in one tube, and reads that carry no labels, and a pool read between a save and its entry in the log, and droplets planned for a Fountain file by counting files that come back, and kept when it is migrated, and 31 kinds of content (logs, tables, source code, text that repeats itself) read back in every codec, and a state written anew by other programs, also from noisy reads |
| `nucle_agent` | 45 | Tool defs, planner, executor, including natural-language `migrate` (redundancy/codec extraction with aliases for Ternary, Fountain, and Yin-Yang) and `help` (regression-guarded against a fixed bug where it silently ran `pool_status` instead), and natural-language migration to HEDGES, and sentences read word for word, 200,000 random ones among them |
| `nucle_lang` | 615 | Lexer/parser, biological and probabilistic pool checks including typed IDT, effects, compile-time control flow, canonical formatting, `test`/`assert`, doc generation, package/lockfile APIs, functions/generics/closures, `Result<T, E>`/`?`, enums and exhaustive pattern matching, effect-annotated function types, real Fountain direct-store/pipeline execution, and a deterministic corpus that drives checker/analyzer/formatter over more than 1,000 shipped-program mutations without panics. New soundness coverage validates whole-program forward and mutually-recursive signatures, ordinary binding/argument/return types, nested calls, Result/enum-producing call arity and generics, strict `protect(File, Recovery) -> DnaFile`, scalar `Ok`/computed `Err`/enum payloads/match arms, and real runtime execution of computed error messages. Pool-valued `match` arms recover at different coverages and join at the worse error rate, feed generic returns and conditions, and `test` blocks assert on top-level simulated pools without seeing each other's locals. Each pool is its own VFS namespace: one file stored into two pools stays two independent replicas, and `delete`/`retrieve` (statement or expression position) touch only the pool they name. Pool `storage:` conditions and store `retain:` requirements parse (including signed temperatures), are diagnosed without storage or with impossible values, pass or fail at run time against the written strands, surface as a catchable `Err`, and survive formatting and `nucle doc`. Imports splice real package declarations (with dependencies, aliases and import-line spans) so imported functions run against imported pools and recovery profiles; `for` loops pass string items as values and rebind their `let`s; closures returned from functions are callable; function bodies see top-level compile-time pools but not run-time values; named functions recurse to a base case, and runaway recursion of functions or closures stops at the call-depth limit. `codec: Hedges` pools and `using hedges` pipelines run and round-trip through the VFS. `storage: silica` pools check retention against those kinetics. A closure passed to a `Fn(...)` parameter, inline or `let`-bound, is narrated by `nucle plan` where the function calls it, and the call carries its real effect. Programs run under a monitor that checks the checker: the shipped examples and 300 generated programs run without an unconfirmed delete, an operation worse than `nucle explain` reported, a closure exceeding its ceiling or a value breaking its type, with the eight defects it found pinned (pipelines called Pure, closures bound inside a function missed, a delete through `confirm hardware`, a store through `confirm physical_key`, a `Void` function returning its last binding, a returned closure counted as Pure, a closure alias missing at run time, a parameter without a ceiling passed into one). A generic function or closure called with a concrete profile has its body checked again with it: a Nanopore-only warning fires at a Nanopore call and not an Illumina one, nests through a generic function calling another, and a recursive generic function is instantiated once. A `let` in a generic body annotated with the type parameter (`let held: Pool<P> = source`) takes each instance's profile; the second check used to compare it with the annotation as written and reject every call. `decode reads` parses with its options and refuses bad ones, is Pure, reports on the MinION sample the numbers `nucle reads` computes, stops the run (or the function it is in) when recovery falls short, decodes unlabelled FASTQ against FASTA references, and formats stably; a leading byte-order mark is not a token. An error in the branch an `if` does not take is reported as a warning, and that branch leaks no bindings. `confirm synthesis` and `confirm sequencing` ceilings each allow one hardware effect, and a call through a `confirm hardware` parameter counts as both, so it fits neither. A closure handed to a call through a parameter, or through a closure the checker cannot see into (an enum payload included), counts at that call: it was dropped, so a delete passed this way was reported Pure and ran under `confirm hardware`. A closure bound by `let` that calls its own argument fits no ceiling, as a literal that does already did not, and a call through a parameter held to a ceiling counts none of the closures passed to it, since what it holds cannot call them. `for f in files of pool` runs its body once per file the pool holds while the program runs (inside functions too, over a pool passed in), with a delete in the body still needing its confirmation and the loop's effect being its body's. A `Fn` parameter can be given a second name, which repeats its type, and a second name for a closure stands for exactly what that closure does; so can a parameter of enum type (`let again: Job = job`), which was reported undeclared. A closure can be stored in an enum: it is checked where the value is built (against the payload type's ceiling, if it names one) and the arm that takes it out can call it or pass it on, where it fits no ceiling unless the payload type declared one. `consensus_vote` types its result with the share of error the consensus decoder left on real reads at that coverage, the worst of a MinION sample and two Illumina array pools: the share never rises with coverage, covers every measured point, matches the decoder on the MinION sample in the repository, and is what the checker infers (a Nanopore pool at 10x is no longer promised the 0.05% that dividing by the coverage squared gave). The standard library package `nuclescript/std`, written in NucleScript, checks clean on its own, and its `clear`, `each_file` and `prune` run on a real VFS over pools of either profile, with the call taking the delete's or the closure's effect, an unconfirmed delete in the closure still refused, a synthesising closure kept out of `prune`'s `confirm physical_key` ceiling, and its README example running as written. The 33 programs frozen as NucleScript 1.0 check to their recorded results (accepted or not, diagnostic codes, each declaration's effect), and the grammar's EBNF matches its 1.0 digest., and random programs compared with a reference model of what their source means, and every way to bind a name held to what a call through it runs, and exported batches of random programs carried out on a model of a lab, from every set of files it can start with, ending with the files a run leaves, and the conditions of a `retrieve`, and error rates carried through random calls, closures and `Result`s and compared with a model, the plan of every generated program compared with its run, 128 levels of nesting in under 1 MB and chains of any length, and simulated stores that leave the pool's own files alone, and every form a value can take in a `let`, a payload, an argument, an arm and a return that v0.1.98 accepted still accepted (10,166 small programs), and every delete that runs in a line of the plan or named by its note, every kind of declaration and expression generated in every place it can stand, runs that stop before an operation the checker got wrong, and one program for each code that can be a warning, held to what v0.1.98 did with it, and what a batch and a plan say of a kept pool against what the run does there, and stores into Fountain pools judged by counted files |
| `nucle_hardware` | 74 | Confirmation gating (effectful/destructive rejection, count/message correctness, sync and async variants, and a dedicated proof that read-only `Qc`/`Recovery` requests never count as effectful), static provider capability/preflight contracts with exact profile matching, bounded waits that preserve resume information, mock provider dry runs, file-export JSON roundtrip and field preservation, parent-directory creation, the job-handle/concurrency model (`submit()` returning before a real simulated delay elapses, multiple concurrent jobs finishing in well under their sequential-sum time, `Pending`/`Running`/`Complete` status transitions), and the real vendor adapters: Twist/IDT/Illumina HTTP request-building/auth-header/status-classification against local `tiny_http` stand-ins, IDT's two-step OAuth2 flow, and Nanopore protocol-state mapping plus a local TLS gRPC MinKNOW stand-in that verifies discovery, submission, resume-token reconstruction, and status polling without an instrument; order sheets checked against each vendor's published limits (IDT scales by pool size, oligo lengths, A/C/G/T only, unique names, the file each vendor takes); a primer pair flanking every oligo, refused when too short or long, outside 40-60% GC, with a run of four, melting more than 5 °C apart, or with its 3' end inside the payload on either strand, and stripped off again, and every oligo of an order checked against the figures the vendors publish, primers and flanks included, and requests that carry the sequences to make, with a request that has none refused, and 58 ways a vendor can put the state of an order |
| `nucle_blockdev` | 40 | The `BlockDevice` contract against both backends; write-once synthesis-array and rewritable-Nanopore behavior; real consensus + Reed-Solomon corruption recovery; batched array latency; blob layout; and atomic, versioned image save/load including backend dimensions, written blocks, Nanopore read counters, write generations, and malformed-image rejection, and twelve writes at once all kept, blocks read back before a write is reported, images damaged or stripped by an older release, blocks without a checksum read with a warning, and images an older release has to refuse, and images stored compactly with their read counters |
| `nucle-cli` | 283 | Cross-process pool persistence, namespace/concurrency/capacity/audit/encryption/integrity/metrics/tenant behavior; version history/retrieve/delete/rename; real Fountain binary round-trip, migration to/from Fountain with historical reads, cross-process droplet extension, empty/unknown codec rejection; persistent block-device images; complete pinned-workspace doctor checks; fail-closed hardware capability/profile validation and strict config handling; loopback-only Twist/IDT/Illumina submit-and-resume flows; Nanopore credential refusal; plus NucleScript check/explain/fmt/test/run/doc/new/package/hardware flows through the real compiled CLI, and `shelf-life`/`simulate --years` (published half-life, temperature and parity ordering, stored-file strand counts, input rejection, decayed molecules reported), and `nucle reads` on the real MinION sample (labelled and blind scoring, `--limit`, rejection of non-dataset input), and `nucle cost` (nucleotides from a real encoding, prices that scale, more parity costing more, unknown codecs refused), and `nucle bootstrap export|inspect` (the file table recovered from a shuffled FASTA dump with no pool at hand, junk input refused), and `--codec hedges` across processes with the codec in the archive header, and `shelf-life --medium silica`, including its carbon lines for each sequencer and synthesis chemistry, and `nucle parity` (a low-fidelity plan past the store default, the store command it prints, a clean channel's small plan, bad targets, codecs and coverage refused), and `store`/`migrate --channel` (parity planned for the channel and written, an explicit `-r` below the plan kept with a warning, migrate planning from the stored bytes, ternary on low-fidelity reads pointed at HEDGES), and `hardware order` (a Twist FASTA holding the stored strands and the header that gives back the file table, simulated stores left out, an IDT CSV with the scales that take it, no sheet written for an order a vendor would refuse), and the language version in `--version` and `check --json`, and `hardware order --flank` (every oligo, header strands included, between one primer pair, `bootstrap inspect --flank` still reading the file table, a badly priming pair writing nothing), with the pilot kit's sheet matching the numbers its README gives, and `nucle restore` (a HEDGES file written back from shuffled reads of its flanked order sheet, some with a base changed or dropped, nothing found without the flanks, a ternary file named but not written, header names that would leave the output directory refused), and `encode`/`decode` round trips against damage (strands duplicated, missing, swapped, shuffled, from another file, or with a wrong, missing or extra base: the right file or an error, never other bytes), strand files written before checksums, and a wrong `--size`, and `retrieve --output` (exact bytes, no overwriting without `--force`, never over a pool's own files), and stores and block writes by several processes at once, and `nucle check` printing the warnings it finds, and order sheets that hold the files a program leaves stored (loops, functions, versions, deletes, folders), two orders for one tube given other primers and restored from the mixture, oligos past a vendor's limits listed and refused, vendor hosts refused without a confirmed request format, and lists, searches and exports in the same order every time, and every example program the pages name being there, and twelve stores at once all kept, programs run on a pool directory and saved whole or not at all, and output files not replaced without `--force`, and a program that only simulates leaving a kept pool byte for byte as it was, and orders in screened strands, one file on the disk for every name restored, and tenants in another spelling, and 62 ways to fail with `--json`, and what a damaged pool or image says on every later command, and no new version made from older bytes, an export of a file that cannot be read, a log that cannot be written, and plans, exports and orders for a kept pool |
| `nucle_lsp` | 20 | UTF-16-correct positions, diagnostics, hover, definition, symbols, context-aware completion, references, safe prepare/rename, and semantic tokens, including real Content-Length-framed JSON-RPC integration tests cross-checked against `nucle check`; `reads` highlighted as a keyword after `decode` and as a name anywhere else., and a file nested past the limit answered with an error |
| `nucle_demo_core` | 10 | Interactive benchmark/pipeline demo engine: end-to-end recovery estimation, unknown-codec/oversized-input rejection, the pipeline visualizer recovering its default message through Illumina and Nanopore noise with 10 reads per strand (and replaying the same run for the same message), and the shelf-life calculator (published half-life, monotone recovery curve, temperature ordering, input validation and defaults) |
| `nucle_playground` | 1 | The server's limit on the size of a request |
| `nucle_wasm` | 1 | The browser's checker gives the warnings of a store that is not expected back, as the command line does |
| **Total** | **1,783 discovered tests (1,779 runnable, 4 ignored; includes 3 doctests)** | **All 1,779 runnable tests passed with `cargo test --no-fail-fast` over these crates on 25 December 2026.** |

CI also checks the Lean proofs in `proofs/`: the effect theorems for a run
cut at any point, the value-shape theorems, returned values included, an interpreter proved to miss
no way the core can fail, and a checker proved to follow the rules. It
fails on any step left unproved and on any axiom beyond Lean's own
`propext` and `Quot.sound`,
and runs `nucle_lang/tests/lean_differential.rs` against that checker:
1,000 generated programs on which the Rust and Lean checkers must agree
(see [docs/soundness.md](docs/soundness.md#the-machine-checked-core)).

---

## Project Structure

```
nucle_codec/     — Encoding/Decoding engine (binary ↔ ATCG)
nucle_synth/     — Synthesis simulator (hardware mock)
nucle_ecc/       — Error correction (Reed-Solomon, fountain, consensus)
nucle_index/     — Retrieval & indexing (CRISPR-sim, vector index)
nucle_durable/   — Flushed, checksummed files with their last good copy
nucle_vfs/       — Virtual file system (syscall-style API, storage/recovery manifests, migration)
nucle_agent/     — Agent interface (one command in a sentence)
nucle_lang/      — NucleScript compiler, MIR optimizer, package registry, lock files, ecosystem APIs, simulation backend, and VFS backend
nucle_hardware/  — Hardware provider adapters (capability/preflight contract, submit()/JobHandle with bounded waits, local providers, and real Twist/IDT/Illumina/Nanopore adapters)
nucle_lsp/       — NucleScript language server (diagnostics, navigation, completion, references, rename, semantic tokens, outline)
nucle_cli/       — Command-line interface
nucle_playground/ — Interactive web playground (tiny_http server + static frontend), also published at github.com/Nuclescript/playground
nucle_demo_core/ — Shared, I/O-free benchmark, pipeline-visualizer and shelf-life logic used by both nucle_playground and nucle_wasm
nucle_wasm/      — Same playground compiled to WebAssembly; live at nuclescript.github.io/playground
editors/vscode/nuclescript/ — VS Code extension: TextMate grammar, language server client, formatter/run commands, native Test Explorer
docs/            — Architecture notes, paper references, and runnable examples/fixtures
packages/        — NucleScript package registry (packages/registry.json) and package releases (presets, profiles, benchmarks, recovery)
proofs/          — Lean 4 proof that the effect and confirmation rules keep their promises for a core of NucleScript
paper/           — LaTeX technical report on NucleScript and its built PDF
```

---

## Contributing

Contributions are welcome — see [CONTRIBUTING.md](CONTRIBUTING.md) for the
dev environment setup, code style, and how to open a pull request. Please
also read the [Code of Conduct](CODE_OF_CONDUCT.md). Found a security
issue? See [SECURITY.md](SECURITY.md) instead of opening a public issue.

## Citing

[paper/nuclescript.pdf](paper/nuclescript.pdf), "NucleScript: A
Programming Language for DNA Data Storage with Checked Effects and
Channel-Typed Pools", is a 20-page technical report archived on Zenodo as
version 5,
[doi:10.5281/zenodo.25826156](https://doi.org/10.5281/zenodo.25826156)
(all versions:
[doi:10.5281/zenodo.24057684](https://doi.org/10.5281/zenodo.24057684)). It
covers the language and its Lean proof for every run of a program, also those
that never end; the programs written to attack the checker, which
[scripts/attacks](scripts/attacks/README.md) runs on any build, and the guard
that holds a run to its promises; what each way of checking found and missed;
the read benchmark against published decoders; the simulated channel beside
real pools; and files read back, from text as well as random bytes. Its source is
`paper/nuclescript.tex`; rebuild it with `cd paper && tectonic
nuclescript.tex`.

[CITATION.cff](CITATION.cff) gives the citation; GitHub shows it under
"Cite this repository". [.zenodo.json](.zenodo.json) describes the
software to Zenodo, which archives every GitHub release from v0.1.74 on and
gives each one a DOI, with the technical report linked as its
documentation. To cite the software, use
[doi:10.5281/zenodo.24552558](https://doi.org/10.5281/zenodo.24552558),
which always resolves to the latest release.

## License

MIT — see [LICENSE](LICENSE) for details.
