"""Is the difference between two decoders more than chance?

Decoders are scored on the same strands and the same reads, so they are
compared strand by strand: only the strands that one of them gets right and
the other does not say anything about which is better. `run.py` and
`decoders.py` keep what became of every strand next to the data, in
DIR/<dataset>/fates/<pool>/, and add to each result how many such strands
there are for every two decoders at every cap.

Standard library only.
"""

import itertools
import json
import math

# How many standard errors a 95% and a 99.9% interval reach either way.
Z95, Z999 = 1.959964, 3.290527


def folder(data, dataset, pool):
    return data / dataset / "fates" / pool


def add_pairs(result, fates):
    """Count the strands only one of two decoders gets right, for all rows
    of a result whose strands are on file, and write them into it."""
    text = json.loads(result.read_text(encoding="utf-8"))
    kept = {}
    for s in text["scores"]:
        cap = "all" if s["cap"] is None else str(s["cap"])
        path = fates / f"{s['decoder']}-{s['version']}-{cap}.txt"
        if path.exists():
            strands = path.read_text(encoding="ascii").strip()
            # The file must be the one this row was counted from.
            if strands.count("1") == s["exact"] and len(strands) == s["strands"]:
                kept.setdefault(s["cap"], {})[s["decoder"]] = strands
    text["pairs"] = [
        {"cap": cap, "a": a, "b": b, "only_a": sum(x == "1" and y == "0" for x, y in zip(rows[a], rows[b])), "only_b": sum(x == "0" and y == "1" for x, y in zip(rows[a], rows[b]))}
        for cap, rows in sorted(kept.items(), key=lambda item: (item[0] is not None, item[0] or 0))
        for a, b in itertools.combinations(sorted(rows), 2)
    ]
    result.write_text(json.dumps(text, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")


def interval(only_a, only_b, strands, z=Z95):
    """Interval for the share of strands A gets right minus B's, 95% as a rule.

    Wald's interval for paired shares after Agresti and Min (2005), who add
    half a strand to each of the four cells so that it holds when hardly any
    strands differ. With none that differ it still has a width.
    """
    a, b, n = only_a + 0.5, only_b + 0.5, strands + 2
    middle = (a - b) / n
    half = z * math.sqrt(a + b - (a - b) ** 2 / n) / n
    return middle - half, middle + half
