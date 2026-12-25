"""Turn the benchmark's results into the tables of docs/benchmark.md.

    python scripts/benchmark/report.py            # print the tables
    python scripts/benchmark/report.py --write    # put them in the page
    python scripts/benchmark/report.py --check    # fail if the page is stale

Reads scripts/benchmark/results/*.json and published.json. Standard library
only.
"""

import argparse
import json
import sys

from fetch import HERE
from pairs import Z95, Z999, interval

PAGE = HERE.parents[1] / "docs" / "benchmark.md"
BEGIN, END = "<!-- tables: scripts/benchmark/report.py --write -->", "<!-- end of tables -->"
CAPS = [1, 2, 3, 5, 10, 20, None]
POLISH, VOTE = "vote_and_polish", "vote"

OTHERS = {"bbs": "BBS", "cpl": "CPL", "acor": "ACOR", "trellis_bma": "Trellis BMA"}

ERP = [f"erp173549.{f}_{c}" for f, copies in (("hifi", (1000, 25, 10, 5, 2)), ("lofi", (1000, 50, 25, 10, 5))) for c in copies]
MGCPLUS = [f"mgcplus.{r}" for r in ("illumina", "nanopore_sup", "nanopore_hac", "nanopore_fast")]
LCRC = [f"lcrc.{r}" for r in ("hfs_illumina", "hfs_minion_fast", "hfs_minion_fast_live", "lcs_illumina", "lcs_minion_sup", "lcs_aged_illumina")]
AGEING = [f"ageing.{day}_{pool}" for pool in ("genscript_gcall", "genscript_gcfix", "twist_gcall", "twist_gcfix") for day in ("0a", "0b", "2d", "4d", "7d")]
# Rows recorded under a commit that was moved before it reached the main
# branch, and a commit there with the same nucle_ecc apart from the benchmark.
SAME_DECODER = {"4bef4556dbce": "dbd1ddf3ba4c"}
# CPL makes random choices. Run twice on the 9,984 strands of `cnr` it got
# 9,480 and 9,473 right with all reads, 9,160 and 9,177 with ten. In points:
CPL_MOVES = {True: 100 * 7 / 9984, False: 100 * 17 / 9984}
# Table rows, in order: the results that make up each and its label. The two
# files of DNAformer's pool were made and sequenced together, and the
# published figures cover both.
ROWS = [
    ("cnr", ["cnr.minion"], "Clustered Nanopore Reads, MinION"),
    ("dnaformer nanopore", ["dnaformer.nanopore_random", "dnaformer.nanopore_semantic"], "DNAformer, MinION R9.4.1"),
    ("dnaformer illumina", ["dnaformer.illumina_random", "dnaformer.illumina_semantic"], "DNAformer, Illumina"),
    *[(name, [name], None) for name in ERP + MGCPLUS + LCRC + AGEING],
]
# Scored so that a slow decoder can be compared on the same strands.
SAMPLE = ("cnr sample", ["cnr.minion_sample"], None)


def load(name):
    path = HERE / "results" / f"{name}.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def merge(parts):
    """One row from the results of several pools. Counts add up."""
    scores = {}
    for part in parts:
        for s in part["scores"]:
            # A row stands for all of its parts or is left out.
            if not all(any((s["decoder"], s["cap"]) == (o["decoder"], o["cap"]) for o in p["scores"]) for p in parts):
                continue
            into = scores.setdefault((s["decoder"], s["cap"]), dict.fromkeys(("strands", "strands_with_reads", "reads", "exact", "edits", "bases", "decode_seconds"), 0))
            for key in into:
                into[key] += s[key]
    # Strands only one of two decoders gets right, where every part has them.
    apart = {}
    for part in parts:
        for p in part.get("pairs", []):
            into = apart.setdefault((p["a"], p["b"], p["cap"]), [0, 0, 0])
            into[0] += p["only_a"]
            into[1] += p["only_b"]
            into[2] += 1
    apart = {k: v[:2] for k, v in apart.items() if v[2] == len(parts)}
    reads = sum(sum(v for k, v in p["dataset"]["reads"].items() if k == "assigned") for p in parts)
    raw = sum(p["raw_error"] * p["dataset"]["reads"]["assigned"] for p in parts) / max(reads, 1)
    return {"scores": scores, "apart": apart, "raw_error": raw, "shared": max(p["shared_16mers"] for p in parts), "idle": all(p["idle_machine"] for p in parts), "parts": parts}


def rows(wanted=ROWS):
    for key, names, label in wanted:
        parts = [load(n) for n in names]
        if all(parts):
            yield key, label or parts[0]["dataset"]["title"], merge(parts)


def table(header, body, words=1):
    """Markdown, with the first `words` columns set left and the rest right."""
    align = ["---"] * words + ["---:"] * (len(header) - words)
    return "\n".join("| " + " | ".join(line) + " |" for line in [header, align, *body])


def percent(a, b, digits=2):
    return f"{100 * a / b:.{digits}f}" if b else "n/a"


