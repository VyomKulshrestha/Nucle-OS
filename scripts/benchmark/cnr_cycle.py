"""How the reference strands of the Clustered Nanopore Reads set overlap.

    python scripts/benchmark/cnr_cycle.py [Centers.txt]

Joins the strands by their 20-mers into the one cyclic sequence they were
all cut from, then counts its k-mers and compares it with itself a quarter
and a half turn on. If the pool has been scored, it also counts how often two
strands that overlap are both rebuilt wrong, and how much wider that makes the
interval for BBS's lead. docs/benchmark.md says what that means for a score.
Standard library only.
"""

import collections
import json
import math
import pathlib
import sys

import pairs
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


def overlapping(strands, whole, bases):
    """Pairs of strands that share at least this many bases of the cycle."""
    wrapped, n = whole + whole[: max(map(len, strands))], len(whole)
    order = sorted((wrapped.index(s), i) for i, s in enumerate(strands))
    for at, (start, i) in enumerate(order):
        for step in range(1, len(order)):
            there, j = order[(at + step) % len(order)]
            if (there - start) % n > len(strands[i]) - bases:
                break
            yield i, j


def wrong_together(close, fates):
    """How many times more often than by chance both of a pair are wrong."""
    close = [(i, j) for i, j in close if "-" not in (fates[i], fates[j])]
    wrong = fates.count("0") / (len(fates) - fates.count("-"))
    return sum(fates[i] == fates[j] == "0" for i, j in close) / len(close) / wrong**2


def lead(close, a, b, z=pairs.Z95):
    """a's share minus b's, as an interval in which the strands of each pair
    may be won or lost together."""
    won = {i: (x == "1") - (y == "1") for i, (x, y) in enumerate(zip(a, b)) if x != "-"}
    mean = sum(won.values()) / len(won)
    spread = sum((w - mean) ** 2 for w in won.values())
    spread += 2 * sum((won[i] - mean) * (won[j] - mean) for i, j in close if i in won and j in won)
    half = z * math.sqrt(spread) / len(won)
    return mean - half, mean + half


def fates_of(decoder):
    """What became of every strand of the pool, all reads used, or None."""
    result = json.loads((pathlib.Path(__file__).parent / "results" / "cnr.minion.json").read_text(encoding="utf-8"))
    version = next(s["version"] for s in result["scores"] if s["decoder"] == decoder and s["cap"] is None)
    path = pairs.folder(default_data_dir(), "cnr", "minion") / f"{decoder}-{version}-all.txt"
    return path.read_text(encoding="ascii").strip() if path.exists() else None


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
    ours, bbs = fates_of("vote_and_polish"), fates_of("bbs")
    if ours and bbs and len(ours) == len(bbs) == len(strands):
        half = list(overlapping(strands, whole, len(strands[0]) // 2))
        print(f"strands that overlap by half or more are both wrong {wrong_together(half, ours):.1f} times as often as by chance for NucleOS, {wrong_together(half, bbs):.1f} times for BBS")
        for name, close in (("were the strands independent", []), ("with those that overlap won or lost together", list(overlapping(strands, whole, 1)))):
            low, high = lead(close, bbs, ours)
            print(f"BBS's lead, {name}: {100 * low:.2f} to {100 * high:.2f} points")


if __name__ == "__main__":
    main()
