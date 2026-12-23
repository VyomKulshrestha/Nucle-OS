# Read benchmark

How well this project rebuilds strands from real sequencing reads, on public
datasets, by fixed rules that anyone can repeat. The datasets are pinned by
checksum and downloaded by a script; none of them is in the repository.

## Rules

- **What is scored.** Reads that are already assigned to their strand go in,
  one rebuilt strand comes out. A strand counts as recovered only if it
  equals its reference base for base. Clustering is not part of this
  benchmark; `nucle reads --blind` measures it (see
  [architecture.md](architecture.md#measured-on-real-nanopore-reads)).
- **Two denominators.** Papers divide by the strands that have at least one
  read. Whoever wants the file back has to divide by every strand designed.
  Both are given. A strand with no read is called missing.
- **Errors left** is the summed edit distance from rebuilt strand to
  reference, over the summed length of the references that have a read.
- **Caps.** Each pool is scored with all its reads and with at most 1, 2, 3,
  5, 10 and 20 per strand. The reads a cap keeps are drawn with a fixed seed
  (2021) and left in file order. A strand with fewer reads than the cap
  keeps them all, so the column for 10 means "at most 10", and the reads
  kept at 5 are among those kept at 10.
- **What the decoder is told.** The strand length, as every codec here fixes
  it, and nothing else. It never sees a reference or another cluster.
- **Two decoders.** `vote` is the partial-order vote. `vote + length-aware
  polish` adds the median polish to the known length, and is what `nucle
  reads` runs. Both are as described in architecture.md, with no setting
  changed for any dataset.
- **Time** is thread-seconds spent decoding, from a laptop (Core i7-13700HX,
  14 threads) that was doing other work as well. Read it as an upper bound
  and to the nearest factor of two.

## Reproducing it

Python 3.10 or later, standard library only, and a Rust toolchain:

```bash
python scripts/benchmark/fetch.py --list     # sizes and licences
python scripts/benchmark/fetch.py cnr        # or no name for all, 3.8 GB
python scripts/benchmark/run.py cnr          # prepares, scores, cleans up
python scripts/benchmark/report.py --write   # rebuilds the tables below
```

`NUCLE_BENCH_DATA` or `--data` sets where the data goes; by default it is
next to the repository, not in it. `run.py dataset/pool` scores one pool.
The counts behind every table are in `scripts/benchmark/results/`, one JSON
file per pool, and do not depend on the number of threads.

`scripts/benchmark/adapters.py` reads each dataset's own format and writes it
in the layout of the Clustered Nanopore Reads set, which `nucle reads` and
`decode reads` also take. A pool carries the names of its strands and the
file they store, where the publishers give them, so that decoding whole
files can be added later; nothing does that yet.

`nucle_ecc::benchmark` holds the scoring and can be pointed at any reads in
that layout:

```bash
cargo run --release -p nucle_ecc --example read_benchmark -- <folder> --out scores.json
```

## Datasets

| Name | Contents | Source | Licence | May be redistributed |
|---|---|---|---|---|
| `cnr` | 10,000 strands of 110 nt, MinION | [microsoft/clustered-nanopore-reads-dataset](https://github.com/microsoft/clustered-nanopore-reads-dataset) | MIT | yes |

### Clustered Nanopore Reads: the strands overlap

All 10,000 reference strands of this set are windows of one cyclic sequence
of 262,144 bases, starting 26 bases apart on average while each is 110 bases
long. Microsoft's README says the strands have long-range dependencies from
an error in generating them; `scripts/benchmark/cnr_cycle.py` rebuilds the
cycle from the strands and checks that all 10,000 lie on it.

The cycle has as many bases as there are 9-mers, 4^9, but it is not the
sequence that holds every 9-mer once: 173,352 of the 262,144 occur, up to
seven times each. It is more regular than that in another way. The base
65,536 places on is always decided by the base: G follows A, T follows C, A
follows T and C follows G. So a quarter of the cycle determines the rest,
and the 10,000 strands hold at most 65,536 independent bases.

What that means for a score:

- A decoder that works on one cluster at a time, like the two here, gains
  nothing from it.
- A decoder that carries statistics from one cluster to another can read
  part of a strand from its neighbours' reads. Its score here will not carry
  over to strands designed independently.
- A model trained on some of these strands and tested on others has seen
  most of the test sequence.

The runner prints this as a warning. For every pool it also reports the
share of 16-mers that occur in more than one strand: 100% here, and close to
zero for strands that do not overlap.

## Results

<!-- tables: scripts/benchmark/report.py --write -->

### Pools

| Pool | Strands | Missing | Reads assigned | Reads per strand read | Raw error | 16-mers shared between strands |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 10,000 | 16 | 269,709 | 27.0 | 5.77% | 100.00% |

### Against published figures

| Dataset | Decoder | Figure | Recovered, % of strands read | Errors left, % of bases |
| --- | ---: | ---: | ---: | ---: |
| Microsoft CNR | CPL | published | 95.01 | 0.138 |
| Microsoft CNR | BBS | published | 94.77 | 0.153 |
| Microsoft CNR | ACOR | published | 94.33 | 0.170 |
| Microsoft CNR | **NucleOS, vote + length-aware polish** | run here | 94.10 | 0.127 |
| Microsoft CNR | MUSCLE | published | 84.70 | 0.236 |
| Microsoft CNR | **NucleOS, vote** | run here | 82.14 | 0.341 |
| Microsoft CNR | BMALA | published | 78.00 | 0.636 |
| Microsoft CNR | VS | published | 8.65 | 7.197 |

### Recovered exactly, % of the strands with a read (vote + length-aware polish)

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.83 | 31.93 | 71.43 | 90.65 | 93.73 | 94.10 |

### Recovered exactly, % of all strands designed (vote + length-aware polish)

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.82 | 31.88 | 71.32 | 90.50 | 93.58 | 93.95 |

### Errors left, % of bases (vote + length-aware polish)

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 5.818 | 5.338 | 1.760 | 0.553 | 0.182 | 0.133 | 0.127 |

### Recovered exactly, % of the strands with a read (vote alone)

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 1.70 | 6.17 | 31.48 | 67.97 | 81.02 | 82.14 |

### Decoding time, thread-seconds per 1,000 strands read (vote + length-aware polish)

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 0.0 | 6.3 | 12.3 | 19.1 | 36.8 | 60.7 | 165.0 |

<!-- end of tables -->
