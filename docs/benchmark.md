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
  all of `cnr` it recovers 94.35% of the strands, against 94.48% with the
  clusters given.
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
- **Two decoders.** `vote` is the likeliest path through the graph of the
  aligned reads. `vote + length-aware polish` fits it to the known length, and
  is what `nucle reads` runs. Both are as described in architecture.md, with
  no setting changed for any dataset.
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
gets a line of As. Of a strand with more than 32 reads CPL draws 32 at
random, so there it works from fewer reads than the others. It does so, and
breaks ties, with a seed taken from the clock: its share on `cnr` moved by
0.07 points between two runs with all reads and by 0.17 with ten. BBS and
ACOR give the same answers every time.

NucleOS and BBS were run on all 43 pools. CPL and ACOR need 10 to 40 minutes
a pool here, and were run on 15 of them, at least one from every dataset,
with all reads and with at most 10, 5 and 3 per strand. The others are further dilutions,
ageing times and base calls of strands that are in the tables, or Illumina
reads of which NucleOS and BBS both rebuild over 98%, and were not thought
worth the time. Trellis BMA needs half an hour for 1,000 strands and was run
on that many of `cnr`; the row it stands in gives the others on the same
1,000.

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
- Strands that overlap also fail together: two that share half their length
  or more are both wrong 5.3 times as often as chance would have it for
  NucleOS, and 3.6 times for BBS. Allowing for that, BBS's lead with all
  reads is 1.06 to 1.91 points, where the tables below, which take strands as
  independent, give 1.11 to 1.85. `cnr_cycle.py` works out both. Nothing said
  below changes with it.

The runner prints a warning that the strands overlap.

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
- Our decoder has seen some of these reads before. The polish was written
  with the first 2,000 strands of `cnr` in view. The consensus under it was
  worked out on all of `cnr` and on up to 2,000 strands of each of eleven
  other pools: the four of `mgcplus`, the six of `lcrc` but for the real-time
  run, and the two `erp173549` runs with 10 copies per strand. The two with
  1,000 copies were decoded on the way as well. All of these were scored more
  than once before the work was done, so our figures on `cnr`, `mgcplus`,
  `lcrc` and `erp173549` are not a test on unseen reads. `dnaformer` and the
  ageing series were not used.
- These are strands, not files. A codec's outer code repairs some wrong and
  missing strands, and how many differs from codec to codec.

## Results

