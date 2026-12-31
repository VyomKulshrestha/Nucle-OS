# The simulated channel

`nucle_synth::molecules` simulates what a sequencer gives back of a pool of
strands. Every recovery figure in these docs that is not marked as real reads
comes from it. This page says what it does, which real pools its numbers come
from, and where it still differs from real pools.

## What happens to a strand

1. **Synthesis** makes each strand in its own amount, and each molecule with
   its own errors. A strand's amount is `exp(spread × z)`, `z` normal; for the
   share of strands that come out **weak** it is multiplied by a uniform draw
   between 0 and 1. Some molecules lack a stretch.
2. **Copies.** What is taken from the tube holds a Poisson number of each
   strand's molecules, `--copies` on average.
3. **Storage** breaks molecules at the rates of
   [Storage decay](architecture.md#storage-decay) and damages bases:
   1.64 × 10⁻⁴ substitutions per base for each half-life, 77% of them C to T or
   G to A (Gimpel et al. 2023).
4. **PCR** copies each molecule 95% of the time in each cycle, so families
   differ in size. Strands also amplify unequally: a standard deviation of
   0.005 per cycle over 30 cycles (Gimpel et al. 2023, who call it an upper
   bound).
5. **Sequencing** gives each strand a Poisson number of reads in proportion to
   its molecules. `--coverage` is the reads sequenced divided by the strands
   ordered. Each read has an error rate of its own, and some places, set by
   the five bases around them, are misread more often in every read.
6. **The library** decides what a read holds besides: which way round it is,
   adapters, a last primer that was cut, two strands in one read. The numbers for
   Nanopore are from the raw reads of LCRC's high-fidelity pool (SRR33980962):
   26 to 40 bases of adapter in front and 9 to 15 behind, 41% of reads 7 to 14
   bases short of the strand's end, 5% with two strands. Illumina's pairs are
   taken as merged into whole strands. In either, half the reads are turned, and
   1 in 1,000 begins as one strand and goes on as another.

There is no rate of lost strands. A strand is lost because it had no molecule
or no read. Errors made in synthesis are in every read of a molecule, so with
few molecules no number of reads votes them out.

The channel is called `molecules-1`. A seed gives the same reads on every run,
and a strand's reads do not depend on the strands after it. The channel used
before it, `independent-copies`, made every read a molecule of its own and lost
strands copy by copy, so that at 5 reads per strand fewer than 1 in 100,000 was
lost. It is kept for seeded runs of it, and the block devices
([architecture.md](architecture.md)) still use it: their recovery figures are
kinder than real pools.

## The numbers

| Profile | Spread | Weak | Lacks a stretch | Errors in the molecule | Errors in each read |
|---|---:|---:|---:|---:|---:|
| Twist | 0.25 | 8% | 0.5% | 0.07% | |
| Illumina | | | | | 0.05% |
| Nanopore | | | | | 5.7% |
| Nanopore, super-accurate calls (`nanopore-sup`) | | | | | 1.2% |
| `array-hifi` | 0.25 | 50% | 0.25% | 0.07% | 0.04% |
| `array-lofi` | 0.60 | 100% | 0.9% | 1.1% | 0.4% |
| IDT, column synthesis | 0.58 | 5% | 0.5% | 0.08%, 0.8% | |

A sequencer's pool is taken to be made by Twist, and a synthesizer's to be read
by Illumina. The numbers of IDT and column synthesis are assumptions: no reads
of such pools are public that we know of.

`Nanopore` is MinION with fast or early base calls. In NucleScript a Nanopore
pool has an error rate of 5%, not the 5.7% simulated: programs branch on that
number, so it stays what it was. `nanopore-sup` can be chosen in the CLI only.

### Where they come from

| Part | Fitted on |
|---|---|
| Errors of Twist's molecules and Illumina's reads | DNAformer's first file, Illumina reads (Bar-Lev et al. 2025). The two cannot be told apart in it; they are split as in `array-hifi`, whose pool Twist made too |
| Errors of `nanopore` | Clustered Nanopore Reads (Srinivasavaradhan et al. 2021) |
| Errors of `nanopore-sup` | DNA-MGC+, PromethION R10.4.1 (Khabbaz et al. 2026), less the errors its Illumina reads show too |
| Errors of the array pools | the 1,000-copy runs of ERP173549 (Gimpel et al. 2026). The share of substitutions that sits in the molecule, 45% and 60%, was set by hand from all eight diluted runs, which give 26 to 55% and 57 to 62% (below) |
| Amounts of Twist's strands | reads per strand in one pool from each of four laboratories, below |
| Amounts of the array pools | the runs of 1,000, 25 and 5 copies, and of 1,000, 50 and 5. For the low-fidelity pool a spread of 0.70 with 60% weak fits as well as the 0.60 with 100% used |

`scripts/channel/fit_yield.py` repeats the fit of the amounts. The four
laboratories' pools differ more from each other than the fit's error, so each
was also left out once and predicted from the other three:

| Pool, Twist's | Lacks at 3 reads per strand | 5 | 10 | Predicted without it |
|---|---:|---:|---:|---:|
| Gimpel et al. 2023, ageing series | 7.2% | 2.1% | 0.5% | 8.5%, 2.7%, 0.7% |
| Bar-Lev et al. 2025, DNAformer | 6.5% | 1.4% | 0.1% | 8.3%, 2.9%, 0.9% |
| Srinivasavaradhan et al. 2021 | 13.1% | 5.2% | 1.0% | 7.0%, 2.0%, 0.6% |
| Gimpel et al. 2026, high fidelity | 13.9% | 7.8% | 3.8% | 7.4%, 2.1%, 0.4% |
| **All four, as used** | | | | 8.3%, 2.9%, 0.9% |

So at 10 reads a pool can lose a ninth of what the profile says, or four times as
much; at 3 reads the pools are within a factor of two of it. LCRC's
high-fidelity pool (Zhang et al. 2026, maker not named), which took no part in
any fit, lacks 10.1%, 3.3% and 0.5%.

Gimpel et al. 2023 give the spread after synthesis as 0.27 and 0.30 for Twist's
pools and 0.58 and 1.30 for electrochemical ones, with GC content held at 50%
and not. In the pools here GC content between 40 and 60% explains next to none
of the spread, except in that last one, so it is not simulated.

## Fewer copies

The runs of ERP173549 were diluted to 2 to 50 copies of each strand. The
copies named are not the molecules that were sequenced. Two reads of one
molecule share the insertions it was made with, so how often two reads of a
strand share one, over how often they do in the undiluted pool, says how many
molecules it had. Counted so, from strands of ordinary amount and without
looking at the ones that are missing:

```bash
cargo run --release -p nucle_vfs --example channel_check -- \
    --pool DIR/erp173549/prepared/hifi_5 --undiluted DIR/erp173549/prepared/hifi_1000
```

```text
hifi_2: 3.2 molecules per strand (2.6-3.8); 0.39 of the substitutions in them
hifi_5: 6.8 molecules per strand (5.9-8.0); 0.55 of the substitutions in them
hifi_10: 11.2 molecules per strand (9.7-13.2); 0.47 of the substitutions in them
hifi_25: 38.7 molecules per strand (31.6-51.9); 0.26 of the substitutions in them
lofi_5: 5.4 molecules per strand (5.0-5.8); 0.57 of the substitutions in them
lofi_10: 7.5 molecules per strand (7.2-7.9); 0.62 of the substitutions in them
lofi_25: 17.7 molecules per strand (16.8-18.8); 0.60 of the substitutions in them
lofi_50: 20.9 molecules per strand (19.6-22.4); 0.61 of the substitutions in them
```

The high-fidelity runs had more molecules than named, and the low-fidelity runs
of 25 and 50 fewer. `scripts/channel/fit_yield.py` counts them and fits the
amounts to them.

**With `--copies` set to what a tube was diluted to, the simulation lacks 0.4 to
1.7 times the strands that the real pool does** (the last column against the real
one). With the molecules counted it is within 0.5 points.

| ERP173549 | Copies named | Molecules counted | Lacks, real | Simulated from those | From the other runs | `--copies` as named |
|---|---:|---:|---:|---:|---:|---:|
| high fidelity | 1,000 | taken as 1,000 | 0.7 (0.6-0.9)% | 0.7 (0.6-0.9)% | | |
| high fidelity | 25 | 38.7 (31.6-51.9) | 1.1 (0.9-1.3)% | 1.0 (0.8-1.2)% | 1.7% | 1.6% |
| high fidelity, not fitted | 10 | 11.2 (9.7-13.2) | 3.2 (2.9-3.5)% | 3.5 (3.2-3.9)% | 2.8% | 4.1% |
| high fidelity | 5 | 6.8 (5.9-8.0) | 5.8 (5.4-6.3)% | 5.9 (5.5-6.3)% | 5.5% | 8.3% |
| high fidelity, not fitted | 2 | 3.2 (2.6-3.8) | 13.1 (12.5-13.7)% | 13.1 (12.5-13.7)% | 19.8% | 22.5% |
| low fidelity | 1,000 | taken as 1,000 | 0.6 (0.5-0.8)% | 0.9 (0.7-1.1)% | | |
| low fidelity | 50 | 20.9 (19.6-22.4) | 3.9 (3.6-4.3)% | 3.5 (3.2-3.8)% | 2.5% | 1.7% |
| low fidelity, not fitted | 25 | 17.7 (16.8-18.8) | 4.5 (4.1-4.9)% | 4.0 (3.7-4.4)% | 5.2% | 2.8% |
| low fidelity, not fitted | 10 | 7.5 (7.2-7.9) | 9.5 (8.9-10.0)% | 9.1 (8.6-9.6)% | 8.1% | 7.2% |
| low fidelity | 5 | 5.4 (5.0-5.8) | 12.9 (12.3-13.5)% | 12.8 (12.2-13.5)% | 13.6% | 14.2% |

In the rows marked "not fitted" the run took no part in fitting the amounts,
but its molecules were counted from its own reads. So those rows test the
spread and the weak share, and not the count. "From the other runs" is the
stricter test: the molecules follow from the copies named, by the relation that
the pool's three other runs have, so in the rows not fitted nothing of the run
itself is used. It gives 0.6 to 1.6 times what the real pools lack. (For the
low-fidelity pool it was made with the fit's own best pair, a spread of 0.70
with 60% weak.)

`--copies` therefore means molecules that are amplified and read, not what a
dilution was meant to hold. The low-fidelity runs were checked by qPCR, at 12.5
copies for 10 and 52 for 50, so qPCR counts molecules that the reads do not
show; we do not know why.

An outside check: Gimpel et al. 2023 find 24% of the sequences of an
electrochemical pool (spread 1.30) lost at 10 copies after one half-life. This
channel loses 23%.

## How reads are sorted

A sequencer does not say which strand a read is of, or which file. A simulated
pool keeps the reads as the sequencer would give them, and `dna_read` works out
the rest. `nucle_index::locate` finds the file's primers in every read of the
pool, either way round, and takes the strand between them. Which strand of the
file that is, it finds out in two ways, and the file's hash says whether it
worked:

1. **By the number.** Strands of ternary, Yin-Yang, `yin-yang-screened` and
   HEDGES start with their number, which is a look in a table. If fewer than four reads in five start
   right, the others go where reads are told to be that have a stretch of 16
   bases in common with them.
2. **As `nucle restore` does it**, with the same code: clusters of reads that are
   alike, each told by its consensus, with strands of the same contents taken
   apart, and for Fountain with the droplets that are thin, doubtful or wrong by
   the others left out.

Until this channel the pool kept the number of each read's strand and `dna_read`
sorted by it, which no sequencer lets it do. `NucleOS::with_labelled_reads` still
does, to see what sorting costs. A file's manifest says which it was, and only as
a hint: the way it names is tried first, and the others if the hash does not come
out.

One file of 100 KB, random bytes, at 10 reads per strand on four cores:

| Reads | Codec | Parity | Came back | Took |
|---|---|---:|---|---:|
| Illumina | ternary | 16 | yes | 1.0 s |
| Illumina | Yin-Yang | 16 | yes | 3.5 s |
| Illumina | HEDGES | 16 | yes | 1.0 s |
| Illumina | Fountain | 4 | yes | 9.7 s |
| Nanopore | HEDGES | 40 | yes | 30 s |
| Nanopore | ternary | 56 | yes | 12 s |
| Nanopore | ternary | 48, 40 | yes | 51 s, 47 s |
| Nanopore | ternary | 16 | no | 64 s |

With enough parity the first way does it. For ternary at that depth that was 56
parity strands a stripe. With less, the second has to compare the reads with each
other, which takes several times as long, and it takes the longest to find that
none is enough. `nucle parity` plans for one loss in 1,000: 57 a stripe for that
ternary file, and 27 for the same file with HEDGES.

**A Fountain file cannot use its parity once a droplet is lost.** Nothing says
which one it was, so the places of the others are unknown, and the parity goes by
their places. What it has are droplets to spare, half as many as it needs: 9,602
for a file of 100 KB, which needs 6,401. Losing some is no harm, but one that was
read wrong spoils the file if it is used. From 5 Illumina reads per strand 114 of
9,342 were. So the spare droplets serve to [tell which are
wrong](architecture.md#how-far-a-failed-read-goes), with the droplets sorted by how
clear their votes were. Files that came back without that, and with it, at 4
parity strands a stripe:

| Reads | Per strand | Copies | 1 KB, of 40 | 10 KB, of 40 | 50 KB, of 10 | 100 KB, of 10 |
|---|---:|---:|---:|---:|---:|---:|
| Illumina | 5 | 1,000 | 40, 40 | 14, 40 | 0, 10 | 0, 10 |
| Illumina | 5 | 10 | 40, 40 | 4, 40 | 0, 10 | 0, 4 |
| Illumina | 10 | 1,000 | 40, 40 | 40, 40 | 10, 10 | 10, 10 |
| Illumina | 10 | 10 | 40, 40 | 35, 40 | 0, 10 | 0, 10 |

| Reads | Per strand | Copies | 1 KB, of 200 | 10 KB | 50 KB, of 10 | 100 KB, of 10 |
|---|---:|---:|---:|---:|---:|---:|
| Nanopore | 10 | 1,000 | 112, 167 | 1, 27 of 100 | 0, 0 | 0, 0 |
| Nanopore | 10 | 10 | 62, 123 | 0, 0 of 40 | | |

Of 220 files of 10 KB from 5 Illumina reads of 10 copies one did not come back,
and its right droplets alone did not make up the file.

From 10 Nanopore reads one droplet in seven comes out wrong, and often too few are
left: of five files of 10 KB the right droplets alone made up one. Of 20 files of
each size, with 4 parity strands a stripe and 1,000 copies:

| Reads | Per strand | 1 KB | 2 KB | 5 KB | 10 KB | 20 KB | 50 KB | 100 KB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Illumina | 5 | 20 | | 20 | 20 | 20 | 20 | 20 |
| Nanopore | 10 | 18 | 6 | 5 | 4 | 4 | | |
| Nanopore | 20 | | | | 19 | 20 | | |

More droplets bring back what parity cannot. Of 40 files of 10 KB from 10 Nanopore
reads 11 came back with the 962 droplets or so that a store writes, and 37 with 1,283.
How a file fares hangs on its own droplets, so `nucle parity FILE -c fountain -p
nanopore` sends that one through the channel several times, with more and more
droplets until it comes back each time, and `nucle store FILE -c fountain
--channel nanopore` writes as many. `nucle extend-fountain` adds some to a stored file.
At 50 KB it does not help: with twice the droplets 1 of 4 files came back. The plan
says so then, and names a codec that does.

Else use another codec for Nanopore reads. The strands of the others carry their
numbers, so their parity makes up for lost ones.

Files of 1 KB that came back of 60, at 10 reads per strand:

| Reads | Codec | Parity | Labelled, 1,000 copies | Sorted | Labelled, 10 copies | Sorted |
|---|---|---:|---:|---:|---:|---:|
| Illumina | ternary, Yin-Yang | 4, 16 | 60 | 60 | 60 | 60 |
| Nanopore | ternary | 4 | 33 | 31 | 12 | 8 |
| Nanopore | ternary | 16 | 60 | 60 | 60 | 60 |
| Nanopore | Yin-Yang | 4 | 11 | 12 | 6 | 4 |
| Nanopore | Yin-Yang | 16 | 60 | 60 | 60 | 60 |
| Nanopore, super-accurate | ternary | 4 | 58 | 58 | 50 | 49 |
| Nanopore, super-accurate | ternary | 16 | 60 | 60 | 60 | 60 |
| Nanopore, super-accurate | Yin-Yang | 4 | 60 | 60 | 60 | 60 |
| Nanopore, super-accurate | Yin-Yang | 16 | 60 | 60 | 60 | 60 |
| `array-lofi` | ternary | 4 | 3 | 3 | 0 | 0 |
| `array-lofi` | ternary | 16 | 60 | 60 | 48 | 48 |
| `array-lofi` | Yin-Yang | 4 | 13 | 13 | 0 | 0 |
| `array-lofi` | Yin-Yang | 16 | 60 | 60 | 60 | 60 |

Sorting costs a few files where the parity is below what the channel needs: at
4 parity strands and 10 copies, 4 more ternary and 2 more Yin-Yang files of 60 are
lost on Nanopore. At 16 parity strands it cost none. HEDGES files, measured in the
same way, came back as often sorted as labelled in every row.

## Against real pools

`scripts/channel/compare.py` sends each pool's own strands through the channel
at the pool's own depth, and measures and decodes both sets of reads with the
same code. Real / simulated, %, with 95% intervals. "Right" is a strand rebuilt
base for base from at most that many of its reads, of all strands ordered:

| Pool, and part in the fit | No read | Right from 1 | 3 | 5 | 10 | 30 |
|---|---:|---:|---:|---:|---:|---:|
| DNAformer, Illumina; errors, amounts | 0.1 (0.0-0.1) / 0.3 (0.3-0.4) | 89.1 (88.0-90.2) / 86.6 (85.3-87.8) | 99.9 (99.7-99.9) / 99.3 (99.0-99.6) | 100.0 (99.8-100.0) / 99.5 (99.2-99.7) | 100.0 (99.8-100.0) / 99.5 (99.2-99.7) | 100.0 (99.8-100.0) / 99.5 (99.2-99.7) |
| DNAformer, Illumina, second file; none | 0.1 (0.0-0.1) / 0.3 (0.3-0.4) | 90.1 (89.0-91.1) / 86.6 (85.3-87.8) | 99.9 (99.7-100.0) / 99.3 (99.0-99.6) | 99.9 (99.8-100.0) / 99.5 (99.2-99.7) | 99.9 (99.8-100.0) / 99.5 (99.2-99.7) | 99.9 (99.8-100.0) / 99.5 (99.2-99.7) |
| LCRC high fidelity, Illumina; none | 0.1 (0.1-0.2) / 0.4 (0.3-0.6) | 86.9 (85.6-88.0) / 84.6 (83.3-85.8) | 99.8 (99.5-99.9) / 99.3 (98.9-99.5) | 99.8 (99.6-99.9) / 99.4 (99.1-99.6) | 99.8 (99.6-99.9) / 99.4 (99.1-99.6) | 99.8 (99.6-99.9) / 99.4 (99.1-99.6) |
| Clustered Nanopore Reads, MinION; errors, amounts | 0.2 (0.1-0.3) / 0.3 (0.2-0.4) | 2.2 (1.7-2.8) / 1.8 (1.4-2.3) | 34.3 (32.6-36.0) / 36.0 (34.3-37.7) | 73.2 (71.6-74.8) / 72.2 (70.6-73.8) | 91.4 (90.4-92.4) / 88.8 (87.6-89.8) | 94.8 (93.9-95.5) / 94.5 (93.7-95.3) |
| DNAformer, MinION (a); none | 0.0 (0.0-0.0) / 0.4 (0.4-0.5) | 14.2 (13.0-15.5) / 0.8 (0.6-1.2) | 57.7 (56.0-59.5) / 30.0 (28.4-31.7) | 85.5 (84.2-86.7) / 67.3 (65.6-69.0) | 96.8 (96.1-97.4) / 86.5 (85.3-87.7) | 98.0 (97.4-98.4) / 91.3 (90.3-92.3) |
| LCRC high fidelity, MinION, fast; none | 0.3 (0.2-0.5) / 0.8 (0.7-1.0) | 0.5 (0.3-0.8) / 0.6 (0.4-0.9) | 14.8 (13.6-16.2) / 21.1 (19.7-22.6) | 44.1 (42.3-45.9) / 58.7 (57.0-60.5) | 67.8 (66.1-69.4) / 77.6 (76.1-79.1) | 71.5 (69.8-73.1) / 79.5 (78.0-80.9) |
| DNA-MGC+, PromethION, fast (b); none | 0.6 (0.5-0.8) / 0.2 (0.2-0.3) | 0.7 (0.5-1.1) / 0.8 (0.5-1.2) | 18.6 (17.2-20.0) / 28.1 (26.5-29.7) | 57.0 (55.2-58.7) / 65.1 (63.4-66.8) | 87.4 (86.2-88.5) / 84.1 (82.7-85.4) | 93.4 (92.5-94.3) / 93.3 (92.3-94.1) |
| DNA-MGC+, PromethION, super-accurate (b); errors | 0.4 (0.3-0.5) / 0.2 (0.1-0.3) | 35.6 (33.9-37.3) / 39.0 (37.3-40.8) | 90.6 (89.5-91.6) / 92.4 (91.4-93.3) | 98.2 (97.7-98.6) / 98.8 (98.3-99.1) | 98.8 (98.4-99.2) / 99.5 (99.1-99.7) | 98.9 (98.5-99.2) / 99.5 (99.1-99.7) |
| LCRC low cost, MinION, super-accurate (b); none | 0.1 (0.1-0.2) / 0.6 (0.5-0.7) | 32.6 (30.9-34.3) / 34.8 (33.1-36.5) | 89.7 (88.5-90.7) / 90.4 (89.3-91.4) | 99.0 (98.6-99.3) / 98.1 (97.5-98.5) | 99.7 (99.5-99.9) / 98.7 (98.2-99.0) | 99.8 (99.5-99.9) / 98.7 (98.2-99.0) |
| ERP173549, high fidelity, 1,000 copies; errors, amounts | 0.7 (0.6-0.9) / 0.7 (0.6-0.9) | 90.0 (88.9-91.0) / 87.3 (86.0-88.4) | 99.1 (98.7-99.4) / 99.2 (98.8-99.5) | 99.4 (99.1-99.6) / 99.2 (98.9-99.5) | 99.4 (99.1-99.6) / 99.2 (98.9-99.5) | 99.4 (99.1-99.6) / 99.2 (98.9-99.5) |
| ERP173549, high fidelity, 25 copies; amounts, count, share (c) | 1.1 (0.9-1.3) / 1.0 (0.8-1.2) | 86.7 (85.5-87.9) / 87.6 (86.4-88.8) | 98.0 (97.4-98.4) / 98.4 (97.9-98.8) | 98.8 (98.4-99.2) / 98.9 (98.5-99.2) | 99.0 (98.5-99.3) / 99.0 (98.5-99.3) | 99.0 (98.5-99.3) / 99.0 (98.5-99.3) |
| ERP173549, high fidelity, 10 copies; count, share (c) | 3.2 (2.9-3.5) / 3.5 (3.2-3.9) | 83.6 (82.2-84.9) / 85.0 (83.7-86.2) | 94.5 (93.6-95.2) / 94.8 (94.0-95.6) | 95.9 (95.1-96.6) / 95.5 (94.7-96.2) | 97.0 (96.3-97.6) / 96.0 (95.2-96.6) | 97.3 (96.7-97.8) / 96.2 (95.4-96.8) |
| ERP173549, high fidelity, 5 copies; amounts, count, share (c) | 5.8 (5.4-6.3) / 5.9 (5.5-6.3) | 80.4 (79.0-81.8) / 82.4 (81.0-83.7) | 89.9 (88.8-91.0) / 91.0 (90.0-92.0) | 91.5 (90.5-92.5) / 92.1 (91.0-93.0) | 92.9 (92.0-93.8) / 92.6 (91.6-93.5) | 93.7 (92.7-94.5) / 93.1 (92.2-94.0) |
| ERP173549, high fidelity, 2 copies; count, share (c) | 13.1 (12.5-13.7) / 13.1 (12.5-13.7) | 77.7 (76.2-79.2) / 76.1 (74.5-77.6) | 83.7 (82.3-85.0) / 82.6 (81.2-83.9) | 84.8 (83.5-86.0) / 83.0 (81.6-84.3) | 85.6 (84.3-86.8) / 83.8 (82.4-85.0) | 86.1 (84.8-87.3) / 84.1 (82.8-85.4) |
| ERP173549, low fidelity, 1,000 copies; errors, amounts | 0.6 (0.5-0.8) / 0.9 (0.7-1.1) | 18.5 (17.1-19.9) / 14.4 (13.2-15.7) | 88.2 (87.0-89.3) / 89.7 (88.6-90.8) | 96.4 (95.6-97.0) / 97.4 (96.7-97.9) | 97.4 (96.8-97.9) / 97.8 (97.2-98.3) | 97.6 (97.0-98.1) / 97.8 (97.2-98.3) |
| ERP173549, low fidelity, 50 copies; amounts, count, share (c) | 3.9 (3.6-4.3) / 3.5 (3.2-3.8) | 13.8 (12.6-15.1) / 16.0 (14.8-17.4) | 71.2 (69.5-72.8) / 73.6 (72.0-75.1) | 83.5 (82.1-84.8) / 85.5 (84.2-86.7) | 87.6 (86.4-88.7) / 88.8 (87.7-89.9) | 88.9 (87.8-90.0) / 90.4 (89.3-91.4) |
| ERP173549, low fidelity, 25 copies; count, share (c) | 4.5 (4.1-4.9) / 4.0 (3.7-4.4) | 15.1 (13.8-16.4) / 14.5 (13.3-15.8) | 69.9 (68.2-71.5) / 70.1 (68.4-71.7) | 82.0 (80.6-83.3) / 82.0 (80.6-83.4) | 86.2 (84.9-87.4) / 86.5 (85.2-87.7) | 87.7 (86.4-88.8) / 88.6 (87.4-89.7) |
| ERP173549, low fidelity, 10 copies; count, share (c) | 9.5 (8.9-10.0) / 9.1 (8.6-9.6) | 13.3 (12.1-14.6) / 12.3 (11.2-13.5) | 54.6 (52.8-56.3) / 55.3 (53.5-57.1) | 67.4 (65.7-69.0) / 66.4 (64.7-68.0) | 72.7 (71.1-74.3) / 72.0 (70.4-73.6) | 77.7 (76.1-79.1) / 76.3 (74.7-77.8) |
| ERP173549, low fidelity, 5 copies; amounts, count, share (c) | 12.9 (12.3-13.5) / 12.8 (12.2-13.5) | 12.9 (11.7-14.1) / 12.9 (11.8-14.2) | 50.3 (48.5-52.1) / 50.2 (48.4-52.0) | 61.7 (59.9-63.4) / 59.3 (57.5-61.0) | 67.4 (65.7-69.1) / 63.6 (61.9-65.3) | 72.0 (70.3-73.5) / 68.6 (66.9-70.2) |

(a) Its publishers kept only reads whose first 12 bases are right, about a third
of them, which the simulation does not do. (b) The pools are not Twist's, and
were simulated as if they were, because it is the reading that is compared:
GenScript made DNA-MGC+'s, and LCRC does not name the maker of its low-cost one.
(c) The run's molecules were counted from its own reads, and it is one of the
eight that the share of substitutions in the molecule was set from.

The intervals hold chance alone. What else is between a real pool and its
simulation:

- **Nanopore's fast calls differ by pool, and `nanopore` is the kind end.** It was
  fitted to a cleaner run, with 5.8% errors, than LCRC's with 6.4%, and gets 6 to
  15 points too many of LCRC's strands right. That is not the error rate alone.
  Simulated at LCRC's own rates (`channel_check --rates 30.6,12.7,21.0`) it still
  gets 74% (72-75) right from 30 reads where the real pool gives 71% (70-73), and
  50% (48-51) against 44% (42-46) from 5. In the real reads a substitution is in
  another read of its strand 4.4% of the time, in those simulated 2.4%. We did not
  add that to the profile, because no one number for it fits both pools: at
  rates a little below DNA-MGC+'s own (`--rates 30.8,13.0,23.5`; its reads have
  31.4, 14.1 and 24.5) the simulation is already too harsh, 88% (87-89) right from
  30 reads against 93% (92-94). A profile fitted to LCRC would move the difference
  and not remove it.
- **Pools differ.** One set of amounts stands for all of Twist's pools.
- **The datasets were filtered.** DNAformer, LCRC and DNA-MGC+ keep reads of
  about the ordered length, so reads that lack a stretch are missing from them
  and not from the simulation. In all of them a read was given to the strand it
  resembled most. In ERP173549 that left out 0.4 to 1.4% of reads, the most
  damaged ones, so its real error rates are somewhat higher than measured.
- **Errors at many copies.** In the array pools two reads share a deletion 4 to
  5% of the time even at 1,000 copies, in the simulation 0.2 to 1%.
- **Damage at few copies.** The low-fidelity runs of 5 and 10 copies have 3 and 5
  reads in 100 with ten errors or more, the simulation 1.

## Not simulated

- Amounts that follow from the sequence, such as GC content or a strand that
  copies badly, beyond the spread.
- Errors that the first cycles of PCR put in many reads of a molecule.
- Strands of one file coming from different syntheses or tubes.

## What it means for a file

At 10 reads per strand about 1 strand in 110 of a Twist pool has no read, at 5
reads 1 in 35, and a file without parity needs them all. Files of 1 KB, written
with the ternary codec, that came back of 100, with 95% intervals (`cargo run
--release -p nucle_vfs --example recovery`). The Nanopore rows are for a pool as
clean as the one the profile was fitted to; LCRC's would give fewer files back:

| Reads | Reads per strand | Parity | 1,000 copies | 10 copies |
|---|---:|---:|---:|---:|
| Illumina | 4 | 0 | 2 (1-7) | 0 (0-4) |
| Illumina | 4 | 4 | 78 (69-85) | 58 (48-67) |
| Illumina | 10 | 0 | 59 (49-68) | 38 (29-48) |
| Illumina | 10 | 3 | 100 (96-100) | 97 (92-99) |
| Illumina | 10 | 4 | 100 (96-100) | 100 (96-100) |
| Nanopore | 10 | 4 | 56 (46-65) | 17 (11-26) |
| Nanopore | 10 | 6 | 86 (78-91) | 44 (35-54) |
| Nanopore | 10 | 12 | 100 (96-100) | 99 (95-100) |
| Illumina | 4 | planned | 100 (96-100) at 13 parity | 100 (96-100) at 15 parity |
| Illumina | 10 | planned | 100 (96-100) at 7 parity | 100 (96-100) at 9 parity |
| Nanopore | 10 | planned | 100 (96-100) at 19 parity | 100 (96-100) at 24 parity |

The rows at 10 copies are if anything too kind. An estimate made apart from this
program, from the share of strands that real pools lack, gives about 80 files of
100 for Illumina at 4 reads and parity 4, where the simulation gives 78, but 27 to
45 at 10 copies, where it gives 58.

`nucle parity` plans the parity for a depth and a number of copies.

### What a program is told

`nucle check` and `nucle run` say when a store may not bring its file back
(`E-STORE-UNLIKELY-RECOVERY` in [errors.md](errors.md)): less often than it asks
for, or than 95% of the time. They look up how strands fare at that depth, in a
table that the planner's trial fills (`nucle_lang/src/strand_outcomes.txt`), at
1,000 copies, and count what it costs, as the [parity plan](architecture.md#parity-planning)
does. A strand that is lost costs one parity strand, and so does one that is wrong
all along, with one more to find them by. But of Illumina reads seven wrong
strands in ten have one wrong symbol. Reed-Solomon corrects each place along the
strands by itself, so such strands cost two parity strands for each of them that
is wrong in the same place, and not one for each.

For a Fountain file none of that says anything, since it cannot use its parity once a
droplet is lost. The two look up files that were counted at that depth, 20 each of 1
and 10 KB and 5 of 50 KB, or 20 where files of that size begin to be lost, each of
other bytes (`nucle_synth/src/fountain_files.txt`), and say how many came back, and at
which depth: the table has 2 to 20 reads per strand. They warn if fewer did than are
asked for, of the smallest that is no smaller than the file.

A file is lost if one of its stripes is, so a large one is lost more often than a
small one at the same parity. The run knows the file. The checker, and with it the
editor, looks how large it is if the program names it by a path that goes on from
the program's own folder. Where it finds none, it says up to which size a file
comes back, and warns if one of 100 KB does not.

Files of random bytes that were counted, 100 for each row:

| File | Reads | Per strand | Codec | Parity | Expected | Came back |
|---|---|---:|---|---:|---:|---:|
| 1 KB | Illumina | 3 | HEDGES | 12 | 99% | 100% |
| 1 KB | Illumina | 3 | ternary | 8 | 85% | 87% |
| 1 KB | Illumina | 5 | HEDGES | 4 | 95% | 96% |
| 1 KB | Illumina | 5 | ternary | 8 | 100% | 100% |
| 1 KB | Illumina | 5 | Yin-Yang | 4 | 97% | 99% |
| 1 KB | Illumina | 10 | HEDGES | 2 | 100% | 98% |
| 1 KB | Illumina | 10 | ternary | 2 | 100% | 98% |
| 1 KB | Illumina | 10 | Yin-Yang | 2 | 100% | 100% |
| 1 KB | Nanopore | 10 | HEDGES | 6 | 100% | 99% |
| 1 KB | Nanopore | 10 | ternary | 12 | 100% | 100% |
| 1 KB | Nanopore | 10 | Yin-Yang | 14 | 100% | 100% |
| 1 KB | Nanopore | 15 | ternary | 8 | 100% | 100% |
| 1 KB | Nanopore | 15 | Yin-Yang | 10 | 100% | 100% |
| 4 KB | Illumina | 3 | ternary | 16 | 23% | 22% |
| 4 KB | Illumina | 4 | HEDGES | 20 | 99% | 99% |
| 4 KB | Illumina | 5 | HEDGES | 12 | 96% | 96% |
| 4 KB | Illumina | 5 | ternary | 12 | 97% | 99% |
| 4 KB | Illumina | 5 | Yin-Yang | 9 | 95% | 97% |
| 4 KB | Illumina | 5 | Yin-Yang | 12 | 100% | 100% |
| 4 KB | Illumina | 10 | HEDGES | 4 | 91% | 95% |
| 4 KB | Illumina | 10 | ternary | 4 | 93% | 98% |
| 4 KB | Illumina | 10 | ternary | 5 | 98% | 99% |
| 4 KB | Illumina | 10 | Yin-Yang | 4 | 98% | 100% |
| 4 KB | Nanopore | 10 | HEDGES | 12 | 98% | 100% |
| 4 KB | Nanopore | 20 | ternary | 12 | 100% | 100% |
| 8 KB | Illumina | 10 | ternary | 4 | 77% | 85% |
| 20 KB | Illumina | 5 | ternary | 16 | 92% | 97% |
| 20 KB | Illumina | 10 | HEDGES | 6 | 95% | 97% |
| 20 KB | Illumina | 10 | HEDGES | 8 | 100% | 100% |
| 20 KB | Illumina | 10 | ternary | 4 | 46% | 48% |
| 20 KB | Illumina | 10 | ternary | 6 | 87% | 94% |
| 20 KB | Illumina | 10 | ternary | 8 | 98% | 100% |
| 20 KB | Illumina | 10 | Yin-Yang | 8 | 99% | 100% |
| 20 KB | Nanopore | 10 | HEDGES | 12 | 90% | 98% |
| 100 KB | Illumina | 10 | HEDGES | 7 | 93% | 95% |
| 100 KB | Illumina | 10 | HEDGES | 10 | 100% | 100% |
| 100 KB | Illumina | 10 | ternary | 10 | 99% | 99% |
| 100 KB | Illumina | 10 | Yin-Yang | 7 | 81% | 85% |
| 100 KB | Illumina | 10 | Yin-Yang | 10 | 99% | 98% |

The table was filled with random bytes. Text fares as well: one line again and
again, a table drawn with lines, JSON, and pieces of README.md and of source
code were counted in ternary, Yin-Yang and the screened codecs, 40 files of
1,000 bytes each, at 3 and 5 Illumina and 10 and 20 nanopore reads per strand
and a parity where some are lost. From 27 to 40 came back, and of random bytes
29 to 37. Files of zeros are the exception, in Yin-Yang at 10 nanopore reads: 23
of 40, where of random bytes it was 36. `nucle parity` tries the file itself,
and with what it plans all 40 came back. Others can be counted with `cargo run
--release -p nucle_vfs --example recovery -- --content random,line,json --file
F`.

Files that came back of 40, by what they hold, at 1,000 copies. The parity was
chosen so that some four in five of the files of random bytes came back, as near
as whole numbers allow, and the noise has the same seeds in every column.
`recovery` draws other files, so its counts differ by chance:

| Codec | Reads per strand | Parity | Random | Line | Table | JSON | README.md | Source | Zeros |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Yin-Yang | Illumina, 3 | 5 | 36 | 36 | 36 | 36 | 36 | 36 | 37 |
| Yin-Yang | Illumina, 5 | 2 | 35 | 37 | 36 | 36 | 37 | 38 | 39 |
| Yin-Yang | Nanopore, 10 | 9 | 36 | 38 | 39 | 38 | 40 | 38 | 23 |
| Yin-Yang | Nanopore, 20 | 4 | 36 | 40 | 40 | 40 | 40 | 38 | 38 |
| ternary | Illumina, 3 | 7 | 33 | 32 | 33 | 33 | 34 | 34 | 34 |
| ternary | Illumina, 5 | 2 | 34 | 32 | 33 | 33 | 34 | 33 | 34 |
| ternary | Nanopore, 10 | 6 | 36 | 36 | 37 | 33 | 35 | 36 | 33 |
| ternary | Nanopore, 20 | 1 | 29 | 27 | 32 | 28 | 28 | 32 | 27 |
| `yin-yang-screened` | Illumina, 3 | 5 | 33 | 34 | 33 | 33 | 33 | 32 | 33 |
| `yin-yang-screened` | Illumina, 5 | 2 | 37 | 36 | 36 | 35 | 37 | 35 | 35 |
| `yin-yang-screened` | Nanopore, 10 | 7 | 34 | 34 | 35 | 35 | 32 | 36 | 38 |
| `yin-yang-screened` | Nanopore, 20 | 3 | 32 | 33 | 34 | 38 | 28 | 35 | 31 |
| `ternary-screened` | Illumina, 3 | 7 | 34 | 32 | 33 | 33 | 34 | 30 | 34 |
| `ternary-screened` | Illumina, 5 | 2 | 34 | 33 | 33 | 33 | not run | not run | not run |
| `ternary-screened` | Nanopore, 10 | 5 | 33 | 32 | 35 | 31 | 27 | 28 | 34 |
| `ternary-screened` | Nanopore, 20 | 1 | 29 | 27 | 34 | 29 | 28 | 32 | 29 |

In 32 of the 39 rows the two are within 3 of each other, and in 36 within 5. In
the seven that are further apart more files came back than expected, by 4 to 8:
reading tries further ways to sort the reads, which can find a strand that the
first did not. All six rows where fewer than 95 came back have a warning, and so
have seven where 95 or more did.
