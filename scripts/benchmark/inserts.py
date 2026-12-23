"""From raw reads to the part of each strand between its primers.

Merging read pairs, finding primers that contain errors, and choosing the
strand a read came from by its k-mers. Everything here works from what a
decoder may know, the primers and the ordered length; only `KmerIndex`,
which does the assignment, sees the reference strands.

Standard library only.
"""

from collections import Counter

COMPLEMENT = str.maketrans("ACGTN", "TGCAN")


def reverse_complement(sequence):
    return sequence.translate(COMPLEMENT)[::-1]


SEED = 16
MIN_OVERLAP = 20
# Share of the overlap in which the two reads may differ.
MAX_MISMATCH = 0.2


def merge_pair(first, first_quality, second, second_quality):
    """One sequence from the two reads of a pair, or None if no overlap is
    found. Where they differ the base with the higher quality stands. What
    either read has beyond the start of the other is adapter, and is cut.
    """
    second, second_quality = reverse_complement(second), second_quality[::-1]
    for seed in range(0, len(second) - SEED + 1, SEED // 2):
        at = first.find(second[seed : seed + SEED])
        if at >= 0:
            offset = at - seed
            break
    else:
        return None
    # `second` starts at `offset` in `first`; before 0 it runs into adapter,
    # and then `first` runs into adapter where `second` ends.
    start, end = max(offset, 0), min(len(first), offset + len(second))
    if end - start < MIN_OVERLAP:
        return None
    a, b = first[start:end], second[start - offset : end - offset]
    if a == b:
        overlap = a
    else:
        if sum(x != y for x, y in zip(a, b)) > MAX_MISMATCH * len(a):
            return None
        qa, qb = first_quality[start:end], second_quality[start - offset : end - offset]
        overlap = "".join(x if x == y or p >= q else y for x, y, p, q in zip(a, b, qa, qb))
    if offset < 0:
        return overlap
    return first[:start] + overlap + second[end - offset :]


class Finder:
    """Finds a short sequence in reads, errors allowed (Myers' bit-vector
    algorithm)."""

    def __init__(self, pattern, most_errors):
        self.length = len(pattern)
        self.most_errors = most_errors
        self.masks = {c: sum(1 << i for i, p in enumerate(pattern) if p == c) for c in "ACGTN"}

    def ends(self, text):
        """Where copies of the pattern end: for every stretch of end
        positions within the allowed edit distance, the first with the
        least."""
        full, top = (1 << self.length) - 1, 1 << (self.length - 1)
        positive, negative, score = full, 0, self.length
        found, best = [], self.most_errors + 1
        for i, c in enumerate(text):
            match = self.masks[c]
            vertical = match | negative
            horizontal = (((match & positive) + positive) ^ positive) | match
            up, down = (negative | ~(horizontal | positive)) & full, positive & horizontal
            if up & top:
                score += 1
            elif down & top:
                score -= 1
            up, down = (up << 1) & full, (down << 1) & full
            positive, negative = (down | ~(vertical | up)) & full, up & vertical
            if score < best:
                if best > self.most_errors:
                    found.append(i + 1)
                else:
                    found[-1] = i + 1
                best = score
            elif score > self.most_errors:
                best = self.most_errors + 1
        return found


class Inserts:
    """Cuts out what lies between a forward and a reverse primer."""

    def __init__(self, forward, reverse, length, slack, most_errors):
        # The reverse primer is found by reading backwards, so that both
        # searches end at the insert.
        self.forward = Finder(forward, most_errors)
        self.reverse = Finder(reverse[::-1], most_errors)
        self.lengths = range(length - slack, length + slack + 1)

    def one_way(self, read):
        starts = self.forward.ends(read)
        if not starts:
            return []
        stops = sorted(len(read) - e for e in self.reverse.ends(read[::-1]))
        inserts = []
        for start in starts:
            stop = next((s for s in stops if s > start), None)
            if stop is not None:
                inserts.append(read[start:stop])
        return inserts

    def find(self, read):
        """Every insert in a read, whichever strand was read: those of the
        ordered length give or take the slack, and how many were not."""
        both = self.one_way(read) + self.one_way(reverse_complement(read))
        right = [i for i in both if len(i) in self.lengths]
        return right, len(both) - len(right)


class KmerIndex:
    """Gives a read to the strand most of its k-mers come from."""

    def __init__(self, references, k=12, least=10):
        self.k = k
        self.least = least
        self.strands = {}
        for number, reference in enumerate(references):
            for i in range(len(reference) - k + 1):
                self.strands.setdefault(reference[i : i + k], set()).add(number)

    def strand(self, read):
        """The strand's number, or None if fewer than `least` k-mers point
        to it or another strand has as many."""
        votes = Counter()
        for i in range(len(read) - self.k + 1):
            votes.update(self.strands.get(read[i : i + self.k], ()))
        top = votes.most_common(2)
        if not top or top[0][1] < self.least or (len(top) == 2 and top[0][1] == top[1][1]):
            return None
        return top[0][0]
