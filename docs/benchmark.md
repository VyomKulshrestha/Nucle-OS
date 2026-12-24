# Read benchmark

How well this project rebuilds strands from real sequencing reads, on public
datasets, by fixed rules that anyone can repeat. The datasets are pinned by
checksum and downloaded by a script; none of them is in the repository.

## Rules

- **What is scored.** Reads that are already assigned to their strand go in,
  one rebuilt strand comes out. A strand counts as recovered only if it
  equals its reference base for base. Clustering is not part of this
  benchmark; `nucle reads --blind` measures it (see
  [architecture.md](architecture.md#measured-on-real-nanopore-reads)). On
  all of `cnr` it finds 10,823 clusters, 100.00% pure, and recovers 93.84% of
  the strands, against 94.10% with the clusters given.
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

After a change to the vote or the polish, one command scores all of our rows
again and rebuilds the tables, the differences from the other decoders
included, which are not run again. With `--keep` the prepared reads (5.2 GB)
stay for the next time:

```bash
python scripts/benchmark/run.py --keep --write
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

BBS was run on every pool. CPL and ACOR need 10 to 40 minutes a pool here,
and were run on 16 of them, at least one from every dataset, with all reads
and with at most 10, 5 and 3 per strand. The others are further dilutions,
ageing times and base calls of strands that are in the tables, or Illumina
reads of which NucleOS and BBS both rebuild over 98%, and were not thought
worth the time. Trellis BMA needs half an hour for 1,000 strands and was run on that
many of `cnr`.

#### Do they reproduce their published figures?

With all reads, against ACOR's Table S1:

- ACOR gives 94.33% on `cnr` and 98.75% on `dnaformer`'s nanopore reads, the
  published figures to the last digit.
- CPL gives 94.95% and 94.88% in two runs on `cnr`, against 95.01%, and
  98.43% on `dnaformer`, against 98.44%; it makes random choices.
- BBS gives 95.96% on `cnr` against 94.77%, and 98.90% on `dnaformer` against
  98.75%. The difference is the program: the table was made with BBS's first
  version, written in C++, as the command line in its supplement shows, and BBS
  has been rewritten in Rust since. Version 0.2.0, the first in Rust, gives
  95.84% on `cnr` at its own defaults, and another paper (CCP-DP, arXiv
  2610.36559) reports 95.82% for BBS. The settings that changed since move
  little: 0.3.0 gives 95.86% with the old alpha of 1, 95.96% with the old upper
  limit on k, and 95.92% searching in one direction. The authors' notes for
  0.2.0 name better handling of the two ends of a read. We have not run the C++
  version, whose build downloads two other libraries, so that this is the
  reason rests on those notes.
- Trellis BMA gives 70.6% on strands 2,001 to 3,000, where BBS's paper
  reports 69.6% for it on all of them. With ten reads per strand it leaves
  7.4 wrong bases per strand on strands 2,001 to 2,100, where its authors'
  notebook shows 8.0.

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

## Where the comparison is not like for like

- The quoted figures are ACOR's Table S1, by ACOR's authors, who ran the
  other decoders themselves. Clusters, reads and the definition of recovery
  are the same as here, and so is the count of errors left. They shuffled
  the reads of a strand, we keep file order, and CPL looked at 32 reads at
  most. The BBS in it is an older program than the one we ran.
- `dnaformer` keeps only reads whose first 12 bases are right, and `mgcplus`
  only those whose last four are, by the way their publishers sorted them.
  That helps every decoder.
- In `erp173549`, `ageing`, `mgcplus` and `lcrc` we gave reads to strands
  with the references at hand. Real reads have to be clustered first, which
  loses strands these tables do not show.
- Our polish was written with the first 2,000 strands of `cnr` in view and
  checked on the two `erp173549` runs with 1,000 copies per strand. It had
  not seen the other pools, and nothing was changed after they were scored.
- These are strands, not files. A codec's outer code repairs some wrong and
  missing strands, and how many differs from codec to codec.

## Results

**Where NucleOS loses.** On noisy nanopore reads. With all reads BBS is ahead
by 1.5 to 2.2 points on `cnr`, 0.6 to 0.7 on `dnaformer`, 0.9 to 1.6 on the
fast calls of `mgcplus` and 3.6 to 5.0 on those of `lcrc`, and at three reads
per strand by up to 10. ACOR and CPL are ahead there as well, by less, except
ACOR on `cnr` and CPL on `lcrc`, where the difference may be chance; at five
reads and fewer CPL falls behind. BBS is also ahead on the high-fidelity
`erp173549` runs with few copies, by 0.04 to 0.4 points.

**Where it is ahead.** On Illumina reads of strands that were made with many
deletions. In the ageing series it recovers more than BBS on every pool from
GenScript, by 0.3 to 1.2 points with all reads and 4.5 to 10 points at three
reads per strand, and by less on most from Twist. The low-fidelity
`erp173549` runs go the same way at three and five reads. On R10.4.1 reads
with super-accurate calls the two are within 0.3 points of each other. ACOR
loses 2 to 5 points on `erp173549` to short repeats: it follows 9-mers, and
of the 560 strands it gets wrong in the high-fidelity run with 1,000 copies,
at ten reads each, 459 are among the 1,025 the Goldman codec wrote.

**What no decoder can mend.** Of the low-fidelity `erp173549` strands diluted
to 5 nominal copies, 1,457 of 11,293 have no read, and of the rest the best
decoder gets 80% right with a hundred reads each. Those reads are copies of
a few molecules and repeat their errors. The two `erp173549` runs quoted in
the README and in architecture.md are the ones with 1,000 copies, the
easiest of the ten.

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
| Ageing series, GenScript, any GC content, not aged, first library | 12,472 | 110 | 1,065,745 | 86.2 | 2.00% | 0.05% |
| Ageing series, GenScript, any GC content, not aged, second library | 12,472 | 137 | 925,708 | 75.0 | 2.38% | 0.05% |
| Ageing series, GenScript, any GC content, aged 2 days | 12,472 | 112 | 976,908 | 79.0 | 2.30% | 0.05% |
| Ageing series, GenScript, any GC content, aged 4 days | 12,472 | 104 | 1,080,941 | 87.4 | 2.56% | 0.05% |
| Ageing series, GenScript, any GC content, aged 7 days | 12,472 | 103 | 1,078,351 | 87.2 | 2.75% | 0.05% |
| Ageing series, GenScript, 50% GC, not aged, first library | 12,402 | 0 | 1,169,935 | 94.3 | 2.57% | 0.03% |
| Ageing series, GenScript, 50% GC, not aged, second library | 12,402 | 0 | 1,137,014 | 91.7 | 2.58% | 0.03% |
| Ageing series, GenScript, 50% GC, aged 2 days | 12,402 | 0 | 1,045,913 | 84.3 | 2.72% | 0.03% |
| Ageing series, GenScript, 50% GC, aged 4 days | 12,402 | 2 | 1,059,902 | 85.5 | 3.06% | 0.03% |
| Ageing series, GenScript, 50% GC, aged 7 days | 12,402 | 0 | 1,123,976 | 90.6 | 2.92% | 0.03% |
| Ageing series, Twist, any GC content, not aged, first library | 12,000 | 9 | 1,152,303 | 96.1 | 0.94% | 0.02% |
| Ageing series, Twist, any GC content, not aged, second library | 12,000 | 12 | 1,245,240 | 103.9 | 0.96% | 0.02% |
| Ageing series, Twist, any GC content, aged 2 days | 12,000 | 16 | 1,001,819 | 83.6 | 1.08% | 0.02% |
| Ageing series, Twist, any GC content, aged 4 days | 12,000 | 17 | 975,999 | 81.4 | 1.03% | 0.02% |
| Ageing series, Twist, any GC content, aged 7 days | 12,000 | 11 | 1,168,384 | 97.5 | 1.13% | 0.02% |
| Ageing series, Twist, 50% GC, not aged, first library | 12,000 | 13 | 962,070 | 80.3 | 0.89% | 0.03% |
| Ageing series, Twist, 50% GC, not aged, second library | 12,000 | 26 | 1,060,408 | 88.6 | 0.96% | 0.03% |
| Ageing series, Twist, 50% GC, aged 2 days | 12,000 | 18 | 1,105,138 | 92.2 | 1.09% | 0.03% |
| Ageing series, Twist, 50% GC, aged 4 days | 12,000 | 20 | 1,159,589 | 96.8 | 1.18% | 0.03% |
| Ageing series, Twist, 50% GC, aged 7 days | 12,000 | 23 | 1,126,402 | 94.0 | 1.15% | 0.03% |

### All reads, next to published figures

| Dataset | Decoder | Figure | Recovered, % of strands read | Errors left, % of bases |
| --- | --- | --- | ---: | ---: |
| Microsoft CNR | BBS | run here | 95.96 | 0.107 |
| Microsoft CNR | CPL | quoted | 95.01 | 0.138 |
| Microsoft CNR | CPL | run here | 94.88 | 0.137 |
| Microsoft CNR | BBS | quoted | 94.77 | 0.153 |
| Microsoft CNR | ACOR | run here | 94.33 | 0.170 |
| Microsoft CNR | ACOR | quoted | 94.33 | 0.170 |
| Microsoft CNR | **NucleOS, vote + length-aware polish** | run here | 94.10 | 0.127 |
| Microsoft CNR | MUSCLE | quoted | 84.70 | 0.236 |
| Microsoft CNR | **NucleOS, vote** | run here | 82.14 | 0.341 |
| Microsoft CNR | BMALA | quoted | 78.00 | 0.636 |
| Microsoft CNR | VS | quoted | 8.65 | 7.197 |
| DNAFormer nanopore | BBS | run here | 98.90 | 0.115 |
| DNAFormer nanopore | BBS | quoted | 98.75 | 0.126 |
| DNAFormer nanopore | ACOR | quoted | 98.75 | 0.140 |
| DNAFormer nanopore | ACOR | run here | 98.75 | 0.140 |
| DNAFormer nanopore | CPL | quoted | 98.44 | 0.128 |
| DNAFormer nanopore | CPL | run here | 98.43 | 0.116 |
| DNAFormer nanopore | **NucleOS, vote + length-aware polish** | run here | 98.23 | 0.121 |
| DNAFormer nanopore | MUSCLE | quoted | 96.27 | 0.162 |
| DNAFormer nanopore | BMALA | quoted | 93.74 | 0.226 |
| DNAFormer nanopore | **NucleOS, vote** | run here | 93.00 | 0.363 |
| DNAFormer nanopore | VS | quoted | 73.90 | 1.284 |
| DNAFormer Illumina | **NucleOS, vote** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | **NucleOS, vote + length-aware polish** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | BBS | run here | 99.99 | 0.000 |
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
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 94.60 | **96.60** (+0.81 to +3.18) | 95.30 (-0.22 to +1.62) | 94.90 (-0.84 to +1.44) | 70.60 (-26.63 to -21.27) |
| Clustered Nanopore Reads, MinION | 94.10 | **95.96** (+1.48 to +2.24) | 94.88 (+0.48 to +1.09) | 94.33 (-0.15 to +0.61) |  |
| DNAformer, MinION R9.4.1 | 98.23 | **98.90** (+0.60 to +0.72) | 98.43 (+0.15 to +0.24) | 98.75 (+0.46 to +0.58) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.74 | 99.79 (-0.01 to +0.12) | 99.58 (-0.25 to -0.07) | 96.24 (-3.84 to -3.15) |  |
| ERP173549, high fidelity, 2 copies per strand | 96.12 | **96.27** (+0.04 to +0.27) | 95.94 (-0.33 to -0.02) | 94.28 (-2.12 to -1.55) |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.95 | 96.81 (-0.35 to +0.07) | 96.19 (-0.99 to -0.55) | 92.69 (-4.65 to -3.87) |  |
| ERP173549, low fidelity, 5 copies per strand | **80.25** | 78.81 (-1.82 to -1.05) | 79.85 (-0.73 to -0.06) | 76.69 (-3.98 to -3.13) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | **99.07** | 98.91 (-0.28 to -0.05) | 98.89 (-0.29 to -0.07) | 98.88 (-0.31 to -0.07) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 98.76 | 98.66 (-0.22 to +0.03) | 98.49 (-0.39 to -0.14) | 98.65 (-0.23 to +0.02) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 93.49 | **94.72** (+0.89 to +1.57) | 93.90 (+0.12 to +0.68) | 93.91 (+0.05 to +0.78) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.90 | 99.91 (-0.02 to +0.04) | 99.83 (-0.13 to -0.01) | 99.91 (-0.02 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 70.83 | **75.13** (+3.61 to +5.00) | 70.59 (-0.79 to +0.31) | 72.91 (+1.37 to +2.80) |  |
| LCRC, low-cost synthesis, Illumina | **99.51** | 99.40 (-0.18 to -0.03) | 98.85 (-0.81 to -0.51) | 99.41 (-0.17 to -0.02) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 99.72 | 99.75 (-0.03 to +0.09) | 99.32 (-0.52 to -0.28) | 99.73 (-0.06 to +0.08) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.66 | **89.13** (+0.12 to +0.84) | 78.24 (-11.01 to -9.81) | 88.92 (-0.10 to +0.62) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **96.09** | 95.15 (-1.17 to -0.70) | 93.92 (-2.45 to -1.88) | 94.20 (-2.16 to -1.60) |  |

### Head to head, at most 10 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 91.60 | 92.80 (-0.25 to +2.65) | 92.80 (-0.08 to +2.48) | 90.70 (-2.51 to +0.71) | 55.90 (-38.68 to -32.58) |
| Clustered Nanopore Reads, MinION | 90.65 | **92.69** (+1.55 to +2.54) | 91.92 (+0.88 to +1.66) | 89.87 (-1.30 to -0.25) |  |
| DNAformer, MinION R9.4.1 | 96.84 | **98.06** (+1.14 to +1.30) | 97.10 (+0.20 to +0.33) | 97.83 (+0.90 to +1.08) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.73 | 99.78 (-0.02 to +0.11) | 99.57 (-0.25 to -0.07) | 95.00 (-5.12 to -4.33) |  |
| ERP173549, high fidelity, 2 copies per strand | 95.29 | **95.58** (+0.12 to +0.45) | 95.42 (-0.02 to +0.29) | 92.87 (-2.77 to -2.08) |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.60 | 96.53 (-0.31 to +0.17) | 95.94 (-0.90 to -0.42) | 92.45 (-4.53 to -3.75) |  |
| ERP173549, low fidelity, 5 copies per strand | 74.06 | 72.76 (-1.78 to -0.82) | **75.18** (+0.72 to +1.51) | 70.15 (-4.43 to -3.39) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 99.02 | 98.91 (-0.23 to +0.01) | 98.90 (-0.23 to -0.01) | 98.88 (-0.27 to -0.02) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 98.64 | 98.64 (-0.13 to +0.13) | 98.41 (-0.36 to -0.10) | 98.59 (-0.19 to +0.09) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 86.02 | **88.26** (+1.67 to +2.82) | 87.09 (+0.63 to +1.52) | 85.61 (-1.04 to +0.22) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.90 | 99.91 (-0.02 to +0.04) | 99.82 (-0.14 to -0.01) | 99.91 (-0.02 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 67.41 | **71.65** (+3.50 to +4.97) | 66.92 (-1.08 to +0.11) | 68.97 (+0.80 to +2.32) |  |
| LCRC, low-cost synthesis, Illumina | 99.47 | 99.39 (-0.16 to -0.01) | 98.81 (-0.81 to -0.50) | 99.39 (-0.16 to +0.00) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 99.69 | 99.74 (-0.01 to +0.12) | 99.29 (-0.52 to -0.28) | 99.73 (-0.04 to +0.11) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.66 | **89.13** (+0.12 to +0.84) | 78.29 (-10.97 to -9.77) | 88.92 (-0.10 to +0.62) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **95.22** | 94.42 (-1.02 to -0.58) | 93.59 (-1.89 to -1.38) | 94.01 (-1.45 to -0.97) |  |

### Head to head, at most 5 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 72.90 | 73.80 (-1.64 to +3.43) | 66.70 (-8.70 to -3.67) | 67.60 (-8.01 to -2.57) | 20.60 (-55.36 to -49.04) |
| Clustered Nanopore Reads, MinION | 71.43 | **74.13** (+1.86 to +3.53) | 66.73 (-5.51 to -3.90) | 68.69 (-3.62 to -1.87) |  |
| DNAformer, MinION R9.4.1 | 86.14 | **91.35** (+5.04 to +5.39) | 82.22 (-4.13 to -3.72) | 90.51 (+4.19 to +4.55) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.63 | **99.76** (+0.04 to +0.21) | 99.05 (-0.75 to -0.41) | 94.94 (-5.09 to -4.30) |  |
| ERP173549, high fidelity, 2 copies per strand | 94.35 | **94.69** (+0.21 to +0.46) | 92.33 (-2.40 to -1.65) | 92.00 (-2.66 to -2.04) |  |
| ERP173549, low fidelity, 1000 copies per strand | **95.01** | 94.18 (-1.17 to -0.48) | 88.42 (-7.10 to -6.08) | 90.44 (-4.99 to -4.15) |  |
| ERP173549, low fidelity, 5 copies per strand | **66.70** | 64.13 (-3.08 to -2.07) | 48.98 (-18.63 to -16.80) | 61.00 (-6.27 to -5.13) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 98.36 | 98.19 (-0.37 to +0.03) | 97.52 (-1.08 to -0.61) | 97.95 (-0.63 to -0.20) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 96.66 | **97.02** (+0.06 to +0.65) | 93.70 (-3.35 to -2.56) | 96.29 (-0.69 to -0.04) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 56.04 | 56.27 (-0.65 to +1.12) | 47.71 (-9.17 to -7.47) | 51.00 (-5.96 to -4.11) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.86 | 99.86 (-0.03 to +0.05) | 99.65 (-0.30 to -0.11) | 99.86 (-0.04 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 42.92 | **46.02** (+2.24 to +3.97) | 33.22 (-10.52 to -8.87) | 42.47 (-1.32 to +0.43) |  |
| LCRC, low-cost synthesis, Illumina | 99.38 | 99.30 (-0.16 to +0.01) | 97.80 (-1.81 to -1.34) | 99.30 (-0.17 to +0.01) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 98.93 | **99.31** (+0.23 to +0.54) | 96.65 (-2.58 to -1.97) | 99.18 (+0.09 to +0.43) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.55 | **89.00** (+0.09 to +0.81) | 77.30 (-11.87 to -10.63) | 88.77 (-0.15 to +0.58) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **93.86** | 91.00 (-3.21 to -2.49) | 88.08 (-6.22 to -5.32) | 89.12 (-5.16 to -4.32) |  |

### Head to head, at most 3 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder is ahead of every other in the row by an interval that leaves out zero.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 32.50 | **36.40** (+1.08 to +6.70) | 1.50 (-33.90 to -27.98) | 31.10 (-4.25 to +1.46) | 3.00 (-32.28 to -26.60) |
| Clustered Nanopore Reads, MinION | 31.93 | **37.52** (+4.69 to +6.49) | 1.44 (-31.40 to -29.57) | 32.39 (-0.46 to +1.38) |  |
| DNAformer, MinION R9.4.1 | 57.70 | **67.51** (+9.56 to +10.06) | 8.77 (-49.24 to -48.63) | 65.54 (+7.59 to +8.09) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 | **99.46** (+0.12 to +0.34) | 85.49 (-14.38 to -13.08) | 94.67 (-4.94 to -4.16) |  |
| ERP173549, high fidelity, 2 copies per strand | 93.21 | **93.73** (+0.37 to +0.67) | 80.16 (-13.78 to -12.33) | 91.09 (-2.43 to -1.81) |  |
| ERP173549, low fidelity, 1000 copies per strand | **86.72** | 83.00 (-4.30 to -3.14) | 11.92 (-75.62 to -73.96) | 77.60 (-9.77 to -8.47) |  |
| ERP173549, low fidelity, 5 copies per strand | **55.16** | 52.90 (-2.79 to -1.75) | 10.68 (-45.53 to -43.43) | 49.42 (-6.35 to -5.14) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 90.06 | 90.41 (-0.14 to +0.84) | 44.49 (-46.51 to -44.61) | 88.89 (-1.70 to -0.65) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 79.37 | **81.88** (+1.83 to +3.18) | 23.81 (-56.49 to -54.62) | 79.78 (-0.30 to +1.12) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 17.45 | **18.69** (+0.52 to +1.96) | 0.45 (-17.68 to -16.31) | 15.59 (-2.58 to -1.14) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.71 | 99.68 (-0.07 to +0.02) | 77.87 (-22.58 to -21.08) | 99.62 (-0.16 to -0.03) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 12.80 | **14.99** (+1.56 to +2.83) | 0.16 (-13.24 to -12.03) | 13.42 (-0.00 to +1.25) |  |
| LCRC, low-cost synthesis, Illumina | 98.10 | 98.03 (-0.25 to +0.12) | 68.43 (-30.50 to -28.83) | 97.77 (-0.54 to -0.13) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 90.29 | **93.47** (+2.70 to +3.66) | 35.46 (-55.74 to -53.90) | 92.55 (+1.76 to +2.76) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 85.29 | **85.82** (+0.05 to +0.99) | 35.98 (-50.25 to -48.36) | 85.07 (-0.71 to +0.26) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **80.44** | 71.61 (-9.54 to -8.13) | 16.64 (-64.68 to -62.91) | 66.61 (-14.60 to -13.06) |  |

### NucleOS and BBS on all 43 pools

NucleOS / BBS, in the same form as above. The last row counts pools, and 20 of them are the ageing series, which is four sets of strands.

| Pool | 3 reads | 5 reads | 10 reads | all reads |
| --- | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 31.93 / **37.52** (+4.69 to +6.49) | 71.43 / **74.13** (+1.86 to +3.53) | 90.65 / **92.69** (+1.55 to +2.54) | 94.10 / **95.96** (+1.48 to +2.24) |
| DNAformer, MinION R9.4.1 | 57.70 / **67.51** (+9.56 to +10.06) | 86.14 / **91.35** (+5.04 to +5.39) | 96.84 / **98.06** (+1.14 to +1.30) | 98.23 / **98.90** (+0.60 to +0.72) |
| DNAformer, Illumina | 99.91 / 99.91 (-0.02 to +0.01) | 99.99 / 99.99 (-0.00 to +0.00) | 99.99 / 99.99 (-0.00 to +0.00) | 99.99 / 99.99 (-0.00 to +0.00) |
| ERP173549, high fidelity, 1000 copies per strand | 99.22 / **99.46** (+0.12 to +0.34) | 99.63 / **99.76** (+0.04 to +0.21) | 99.73 / 99.78 (-0.02 to +0.11) | 99.74 / 99.79 (-0.01 to +0.12) |
| ERP173549, high fidelity, 25 copies per strand | 97.62 / **98.13** (+0.35 to +0.67) | 98.73 / **99.04** (+0.19 to +0.43) | 99.29 / **99.46** (+0.07 to +0.27) | 99.43 / **99.53** (+0.04 to +0.18) |
| ERP173549, high fidelity, 10 copies per strand | 95.17 / **95.90** (+0.55 to +0.91) | 97.33 / **97.73** (+0.26 to +0.54) | 98.19 / **98.58** (+0.25 to +0.54) | 98.71 / **98.98** (+0.15 to +0.38) |
| ERP173549, high fidelity, 5 copies per strand | 93.75 / **94.14** (+0.25 to +0.54) | 95.53 / **95.82** (+0.17 to +0.39) | 96.75 / 96.78 (-0.13 to +0.18) | 97.34 / **97.55** (+0.10 to +0.31) |
| ERP173549, high fidelity, 2 copies per strand | 93.21 / **93.73** (+0.37 to +0.67) | 94.35 / **94.69** (+0.21 to +0.46) | 95.29 / **95.58** (+0.12 to +0.45) | 96.12 / **96.27** (+0.04 to +0.27) |
| ERP173549, low fidelity, 1000 copies per strand | **86.72** / 83.00 (-4.30 to -3.14) | **95.01** / 94.18 (-1.17 to -0.48) | 96.60 / 96.53 (-0.31 to +0.17) | 96.95 / 96.81 (-0.35 to +0.07) |
| ERP173549, low fidelity, 50 copies per strand | **72.74** / 68.78 (-4.53 to -3.39) | **84.23** / 82.38 (-2.29 to -1.41) | 88.88 / 88.85 (-0.37 to +0.31) | 90.60 / 90.76 (-0.14 to +0.45) |
| ERP173549, low fidelity, 25 copies per strand | **71.51** / 68.07 (-4.00 to -2.88) | **83.04** / 81.14 (-2.33 to -1.47) | 87.61 / 87.81 (-0.15 to +0.56) | 89.69 / **90.21** (+0.23 to +0.81) |
| ERP173549, low fidelity, 10 copies per strand | **58.56** / 56.66 (-2.44 to -1.35) | **71.47** / 69.38 (-2.59 to -1.60) | 77.97 / 77.61 (-0.83 to +0.10) | **83.36** / 82.87 (-0.88 to -0.10) |
| ERP173549, low fidelity, 5 copies per strand | **55.16** / 52.90 (-2.79 to -1.75) | **66.70** / 64.13 (-3.08 to -2.07) | **74.06** / 72.76 (-1.78 to -0.82) | **80.25** / 78.81 (-1.82 to -1.05) |
| DNA-MGC+ in vitro, six codecs, Illumina | **97.19** / 96.79 (-0.55 to -0.23) | **98.64** / 98.49 (-0.25 to -0.06) | **98.84** / 98.72 (-0.21 to -0.03) | **98.90** / 98.74 (-0.24 to -0.08) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 90.06 / 90.41 (-0.14 to +0.84) | 98.36 / 98.19 (-0.37 to +0.03) | 99.02 / 98.91 (-0.23 to +0.01) | **99.07** / 98.91 (-0.28 to -0.05) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 79.37 / **81.88** (+1.83 to +3.18) | 96.66 / **97.02** (+0.06 to +0.65) | 98.64 / 98.64 (-0.13 to +0.13) | 98.76 / 98.66 (-0.22 to +0.03) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 17.45 / **18.69** (+0.52 to +1.96) | 56.04 / 56.27 (-0.65 to +1.12) | 86.02 / **88.26** (+1.67 to +2.82) | 93.49 / **94.72** (+0.89 to +1.57) |
| LCRC, high-fidelity synthesis, Illumina | 99.71 / 99.68 (-0.07 to +0.02) | 99.86 / 99.86 (-0.03 to +0.05) | 99.90 / 99.91 (-0.02 to +0.04) | 99.90 / 99.91 (-0.02 to +0.04) |
| LCRC, high-fidelity synthesis, MinION, fast calls | 12.80 / **14.99** (+1.56 to +2.83) | 42.92 / **46.02** (+2.24 to +3.97) | 67.41 / **71.65** (+3.50 to +4.97) | 70.83 / **75.13** (+3.61 to +5.00) |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 4.74 / **5.27** (+0.09 to +0.97) | 15.37 / **16.44** (+0.43 to +1.70) | 20.51 / **22.38** (+1.23 to +2.52) | 20.74 / **22.66** (+1.28 to +2.56) |
| LCRC, low-cost synthesis, Illumina | 98.10 / 98.03 (-0.25 to +0.12) | 99.38 / 99.30 (-0.16 to +0.01) | **99.47** / 99.39 (-0.16 to -0.01) | **99.51** / 99.40 (-0.18 to -0.03) |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 90.29 / **93.47** (+2.70 to +3.66) | 98.93 / **99.31** (+0.23 to +0.54) | 99.69 / 99.74 (-0.01 to +0.12) | 99.72 / 99.75 (-0.03 to +0.09) |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 85.29 / **85.82** (+0.05 to +0.99) | 88.55 / **89.00** (+0.09 to +0.81) | 88.66 / **89.13** (+0.12 to +0.84) | 88.66 / **89.13** (+0.12 to +0.84) |
| Ageing series, GenScript, any GC content, not aged, first library | **85.28** / 80.21 (-5.67 to -4.48) | **94.85** / 93.10 (-2.04 to -1.45) | **95.75** / 95.08 (-0.86 to -0.46) | **96.54** / 95.63 (-1.13 to -0.68) |
| Ageing series, GenScript, any GC content, not aged, second library | **82.42** / 74.48 (-8.60 to -7.29) | **93.34** / 91.11 (-2.57 to -1.88) | **94.47** / 93.81 (-0.90 to -0.43) | **95.31** / 94.41 (-1.16 to -0.66) |
| Ageing series, GenScript, any GC content, aged 2 days | **82.44** / 75.05 (-8.05 to -6.73) | **93.83** / 91.76 (-2.41 to -1.75) | **94.85** / 94.30 (-0.77 to -0.33) | **95.65** / 94.79 (-1.10 to -0.61) |
| Ageing series, GenScript, any GC content, aged 4 days | **81.41** / 72.73 (-9.37 to -8.00) | **93.93** / 91.21 (-3.06 to -2.37) | **95.39** / 94.59 (-1.01 to -0.59) | **96.34** / 95.36 (-1.21 to -0.75) |
| Ageing series, GenScript, any GC content, aged 7 days | **80.44** / 71.61 (-9.54 to -8.13) | **93.86** / 91.00 (-3.21 to -2.49) | **95.22** / 94.42 (-1.02 to -0.58) | **96.09** / 95.15 (-1.17 to -0.70) |
| Ageing series, GenScript, 50% GC, not aged, first library | **85.02** / 77.20 (-8.47 to -7.17) | **97.05** / 94.82 (-2.53 to -1.94) | **98.17** / 97.93 (-0.35 to -0.13) | **99.28** / 98.82 (-0.61 to -0.31) |
| Ageing series, GenScript, 50% GC, not aged, second library | **84.65** / 76.90 (-8.41 to -7.08) | **96.76** / 94.50 (-2.56 to -1.96) | **97.96** / 97.61 (-0.47 to -0.23) | **99.08** / 98.39 (-0.86 to -0.53) |
| Ageing series, GenScript, 50% GC, aged 2 days | **83.51** / 74.93 (-9.26 to -7.89) | **96.75** / 94.36 (-2.69 to -2.08) | **98.13** / 97.73 (-0.53 to -0.26) | **99.12** / 98.49 (-0.80 to -0.46) |
| Ageing series, GenScript, 50% GC, aged 4 days | **81.15** / 71.98 (-9.88 to -8.46) | **96.21** / 93.31 (-3.26 to -2.53) | **98.34** / 97.74 (-0.76 to -0.43) | **99.40** / 98.63 (-0.94 to -0.59) |
| Ageing series, GenScript, 50% GC, aged 7 days | **81.41** / 72.75 (-9.38 to -7.96) | **96.65** / 93.79 (-3.20 to -2.51) | **98.14** / 97.85 (-0.42 to -0.16) | **99.18** / 98.69 (-0.65 to -0.32) |
| Ageing series, Twist, any GC content, not aged, first library | **96.66** / 95.79 (-1.13 to -0.62) | 98.97 / 98.92 (-0.13 to +0.03) | 99.08 / 99.12 (-0.01 to +0.08) | **99.53** / 99.32 (-0.32 to -0.11) |
| Ageing series, Twist, any GC content, not aged, second library | **96.15** / 95.60 (-0.78 to -0.30) | 98.78 / 98.70 (-0.17 to +0.01) | 99.04 / 99.07 (-0.03 to +0.10) | **99.51** / 99.31 (-0.30 to -0.10) |
| Ageing series, Twist, any GC content, aged 2 days | **96.26** / 95.05 (-1.47 to -0.95) | **98.85** / 98.73 (-0.22 to -0.01) | 99.07 / 99.06 (-0.07 to +0.04) | **99.57** / 99.23 (-0.46 to -0.22) |
| Ageing series, Twist, any GC content, aged 4 days | **96.19** / 95.42 (-1.03 to -0.51) | **98.87** / 98.66 (-0.30 to -0.10) | 99.09 / 99.03 (-0.12 to +0.00) | **99.45** / 99.25 (-0.30 to -0.10) |
| Ageing series, Twist, any GC content, aged 7 days | **95.80** / 94.39 (-1.70 to -1.12) | **98.83** / 98.68 (-0.25 to -0.05) | 99.02 / 99.00 (-0.08 to +0.03) | **99.39** / 99.24 (-0.25 to -0.05) |
| Ageing series, Twist, 50% GC, not aged, first library | 96.59 / 96.45 (-0.34 to +0.05) | 98.87 / 98.85 (-0.09 to +0.05) | 99.02 / 99.04 (-0.05 to +0.08) | 99.29 / 99.24 (-0.13 to +0.03) |
| Ageing series, Twist, 50% GC, not aged, second library | **96.37** / 95.71 (-0.89 to -0.43) | 98.91 / 98.86 (-0.13 to +0.04) | 99.05 / 99.04 (-0.05 to +0.03) | **99.39** / 99.19 (-0.29 to -0.11) |
| Ageing series, Twist, 50% GC, aged 2 days | **96.24** / 95.19 (-1.31 to -0.79) | **98.78** / 98.60 (-0.27 to -0.10) | 98.94 / 98.91 (-0.07 to +0.00) | **99.40** / 99.14 (-0.37 to -0.15) |
| Ageing series, Twist, 50% GC, aged 4 days | **96.09** / 94.77 (-1.58 to -1.04) | **98.75** / 98.57 (-0.28 to -0.07) | 98.96 / 98.91 (-0.10 to +0.02) | **99.47** / 99.23 (-0.34 to -0.13) |
| Ageing series, Twist, 50% GC, aged 7 days | **95.59** / 94.83 (-1.04 to -0.48) | **98.82** / 98.65 (-0.27 to -0.08) | 99.04 / 99.01 (-0.08 to +0.03) | **99.47** / 99.27 (-0.29 to -0.09) |
| **Pools ahead beyond chance** | 25 / 13 | 22 / 12 | 13 / 9 | 24 / 11 |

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
| Ageing series, GenScript, any GC content, not aged, first library | 19.75 | 38.16 | 85.28 | 94.85 | 95.75 | 95.89 | 96.54 |
| Ageing series, GenScript, any GC content, not aged, second library | 16.04 | 31.73 | 82.42 | 93.34 | 94.47 | 94.77 | 95.31 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.87 | 31.42 | 82.44 | 93.83 | 94.85 | 95.09 | 95.65 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.85 | 28.35 | 81.41 | 93.93 | 95.39 | 95.73 | 96.34 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.20 | 27.64 | 80.44 | 93.86 | 95.22 | 95.50 | 96.09 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 33.77 | 85.02 | 97.05 | 98.17 | 98.40 | 99.28 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 32.22 | 84.65 | 96.76 | 97.96 | 98.27 | 99.08 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 30.55 | 83.51 | 96.75 | 98.13 | 98.34 | 99.12 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 28.16 | 81.15 | 96.21 | 98.34 | 98.82 | 99.40 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 27.25 | 81.41 | 96.65 | 98.14 | 98.38 | 99.18 |
| Ageing series, Twist, any GC content, not aged, first library | 49.32 | 52.09 | 96.66 | 98.97 | 99.08 | 99.16 | 99.53 |
| Ageing series, Twist, any GC content, not aged, second library | 45.35 | 46.91 | 96.15 | 98.78 | 99.04 | 99.13 | 99.51 |
| Ageing series, Twist, any GC content, aged 2 days | 43.83 | 46.30 | 96.26 | 98.85 | 99.07 | 99.17 | 99.57 |
| Ageing series, Twist, any GC content, aged 4 days | 41.84 | 43.50 | 96.19 | 98.87 | 99.09 | 99.19 | 99.45 |
| Ageing series, Twist, any GC content, aged 7 days | 41.24 | 43.66 | 95.80 | 98.83 | 99.02 | 99.10 | 99.39 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.79 | 51.14 | 96.59 | 98.87 | 99.02 | 99.08 | 99.29 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.14 | 47.44 | 96.37 | 98.91 | 99.05 | 99.09 | 99.39 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.70 | 45.73 | 96.24 | 98.78 | 98.94 | 98.97 | 99.40 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.56 | 42.90 | 96.09 | 98.75 | 98.96 | 98.96 | 99.47 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.08 | 41.75 | 95.59 | 98.82 | 99.04 | 99.13 | 99.47 |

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
| Ageing series, GenScript, any GC content, not aged, first library | 19.57 | 37.82 | 84.53 | 94.01 | 94.90 | 95.04 | 95.69 |
| Ageing series, GenScript, any GC content, not aged, second library | 15.86 | 31.38 | 81.52 | 92.31 | 93.43 | 93.73 | 94.27 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.72 | 31.13 | 81.70 | 92.99 | 93.99 | 94.24 | 94.79 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.73 | 28.11 | 80.73 | 93.14 | 94.60 | 94.93 | 95.53 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.09 | 27.41 | 79.78 | 93.08 | 94.44 | 94.72 | 95.29 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 33.77 | 85.02 | 97.05 | 98.17 | 98.40 | 99.28 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 32.22 | 84.65 | 96.76 | 97.96 | 98.27 | 99.08 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 30.55 | 83.51 | 96.75 | 98.13 | 98.34 | 99.12 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 28.16 | 81.13 | 96.19 | 98.32 | 98.81 | 99.38 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 27.25 | 81.41 | 96.65 | 98.14 | 98.38 | 99.18 |
| Ageing series, Twist, any GC content, not aged, first library | 49.28 | 52.05 | 96.59 | 98.89 | 99.01 | 99.08 | 99.46 |
| Ageing series, Twist, any GC content, not aged, second library | 45.30 | 46.87 | 96.05 | 98.68 | 98.94 | 99.03 | 99.41 |
| Ageing series, Twist, any GC content, aged 2 days | 43.77 | 46.23 | 96.13 | 98.72 | 98.94 | 99.03 | 99.44 |
| Ageing series, Twist, any GC content, aged 4 days | 41.78 | 43.44 | 96.05 | 98.72 | 98.95 | 99.05 | 99.31 |
| Ageing series, Twist, any GC content, aged 7 days | 41.20 | 43.62 | 95.71 | 98.74 | 98.93 | 99.01 | 99.30 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.73 | 51.08 | 96.48 | 98.76 | 98.92 | 98.97 | 99.18 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.04 | 47.34 | 96.16 | 98.69 | 98.83 | 98.88 | 99.17 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.63 | 45.66 | 96.10 | 98.63 | 98.79 | 98.82 | 99.25 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.49 | 42.83 | 95.92 | 98.58 | 98.79 | 98.80 | 99.30 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.00 | 41.67 | 95.41 | 98.63 | 98.85 | 98.94 | 99.28 |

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
| Ageing series, GenScript, any GC content, not aged, first library | 2.459 | 1.418 | 0.452 | 0.268 | 0.206 | 0.168 | 0.122 |
| Ageing series, GenScript, any GC content, not aged, second library | 2.792 | 1.560 | 0.415 | 0.228 | 0.190 | 0.156 | 0.133 |
| Ageing series, GenScript, any GC content, aged 2 days | 2.764 | 1.698 | 0.511 | 0.296 | 0.244 | 0.206 | 0.167 |
| Ageing series, GenScript, any GC content, aged 4 days | 2.946 | 1.715 | 0.443 | 0.233 | 0.179 | 0.148 | 0.113 |
| Ageing series, GenScript, any GC content, aged 7 days | 3.161 | 1.911 | 0.479 | 0.241 | 0.183 | 0.161 | 0.135 |
| Ageing series, GenScript, 50% GC, not aged, first library | 2.769 | 1.538 | 0.430 | 0.216 | 0.130 | 0.090 | 0.029 |
| Ageing series, GenScript, 50% GC, not aged, second library | 2.737 | 1.563 | 0.417 | 0.199 | 0.126 | 0.092 | 0.034 |
| Ageing series, GenScript, 50% GC, aged 2 days | 2.868 | 1.675 | 0.429 | 0.194 | 0.122 | 0.095 | 0.043 |
| Ageing series, GenScript, 50% GC, aged 4 days | 3.236 | 1.839 | 0.395 | 0.134 | 0.072 | 0.036 | 0.016 |
| Ageing series, GenScript, 50% GC, aged 7 days | 3.135 | 1.897 | 0.477 | 0.197 | 0.116 | 0.087 | 0.035 |
| Ageing series, Twist, any GC content, not aged, first library | 0.926 | 0.812 | 0.133 | 0.102 | 0.093 | 0.070 | 0.026 |
| Ageing series, Twist, any GC content, not aged, second library | 0.989 | 1.017 | 0.228 | 0.171 | 0.122 | 0.083 | 0.035 |
| Ageing series, Twist, any GC content, aged 2 days | 1.091 | 0.937 | 0.136 | 0.100 | 0.077 | 0.052 | 0.024 |
| Ageing series, Twist, any GC content, aged 4 days | 1.044 | 1.048 | 0.211 | 0.149 | 0.103 | 0.075 | 0.042 |
| Ageing series, Twist, any GC content, aged 7 days | 1.128 | 0.984 | 0.137 | 0.095 | 0.085 | 0.066 | 0.030 |
| Ageing series, Twist, 50% GC, not aged, first library | 0.905 | 0.924 | 0.233 | 0.181 | 0.123 | 0.099 | 0.056 |
| Ageing series, Twist, 50% GC, not aged, second library | 0.965 | 0.997 | 0.232 | 0.170 | 0.129 | 0.086 | 0.051 |
| Ageing series, Twist, 50% GC, aged 2 days | 1.070 | 0.914 | 0.144 | 0.116 | 0.095 | 0.087 | 0.027 |
| Ageing series, Twist, 50% GC, aged 4 days | 1.165 | 1.025 | 0.150 | 0.117 | 0.098 | 0.088 | 0.027 |
| Ageing series, Twist, 50% GC, aged 7 days | 1.176 | 1.195 | 0.244 | 0.174 | 0.126 | 0.088 | 0.033 |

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
| Ageing series, GenScript, any GC content, not aged, first library | 19.75 | 34.78 | 70.87 | 91.51 | 94.78 | 94.99 | 95.03 |
| Ageing series, GenScript, any GC content, not aged, second library | 16.04 | 28.16 | 67.69 | 89.34 | 92.78 | 92.98 | 93.02 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.87 | 28.37 | 67.10 | 89.55 | 93.69 | 94.02 | 94.10 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.85 | 24.91 | 66.73 | 89.57 | 93.87 | 94.19 | 94.24 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.20 | 24.74 | 65.15 | 89.65 | 93.74 | 94.02 | 94.00 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 29.86 | 66.96 | 92.96 | 97.45 | 98.19 | 98.28 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 28.41 | 66.45 | 92.63 | 97.24 | 97.92 | 98.21 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 26.88 | 65.51 | 92.56 | 97.35 | 98.01 | 98.18 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 24.25 | 62.99 | 90.32 | 96.31 | 97.49 | 97.62 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 23.86 | 62.68 | 91.99 | 97.31 | 97.98 | 98.29 |
| Ageing series, Twist, any GC content, not aged, first library | 49.32 | 47.64 | 94.43 | 96.58 | 98.62 | 98.85 | 99.05 |
| Ageing series, Twist, any GC content, not aged, second library | 45.35 | 43.77 | 82.99 | 95.70 | 98.14 | 98.86 | 99.25 |
| Ageing series, Twist, any GC content, aged 2 days | 43.83 | 41.85 | 93.83 | 96.39 | 98.46 | 98.81 | 98.96 |
| Ageing series, Twist, any GC content, aged 4 days | 41.84 | 40.62 | 82.44 | 95.48 | 98.23 | 98.97 | 99.30 |
| Ageing series, Twist, any GC content, aged 7 days | 41.24 | 39.29 | 93.34 | 96.41 | 98.35 | 98.71 | 98.94 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.79 | 46.88 | 82.69 | 95.39 | 98.16 | 98.89 | 99.10 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.14 | 43.71 | 82.25 | 95.31 | 97.95 | 98.86 | 99.21 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.70 | 42.03 | 94.32 | 97.05 | 98.51 | 98.69 | 98.82 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.56 | 38.87 | 93.77 | 96.84 | 98.51 | 98.66 | 98.86 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.08 | 38.43 | 80.67 | 94.75 | 97.95 | 98.82 | 99.25 |

</details>

### Time

Thread-seconds per 1,000 strands read, vote + length-aware polish.

All pools are still to be re-measured on an idle machine (`run.py --idle`).

NucleOS rows were made with commit 754f386cf689.

<!-- end of tables -->
