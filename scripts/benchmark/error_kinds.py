"""What kinds of errors the reads of a pool have, per 100 bases.

    python scripts/benchmark/error_kinds.py [--data DIR] [dataset[/pool] ...]

Aligns the first three reads of every twentieth strand that has reads with
their strand, with the fewest edits, and counts the bases read wrong, lost
and gained. Where an alignment could be drawn in several ways a base read
wrong is preferred to one lost and one gained. Takes about 10 seconds a
pool, and two minutes for each of DNAformer's.

Standard library only.
"""

import argparse
import itertools
import pathlib

import adapters
from fetch import default_data_dir
from run import selected

EVERY, READS = 20, 3


def edits(strand, read):
    """(bases read wrong, lost, gained) in an alignment with the fewest."""
    rows = [list(range(len(read) + 1))]
    for i, base in enumerate(strand, 1):
        last, row = rows[-1], [i]
        for j, called in enumerate(read, 1):
            row.append(min(last[j - 1] + (base != called), last[j] + 1, row[-1] + 1))
        rows.append(row)
    wrong = lost = gained = 0
    i, j = len(strand), len(read)
    while i or j:
        here = rows[i][j]
        if i and j and here == rows[i - 1][j - 1] + (strand[i - 1] != read[j - 1]):
            wrong += strand[i - 1] != read[j - 1]
            i, j = i - 1, j - 1
        elif i and here == rows[i - 1][j] + 1:
            lost, i = lost + 1, i - 1
        else:
            gained, j = gained + 1, j - 1
    return wrong, lost, gained


def kinds(folder):
    """The same per 100 bases for a prepared pool, and the reads looked at."""
    strands = ((s, r) for s, r in zip(adapters.lines(folder / "Centers.txt"), adapters.cnr_blocks(folder / "Clusters.txt"), strict=True) if r)
    total, bases, seen = [0, 0, 0], 0, 0
    for strand, reads in itertools.islice(strands, 0, None, EVERY):
        for read in reads[:READS]:
            total = [t + e for t, e in zip(total, edits(strand, read))]
            bases, seen = bases + len(strand), seen + 1
    return [100 * t / bases for t in total], seen


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("targets", nargs="*", metavar="dataset[/pool]", help="all of them if none is given")
    parser.add_argument("--data", type=pathlib.Path, default=default_data_dir(), help="where fetch.py put the data (default: %(default)s)")
    args = parser.parse_args()
    print(f"{'pool':36}{'wrong':>7}{'lost':>7}{'gained':>7}   reads")
    for dataset, pool in selected(args.targets, args.data):
        folder, _ = adapters.prepare(dataset, pool, args.data)
        (wrong, lost, gained), seen = kinds(folder)
        print(f"{dataset + '/' + pool:36}{wrong:7.2f}{lost:7.2f}{gained:7.2f}   {seen:,}", flush=True)


if __name__ == "__main__":
    main()
