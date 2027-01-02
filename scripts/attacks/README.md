# Programs written to get around the checker

`programs.txt.gz` holds 7,063 NucleScript programs. They were written
before the release of v0.1.99, to make a program that `nucle check` accepts run
something that `nucle explain` does not report. `check.py`
runs them on a build of `nucle` and prints a column of Table 1 of
[the paper](../../paper/nuclescript.pdf):

```bash
cargo build --release -p nucle-cli
python scripts/attacks/check.py target/release/nucle-cli
```

| | v0.1.98 | 60197523 | v0.1.99 |
|---|---:|---:|---:|
| Programs with a delete that ran and was not reported | 35 | 55 | 0 |
| Programs with a delete that ran and was not in the plan | 90 | 6 | 0 |
| Programs that hung or ended in an internal error | 18 | 8 | 0 |
| Programs accepted | 1,381 | 1,936 | 1,656 |
| Programs that the guard stopped | no guard | no guard | 0 |

`60197523` is a commit of 24 December 2026, before the last rounds of the attack
and before the guard, which stops a run before an operation that was not reported.

Most of these programs were written to break the language, and many are
variations of one idea. The counts say nothing about how often an ordinary
program would meet such a hole, and none about holes that no program here has.

## What is counted

- The table is of the 6,919 programs that were there when the guard was finished.
  `--all` adds 144 later ones. On v0.1.99 `--all` accepts 1,736. Three or
  four of those count as hung: they read files of 6,000 bytes in HEDGES back from
  simulated nanopore reads, which can take longer than the limit.
- A delete **ran** if `nucle run` says that it removed a file. It was **not
  reported** if no top-level declaration in `nucle explain` is Destructive, and
  **not in the plan** if `nucle plan` lists no delete and no note of it says that
  one may happen. A program that reports one delete and runs another too passes,
  so the first two rows can only be too low.
- A command that takes over 40 seconds counts as **hung**, so on a slow or
  busy machine this row can be higher. On v0.1.98 `34/lb_200.nsl` takes about that
  long, and the row is 18 or 19.
- Each program is counted once, however many copies of it were kept.
- `--show` names the programs. The exit code is 1 if one is in the first two rows.

Everything is unpacked into a temporary folder, which is removed at the end. The
programs store into and delete from pools in memory. `NUCLEOS_` variables
are taken out of the environment, so no pool on the disk is touched.

It needs Python 3.10 or later and nothing else, and takes one
minute for v0.1.99 on a PC with four programs at a time (`--jobs`), three with
`--all`, and 7 to 13 minutes for v0.1.98, some of whose runs do not end. The
programs were written on Windows; a few name a file with a backslash and can fail
to find it elsewhere.

## The archive

After decompression each entry is a line `==== LENGTH MARK NAME`, that many bytes, and
a line end. The mark is `table` for a program of Table 1, `later` for one
that came after, and `file` for a file that programs in the same folder name. The
folders are the rounds and scripts the programs came from, numbered in the order they were
written. `Centers.txt` and `Clusters.txt` are the sample of the Clustered Nanopore Reads
dataset (Microsoft, MIT licence) that is also in `nucle_ecc/tests/fixtures/cnr/`.