def by_cap(data, decoder, cell):
    header = ["Pool"] + ["all" if c is None else str(c) for c in CAPS]
    return table(header, [[label] + [cell(row["scores"][decoder, c]) if (decoder, c) in row["scores"] else "" for c in CAPS] for _, label, row in data])


def tables():
    data = list(rows())
    published = json.loads((HERE / "published.json").read_text(encoding="utf-8"))
    out = []

    body = []
    for _, label, row in data:
        s = row["scores"][POLISH, None]
        body.append([label, f"{s['strands']:,}", f"{s['strands'] - s['strands_with_reads']:,}", f"{s['reads']:,}",
                     f"{s['reads'] / max(s['strands_with_reads'], 1):.1f}", f"{100 * row['raw_error']:.2f}%", f"{100 * row['shared']:.2f}%"])
    out += ["### Pools", table(["Pool", "Strands", "Missing", "Reads assigned", "Reads per strand read", "Raw error", "16-mers shared between strands"], body)]

    body = []
    for entry in published["datasets"]:
        row = next((r for key, _, r in data if key == entry["row"]), None)
        if row is None:
            continue
        lines = [(row["scores"][VOTE, None], "**NucleOS, vote**"), (row["scores"][POLISH, None], "**NucleOS, vote + length-aware polish**")]
        lines += [(row["scores"][d, None], title) for d, title in OTHERS.items() if (d, None) in row["scores"]]
        lines = [(s["exact"] / s["strands_with_reads"], 100 * s["edits"] / s["bases"], name, "run here") for s, name in lines]
        lines += [(m["exact"], 100 * (1 - m["accuracy"]), name, "quoted") for name, m in entry["methods"].items()]
        for exact, residual, name, origin in sorted(lines, reverse=True):
            body.append([entry["name"], name, origin, f"{100 * exact:.2f}", f"{residual:.3f}"])
    out += ["### All reads, next to published figures", table(["Dataset", "Decoder", "Figure", "Recovered, % of strands read", "Errors left, % of bases"], body, words=3)]

    # Every interval below, which WHAT_COUNTS counts once they are all there.
    compared = set()
    out += ["### Which differences count", WHAT_COUNTS]
    for cap in (None, 10, 5, 3):
        body = []
        for _, label, row in list(rows([SAMPLE])) + data:
            there = [d for d in (POLISH, *OTHERS) if share(row, d, cap) is not None]
            # Pools where only BBS was run have a table of their own.
            if len(there) > 2:
                best = ahead_of_all(row, there, cap)
                compared.update((label, d, cap) for d in there[1:] if difference(row, d, POLISH, cap))
                body.append([label] + [against_ours(row, d, cap, best) if d in there else "" for d in (POLISH, *OTHERS)])
        if body:
            reads = "all reads" if cap is None else f"at most {cap} reads per strand"
            out += [f"### Head to head, {reads}", HEAD_TO_HEAD, table(["Pool", "NucleOS", *OTHERS.values()], body)]

    caps = (1, 2, 3, 5, 10, None)
    body = []
    for _, label, row in data:
        if share(row, "bbs", None) is not None:
            cells = []
            for cap in caps:
                best = ahead_of_all(row, (POLISH, "bbs"), cap)
                compared.add((label, "bbs", cap))
                cells.append(f"{against_ours(row, POLISH, cap, best)} / {against_ours(row, 'bbs', cap, best)}")
            body.append([label, *cells])
    if body:
        header = ["Pool"] + ["all reads" if c is None else "1 read" if c == 1 else f"{c} reads" for c in caps]
        both = [row for _, _, row in data if ("bbs", None) in row["scores"]]
        for name, grade in (("**Pools with a lead**", "lead"), ("Pools with a marginal difference", "marginal")):
            tally = [[sum(standing(row, a, b, cap) == grade for row in both) for a, b in ((POLISH, "bbs"), ("bbs", POLISH))] for cap in caps]
            body.append([name] + [f"{ours} / {theirs}" for ours, theirs in tally])
        out += [f"### NucleOS and BBS on all {len(both)} pools", "NucleOS / BBS, in the same form as above. The last two rows count pools, and 20 of them are the ageing series, which is four sets of strands.", table(header, body)]

    def folded(title, text):
        return f"<details><summary>{title}</summary>\n\n{text}\n\n</details>"

    out += [
        "### NucleOS by reads per strand",
        "Vote + length-aware polish. Recovered exactly, % of the strands with a read:",
        by_cap(data, POLISH, lambda s: percent(s["exact"], s["strands_with_reads"])),
        "Recovered exactly, % of all strands designed:",
        by_cap(data, POLISH, lambda s: percent(s["exact"], s["strands"])),
        folded("Errors left, % of bases", by_cap(data, POLISH, lambda s: percent(s["edits"], s["bases"], 3))),
        folded("The vote alone: recovered exactly, % of the strands with a read", by_cap(data, VOTE, lambda s: percent(s["exact"], s["strands_with_reads"]))),
    ]

    timed = [row for row in data if row[2]["idle"]]
    out += ["### Time", "Thread-seconds per 1,000 strands read, vote + length-aware polish."]
    if timed:
        out.append(by_cap(timed, POLISH, lambda s: f"{1000 * s['decode_seconds'] / max(s['strands_with_reads'], 1):.1f}"))
    if len(timed) < len(data):
        waiting = "All pools are" if not timed else f"{len(data) - len(timed)} of {len(data)} pools are"
        out.append(f"{waiting} still to be re-measured on an idle machine (`run.py --idle`).")

    versions = sorted({s["version"] for _, _, row in data for part in row["parts"] for s in part["scores"] if s["decoder"] in (VOTE, POLISH)})
    out.append("NucleOS rows were made with the decoder of commit " + ", ".join(f"{SAME_DECODER[v]} (recorded as {v})" if v in SAME_DECODER else v for v in versions) + ".")
    n = len(compared)
    return "\n\n".join(out).replace("COMPARISONS", str(n)).replace("BY_CHANCE", f"{n * 0.05:.0f}").replace("STRICTLY", "fewer than one" if n < 1000 else f"{n / 1000:.0f}")