Points are percentage points of the strands read, given as 95% intervals;
over several pools, from the lowest end to the highest. With some 400
comparisons on this page, about 20 such intervals would leave out zero by
chance alone. So "leads" and "ahead" mean that a 99.9% interval leaves out
zero too, "marginal" that only the 95% interval does, and "level" that
neither does. [Below](#which-differences-count) is the rule in full.

**Where NucleOS is ahead.** Mostly on Illumina reads of strands made with
many deletions. The reads of the ageing series lack 1.6 to 2.0 bases in 100
on the pools from GenScript and 0.1 to 0.3 on those from Twist, as
`scripts/benchmark/error_kinds.py` counts them. On all ten GenScript pools it
leads BBS with all reads, by 0.30 to 1.29 points, and at two, three (6.18 to
11.37) and five reads per strand; at ten it leads on eight and is marginally
ahead on two. On those from Twist it leads on eight of ten with all reads, by
0.07 to 0.42, and at ten reads the two are level on nine. The low-fidelity
`erp173549` runs lack 0.8 to 2.5 bases in 100, against 0.1 to 0.3 on the
high-fidelity ones. It leads BBS on all five at three and at five reads per
strand, by 0.52 to 4.78, and with all reads on the two with the fewest
copies; the other three are level. Of the PromethION R10.4.1 reads with
super-accurate calls it recovers 99.10%, a lead on ACOR (0.09 to 0.33) and
marginally more than BBS and CPL.

With all reads it leads BBS on 21 of the 43 pools and BBS leads on 7; on 3
more it is marginally ahead, on 4 marginally behind, and 8 are level. But 20
of the 43 are the ageing series, and 18 of the 21 leads are there.

**Where others are ahead.**

- Noisy nanopore reads. With all reads BBS leads by 1.11 to 1.85 points on
  `cnr`, 0.52 to 0.64 on `dnaformer`, 0.60 to 1.28 on the fast calls of
  `mgcplus` and 2.79 to 4.18 on those of `lcrc`. At three reads per strand
  its lead is 9.00 to 9.49 on `dnaformer` and 2.32 to 3.70 on the
  high-accuracy calls of `mgcplus`. ACOR leads on `dnaformer` by 0.38 to
  0.50, and by 7.03 to 7.53 at three reads, and on the fast calls of `lcrc`
  by 0.54 to 1.98; it is level on `cnr` and the fast calls of `mgcplus`. CPL
  is marginally ahead on `cnr`, by 0.11 to 0.69, and on `dnaformer`, by 0.07
  to 0.16. At five reads and fewer it leads nowhere and is behind on almost
  every pool.
- One or two reads per strand. With one read BBS leads on 20 pools, by up to
  2.32 points, is marginally ahead on 4 and behind on none: it fits a single
  read to the length of the strand, where ours hands it back as it is. With
  two it leads on 19, by up to 10.53 points, and NucleOS on 12, by up to
  9.99.
- High-fidelity Illumina reads. BBS leads on all five high-fidelity
  `erp173549` runs at three reads per strand, by 0.10 to 0.69 points, and on
  four of them at five. With all reads it leads on the run with 10 copies, by
  0.11 to 0.33, and is marginally ahead on those with 25, 5 and 2.
- The low-cost pool of `lcrc`. On its super-accurate nanopore calls BBS leads
  by 2.68 to 3.64 points at three reads per strand and ACOR by 1.73 to 2.75.
  With all reads BBS is marginally ahead there, by 0.01 to 0.14. After ageing
  BBS leads with all reads, by 0.24 to 0.94, and ACOR is marginally ahead, by
  0.02 to 0.73.
- At ten reads per strand CPL leads on the low-fidelity `erp173549` run with
  5 copies, by 0.66 to 1.44 points.

ACOR loses 1.55 to 4.69 points on `erp173549` with all reads, to short
repeats: it follows 9-mers, and of the 560 strands it gets wrong in the
high-fidelity run with 1,000 copies, at ten reads each, 459 are among the
1,025 the Goldman codec wrote.

**What the newest consensus changed.** These rows are from the decoder of
commit dbd1ddf; the rows before them were those of v0.1.98. Strand by strand
on the same reads, and by the same rule, 7 of the 43 pools are better with all
reads, by up to 1.16 points, 4 are marginally better and none is worse. At
two reads per strand 16 are better and 15 worse, the super-accurate calls of
`lcrc` the most, by 1.76 to 2.48 points. Next to the other decoders:

- With all reads BBS led on the low-fidelity `erp173549` run with 25 copies,
  and is now level. CPL led on `cnr` and `dnaformer` and is now marginally
  ahead. We were level with CPL on the fast calls of `lcrc` and now lead.
- With all reads we were level with BBS on the super-accurate calls of
  `lcrc`, and with ACOR on its aged pool, and are now marginally behind. BBS
  was marginally ahead on that aged pool and now leads. With fewer reads we also fell marginally behind ACOR on the high-accuracy calls
  of `mgcplus` (three) and BBS on the Illumina reads of the low-cost `lcrc`
  pool (two).
- BBS led on `cnr` at five reads per strand, and on the fast calls of
  `mgcplus` at three, and both are now level.

**What no decoder can mend.** Of the low-fidelity `erp173549` strands diluted
to 5 nominal copies, 1,457 of 11,293 have no read, and of the rest the best
decoder gets 80.30% right with a hundred reads each. Those reads are copies of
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
| Microsoft CNR | **NucleOS, vote + length-aware polish** | run here | 94.48 | 0.116 |
| Microsoft CNR | ACOR | run here | 94.33 | 0.170 |
| Microsoft CNR | ACOR | quoted | 94.33 | 0.170 |
| Microsoft CNR | MUSCLE | quoted | 84.70 | 0.236 |
| Microsoft CNR | **NucleOS, vote** | run here | 84.19 | 0.229 |
| Microsoft CNR | BMALA | quoted | 78.00 | 0.636 |
| Microsoft CNR | VS | quoted | 8.65 | 7.197 |
| DNAFormer nanopore | BBS | run here | 98.90 | 0.115 |
| DNAFormer nanopore | BBS | quoted | 98.75 | 0.126 |
| DNAFormer nanopore | ACOR | quoted | 98.75 | 0.140 |
| DNAFormer nanopore | ACOR | run here | 98.75 | 0.140 |
| DNAFormer nanopore | CPL | quoted | 98.44 | 0.128 |
| DNAFormer nanopore | CPL | run here | 98.43 | 0.116 |
| DNAFormer nanopore | **NucleOS, vote + length-aware polish** | run here | 98.32 | 0.119 |
| DNAFormer nanopore | **NucleOS, vote** | run here | 96.45 | 0.154 |
| DNAFormer nanopore | MUSCLE | quoted | 96.27 | 0.162 |
| DNAFormer nanopore | BMALA | quoted | 93.74 | 0.226 |
| DNAFormer nanopore | VS | quoted | 73.90 | 1.284 |
| DNAFormer Illumina | **NucleOS, vote + length-aware polish** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | BBS | run here | 99.99 | 0.000 |
| DNAFormer Illumina | **NucleOS, vote** | run here | 99.99 | 0.000 |
| DNAFormer Illumina | MUSCLE | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | BMALA | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | VS | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | CPL | quoted | 99.99 | 0.000 |
| DNAFormer Illumina | BBS | quoted | 99.94 | 0.008 |
| DNAFormer Illumina | ACOR | quoted | 99.92 | 0.010 |

### Which differences count

The brackets below hold 394 different intervals of 95%. Were no decoder better than another, about 20 of them would leave out zero all the same. So a lead counts only where a 99.9% interval leaves out zero too, which fewer than one would by chance. A difference that only the 95% interval shows is called marginal, and anything less level. CPL makes random choices, so its intervals must also leave out what its share moved between two runs on `cnr`: 0.07 points with all reads and 0.17 with ten, which stands for fewer as well. All this is decided before rounding, so an end printed as 0.00 can lie on either side of zero.

### Head to head, all reads

Recovered exactly, % of the strands with a read. All run here on the same reads, except that CPL uses at most 32 of a strand's, drawn at random. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder has a lead on every other in the row, by the rule above.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 94.50 | 96.60 (+0.93 to +3.26) | 95.30 (-0.10 to +1.69) | 94.90 (-0.72 to +1.52) | 70.60 (-26.53 to -21.18) |
| Clustered Nanopore Reads, MinION | 94.48 | **95.96** (+1.11 to +1.85) | 94.88 (+0.11 to +0.69) | 94.33 (-0.53 to +0.23) |  |
| DNAformer, MinION R9.4.1 | 98.32 | **98.90** (+0.52 to +0.64) | 98.43 (+0.07 to +0.16) | 98.75 (+0.38 to +0.50) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.75 | 99.79 (-0.02 to +0.11) | 99.58 (-0.26 to -0.08) | 96.24 (-3.85 to -3.16) |  |
| ERP173549, high fidelity, 2 copies per strand | 96.12 | 96.27 (+0.04 to +0.27) | 95.94 (-0.33 to -0.02) | 94.28 (-2.12 to -1.55) |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.99 | 96.81 (-0.39 to +0.03) | 96.19 (-1.02 to -0.58) | 92.69 (-4.69 to -3.90) |  |
| ERP173549, low fidelity, 5 copies per strand | 80.30 | 78.81 (-1.87 to -1.10) | 79.85 (-0.77 to -0.12) | 76.69 (-4.04 to -3.18) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 99.10 | 98.91 (-0.30 to -0.07) | 98.89 (-0.31 to -0.10) | 98.88 (-0.33 to -0.09) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 98.72 | 98.66 (-0.18 to +0.06) | 98.49 (-0.35 to -0.11) | 98.65 (-0.19 to +0.06) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 93.79 | **94.72** (+0.60 to +1.28) | 93.90 (-0.15 to +0.38) | 93.91 (-0.24 to +0.49) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.90 | 99.91 (-0.02 to +0.04) | 99.83 (-0.13 to -0.01) | 99.91 (-0.02 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 71.65 | **75.13** (+2.79 to +4.18) | 70.59 (-1.59 to -0.53) | 72.91 (+0.54 to +1.98) |  |
| LCRC, low-cost synthesis, Illumina | 99.50 | 99.40 (-0.16 to -0.02) | 98.85 (-0.80 to -0.50) | 99.41 (-0.16 to -0.01) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 99.68 | 99.75 (+0.01 to +0.14) | 99.32 (-0.48 to -0.24) | 99.73 (-0.02 to +0.12) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.54 | 89.13 (+0.24 to +0.94) | 78.24 (-10.90 to -9.70) | 88.92 (+0.02 to +0.73) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **96.21** | 95.15 (-1.29 to -0.83) | 93.92 (-2.58 to -2.00) | 94.20 (-2.28 to -1.73) |  |

### Head to head, at most 10 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads, except that CPL uses at most 32 of a strand's, drawn at random. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder has a lead on every other in the row, by the rule above.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 92.40 | 92.80 (-0.91 to +1.71) | 92.80 (-0.72 to +1.52) | 90.70 (-3.23 to -0.16) | 55.90 (-39.46 to -33.39) |
| Clustered Nanopore Reads, MinION | 91.39 | 92.69 (+0.82 to +1.78) | 91.92 (+0.17 to +0.89) | 89.87 (-2.03 to -0.99) |  |
| DNAformer, MinION R9.4.1 | 96.95 | **98.06** (+1.03 to +1.19) | 97.10 (+0.09 to +0.21) | 97.83 (+0.79 to +0.96) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.74 | 99.78 (-0.02 to +0.09) | 99.57 (-0.26 to -0.08) | 95.00 (-5.13 to -4.34) |  |
| ERP173549, high fidelity, 2 copies per strand | 95.28 | 95.58 (+0.12 to +0.47) | 95.42 (-0.01 to +0.30) | 92.87 (-2.76 to -2.07) |  |
| ERP173549, low fidelity, 1000 copies per strand | 96.77 | 96.53 (-0.47 to -0.01) | 95.94 (-1.06 to -0.60) | 92.45 (-4.71 to -3.91) |  |
| ERP173549, low fidelity, 5 copies per strand | 74.14 | 72.76 (-1.85 to -0.90) | **75.18** (+0.66 to +1.44) | 70.15 (-4.51 to -3.46) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 99.03 | 98.91 (-0.24 to +0.00) | 98.90 (-0.23 to -0.02) | 98.88 (-0.28 to -0.03) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 98.62 | 98.64 (-0.11 to +0.16) | 98.41 (-0.33 to -0.08) | 98.59 (-0.17 to +0.12) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 86.57 | **88.26** (+1.11 to +2.27) | 87.09 (+0.11 to +0.93) | 85.61 (-1.59 to -0.34) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.90 | 99.91 (-0.02 to +0.04) | 99.82 (-0.14 to -0.01) | 99.91 (-0.02 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 68.25 | **71.65** (+2.66 to +4.14) | 66.92 (-1.89 to -0.75) | 68.97 (-0.04 to +1.49) |  |
| LCRC, low-cost synthesis, Illumina | 99.46 | 99.39 (-0.15 to -0.00) | 98.81 (-0.80 to -0.50) | 99.39 (-0.14 to +0.01) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 99.65 | 99.74 (+0.03 to +0.16) | 99.29 (-0.48 to -0.23) | 99.73 (+0.00 to +0.15) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.54 | 89.13 (+0.24 to +0.94) | 78.29 (-10.85 to -9.66) | 88.92 (+0.02 to +0.73) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **95.28** | 94.42 (-1.08 to -0.64) | 93.59 (-1.95 to -1.43) | 94.01 (-1.50 to -1.03) |  |

### Head to head, at most 5 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads, except that CPL uses at most 32 of a strand's, drawn at random. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder has a lead on every other in the row, by the rule above.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 74.60 | 73.80 (-3.31 to +1.71) | 66.70 (-10.37 to -5.40) | 67.60 (-9.74 to -4.23) | 20.60 (-57.06 to -50.73) |
| Clustered Nanopore Reads, MinION | 73.32 | 74.13 (-0.01 to +1.64) | 66.73 (-7.38 to -5.79) | 68.69 (-5.50 to -3.75) |  |
| DNAformer, MinION R9.4.1 | 86.69 | **91.35** (+4.49 to +4.84) | 82.22 (-4.67 to -4.27) | 90.51 (+3.64 to +4.00) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.63 | 99.76 (+0.04 to +0.21) | 99.05 (-0.75 to -0.41) | 94.94 (-5.09 to -4.30) |  |
| ERP173549, high fidelity, 2 copies per strand | 94.34 | **94.69** (+0.22 to +0.47) | 92.33 (-2.39 to -1.64) | 92.00 (-2.66 to -2.03) |  |
| ERP173549, low fidelity, 1000 copies per strand | **95.05** | 94.18 (-1.20 to -0.52) | 88.42 (-7.13 to -6.12) | 90.44 (-5.03 to -4.18) |  |
| ERP173549, low fidelity, 5 copies per strand | **66.86** | 64.13 (-3.23 to -2.22) | 48.98 (-18.79 to -16.95) | 61.00 (-6.43 to -5.28) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 98.36 | 98.19 (-0.36 to +0.04) | 97.52 (-1.07 to -0.60) | 97.95 (-0.62 to -0.19) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 96.64 | 97.02 (+0.08 to +0.67) | 93.70 (-3.33 to -2.55) | 96.29 (-0.67 to -0.02) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 56.82 | 56.27 (-1.44 to +0.35) | 47.71 (-9.96 to -8.26) | 51.00 (-6.76 to -4.89) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.86 | 99.86 (-0.03 to +0.05) | 99.65 (-0.30 to -0.11) | 99.86 (-0.04 to +0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 43.88 | **46.02** (+1.26 to +3.01) | 33.22 (-11.48 to -9.84) | 42.47 (-2.30 to -0.52) |  |
| LCRC, low-cost synthesis, Illumina | 99.36 | 99.30 (-0.14 to +0.02) | 97.80 (-1.79 to -1.33) | 99.30 (-0.15 to +0.03) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 98.93 | 99.31 (+0.23 to +0.53) | 96.65 (-2.58 to -1.97) | 99.18 (+0.09 to +0.43) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 88.42 | 89.00 (+0.23 to +0.94) | 77.30 (-11.73 to -10.50) | 88.77 (-0.01 to +0.71) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **93.95** | 91.00 (-3.31 to -2.59) | 88.08 (-6.32 to -5.42) | 89.12 (-5.26 to -4.41) |  |

### Head to head, at most 3 reads per strand

Recovered exactly, % of the strands with a read. All run here on the same reads, except that CPL uses at most 32 of a strand's, drawn at random. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that only one of the two gets right. A figure is bold only if its decoder has a lead on every other in the row, by the rule above.

| Pool | NucleOS | BBS | CPL | ACOR | Trellis BMA |
| --- | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION, strands 2,001 to 3,000 | 35.30 | 36.40 (-1.79 to +3.99) | 1.50 (-36.73 to -30.73) | 31.10 (-7.05 to -1.34) | 3.00 (-35.16 to -29.31) |
| Clustered Nanopore Reads, MinION | 35.00 | **37.52** (+1.62 to +3.42) | 1.44 (-34.48 to -32.61) | 32.39 (-3.53 to -1.68) |  |
| DNAformer, MinION R9.4.1 | 58.26 | **67.51** (+9.00 to +9.49) | 8.77 (-49.80 to -49.19) | 65.54 (+7.03 to +7.53) |  |
| ERP173549, high fidelity, 1000 copies per strand | 99.24 | **99.46** (+0.10 to +0.32) | 85.49 (-14.39 to -13.10) | 94.67 (-4.95 to -4.18) |  |
| ERP173549, high fidelity, 2 copies per strand | 93.39 | **93.73** (+0.19 to +0.50) | 80.16 (-13.95 to -12.50) | 91.09 (-2.61 to -1.98) |  |
| ERP173549, low fidelity, 1000 copies per strand | **86.90** | 83.00 (-4.47 to -3.33) | 11.92 (-75.79 to -74.14) | 77.60 (-9.95 to -8.65) |  |
| ERP173549, low fidelity, 5 copies per strand | **55.24** | 52.90 (-2.85 to -1.82) | 10.68 (-45.60 to -43.50) | 49.42 (-6.42 to -5.21) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 90.06 | 90.41 (-0.14 to +0.84) | 44.49 (-46.51 to -44.61) | 88.89 (-1.70 to -0.65) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 78.87 | **81.88** (+2.32 to +3.70) | 23.81 (-55.99 to -54.11) | 79.78 (+0.19 to +1.64) |  |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 18.22 | 18.69 (-0.26 to +1.20) | 0.45 (-18.46 to -17.06) | 15.59 (-3.36 to -1.90) |  |
| LCRC, high-fidelity synthesis, Illumina | 99.72 | 99.68 (-0.08 to +0.01) | 77.87 (-22.59 to -21.09) | 99.62 (-0.17 to -0.04) |  |
| LCRC, high-fidelity synthesis, MinION, fast calls | 13.85 | **14.99** (+0.51 to +1.78) | 0.16 (-14.31 to -13.06) | 13.42 (-1.06 to +0.21) |  |
| LCRC, low-cost synthesis, Illumina | 98.02 | 98.03 (-0.17 to +0.19) | 68.43 (-30.42 to -28.75) | 97.77 (-0.46 to -0.05) |  |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 90.31 | **93.47** (+2.68 to +3.64) | 35.46 (-55.76 to -53.92) | 92.55 (+1.73 to +2.75) |  |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 85.05 | 85.82 (+0.30 to +1.23) | 35.98 (-50.01 to -48.12) | 85.07 (-0.47 to +0.50) |  |
| Ageing series, GenScript, any GC content, aged 7 days | **82.15** | 71.61 (-11.24 to -9.84) | 16.64 (-66.37 to -64.63) | 66.61 (-16.30 to -14.77) |  |

### NucleOS and BBS on all 43 pools

NucleOS / BBS, in the same form as above. The last two rows count pools, and 20 of them are the ageing series, which is four sets of strands.

| Pool | 1 read | 2 reads | 3 reads | 5 reads | 10 reads | all reads |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 / 2.05 (+0.04 to +0.17) | 3.31 / **6.30** (+2.51 to +3.48) | 35.00 / **37.52** (+1.62 to +3.42) | 73.32 / 74.13 (-0.01 to +1.64) | 91.39 / **92.69** (+0.82 to +1.78) | 94.48 / **95.96** (+1.11 to +1.85) |
| DNAformer, MinION R9.4.1 | 14.72 / **14.76** (+0.02 to +0.05) | 17.26 / **25.87** (+8.36 to +8.85) | 58.26 / **67.51** (+9.00 to +9.49) | 86.69 / **91.35** (+4.49 to +4.84) | 96.95 / **98.06** (+1.03 to +1.19) | 98.32 / **98.90** (+0.52 to +0.64) |
| DNAformer, Illumina | 89.49 / **89.53** (+0.03 to +0.06) | 91.19 / **93.66** (+2.29 to +2.64) | 99.91 / 99.91 (-0.01 to +0.01) | 99.99 / 99.99 (-0.00 to +0.00) | 99.99 / 99.99 (-0.00 to +0.00) | 99.99 / 99.99 (-0.00 to +0.00) |
| ERP173549, high fidelity, 1000 copies per strand | 89.62 / **90.14** (+0.39 to +0.66) | 91.77 / **93.91** (+1.62 to +2.64) | 99.24 / **99.46** (+0.10 to +0.32) | 99.63 / 99.76 (+0.04 to +0.21) | 99.74 / 99.78 (-0.02 to +0.09) | 99.75 / 99.79 (-0.02 to +0.11) |
| ERP173549, high fidelity, 25 copies per strand | 86.05 / **86.26** (+0.12 to +0.29) | 85.98 / **89.88** (+3.29 to +4.52) | 97.60 / **98.13** (+0.36 to +0.69) | 98.75 / **99.04** (+0.17 to +0.42) | 99.29 / **99.46** (+0.07 to +0.27) | 99.43 / 99.53 (+0.04 to +0.18) |
| ERP173549, high fidelity, 10 copies per strand | 83.58 / **83.77** (+0.11 to +0.28) | 83.65 / **86.62** (+2.33 to +3.62) | 95.42 / **95.90** (+0.31 to +0.66) | 97.45 / **97.73** (+0.15 to +0.42) | 98.23 / **98.58** (+0.20 to +0.49) | 98.76 / **98.98** (+0.11 to +0.33) |
| ERP173549, high fidelity, 5 copies per strand | 83.99 / **84.12** (+0.06 to +0.20) | 84.00 / **86.79** (+2.18 to +3.41) | 93.87 / **94.14** (+0.12 to +0.43) | 95.57 / **95.82** (+0.12 to +0.37) | 96.76 / 96.78 (-0.14 to +0.18) | 97.39 / 97.55 (+0.06 to +0.26) |
| ERP173549, high fidelity, 2 copies per strand | 85.99 / **86.15** (+0.08 to +0.25) | 86.07 / **88.14** (+1.51 to +2.63) | 93.39 / **93.73** (+0.19 to +0.50) | 94.34 / **94.69** (+0.22 to +0.47) | 95.28 / **95.58** (+0.12 to +0.47) | 96.12 / 96.27 (+0.04 to +0.27) |
| ERP173549, low fidelity, 1000 copies per strand | 17.78 / **18.12** (+0.23 to +0.45) | 26.23 / **29.66** (+2.52 to +4.34) | **86.90** / 83.00 (-4.47 to -3.33) | **95.05** / 94.18 (-1.20 to -0.52) | 96.77 / 96.53 (-0.47 to -0.01) | 96.99 / 96.81 (-0.39 to +0.03) |
| ERP173549, low fidelity, 50 copies per strand | 14.71 / **15.01** (+0.19 to +0.40) | 20.62 / **22.91** (+1.44 to +3.13) | **72.99** / 68.78 (-4.78 to -3.64) | **84.34** / 82.38 (-2.39 to -1.52) | 89.00 / 88.85 (-0.48 to +0.19) | 90.85 / 90.76 (-0.37 to +0.19) |
| ERP173549, low fidelity, 25 copies per strand | 15.62 / **15.87** (+0.15 to +0.35) | 21.96 / **24.04** (+1.22 to +2.94) | **71.73** / 68.07 (-4.22 to -3.11) | **83.11** / 81.14 (-2.40 to -1.55) | 87.80 / 87.81 (-0.33 to +0.37) | 90.01 / 90.21 (-0.08 to +0.47) |
| ERP173549, low fidelity, 10 copies per strand | 14.25 / **14.47** (+0.12 to +0.31) | 19.99 / **21.56** (+0.74 to +2.39) | **59.00** / 56.66 (-2.88 to -1.80) | **71.71** / 69.38 (-2.84 to -1.84) | 78.17 / 77.61 (-1.02 to -0.10) | **83.81** / 82.87 (-1.32 to -0.56) |
| ERP173549, low fidelity, 5 copies per strand | 14.31 / **14.51** (+0.10 to +0.28) | 18.04 / **20.05** (+1.19 to +2.84) | **55.24** / 52.90 (-2.85 to -1.82) | **66.86** / 64.13 (-3.23 to -2.22) | **74.14** / 72.76 (-1.85 to -0.90) | **80.30** / 78.81 (-1.87 to -1.10) |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.38 / 65.38 (-0.02 to +0.02) | **66.38** / 57.23 (-9.99 to -8.32) | **97.16** / 96.79 (-0.53 to -0.20) | 98.64 / 98.49 (-0.24 to -0.05) | 98.83 / 98.72 (-0.20 to -0.02) | **98.89** / 98.74 (-0.23 to -0.07) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.16 / 33.16 (-0.02 to +0.02) | **48.68** / 45.88 (-3.69 to -1.90) | 90.06 / 90.41 (-0.14 to +0.84) | 98.36 / 98.19 (-0.36 to +0.04) | 99.03 / 98.91 (-0.24 to +0.00) | 99.10 / 98.91 (-0.30 to -0.07) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.70 / 20.70 (-0.02 to +0.02) | 32.32 / **35.01** (+1.82 to +3.57) | 78.87 / **81.88** (+2.32 to +3.70) | 96.64 / 97.02 (+0.08 to +0.67) | 98.62 / 98.64 (-0.11 to +0.16) | 98.72 / 98.66 (-0.18 to +0.06) |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 / 0.74 (-0.02 to +0.02) | 1.45 / **2.08** (+0.34 to +0.92) | 18.22 / 18.69 (-0.26 to +1.20) | 56.82 / 56.27 (-1.44 to +0.35) | 86.57 / **88.26** (+1.11 to +2.27) | 93.79 / **94.72** (+0.60 to +1.28) |
| LCRC, high-fidelity synthesis, Illumina | 86.12 / 86.12 (-0.02 to +0.02) | 87.58 / **89.06** (+0.87 to +2.09) | 99.72 / 99.68 (-0.08 to +0.01) | 99.86 / 99.86 (-0.03 to +0.05) | 99.90 / 99.91 (-0.02 to +0.04) | 99.90 / 99.91 (-0.02 to +0.04) |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.50 / 0.50 (-0.02 to +0.03) | 0.80 / **1.44** (+0.40 to +0.88) | 13.85 / **14.99** (+0.51 to +1.78) | 43.88 / **46.02** (+1.26 to +3.01) | 68.25 / **71.65** (+2.66 to +4.14) | 71.65 / **75.13** (+2.79 to +4.18) |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.12 / 0.13 (-0.02 to +0.03) | 0.22 / 0.41 (+0.07 to +0.32) | 5.66 / 5.27 (-0.85 to +0.07) | 16.14 / 16.44 (-0.35 to +0.95) | 21.21 / **22.38** (+0.52 to +1.83) | 21.45 / **22.66** (+0.56 to +1.86) |
| LCRC, low-cost synthesis, Illumina | 52.01 / **52.17** (+0.09 to +0.24) | 73.78 / 74.91 (+0.36 to +1.91) | 98.02 / 98.03 (-0.17 to +0.19) | 99.36 / 99.30 (-0.14 to +0.02) | 99.46 / 99.39 (-0.15 to -0.00) | 99.50 / 99.40 (-0.16 to -0.02) |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.25 / **31.58** (+0.23 to +0.44) | 47.31 / **56.95** (+8.75 to +10.53) | 90.31 / **93.47** (+2.68 to +3.64) | 98.93 / **99.31** (+0.23 to +0.53) | 99.65 / 99.74 (+0.03 to +0.16) | 99.68 / 99.75 (+0.01 to +0.14) |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.94 / **33.14** (+0.12 to +0.29) | 47.03 / **50.86** (+2.91 to +4.74) | 85.05 / 85.82 (+0.30 to +1.23) | 88.42 / 89.00 (+0.23 to +0.94) | 88.54 / **89.13** (+0.24 to +0.94) | 88.54 / **89.13** (+0.24 to +0.94) |
| Ageing series, GenScript, any GC content, not aged, first library | 19.75 / 19.79 (+0.01 to +0.09) | **38.92** / 36.66 (-3.13 to -1.39) | **86.97** / 80.21 (-7.35 to -6.18) | **95.02** / 93.10 (-2.22 to -1.62) | **95.74** / 95.08 (-0.86 to -0.45) | **96.56** / 95.63 (-1.16 to -0.70) |
| Ageing series, GenScript, any GC content, not aged, second library | 16.04 / 16.04 (-0.01 to +0.03) | **31.96** / 28.81 (-3.99 to -2.30) | **84.05** / 74.48 (-10.21 to -8.93) | **93.54** / 91.11 (-2.77 to -2.09) | **94.50** / 93.81 (-0.92 to -0.47) | **95.38** / 94.41 (-1.22 to -0.73) |
| Ageing series, GenScript, any GC content, aged 2 days | 15.87 / 15.92 (+0.01 to +0.10) | **32.05** / 28.83 (-4.04 to -2.38) | **83.99** / 75.05 (-9.59 to -8.29) | **93.99** / 91.76 (-2.56 to -1.90) | **94.89** / 94.30 (-0.82 to -0.38) | **95.72** / 94.79 (-1.18 to -0.68) |
| Ageing series, GenScript, any GC content, aged 4 days | 13.85 / 13.87 (-0.01 to +0.04) | **28.72** / 25.33 (-4.20 to -2.57) | **82.92** / 72.73 (-10.86 to -9.52) | **94.11** / 91.21 (-3.24 to -2.55) | **95.41** / 94.59 (-1.03 to -0.61) | **96.38** / 95.36 (-1.25 to -0.79) |
| Ageing series, GenScript, any GC content, aged 7 days | 13.20 / 13.21 (-0.01 to +0.03) | **28.03** / 24.68 (-4.16 to -2.54) | **82.15** / 71.61 (-11.24 to -9.84) | **93.95** / 91.00 (-3.31 to -2.59) | **95.28** / 94.42 (-1.08 to -0.64) | **96.21** / 95.15 (-1.29 to -0.83) |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 / 14.39 (-0.00 to +0.07) | **34.24** / 30.12 (-4.95 to -3.27) | **87.01** / 77.20 (-10.45 to -9.17) | **97.07** / 94.82 (-2.55 to -1.96) | 98.07 / 97.93 (-0.26 to -0.03) | **99.31** / 98.82 (-0.64 to -0.34) |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 / 14.01 (-0.00 to +0.07) | **33.08** / 29.31 (-4.62 to -2.93) | **86.34** / 76.90 (-10.10 to -8.78) | **96.90** / 94.50 (-2.70 to -2.10) | **97.95** / 97.61 (-0.46 to -0.22) | **99.10** / 98.39 (-0.88 to -0.54) |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 / 13.26 (-0.00 to +0.07) | **31.04** / 27.20 (-4.69 to -3.00) | **85.25** / 74.93 (-10.99 to -9.65) | **96.86** / 94.36 (-2.80 to -2.18) | **98.03** / 97.73 (-0.43 to -0.16) | **99.12** / 98.49 (-0.80 to -0.46) |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 / 11.40 (-0.01 to +0.03) | **28.65** / 23.13 (-6.34 to -4.70) | **82.65** / 71.98 (-11.37 to -9.96) | **96.27** / 93.31 (-3.31 to -2.59) | **98.38** / 97.74 (-0.79 to -0.48) | **99.51** / 98.63 (-1.06 to -0.70) |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 / 11.39 (+0.01 to +0.09) | **27.78** / 24.38 (-4.22 to -2.59) | **83.34** / 72.75 (-11.29 to -9.89) | **96.64** / 93.79 (-3.19 to -2.50) | 98.02 / 97.85 (-0.31 to -0.05) | **99.16** / 98.69 (-0.63 to -0.30) |
| Ageing series, Twist, any GC content, not aged, first library | 49.32 / 49.32 (-0.02 to +0.02) | 51.83 / 50.89 (-1.92 to +0.03) | **96.64** / 95.79 (-1.10 to -0.61) | 98.95 / 98.92 (-0.12 to +0.05) | 99.08 / 99.12 (-0.01 to +0.08) | **99.50** / 99.32 (-0.28 to -0.09) |
| Ageing series, Twist, any GC content, not aged, second library | 45.35 / **46.90** (+1.33 to +1.77) | 47.80 / 48.82 (+0.06 to +1.97) | **96.37** / 95.60 (-1.01 to -0.52) | 98.72 / 98.70 (-0.12 to +0.07) | 99.04 / 99.07 (-0.03 to +0.10) | **99.52** / 99.31 (-0.31 to -0.11) |
| Ageing series, Twist, any GC content, aged 2 days | 43.83 / 43.83 (-0.01 to +0.03) | 46.08 / 45.07 (-1.98 to -0.04) | **96.19** / 95.05 (-1.40 to -0.87) | 98.86 / 98.73 (-0.23 to -0.02) | 99.08 / 99.06 (-0.08 to +0.03) | **99.54** / 99.23 (-0.42 to -0.19) |
| Ageing series, Twist, any GC content, aged 4 days | 41.84 / **43.25** (+1.20 to +1.62) | 44.26 / 45.39 (+0.16 to +2.09) | **96.35** / 95.42 (-1.19 to -0.68) | **98.85** / 98.66 (-0.28 to -0.08) | 99.04 / 99.03 (-0.07 to +0.06) | **99.45** / 99.25 (-0.30 to -0.10) |
| Ageing series, Twist, any GC content, aged 7 days | 41.24 / 41.24 (-0.02 to +0.02) | 43.43 / 41.84 (-2.55 to -0.63) | **95.85** / 94.39 (-1.76 to -1.18) | 98.84 / 98.68 (-0.26 to -0.06) | 99.05 / 99.00 (-0.10 to -0.00) | 99.39 / 99.24 (-0.25 to -0.05) |
| Ageing series, Twist, 50% GC, not aged, first library | 48.79 / **50.71** (+1.68 to +2.17) | 51.83 / 53.33 (+0.55 to +2.45) | 96.74 / 96.45 (-0.49 to -0.10) | 98.86 / 98.85 (-0.09 to +0.07) | 99.03 / 99.04 (-0.06 to +0.07) | 99.32 / 99.24 (-0.16 to +0.01) |
| Ageing series, Twist, 50% GC, not aged, second library | 45.14 / **47.20** (+1.81 to +2.32) | 48.36 / 48.95 (-0.37 to +1.54) | **96.63** / 95.71 (-1.15 to -0.68) | 98.89 / 98.86 (-0.11 to +0.06) | 99.03 / 99.04 (-0.04 to +0.05) | **99.39** / 99.19 (-0.29 to -0.11) |
| Ageing series, Twist, 50% GC, aged 2 days | 43.70 / 43.70 (-0.02 to +0.02) | 45.54 / 45.06 (-1.46 to +0.49) | **96.25** / 95.19 (-1.31 to -0.81) | **98.76** / 98.60 (-0.25 to -0.09) | 98.92 / 98.91 (-0.04 to +0.02) | **99.39** / 99.14 (-0.36 to -0.14) |
| Ageing series, Twist, 50% GC, aged 4 days | 40.56 / 40.56 (-0.02 to +0.02) | 42.66 / 41.54 (-2.08 to -0.16) | **96.09** / 94.77 (-1.59 to -1.05) | 98.73 / 98.57 (-0.25 to -0.06) | 98.93 / 98.91 (-0.08 to +0.04) | **99.47** / 99.23 (-0.35 to -0.13) |
| Ageing series, Twist, 50% GC, aged 7 days | 40.08 / **41.66** (+1.36 to +1.81) | 42.29 / 43.27 (+0.02 to +1.94) | **95.75** / 94.83 (-1.20 to -0.64) | 98.81 / 98.65 (-0.26 to -0.06) | 99.02 / 99.01 (-0.07 to +0.05) | **99.45** / 99.27 (-0.28 to -0.07) |
| **Pools with a lead** | 0 / 20 | 12 / 19 | 25 / 10 | 17 / 7 | 9 / 9 | 21 / 7 |
| Pools with a marginal difference | 0 / 4 | 3 / 6 | 1 / 1 | 5 / 3 | 7 / 1 | 3 / 4 |

### NucleOS by reads per strand

Vote + length-aware polish. Recovered exactly, % of the strands with a read:

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.31 | 35.00 | 73.32 | 91.39 | 94.22 | 94.48 |
| DNAformer, MinION R9.4.1 | 14.72 | 17.26 | 58.26 | 86.69 | 96.95 | 98.22 | 98.32 |
| DNAformer, Illumina | 89.49 | 91.19 | 99.91 | 99.99 | 99.99 | 99.99 | 99.99 |
| ERP173549, high fidelity, 1000 copies per strand | 89.62 | 91.77 | 99.24 | 99.63 | 99.74 | 99.74 | 99.75 |
| ERP173549, high fidelity, 25 copies per strand | 86.05 | 85.98 | 97.60 | 98.75 | 99.29 | 99.40 | 99.43 |
| ERP173549, high fidelity, 10 copies per strand | 83.58 | 83.65 | 95.42 | 97.45 | 98.23 | 98.61 | 98.76 |
| ERP173549, high fidelity, 5 copies per strand | 83.99 | 84.00 | 93.87 | 95.57 | 96.76 | 97.07 | 97.39 |
| ERP173549, high fidelity, 2 copies per strand | 85.99 | 86.07 | 93.39 | 94.34 | 95.28 | 95.81 | 96.12 |
| ERP173549, low fidelity, 1000 copies per strand | 17.78 | 26.23 | 86.90 | 95.05 | 96.77 | 96.99 | 96.99 |
| ERP173549, low fidelity, 50 copies per strand | 14.71 | 20.62 | 72.99 | 84.34 | 89.00 | 90.70 | 90.85 |
| ERP173549, low fidelity, 25 copies per strand | 15.62 | 21.96 | 71.73 | 83.11 | 87.80 | 89.54 | 90.01 |
| ERP173549, low fidelity, 10 copies per strand | 14.25 | 19.99 | 59.00 | 71.71 | 78.17 | 82.23 | 83.81 |
| ERP173549, low fidelity, 5 copies per strand | 14.31 | 18.04 | 55.24 | 66.86 | 74.14 | 78.52 | 80.30 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.38 | 66.38 | 97.16 | 98.64 | 98.83 | 98.88 | 98.89 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.16 | 48.68 | 90.06 | 98.36 | 99.03 | 99.06 | 99.10 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.70 | 32.32 | 78.87 | 96.64 | 98.62 | 98.70 | 98.72 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 1.45 | 18.22 | 56.82 | 86.57 | 92.97 | 93.79 |
| LCRC, high-fidelity synthesis, Illumina | 86.12 | 87.58 | 99.72 | 99.86 | 99.90 | 99.90 | 99.90 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.50 | 0.80 | 13.85 | 43.88 | 68.25 | 71.44 | 71.65 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.12 | 0.22 | 5.66 | 16.14 | 21.21 | 21.45 | 21.45 |
| LCRC, low-cost synthesis, Illumina | 52.01 | 73.78 | 98.02 | 99.36 | 99.46 | 99.50 | 99.50 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.25 | 47.31 | 90.31 | 98.93 | 99.65 | 99.68 | 99.68 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.94 | 47.03 | 85.05 | 88.42 | 88.54 | 88.54 | 88.54 |
| Ageing series, GenScript, any GC content, not aged, first library | 19.75 | 38.92 | 86.97 | 95.02 | 95.74 | 95.91 | 96.56 |
| Ageing series, GenScript, any GC content, not aged, second library | 16.04 | 31.96 | 84.05 | 93.54 | 94.50 | 94.80 | 95.38 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.87 | 32.05 | 83.99 | 93.99 | 94.89 | 95.11 | 95.72 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.85 | 28.72 | 82.92 | 94.11 | 95.41 | 95.78 | 96.38 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.20 | 28.03 | 82.15 | 93.95 | 95.28 | 95.59 | 96.21 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 34.24 | 87.01 | 97.07 | 98.07 | 98.46 | 99.31 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 33.08 | 86.34 | 96.90 | 97.95 | 98.30 | 99.10 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 31.04 | 85.25 | 96.86 | 98.03 | 98.32 | 99.12 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 28.65 | 82.65 | 96.27 | 98.38 | 98.90 | 99.51 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 27.78 | 83.34 | 96.64 | 98.02 | 98.37 | 99.16 |
| Ageing series, Twist, any GC content, not aged, first library | 49.32 | 51.83 | 96.64 | 98.95 | 99.08 | 99.13 | 99.50 |
| Ageing series, Twist, any GC content, not aged, second library | 45.35 | 47.80 | 96.37 | 98.72 | 99.04 | 99.14 | 99.52 |
| Ageing series, Twist, any GC content, aged 2 days | 43.83 | 46.08 | 96.19 | 98.86 | 99.08 | 99.16 | 99.54 |
| Ageing series, Twist, any GC content, aged 4 days | 41.84 | 44.26 | 96.35 | 98.85 | 99.04 | 99.16 | 99.45 |
| Ageing series, Twist, any GC content, aged 7 days | 41.24 | 43.43 | 95.85 | 98.84 | 99.05 | 99.08 | 99.39 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.79 | 51.83 | 96.74 | 98.86 | 99.03 | 99.09 | 99.32 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.14 | 48.36 | 96.63 | 98.89 | 99.03 | 99.11 | 99.39 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.70 | 45.54 | 96.25 | 98.76 | 98.92 | 98.97 | 99.39 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.56 | 42.66 | 96.09 | 98.73 | 98.93 | 98.96 | 99.47 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.08 | 42.29 | 95.75 | 98.81 | 99.02 | 99.10 | 99.45 |

Recovered exactly, % of all strands designed:

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 3.30 | 34.94 | 73.20 | 91.24 | 94.07 | 94.33 |
| DNAformer, MinION R9.4.1 | 14.72 | 17.26 | 58.25 | 86.67 | 96.93 | 98.19 | 98.30 |
| DNAformer, Illumina | 89.45 | 91.15 | 99.86 | 99.94 | 99.94 | 99.94 | 99.94 |
| ERP173549, high fidelity, 1000 copies per strand | 88.95 | 91.09 | 98.50 | 98.89 | 99.00 | 99.00 | 99.01 |
| ERP173549, high fidelity, 25 copies per strand | 85.12 | 85.05 | 96.55 | 97.68 | 98.22 | 98.33 | 98.35 |
| ERP173549, high fidelity, 10 copies per strand | 80.92 | 80.98 | 92.38 | 94.34 | 95.10 | 95.47 | 95.61 |
| ERP173549, high fidelity, 5 copies per strand | 79.10 | 79.11 | 88.41 | 90.01 | 91.13 | 91.42 | 91.72 |
| ERP173549, high fidelity, 2 copies per strand | 74.71 | 74.78 | 81.14 | 81.97 | 82.79 | 83.25 | 83.51 |
| ERP173549, low fidelity, 1000 copies per strand | 17.67 | 26.07 | 86.37 | 94.47 | 96.17 | 96.40 | 96.40 |
| ERP173549, low fidelity, 50 copies per strand | 14.14 | 19.82 | 70.15 | 81.05 | 85.53 | 87.17 | 87.31 |
| ERP173549, low fidelity, 25 copies per strand | 14.91 | 20.97 | 68.49 | 79.36 | 83.83 | 85.50 | 85.95 |
| ERP173549, low fidelity, 10 copies per strand | 12.90 | 18.10 | 53.41 | 64.93 | 70.77 | 74.44 | 75.88 |
| ERP173549, low fidelity, 5 copies per strand | 12.47 | 15.71 | 48.11 | 58.23 | 64.57 | 68.39 | 69.94 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.06 | 66.06 | 96.68 | 98.15 | 98.35 | 98.40 | 98.41 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.04 | 48.49 | 89.73 | 97.99 | 98.66 | 98.69 | 98.73 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.60 | 32.16 | 78.49 | 96.18 | 98.15 | 98.24 | 98.25 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 1.44 | 18.10 | 56.47 | 86.04 | 92.40 | 93.20 |
| LCRC, high-fidelity synthesis, Illumina | 85.99 | 87.45 | 99.57 | 99.71 | 99.75 | 99.75 | 99.75 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.49 | 0.80 | 13.80 | 43.74 | 68.02 | 71.20 | 71.41 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.11 | 0.20 | 5.24 | 14.96 | 19.66 | 19.88 | 19.88 |
| LCRC, low-cost synthesis, Illumina | 51.93 | 73.67 | 97.87 | 99.21 | 99.31 | 99.34 | 99.34 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.21 | 47.25 | 90.21 | 98.82 | 99.54 | 99.57 | 99.57 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.18 | 45.96 | 83.11 | 86.40 | 86.52 | 86.52 | 86.52 |
| Ageing series, GenScript, any GC content, not aged, first library | 19.57 | 38.57 | 86.20 | 94.18 | 94.89 | 95.06 | 95.71 |
| Ageing series, GenScript, any GC content, not aged, second library | 15.86 | 31.61 | 83.13 | 92.51 | 93.47 | 93.75 | 94.33 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.72 | 31.76 | 83.23 | 93.14 | 94.04 | 94.26 | 94.86 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.73 | 28.48 | 82.23 | 93.32 | 94.61 | 94.98 | 95.57 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.09 | 27.80 | 81.47 | 93.18 | 94.49 | 94.80 | 95.41 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 34.24 | 87.01 | 97.07 | 98.07 | 98.46 | 99.31 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 33.08 | 86.34 | 96.90 | 97.95 | 98.30 | 99.10 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 31.04 | 85.25 | 96.86 | 98.03 | 98.32 | 99.12 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 28.65 | 82.63 | 96.25 | 98.36 | 98.89 | 99.49 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 27.78 | 83.34 | 96.64 | 98.02 | 98.37 | 99.16 |
| Ageing series, Twist, any GC content, not aged, first library | 49.28 | 51.79 | 96.57 | 98.88 | 99.01 | 99.06 | 99.42 |
| Ageing series, Twist, any GC content, not aged, second library | 45.30 | 47.75 | 96.28 | 98.62 | 98.94 | 99.04 | 99.42 |
| Ageing series, Twist, any GC content, aged 2 days | 43.77 | 46.02 | 96.06 | 98.72 | 98.95 | 99.03 | 99.41 |
| Ageing series, Twist, any GC content, aged 4 days | 41.78 | 44.20 | 96.22 | 98.71 | 98.90 | 99.02 | 99.31 |
| Ageing series, Twist, any GC content, aged 7 days | 41.20 | 43.39 | 95.77 | 98.75 | 98.96 | 98.99 | 99.30 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.73 | 51.77 | 96.63 | 98.75 | 98.92 | 98.98 | 99.21 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.04 | 48.26 | 96.42 | 98.67 | 98.82 | 98.89 | 99.17 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.63 | 45.48 | 96.11 | 98.62 | 98.77 | 98.83 | 99.24 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.49 | 42.59 | 95.93 | 98.57 | 98.77 | 98.80 | 99.31 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.00 | 42.21 | 95.57 | 98.62 | 98.83 | 98.91 | 99.26 |

<details><summary>Errors left, % of bases</summary>

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 5.818 | 5.332 | 1.603 | 0.494 | 0.166 | 0.120 | 0.116 |
| DNAformer, MinION R9.4.1 | 4.302 | 4.069 | 1.048 | 0.333 | 0.153 | 0.124 | 0.119 |
| DNAformer, Illumina | 0.126 | 0.097 | 0.001 | 0.000 | 0.000 | 0.000 | 0.000 |
| ERP173549, high fidelity, 1000 copies per strand | 0.296 | 0.126 | 0.019 | 0.009 | 0.008 | 0.007 | 0.007 |
| ERP173549, high fidelity, 25 copies per strand | 0.452 | 0.332 | 0.089 | 0.049 | 0.029 | 0.027 | 0.027 |
| ERP173549, high fidelity, 10 copies per strand | 0.458 | 0.339 | 0.120 | 0.070 | 0.054 | 0.047 | 0.045 |
| ERP173549, high fidelity, 5 copies per strand | 0.373 | 0.326 | 0.137 | 0.111 | 0.088 | 0.082 | 0.076 |
| ERP173549, high fidelity, 2 copies per strand | 0.365 | 0.318 | 0.165 | 0.146 | 0.134 | 0.128 | 0.124 |
| ERP173549, low fidelity, 1000 copies per strand | 2.057 | 1.394 | 0.320 | 0.155 | 0.114 | 0.109 | 0.109 |
| ERP173549, low fidelity, 50 copies per strand | 2.307 | 1.778 | 0.712 | 0.493 | 0.371 | 0.339 | 0.336 |
| ERP173549, low fidelity, 25 copies per strand | 2.295 | 1.739 | 0.719 | 0.504 | 0.388 | 0.351 | 0.340 |
| ERP173549, low fidelity, 10 copies per strand | 3.688 | 2.543 | 1.490 | 1.149 | 0.969 | 0.848 | 0.799 |
| ERP173549, low fidelity, 5 copies per strand | 2.960 | 2.330 | 1.379 | 1.086 | 0.948 | 0.877 | 0.850 |
| DNA-MGC+ in vitro, six codecs, Illumina | 0.510 | 0.528 | 0.037 | 0.022 | 0.020 | 0.019 | 0.019 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 1.806 | 1.139 | 0.145 | 0.028 | 0.020 | 0.020 | 0.019 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 2.726 | 1.890 | 0.335 | 0.058 | 0.036 | 0.035 | 0.035 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 7.063 | 6.046 | 2.265 | 0.760 | 0.247 | 0.168 | 0.159 |
| LCRC, high-fidelity synthesis, Illumina | 0.126 | 0.099 | 0.002 | 0.001 | 0.001 | 0.001 | 0.001 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 6.418 | 5.695 | 2.218 | 0.972 | 0.540 | 0.502 | 0.500 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 7.373 | 6.792 | 4.125 | 3.425 | 3.305 | 3.302 | 3.302 |
| LCRC, low-cost synthesis, Illumina | 0.705 | 0.370 | 0.028 | 0.009 | 0.008 | 0.008 | 0.008 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 1.906 | 1.291 | 0.134 | 0.016 | 0.009 | 0.009 | 0.009 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 1.430 | 0.997 | 0.267 | 0.225 | 0.225 | 0.225 | 0.225 |
| Ageing series, GenScript, any GC content, not aged, first library | 2.459 | 1.373 | 0.414 | 0.261 | 0.207 | 0.166 | 0.121 |
| Ageing series, GenScript, any GC content, not aged, second library | 2.792 | 1.617 | 0.443 | 0.254 | 0.198 | 0.163 | 0.137 |
| Ageing series, GenScript, any GC content, aged 2 days | 2.764 | 1.641 | 0.466 | 0.286 | 0.242 | 0.202 | 0.161 |
| Ageing series, GenScript, any GC content, aged 4 days | 2.946 | 1.768 | 0.471 | 0.268 | 0.193 | 0.159 | 0.120 |
| Ageing series, GenScript, any GC content, aged 7 days | 3.161 | 1.970 | 0.503 | 0.265 | 0.191 | 0.165 | 0.136 |
| Ageing series, GenScript, 50% GC, not aged, first library | 2.769 | 1.494 | 0.393 | 0.215 | 0.134 | 0.083 | 0.024 |
| Ageing series, GenScript, 50% GC, not aged, second library | 2.737 | 1.506 | 0.380 | 0.195 | 0.128 | 0.088 | 0.032 |
| Ageing series, GenScript, 50% GC, aged 2 days | 2.868 | 1.633 | 0.398 | 0.195 | 0.129 | 0.091 | 0.042 |
| Ageing series, GenScript, 50% GC, aged 4 days | 3.236 | 1.886 | 0.411 | 0.153 | 0.072 | 0.036 | 0.014 |
| Ageing series, GenScript, 50% GC, aged 7 days | 3.135 | 1.841 | 0.438 | 0.198 | 0.121 | 0.081 | 0.034 |
| Ageing series, Twist, any GC content, not aged, first library | 0.926 | 0.889 | 0.186 | 0.145 | 0.125 | 0.081 | 0.028 |
| Ageing series, Twist, any GC content, not aged, second library | 0.989 | 0.962 | 0.211 | 0.160 | 0.118 | 0.082 | 0.033 |
| Ageing series, Twist, any GC content, aged 2 days | 1.091 | 1.009 | 0.192 | 0.142 | 0.097 | 0.057 | 0.026 |
| Ageing series, Twist, any GC content, aged 4 days | 1.044 | 0.995 | 0.199 | 0.142 | 0.101 | 0.074 | 0.040 |
| Ageing series, Twist, any GC content, aged 7 days | 1.128 | 1.054 | 0.186 | 0.132 | 0.106 | 0.071 | 0.032 |
| Ageing series, Twist, 50% GC, not aged, first library | 0.905 | 0.876 | 0.215 | 0.167 | 0.119 | 0.095 | 0.049 |
| Ageing series, Twist, 50% GC, not aged, second library | 0.965 | 0.942 | 0.214 | 0.159 | 0.126 | 0.086 | 0.048 |
| Ageing series, Twist, 50% GC, aged 2 days | 1.070 | 1.004 | 0.212 | 0.172 | 0.124 | 0.095 | 0.028 |
| Ageing series, Twist, 50% GC, aged 4 days | 1.165 | 1.118 | 0.217 | 0.168 | 0.127 | 0.099 | 0.028 |
| Ageing series, Twist, 50% GC, aged 7 days | 1.176 | 1.143 | 0.226 | 0.161 | 0.120 | 0.090 | 0.032 |

</details>

<details><summary>The vote alone: recovered exactly, % of the strands with a read</summary>

| Pool | 1 | 2 | 3 | 5 | 10 | 20 | all |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clustered Nanopore Reads, MinION | 1.95 | 1.70 | 15.94 | 42.58 | 75.51 | 84.28 | 84.19 |
| DNAformer, MinION R9.4.1 | 14.72 | 13.22 | 45.04 | 72.33 | 93.22 | 96.33 | 96.45 |
| DNAformer, Illumina | 89.49 | 89.89 | 99.88 | 99.99 | 99.99 | 99.99 | 99.99 |
| ERP173549, high fidelity, 1000 copies per strand | 89.62 | 90.37 | 98.56 | 99.36 | 99.66 | 99.67 | 99.68 |
| ERP173549, high fidelity, 25 copies per strand | 86.05 | 85.27 | 97.15 | 98.12 | 99.00 | 99.14 | 99.15 |
| ERP173549, high fidelity, 10 copies per strand | 83.58 | 82.85 | 94.85 | 96.38 | 97.62 | 98.17 | 98.31 |
| ERP173549, high fidelity, 5 copies per strand | 83.99 | 83.51 | 93.33 | 94.71 | 95.97 | 96.48 | 96.90 |
| ERP173549, high fidelity, 2 copies per strand | 85.99 | 85.82 | 92.97 | 93.70 | 94.77 | 95.21 | 95.53 |
| ERP173549, low fidelity, 1000 copies per strand | 17.78 | 21.42 | 81.06 | 92.03 | 93.85 | 94.15 | 94.30 |
| ERP173549, low fidelity, 50 copies per strand | 14.71 | 16.86 | 67.25 | 80.31 | 86.17 | 87.89 | 88.14 |
| ERP173549, low fidelity, 25 copies per strand | 15.62 | 17.90 | 65.60 | 78.78 | 85.16 | 87.03 | 87.45 |
| ERP173549, low fidelity, 10 copies per strand | 14.25 | 16.81 | 52.42 | 65.45 | 73.25 | 78.20 | 80.08 |
| ERP173549, low fidelity, 5 copies per strand | 14.31 | 15.44 | 49.02 | 61.35 | 69.60 | 74.84 | 77.05 |
| DNA-MGC+ in vitro, six codecs, Illumina | 65.38 | 62.17 | 96.82 | 98.47 | 98.70 | 98.77 | 98.81 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, super-accurate calls | 33.16 | 42.77 | 79.49 | 95.12 | 98.38 | 98.60 | 98.64 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, high-accuracy calls | 20.70 | 27.30 | 63.80 | 90.24 | 97.78 | 98.29 | 98.27 |
| DNA-MGC+ in vitro, six codecs, PromethION R10.4.1, fast calls | 0.74 | 0.98 | 8.34 | 33.35 | 71.62 | 84.22 | 86.08 |
| LCRC, high-fidelity synthesis, Illumina | 86.12 | 86.23 | 99.65 | 99.84 | 99.89 | 99.89 | 99.89 |
| LCRC, high-fidelity synthesis, MinION, fast calls | 0.50 | 0.56 | 6.45 | 24.36 | 50.73 | 55.66 | 55.84 |
| LCRC, high-fidelity synthesis, MinION, fast calls, real-time run | 0.12 | 0.13 | 2.05 | 7.72 | 11.80 | 12.09 | 12.09 |
| LCRC, low-cost synthesis, Illumina | 52.01 | 65.17 | 93.25 | 99.04 | 99.35 | 99.39 | 99.39 |
| LCRC, low-cost synthesis, MinION, super-accurate calls | 31.25 | 38.17 | 77.16 | 95.90 | 99.22 | 99.31 | 99.31 |
| LCRC, low-cost synthesis after accelerated ageing, Illumina | 32.94 | 42.21 | 79.25 | 86.59 | 86.89 | 86.89 | 86.89 |
| Ageing series, GenScript, any GC content, not aged, first library | 19.75 | 34.78 | 70.03 | 91.63 | 94.40 | 94.63 | 94.52 |
| Ageing series, GenScript, any GC content, not aged, second library | 16.04 | 28.16 | 66.17 | 89.11 | 92.83 | 92.95 | 92.96 |
| Ageing series, GenScript, any GC content, aged 2 days | 15.87 | 28.37 | 66.60 | 89.84 | 93.29 | 93.49 | 93.34 |
| Ageing series, GenScript, any GC content, aged 4 days | 13.85 | 24.91 | 65.62 | 89.34 | 93.85 | 94.10 | 94.05 |
| Ageing series, GenScript, any GC content, aged 7 days | 13.20 | 24.74 | 64.11 | 89.63 | 93.83 | 93.96 | 93.94 |
| Ageing series, GenScript, 50% GC, not aged, first library | 14.36 | 29.86 | 63.50 | 91.04 | 96.65 | 97.48 | 97.61 |
| Ageing series, GenScript, 50% GC, not aged, second library | 13.98 | 28.41 | 63.79 | 91.24 | 96.34 | 97.28 | 97.36 |
| Ageing series, GenScript, 50% GC, aged 2 days | 13.23 | 26.88 | 61.51 | 90.66 | 96.30 | 97.27 | 97.40 |
| Ageing series, GenScript, 50% GC, aged 4 days | 11.39 | 24.25 | 59.19 | 89.19 | 96.10 | 97.24 | 97.42 |
| Ageing series, GenScript, 50% GC, aged 7 days | 11.34 | 23.86 | 59.47 | 90.17 | 96.27 | 97.31 | 97.36 |
| Ageing series, Twist, any GC content, not aged, first library | 49.32 | 47.64 | 95.10 | 98.17 | 98.94 | 99.00 | 98.97 |
| Ageing series, Twist, any GC content, not aged, second library | 45.35 | 43.77 | 94.72 | 97.94 | 98.56 | 98.73 | 98.83 |
| Ageing series, Twist, any GC content, aged 2 days | 43.83 | 41.85 | 94.48 | 98.03 | 98.86 | 98.92 | 98.94 |
| Ageing series, Twist, any GC content, aged 4 days | 41.84 | 40.62 | 94.78 | 97.86 | 98.73 | 98.76 | 98.82 |
| Ageing series, Twist, any GC content, aged 7 days | 41.24 | 39.29 | 94.21 | 98.03 | 98.75 | 98.87 | 98.88 |
| Ageing series, Twist, 50% GC, not aged, first library | 48.79 | 46.88 | 95.07 | 98.04 | 98.67 | 98.82 | 98.86 |
| Ageing series, Twist, 50% GC, not aged, second library | 45.14 | 43.71 | 94.81 | 97.98 | 98.66 | 98.81 | 98.90 |
| Ageing series, Twist, 50% GC, aged 2 days | 43.70 | 42.03 | 95.08 | 98.14 | 98.77 | 98.84 | 98.87 |
| Ageing series, Twist, 50% GC, aged 4 days | 40.56 | 38.87 | 94.83 | 98.05 | 98.79 | 98.79 | 98.85 |
| Ageing series, Twist, 50% GC, aged 7 days | 40.08 | 38.43 | 93.82 | 97.76 | 98.57 | 98.76 | 98.90 |

</details>

### Time

Thread-seconds per 1,000 strands read, vote + length-aware polish.

All pools are still to be re-measured on an idle machine (`run.py --idle`).

NucleOS rows were made with the decoder of commit dbd1ddf3ba4c (recorded as 4bef4556dbce).

<!-- end of tables -->
