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
- **Time** is thread-seconds spent decoding. It is shown only for results
  taken with `run.py --idle` on a machine with nothing else running; the
  other pools are marked to be re-measured.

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

### Other decoders

`scripts/benchmark/decoders.py` runs four published decoders on the reads a
cap keeps, the same ones our own get, and scores their answers by the same
code. They are not part of this repository. Each comes from the repository
its paper names, and is built by hand from the commit below:

| Decoder | Source and commit | Licence | Build | Settings |
|---|---|---|---|---|
| BBS 0.3.0 | [GZHoffie/bbs](https://github.com/GZHoffie/bbs) `2690d13e` | MIT | `cargo build --release --locked` | defaults: k from 4 to 62, beam width 20, alpha 3, both directions |
| CPL | [itaiorr/Deep-DNA-based-storage](https://github.com/itaiorr/Deep-DNA-based-storage) `167a6826`, folder `CPL` | MIT | delete the object files that come with it, then `g++ -std=c++17 -O3 -o cpl *.cpp` | defaults: R = 1, at most 32 reads per strand |
| ACOR 0.2.0 | [Jarvis5272/ACOR-Real-Time](https://github.com/Jarvis5272/ACOR-Real-Time) `93a00d8d` | MIT | its CMake `portable-release` profile, on Linux | defaults: k = 9, beam width 16 |
| Trellis BMA | [microsoft/TrellisBMA](https://github.com/microsoft/TrellisBMA) `77cb3d39` | MIT | none; Python with numpy 1.26.4, numba 0.60.0, scipy 1.13.1, pandas 2.2.2 and matplotlib 3.9.0 | as its `Experiment1.ipynb` for real reads: look-ahead, drift 15, error rates learned from strands 1 to 2,000 of `cnr` |

```bash
python scripts/benchmark/decoders.py --program bbs=path/to/bbs cnr
```

Each is given the reads and the strand length and nothing else. CPL's input
format has a line for the reference, which it uses to report distances; it
gets a line of As. CPL draws its 32 reads, and breaks ties, with a seed
taken from the clock, so its rows move a little from run to run. BBS and
ACOR give the same answers every time.

#### Do they reproduce their published figures?

On all reads of `cnr`, against ACOR's Table S1:

- ACOR gives 94.33%, the published figure to the last digit.
- CPL gives 94.95% against 95.01%; it makes random choices.
- BBS gives 95.96% against 94.77%. The difference is the program: the table
  was made with BBS's first version, written in C++, as the command line in
  its supplement shows, and BBS has been rewritten in Rust since. Version
  0.2.0, the first in Rust, gives 95.84% here at its own defaults, and
  another paper (CCP-DP, arXiv 2610.36559) reports 95.82% for BBS. The
  settings that changed since move little: 0.3.0 gives 95.86% with the old
  alpha of 1, 95.96% with the old upper limit on k, and 95.92% searching in
  one direction. The authors' notes for 0.2.0 name better handling of the
  two ends of a read. We have not run the C++ version, whose build
  downloads two other libraries, so that this is the reason rests on those
  notes.
- Trellis BMA leaves 7.4 wrong bases per strand on strands 2,001 to 2,100
  with ten reads each, where its authors' notebook shows 8.0.

That ACOR and CPL agree is also the check on our own scoring.

## Datasets

| Name | Contents | Source | Licence | May be redistributed |
|---|---|---|---|---|
| `cnr` | 10,000 strands of 110 nt, MinION. Srinivasavaradhan et al., ISIT 2021 | [microsoft/clustered-nanopore-reads-dataset](https://github.com/microsoft/clustered-nanopore-reads-dataset) | MIT | yes |
| `dnaformer` | 110,000 strands of 140 nt, MinION R9.4.1 (two flow cells) and Illumina. Bar-Lev et al., *Nature Machine Intelligence* 2025 | [Zenodo 17473983](https://zenodo.org/records/17473983) | CC-BY-4.0 | yes |
| `erp173549` | 11,293 strands of 129 nt from six codecs, high- and low-fidelity synthesis, diluted to five nominal copy numbers each, Illumina. Gimpel et al., *Nature Communications* 2026 | [ENA PRJEB90546](https://www.ebi.ac.uk/ena/browser/view/PRJEB90546); strands from [fml-ethz/dt4dds-benchmark_notebooks](https://github.com/fml-ethz/dt4dds-benchmark_notebooks) | strands GPL-3.0; reads carry no licence | no |
| `mgcplus` | 11,787 strands of 130 nt from three codecs in six settings, HEDGES and DNA-Aeon among them; Illumina and PromethION R10.4.1, called three ways. Khabbaz et al., arXiv 2603.14527 | [Zenodo 18848901](https://zenodo.org/records/18848901) | CC-BY-4.0 | yes |
| `lcrc` | 11,745 strands of 160 nt between primers, two syntheses, MinION and Illumina, one pool aged. Zhang et al., *Science Advances* 2026 | [SRA PRJNA1276869](https://www.ebi.ac.uk/ena/browser/view/PRJNA1276869); strands from [dna-storage-lab/DNAStorage_LCRC](https://github.com/dna-storage-lab/DNAStorage_LCRC) | strands MIT; reads carry no licence | strands yes, reads not stated |
| `ageing` | four pools of 12,000 to 12,472 strands of 102 to 117 nt, not aged (two libraries) and aged for 2, 4 and 7 days, Illumina. Gimpel et al., *Nature Communications* 2023 | [ENA PRJEB65931](https://www.ebi.ac.uk/ena/browser/view/PRJEB65931), runs ERR12033803 to ERR12033822; strands from [fml-ethz/dt4dds_notebooks](https://github.com/fml-ethz/dt4dds_notebooks) | strands carry no licence; reads carry none | no |

Reads in ENA and SRA are open to everyone under the archives' policy, but no
licence comes with them, so this project does not pass them on. Only read 1
of `erp173549` and `ageing` is fetched; it covers the whole strand.

### How reads get their strand

For `cnr` and `dnaformer` the publishers did it. DNAformer's rule matters
for its score: a read counts only if its first 12 bases equal a strand's
index exactly. By its supplement that keeps 2,354,584 of 7,407,030 nanopore
reads, so the reads scored here are the better third, and none has an error
in its first 12 bases.

For the other four we do it, in `adapters.py`: each read, cut out of its
primers or adapter without looking at the references, goes to the strand
that most of its 12-mers come from, provided enough do (20 for the Illumina
read-1 sets, 10 where primers were found) and no other strand has as many.
This uses the reference strands, so it is easier than what a real decode
has to do. The results record how many reads were left out, and why.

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

The runner prints this as a warning.

### What strands share in the other pools

For every pool the runner reports the share of 16-mers that occur in more
than one strand, 100% for `cnr`. Primers are cut off everywhere before this
is counted, so none of it is primers.

- `dnaformer`, 0.28% and 0.42% for its two files. Random strands would share
  0.16% by chance, there being 55,000 of them; the rest is spread along the
  strand and comes with a code that rules out some sequences.
- `erp173549`, 9.25%, where chance gives 0.03%. Nearly three quarters of it
  is the Goldman codec, which writes every stretch of the file into four
  strands, two of them reversed, and turns some bytes into short repeats: 74%
  of the 16-mers of its strands occur in another. The strands of HEDGES, the
  Fountain code and Yin-Yang share 3 to 8%, in the payload; we did not trace
  why. Those of DNA-Aeon and Reed-Solomon share 0.1% or less.
- `mgcplus`, 1.62%; the other pools under 0.1%.

This helps no decoder here, since none of the five looks at the reads of
more than one strand at a time. It would help one that does. It does make
reads harder to assign: one that fits two strands equally well is left out.

## Results

<!-- tables: scripts/benchmark/report.py --write -->

### Pools

| Pool | Strands | Missing | Reads assigned | Reads per strand read | Raw error | 16-mers shared between strands |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 10,000 | 16 | 269,709 | 27.0 | 5.77% | 100.00% |
| DNAformer, MinION R9.4.1 | 110,000 | 24 | 2,354,584 | 21.4 | 4.40% | 0.42% |
| DNAformer, Illumina | 110,000 | 56 | 3,183,840 | 29.0 | 0.12% | 0.42% |
| ERP173549, high fidelity, 1000 copies per strand | 11,293 | 84 | 704,242 | 62.8 | 0.17% | 9.25% |
| ERP173549, high fidelity, 25 copies per strand | 11,293 | 122 | 1,411,232 | 126.3 | 0.32% | 9.25% |
| ERP173549, high fidelity, 10 copies per strand | 11,293 | 360 | 1,381,953 | 126.4 | 0.29% | 9.25% |
| ERP173549, high fidelity, 5 copies per strand | 11,293 | 657 | 1,335,075 | 125.5 | 0.25% | 9.25% |
| ERP173549, high fidelity, 2 copies per strand | 11,293 | 1,481 | 1,038,156 | 105.8 | 0.21% | 9.25% |
| ERP173549, low fidelity, 1000 copies per strand | 11,293 | 69 | 1,062,691 | 94.7 | 1.68% | 9.25% |
| ERP173549, low fidelity, 50 copies per strand | 11,293 | 440 | 1,051,608 | 96.9 | 1.94% | 9.25% |
| ERP173549, low fidelity, 25 copies per strand | 11,293 | 510 | 1,107,018 | 102.7 | 1.90% | 9.25% |
| ERP173549, low fidelity, 10 copies per strand | 11,293 | 1,069 | 1,202,948 | 117.7 | 2.99% | 9.25% |
| ERP173549, low fidelity, 5 copies per strand | 11,293 | 1,457 | 1,017,671 | 103.5 | 2.19% | 9.25% |
| DNA-MGC+ in vitro, six codecs, Illumina | 11,787 | 58 | 3,235,132 | 275.8 | 0.47% | 1.62% |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 11,787 | 44 | 683,974 | 58.2 | 1.76% | 1.62% |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 11,787 | 56 | 591,964 | 50.5 | 2.68% | 1.62% |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 11,787 | 73 | 436,464 | 37.3 | 6.99% | 1.62% |
| LCRC, high-fidelity synthesis, Illumina | 11,745 | 17 | 230,975 | 19.7 | 0.12% | 0.06% |
| LCRC, high-fidelity synthesis, MinION, fast calls | 11,745 | 39 | 124,845 | 10.7 | 6.44% | 0.06% |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 11,745 | 857 | 43,768 | 4.0 | 7.41% | 0.06% |
| LCRC, low-cost synthesis, Illumina | 11,745 | 18 | 186,972 | 15.9 | 0.71% | 0.06% |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 11,745 | 13 | 192,511 | 16.4 | 1.87% | 0.06% |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 11,745 | 268 | 60,574 | 5.3 | 1.40% | 0.06% |
| Ageing series, Genscript, GC content free, not aged, first library | 12,472 | 110 | 1,065,745 | 86.2 | 2.00% | 0.05% |
| Ageing series, Genscript, GC content free, not aged, second library | 12,472 | 137 | 925,708 | 75.0 | 2.38% | 0.05% |
| Ageing series, Genscript, GC content 50%, not aged, first library | 12,402 | 0 | 1,169,935 | 94.3 | 2.57% | 0.03% |
| Ageing series, Genscript, GC content 50%, not aged, second library | 12,402 | 0 | 1,137,014 | 91.7 | 2.58% | 0.03% |
| Ageing series, Twist, GC content free, not aged, first library | 12,000 | 9 | 1,152,303 | 96.1 | 0.94% | 0.02% |
| Ageing series, Twist, GC content 50%, not aged, first library | 12,000 | 13 | 962,070 | 80.3 | 0.89% | 0.03% |

### All reads, next to published figures

| Dataset | Decoder | Figure | Recovered, % of strands read | Errors left, % of bases |
| --- | --- | --- | ---: | ---: |
| Microsoft CNR | BBS | run here | 95.96 | 0.107 |
| Microsoft CNR | CPL | quoted | 95.01 | 0.138 |
| Microsoft CNR | CPL | run here | 94.95 | 0.139 |
| Microsoft CNR | BBS | quoted | 94.77 | 0.153 |
| Microsoft CNR | ACOR | run here | 94.33 | 0.170 |
| Microsoft CNR | ACOR | quoted | 94.33 | 0.170 |
| Microsoft CNR | **NucleOS, vote + length-aware polish** | run here | 94.10 | 0.127 |
| Microsoft CNR | MUSCLE | quoted | 84.70 | 0.236 |
| Microsoft CNR | **NucleOS, vote** | run here | 82.14 | 0.341 |
| Microsoft CNR | BMALA | quoted | 78.00 | 0.636 |
| Microsoft CNR | VS | quoted | 8.65 | 7.197 |
| DNAFormer nanopore | BBS | quoted | 98.75 | 0.126 |
| DNAFormer nanopore | ACOR | quoted | 98.75 | 0.140 |
| DNAFormer nanopore | CPL | quoted | 98.44 | 0.128 |
| DNAFormer nanopore | **NucleOS, vote + length-aware polish** | run here | 98.23 | 0.121 |
| DNAFormer nanopore | MUSCLE | quoted | 96.27 | 0.162 |
| DNAFormer nanopore | BMALA | quoted | 93.74 | 0.226 |
| DNAFormer nanopore | **NucleOS, vote** | run here | 93.00 | 0.363 |
| DNAFormer nanopore | VS | quoted | 73.90 | 1.284 |
| DNAFormer Illumina | **NucleOS, vote** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | **NucleOS, vote + length-aware polish** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | MUSCLE | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | BMALA | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | VS | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | CPL | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | BBS | quoted | 99.94 | 0.008 |
| DNAFormer Illumina | ACOR | quoted | 99.92 | 0.010 |

### Head to head, all reads

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 94.60 | 96.60 | 95.00 | 94.90 |  |
| Clustered Nanopore Reads, MinION | 94.10 | 95.96 | 94.95 | 94.33 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.74 | 99.79 | 99.58 | 96.24 |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.95 | 96.81 | 96.21 | 92.69 |  |
| ERP173549, low fidelity, 5 copies per strand | 80.25 | 78.81 |  | 76.69 |  |

### Head to head, at most 10 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 91.60 | 92.80 | 92.30 | 90.70 | 55.90 |
| Clustered Nanopore Reads, MinION | 90.65 | 92.69 | 91.75 | 89.87 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.73 | 99.78 | 99.57 | 95.00 |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.60 | 96.53 | 95.96 | 92.45 |  |
| ERP173549, low fidelity, 5 copies per strand | 74.06 | 72.76 |  | 70.15 |  |

### Head to head, at most 5 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 72.90 | 73.80 | 67.30 | 67.60 | 20.60 |
| Clustered Nanopore Reads, MinION | 71.43 | 74.13 |  | 68.69 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.63 | 99.76 | 99.04 | 94.94 |  |
| ERP173549, low fidelity, 1000 copies per strand | 95.01 | 94.18 | 88.48 | 90.44 |  |
| ERP173549, low fidelity, 5 copies per strand | 66.70 | 64.13 |  | 61.00 |  |

### Head to head, at most 3 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 32.50 | 36.40 | 1.00 | 31.10 | 3.00 |
| Clustered Nanopore Reads, MinION | 31.93 | 37.52 |  | 32.39 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 | 99.46 | 85.48 | 94.67 |  |
| ERP173549, low fidelity, 1000 copies per strand | 86.72 | 83.00 | 11.86 | 77.60 |  |
| ERP173549, low fidelity, 5 copies per strand | 55.16 | 52.90 |  | 49.42 |  |

### NucleOS and BBS on every pool

NucleOS / BBS, in the same form as above.

| Pool | 3 reads | 5 reads | 10 reads | all reads |
| --- | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 31.93 / 37.52 | 71.43 / 74.13 | 90.65 / 92.69 | 94.10 / 95.96 |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 / 99.46 | 99.63 / 99.76 | 99.73 / 99.78 | 99.74 / 99.79 |
| ERP173549, high fidelity, 2 copies per strand | 93.21 / 93.73 | 94.35 / 94.69 | 95.29 / 95.58 | 96.12 / 96.27 |
| ERP173549, low fidelity, 1000 copies per strand | 86.72 / 83.00 | 95.01 / 94.18 | 96.60 / 96.53 | 96.95 / 96.81 |
| ERP173549, low fidelity, 5 copies per strand | 55.16 / 52.90 | 66.70 / 64.13 | 74.06 / 72.76 | 80.25 / 78.81 |

### NucleOS by reads per strand

Vote + length-aware polish. Recovered exactly, % of the strands with a read:

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.83 | 31.93 | 71.43 | 90.65 | 93.73 | 94.10 |
| DNAformer, MinION R9.4.1 | 14.72 | 18.75 | 57.70 | 86.14 | 96.84 | 98.14 | 98.23 |
| DNAformer, Illumina | 89.49 | 91.22 | 99.91 | 99.99 | 99.99 | 99.99 | 99.99 |
| ERP173549, high fidelity, 1000 copies per strand | 89.62 | 91.69 | 99.22 | 99.63 | 99.73 | 99.73 | 99.74 |
| ERP173549, high fidelity, 25 copies per strand | 86.05 | 86.45 | 97.62 | 98.73 | 99.29 | 99.40 | 99.43 |
| ERP173549, high fidelity, 10 copies per strand | 83.58 | 83.98 | 95.17 | 97.33 | 98.19 | 98.56 | 98.71 |
| ERP173549, high fidelity, 5 copies per strand | 83.99 | 84.40 | 93.75 | 95.53 | 96.75 | 97.04 | 97.34 |
| ERP173549, high fidelity, 2 copies per strand | 85.99 | 86.34 | 93.21 | 94.35 | 95.29 | 95.83 | 96.12 |
| ERP173549, low fidelity, 1000 copies per strand | 17.78 | 26.10 | 86.72 | 95.01 | 96.60 | 96.92 | 96.95 |
| ERP173549, low fidelity, 50 copies per strand | 14.71 | 20.29 | 72.74 | 84.23 | 88.88 | 90.38 | 90.60 |
| ERP173549, low fidelity, 25 copies per strand | 15.62 | 21.80 | 71.51 | 83.04 | 87.61 | 89.24 | 89.69 |
| ERP173549, low fidelity, 10 copies per strand | 14.25 | 19.84 | 58.56 | 71.47 | 77.97 | 81.84 | 83.36 |
| ERP173549, low fidelity, 5 copies per strand | 14.31 | 17.98 | 55.16 | 66.70 | 74.06 | 78.40 | 80.25 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.38 | 66.17 | 97.19 | 98.64 | 98.84 | 98.89 | 98.90 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.16 | 48.85 | 90.06 | 98.36 | 99.02 | 99.05 | 99.07 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.70 | 32.71 | 79.37 | 96.66 | 98.64 | 98.74 | 98.76 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 1.60 | 17.45 | 56.04 | 86.02 | 92.74 | 93.49 |
| LCRC, high-fidelity synthesis, Illumina | 86.12 | 87.59 | 99.71 | 99.86 | 99.90 | 99.90 | 99.90 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.50 | 0.89 | 12.80 | 42.92 | 67.41 | 70.61 | 70.83 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.12 | 0.23 | 4.74 | 15.37 | 20.51 | 20.74 | 20.74 |
| LCRC, low-cost synthesis, Illumina | 52.01 | 75.54 | 98.10 | 99.38 | 99.47 | 99.51 | 99.51 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.25 | 49.43 | 90.29 | 98.93 | 99.69 | 99.72 | 99.72 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.94 | 48.84 | 85.29 | 88.55 | 88.66 | 88.66 | 88.66 |
| Ageing series, Genscript, GC content free, not aged, first library | 19.75 | 38.16 | 85.28 | 94.85 | 95.75 | 95.89 | 96.54 |
| Ageing series, Genscript, GC content free, not aged, second library | 16.04 | 31.73 | 82.42 | 93.34 | 94.47 | 94.77 | 95.31 |
| Ageing series, Genscript, GC content 50%, not aged, first library | 14.36 | 33.77 | 85.02 | 97.05 | 98.17 | 98.40 | 99.28 |
| Ageing series, Genscript, GC content 50%, not aged, second library | 13.98 | 32.22 | 84.65 | 96.76 | 97.96 | 98.27 | 99.08 |
| Ageing series, Twist, GC content free, not aged, first library | 49.32 | 52.09 | 96.66 | 98.97 | 99.08 | 99.16 | 99.53 |
| Ageing series, Twist, GC content 50%, not aged, first library | 48.79 | 51.14 | 96.59 | 98.87 | 99.02 | 99.08 | 99.29 |

Recovered exactly, % of all strands designed:

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.82 | 31.88 | 71.32 | 90.50 | 93.58 | 93.95 |
| DNAformer, MinION R9.4.1 | 14.72 | 18.75 | 57.69 | 86.12 | 96.82 | 98.12 | 98.21 |
| DNAformer, Illumina | 89.45 | 91.17 | 99.86 | 99.94 | 99.94 | 99.94 | 99.94 |
| ERP173549, high fidelity, 1000 copies per strand | 88.95 | 91.00 | 98.49 | 98.89 | 98.99 | 98.99 | 99.00 |
| ERP173549, high fidelity, 25 copies per strand | 85.12 | 85.51 | 96.56 | 97.66 | 98.22 | 98.33 | 98.35 |
| ERP173549, high fidelity, 10 copies per strand | 80.92 | 81.30 | 92.14 | 94.23 | 95.06 | 95.42 | 95.56 |
| ERP173549, high fidelity, 5 copies per strand | 79.10 | 79.49 | 88.29 | 89.98 | 91.12 | 91.39 | 91.68 |
| ERP173549, high fidelity, 2 copies per strand | 74.71 | 75.02 | 80.99 | 81.98 | 82.79 | 83.26 | 83.51 |
| ERP173549, low fidelity, 1000 copies per strand | 17.67 | 25.94 | 86.19 | 94.43 | 96.01 | 96.33 | 96.36 |
| ERP173549, low fidelity, 50 copies per strand | 14.14 | 19.50 | 69.91 | 80.95 | 85.42 | 86.86 | 87.07 |
| ERP173549, low fidelity, 25 copies per strand | 14.91 | 20.82 | 68.28 | 79.29 | 83.65 | 85.21 | 85.64 |
| ERP173549, low fidelity, 10 copies per strand | 12.90 | 17.96 | 53.02 | 64.70 | 70.59 | 74.09 | 75.47 |
| ERP173549, low fidelity, 5 copies per strand | 12.47 | 15.66 | 48.05 | 58.10 | 64.51 | 68.28 | 69.89 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.06 | 65.84 | 96.71 | 98.16 | 98.35 | 98.41 | 98.41 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.04 | 48.66 | 89.73 | 98.00 | 98.65 | 98.68 | 98.70 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.60 | 32.55 | 78.99 | 96.20 | 98.18 | 98.27 | 98.29 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 1.59 | 17.34 | 55.69 | 85.48 | 92.17 | 92.92 |
| LCRC, high-fidelity synthesis, Illumina | 85.99 | 87.46 | 99.57 | 99.71 | 99.75 | 99.75 | 99.75 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.49 | 0.89 | 12.75 | 42.78 | 67.19 | 70.38 | 70.59 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.11 | 0.21 | 4.39 | 14.25 | 19.01 | 19.23 | 19.23 |
| LCRC, low-cost synthesis, Illumina | 51.93 | 75.42 | 97.95 | 99.23 | 99.32 | 99.35 | 99.35 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.21 | 49.37 | 90.19 | 98.82 | 99.58 | 99.61 | 99.61 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.18 | 47.72 | 83.35 | 86.53 | 86.63 | 86.63 | 86.63 |
| Ageing series, Genscript, GC content free, not aged, first library | 19.57 | 37.82 | 84.53 | 94.01 | 94.90 | 95.04 | 95.69 |
| Ageing series, Genscript, GC content free, not aged, second library | 15.86 | 31.38 | 81.52 | 92.31 | 93.43 | 93.73 | 94.27 |
| Ageing series, Genscript, GC content 50%, not aged, first library | 14.36 | 33.77 | 85.02 | 97.05 | 98.17 | 98.40 | 99.28 |
| Ageing series, Genscript, GC content 50%, not aged, second library | 13.98 | 32.22 | 84.65 | 96.76 | 97.96 | 98.27 | 99.08 |
| Ageing series, Twist, GC content free, not aged, first library | 49.28 | 52.05 | 96.59 | 98.89 | 99.01 | 99.08 | 99.46 |
| Ageing series, Twist, GC content 50%, not aged, first library | 48.73 | 51.08 | 96.48 | 98.76 | 98.92 | 98.97 | 99.18 |

<details><summary>Errors left, % of bases</summary>

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 5.818 | 5.338 | 1.760 | 0.553 | 0.182 | 0.133 | 0.127 |
| DNAformer, MinION R9.4.1 | 4.302 | 4.072 | 1.100 | 0.353 | 0.156 | 0.126 | 0.121 |
| DNAformer, Illumina | 0.126 | 0.097 | 0.001 | 0.000 | 0.000 | 0.000 | 0.000 |
| ERP173549, high fidelity, 1000 copies per strand | 0.296 | 0.121 | 0.019 | 0.008 | 0.008 | 0.007 | 0.007 |
| ERP173549, high fidelity, 25 copies per strand | 0.452 | 0.330 | 0.089 | 0.051 | 0.030 | 0.028 | 0.028 |
| ERP173549, high fidelity, 10 copies per strand | 0.458 | 0.332 | 0.127 | 0.075 | 0.056 | 0.050 | 0.048 |
| ERP173549, high fidelity, 5 copies per strand | 0.373 | 0.319 | 0.141 | 0.116 | 0.090 | 0.083 | 0.079 |
| ERP173549, high fidelity, 2 copies per strand | 0.365 | 0.313 | 0.172 | 0.150 | 0.134 | 0.127 | 0.124 |
| ERP173549, low fidelity, 1000 copies per strand | 2.057 | 1.373 | 0.311 | 0.159 | 0.120 | 0.110 | 0.110 |
| ERP173549, low fidelity, 50 copies per strand | 2.307 | 1.765 | 0.701 | 0.493 | 0.378 | 0.347 | 0.340 |
| ERP173549, low fidelity, 25 copies per strand | 2.295 | 1.720 | 0.720 | 0.504 | 0.401 | 0.365 | 0.357 |
| ERP173549, low fidelity, 10 copies per strand | 3.688 | 2.549 | 1.475 | 1.141 | 0.973 | 0.874 | 0.822 |
| ERP173549, low fidelity, 5 copies per strand | 2.960 | 2.319 | 1.365 | 1.091 | 0.959 | 0.882 | 0.855 |
| DNA-MGC+ in vitro, six codecs, Illumina | 0.510 | 0.535 | 0.037 | 0.021 | 0.020 | 0.019 | 0.019 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 1.806 | 1.134 | 0.146 | 0.028 | 0.020 | 0.020 | 0.020 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 2.726 | 1.879 | 0.332 | 0.058 | 0.035 | 0.034 | 0.034 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 7.063 | 5.953 | 2.373 | 0.800 | 0.260 | 0.175 | 0.168 |
| LCRC, high-fidelity synthesis, Illumina | 0.126 | 0.099 | 0.002 | 0.001 | 0.001 | 0.001 | 0.001 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 6.418 | 5.737 | 2.382 | 1.027 | 0.571 | 0.531 | 0.529 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 7.373 | 6.825 | 4.267 | 3.511 | 3.379 | 3.376 | 3.376 |
| LCRC, low-cost synthesis, Illumina | 0.705 | 0.345 | 0.027 | 0.009 | 0.008 | 0.008 | 0.008 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 1.906 | 1.249 | 0.137 | 0.016 | 0.008 | 0.008 | 0.008 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 1.430 | 0.964 | 0.262 | 0.223 | 0.223 | 0.223 | 0.223 |
| Ageing series, Genscript, GC content free, not aged, first library | 2.459 | 1.418 | 0.452 | 0.268 | 0.206 | 0.168 | 0.122 |
| Ageing series, Genscript, GC content free, not aged, second library | 2.792 | 1.560 | 0.415 | 0.228 | 0.190 | 0.156 | 0.133 |
| Ageing series, Genscript, GC content 50%, not aged, first library | 2.769 | 1.538 | 0.430 | 0.216 | 0.130 | 0.090 | 0.029 |
| Ageing series, Genscript, GC content 50%, not aged, second library | 2.737 | 1.563 | 0.417 | 0.199 | 0.126 | 0.092 | 0.034 |
| Ageing series, Twist, GC content free, not aged, first library | 0.926 | 0.812 | 0.133 | 0.102 | 0.093 | 0.070 | 0.026 |
| Ageing series, Twist, GC content 50%, not aged, first library | 0.905 | 0.924 | 0.233 | 0.181 | 0.123 | 0.099 | 0.056 |

</details>

<details><summary>The vote alone: recovered exactly, % of the strands with a read</summary>

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 1.70 | 6.17 | 31.48 | 67.97 | 81.02 | 82.14 |
| DNAformer, MinION R9.4.1 | 14.72 | 13.22 | 27.48 | 59.53 | 84.15 | 92.31 | 93.00 |
| DNAformer, Illumina | 89.49 | 89.89 | 99.62 | 99.95 | 99.99 | 99.99 | 99.99 |
| ERP173549, high fidelity, 1000 copies per strand | 89.62 | 90.37 | 98.82 | 99.42 | 99.67 | 99.69 | 99.70 |
| ERP173549, high fidelity, 25 copies per strand | 86.05 | 85.27 | 95.83 | 97.02 | 98.08 | 98.30 | 98.36 |
| ERP173549, high fidelity, 10 copies per strand | 83.58 | 82.85 | 93.88 | 95.74 | 97.05 | 97.47 | 97.75 |
| ERP173549, high fidelity, 5 copies per strand | 83.99 | 83.51 | 92.59 | 94.04 | 95.59 | 95.94 | 96.49 |
| ERP173549, high fidelity, 2 copies per strand | 85.99 | 85.82 | 92.41 | 93.18 | 94.30 | 94.86 | 95.15 |
| ERP173549, low fidelity, 1000 copies per strand | 17.78 | 21.42 | 78.53 | 92.39 | 94.98 | 95.41 | 95.45 |
| ERP173549, low fidelity, 50 copies per strand | 14.71 | 16.86 | 64.90 | 77.33 | 85.99 | 87.93 | 88.46 |
| ERP173549, low fidelity, 25 copies per strand | 15.62 | 17.90 | 63.38 | 75.71 | 84.73 | 86.95 | 87.68 |
| ERP173549, low fidelity, 10 copies per strand | 14.25 | 16.81 | 51.32 | 62.25 | 72.42 | 77.09 | 79.71 |
| ERP173549, low fidelity, 5 copies per strand | 14.31 | 15.44 | 47.85 | 58.14 | 68.29 | 73.13 | 76.06 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.38 | 62.17 | 95.02 | 97.58 | 98.58 | 98.61 | 98.64 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.16 | 42.77 | 73.32 | 93.01 | 98.28 | 98.52 | 98.55 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.70 | 27.30 | 56.34 | 86.86 | 97.35 | 98.08 | 98.12 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 0.98 | 5.11 | 27.44 | 65.78 | 82.56 | 85.39 |
| LCRC, high-fidelity synthesis, Illumina | 86.12 | 86.23 | 99.55 | 99.82 | 99.89 | 99.89 | 99.89 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.50 | 0.56 | 2.73 | 20.04 | 47.31 | 53.02 | 53.25 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.12 | 0.13 | 0.81 | 5.32 | 9.57 | 9.95 | 9.94 |
| LCRC, low-cost synthesis, Illumina | 52.01 | 65.17 | 92.39 | 98.62 | 99.25 | 99.31 | 99.32 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.25 | 38.17 | 65.33 | 91.62 | 98.59 | 98.87 | 98.87 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.94 | 42.21 | 75.69 | 83.65 | 84.73 | 84.75 | 84.75 |
| Ageing series, Genscript, GC content free, not aged, first library | 19.75 | 34.78 | 70.87 | 91.51 | 94.78 | 94.99 | 95.03 |
| Ageing series, Genscript, GC content free, not aged, second library | 16.04 | 28.16 | 67.69 | 89.34 | 92.78 | 92.98 | 93.02 |
| Ageing series, Genscript, GC content 50%, not aged, first library | 14.36 | 29.86 | 66.96 | 92.96 | 97.45 | 98.19 | 98.28 |
| Ageing series, Genscript, GC content 50%, not aged, second library | 13.98 | 28.41 | 66.45 | 92.63 | 97.24 | 97.92 | 98.21 |
| Ageing series, Twist, GC content free, not aged, first library | 49.32 | 47.64 | 94.43 | 96.58 | 98.62 | 98.85 | 99.05 |
| Ageing series, Twist, GC content 50%, not aged, first library | 48.79 | 46.88 | 82.69 | 95.39 | 98.16 | 98.89 | 99.10 |

</details>

### Time

Thread-seconds per 1,000 strands read, vote + length-aware polish.

All pools are still to be re-measured on an idle machine (`run.py --idle`).

NucleOS rows were made with commit 754f386cf689.

<!-- end of tables -->