def share(row, decoder, cap):
    s = row["scores"].get((decoder, cap))
    return round(100 * s["exact"] / s["strands_with_reads"], 2) if s else None


WHAT_COUNTS = (
    "The brackets below hold COMPARISONS different intervals of 95%. Were no decoder better than another, about BY_CHANCE of them would leave "
    "out zero all the same. So a lead counts only where a 99.9% interval leaves out zero too, which STRICTLY would by chance. A difference "
    "that only the 95% interval shows is called marginal, and anything less level. CPL makes random choices, so its intervals must also "
    f"leave out what its share moved between two runs on `cnr`: {CPL_MOVES[True]:.2f} points with all reads and {CPL_MOVES[False]:.2f} with ten, "
    "which stands for fewer as well. All this is decided before rounding, so an end printed as 0.00 can lie on either side of zero."
)
HEAD_TO_HEAD = (
    "Recovered exactly, % of the strands with a read. All run here on the same reads, except that CPL uses at most 32 of a strand's, drawn "
    "at random. In brackets, how many points the decoder is ahead of NucleOS (behind, if negative), as a 95% interval over the strands that "
    "only one of the two gets right. A figure is bold only if its decoder has a lead on every other in the row, by the rule above."
)


def difference(row, a, b, cap, z=Z95):
    """Interval for a's share of strands minus b's, in points."""
    first, second = sorted((a, b))
    if (first, second, cap) not in row["apart"]:
        return None
    only_first, only_second = row["apart"][first, second, cap]
    low, high = interval(only_first, only_second, row["scores"][a, cap]["strands_with_reads"], z)
    return (100 * low, 100 * high) if a == first else (-100 * high, -100 * low)


def standing(row, a, b, cap):
    """Whether a has a "lead" on b, is ahead by a "marginal" difference, or
    neither (None).

    With hundreds of comparisons, one in twenty 95% intervals leaves out zero
    by chance, so a lead takes a 99.9% interval that does. CPL's intervals
    must leave out what it moves from run to run as well.
    """
    if difference(row, a, b, cap) is None:
        return None
    least = CPL_MOVES[cap is None] if "cpl" in (a, b) else 0
    if difference(row, a, b, cap, Z999)[0] > least:
        return "lead"
    return "marginal" if difference(row, a, b, cap)[0] > least else None


def ahead_of_all(row, decoders, cap):
    """The decoder with a lead on each of the others."""
    return next((a for a in decoders if all(standing(row, a, b, cap) == "lead" for b in decoders if b != a)), None)


def against_ours(row, decoder, cap, best):
    figure = f"{share(row, decoder, cap):.2f}"
    if decoder == best:
        figure = f"**{figure}**"
    gap = None if decoder == POLISH else difference(row, decoder, POLISH, cap)
    return figure if gap is None else f"{figure} ({gap[0]:+.2f} to {gap[1]:+.2f})"


def refreshed():
    """The page with the tables the results give."""
    before, _, rest = PAGE.read_text(encoding="utf-8").partition(BEGIN)
    _, _, after = rest.partition(END)
    return f"{before}{BEGIN}\n\n{tables()}\n\n{END}{after}"


def write():
    PAGE.write_text(refreshed(), encoding="utf-8", newline="\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--write", action="store_true", help=f"replace the tables in {PAGE.name}")
    parser.add_argument("--check", action="store_true", help="exit with 1 if the page's tables differ from the results")
    args = parser.parse_args()
    if args.write:
        write()
    elif args.check:
        if refreshed() != PAGE.read_text(encoding="utf-8"):
            sys.exit(f"{PAGE.name} is out of date: run python scripts/benchmark/report.py --write")
    else:
        print(tables())


if __name__ == "__main__":
    main()
