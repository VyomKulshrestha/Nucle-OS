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

The runner prints this as a warning. For every pool it also reports the
share of 16-mers that occur in more than one strand: 100% here, and close to
zero for strands that do not overlap.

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

Recovered exactly, % of the strands with a read. All run here on the same reads; best in bold.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 94.60 | **96.60** | 95.00 | 94.90 |  |
| Clustered Nanopore Reads, MinION | 94.10 | **95.96** | 94.95 | 94.33 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.74 | **99.79** | 99.58 | 96.24 |  |
| ERP173549, low fidelity, 1000 copies per strand | **96.95** | 96.81 | 96.21 | 92.69 |  |
| ERP173549, low fidelity, 5 copies per strand | **80.25** | 78.81 |  | 76.69 |  |

### Head to head, at most 10 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads; best in bold.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 91.60 | **92.80** | 92.30 | 90.70 | 55.90 |
| Clustered Nanopore Reads, MinION | 90.65 | **92.69** | 91.75 | 89.87 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.73 | **99.78** | 99.57 | 95.00 |  |
| ERP173549, low fidelity, 1000 copies per strand | **96.60** | 96.53 | 95.96 | 92.45 |  |
| ERP173549, low fidelity, 5 copies per strand | **74.06** | 72.76 |  | 70.15 |  |

### Head to head, at most 5 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads; best in bold.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 72.90 | **73.80** | 67.30 | 67.60 | 20.60 |
| Clustered Nanopore Reads, MinION | 71.43 | **74.13** |  | 68.69 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.63 | **99.76** | 99.04 | 94.94 |  |
| ERP173549, low fidelity, 1000 copies per strand | **95.01** | 94.18 | 88.48 | 90.44 |  |
| ERP173549, low fidelity, 5 copies per strand | **66.70** | 64.13 |  | 61.00 |  |

### Head to head, at most 3 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads; best in bold.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 32.50 | **36.40** | 1.00 | 31.10 | 3.00 |
| Clustered Nanopore Reads, MinION | 31.93 | **37.52** |  | 32.39 |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 | **99.46** | 85.48 | 94.67 |  |
| ERP173549, low fidelity, 1000 copies per strand | **86.72** | 83.00 | 11.86 | 77.60 |  |
| ERP173549, low fidelity, 5 copies per strand | **55.16** | 52.90 |  | 49.42 |  |

### NucleOS and BBS on every pool

Recovered exactly, % of the strands with a read, at most 3, 5 and 10 reads per strand and all.

| Pool | NucleOS, 3 | BBS, 3 | NucleOS, 5 | BBS, 5 | NucleOS, 10 | BBS, 10 | NucleOS, all | BBS, all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 31.93 | **37.52** | 71.43 | **74.13** | 90.65 | **92.69** | 94.10 | **95.96** |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 | **99.46** | 99.63 | **99.76** | 99.73 | **99.78** | 99.74 | **99.79** |
| ERP173549, high fidelity, 2 copies per strand | 93.21 | **93.73** | 94.35 | **94.69** | 95.29 | **95.58** | 96.12 | **96.27** |
| ERP173549, low fidelity, 1000 copies per strand | **86.72** | 83.00 | **95.01** | 94.18 | **96.60** | 96.53 | **96.95** | 96.81 |
| ERP173549, low fidelity, 5 copies per strand | **55.16** | 52.90 | **66.70** | 64.13 | **74.06** | 72.76 | **80.25** | 78.81 |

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

</details>

### Time

Thread-seconds per 1,000 strands read, vote + length-aware polish.

All pools are still to be re-measured on an idle machine (`run.py --idle`).

NucleOS rows were made with commit 754f386cf689.

<!-- end of tables -->
