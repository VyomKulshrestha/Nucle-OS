"""How the reference strands of the Clustered Nanopore Reads set overlap.

    python scripts/benchmark/cnr_cycle.py [Centers.txt]

Joins the strands by their 20-mers into the one cyclic sequence they were
all cut from, then counts its k-mers and compares it with itself a quarter
and a half turn on. docs/benchmark.md says what that means for a score.
Standard library only.
"""

import collections
import sys

from fetch import default_data_dir

JOIN = 20


def cycle(strands, k=JOIN):
    """The cyclic sequence the strands are windows of, or None."""
    follows = {}
    for s in strands:
        for i in range(len(s) - k):
            if follows.setdefault(s[i : i + k], s[i + k]) != s[i + k]:
                return None
    start = here = strands[0][:k]
    out = []
    while here in follows and len(out) <= len(follows):
        out.append(here[0])
        here = here[1:] + follows[here]
        if here == start:
            return "".join(out)
    return None


def kmer_counts(sequence, k):
    """How many k-mers of a cyclic sequence occur once, twice and so on."""
    wrapped = sequence + sequence[: k - 1]
    kmers = collections.Counter(wrapped[i : i + k] for i in range(len(sequence)))
    return dict(sorted(collections.Counter(kmers.values()).items()))


def turn(sequence, step):
    """Which base stands `step` places on from each base, if always the same."""
    seen = {}
    for a, b in zip(sequence, sequence[step:] + sequence[:step]):
        if seen.setdefault(a, b) != b:
            return None
    return seen


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else default_data_dir() / "cnr" / "raw" / "Centers.txt"
    strands = open(path, encoding="ascii").read().split()
    whole = cycle(strands)
    if whole is None:
        sys.exit("the strands are not windows of one cyclic sequence")
    wrapped = whole + whole[: max(map(len, strands))]
    n = len(whole)
    print(f"cycle of {n:,} bases; {sum(s in wrapped for s in strands):,} of {len(strands):,} strands are windows of it, {n / len(strands):.1f} bases apart on average")
    for k in (8, 9, 10):
        counts = kmer_counts(whole, k)
        print(f"{k}-mers: {sum(counts.values()):,} different ones of {4**k:,}; by number of occurrences: {counts}")
    for part in (2, 4, 8):
        print(f"the base {n // part:,} places on: {turn(whole, n // part) or 'not fixed by the base'}")


if __name__ == "__main__":
    main()
