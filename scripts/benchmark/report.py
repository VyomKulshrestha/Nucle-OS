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

PAGE = HERE.parents[1] / "docs" / "benchmark.md"
BEGIN, END = "<!-- tables: scripts/benchmark/report.py --write -->", "<!-- end of tables -->"
CAPS = [1, 2, 3, 5, 10, 20, None]
POLISH, VOTE = "vote_and_polish", "vote"

ERP = [f"erp173549.{f}_{c}" for f, copies in (("hifi", (1000, 25, 10, 5, 2)), ("lofi", (1000, 50, 25, 10, 5))) for c in copies]
# Table rows, in order: the results that make up each and its label. The two
# files of DNAformer's pool were made and sequenced together, and the
# published figures cover both.
ROWS = [
    ("cnr", ["cnr.minion"], "Clustered Nanopore Reads, MinION"),
    ("dnaformer nanopore", ["dnaformer.nanopore_random", "dnaformer.nanopore_semantic"], "DNAformer, MinION R9.4.1"),
    ("dnaformer illumina", ["dnaformer.illumina_random", "dnaformer.illumina_semantic"], "DNAformer, Illumina"),
    *[(name, [name], None) for name in ERP],
]


def load(name):
    path = HERE / "results" / f"{name}.json"
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def merge(parts):
    """One row from the results of several pools. Counts add up."""
    scores = {}
    for part in parts:
        for s in part["scores"]:
            into = scores.setdefault((s["decoder"], s["cap"]), dict.fromkeys(("strands", "strands_with_reads", "reads", "exact", "edits", "bases", "decode_seconds"), 0))
            for key in into:
                into[key] += s[key]
    reads = sum(sum(v for k, v in p["dataset"]["reads"].items() if k == "assigned") for p in parts)
    raw = sum(p["raw_error"] * p["dataset"]["reads"]["assigned"] for p in parts) / max(reads, 1)
    return {"scores": scores, "raw_error": raw, "shared": max(p["shared_16mers"] for p in parts), "idle": all(p["idle_machine"] for p in parts), "parts": parts}


def rows():
    for key, names, label in ROWS:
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
        ours = {"NucleOS, vote": row["scores"][VOTE, None], "NucleOS, vote + length-aware polish": row["scores"][POLISH, None]}
        lines = [(s["exact"] / s["strands_with_reads"], 100 * s["edits"] / s["bases"], f"**{name}**", "run here") for name, s in ours.items()]
        lines += [(m["exact"], 100 * (1 - m["accuracy"]), name, "published") for name, m in entry["methods"].items()]
        for exact, residual, name, origin in sorted(lines, reverse=True):
            body.append([entry["name"], name, origin, f"{100 * exact:.2f}", f"{residual:.3f}"])
    out += ["### Against published figures", table(["Dataset", "Decoder", "Figure", "Recovered, % of strands read", "Errors left, % of bases"], body, words=3)]

    out += [
        "### Recovered exactly, % of the strands with a read (vote + length-aware polish)",
        by_cap(data, POLISH, lambda s: percent(s["exact"], s["strands_with_reads"])),
        "### Recovered exactly, % of all strands designed (vote + length-aware polish)",
        by_cap(data, POLISH, lambda s: percent(s["exact"], s["strands"])),
        "### Errors left, % of bases (vote + length-aware polish)",
        by_cap(data, POLISH, lambda s: percent(s["edits"], s["bases"], 3)),
        "### Recovered exactly, % of the strands with a read (vote alone)",
        by_cap(data, VOTE, lambda s: percent(s["exact"], s["strands_with_reads"])),
        "### Decoding time, thread-seconds per 1,000 strands read (vote + length-aware polish)",
        by_cap([r for r in data if r[2]["idle"]], POLISH, lambda s: f"{1000 * s['decode_seconds'] / max(s['strands_with_reads'], 1):.1f}")
        if any(row["idle"] for _, _, row in data)
        else "",
    ]
    if busy := [label for _, label, row in data if not row["idle"]]:
        out.append(f"To be re-measured on an idle machine (`run.py --idle`): {'; '.join(busy)}.")
    out = [block for block in out if block]
    return "\n\n".join(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--write", action="store_true", help=f"replace the tables in {PAGE.name}")
    parser.add_argument("--check", action="store_true", help="exit with 1 if the page's tables differ from the results")
    args = parser.parse_args()
    text = tables()
    if not (args.write or args.check):
        print(text)
        return
    page = PAGE.read_text(encoding="utf-8")
    before, _, rest = page.partition(BEGIN)
    _, _, after = rest.partition(END)
    fresh = f"{before}{BEGIN}\n\n{text}\n\n{END}{after}"
    if args.write:
        PAGE.write_text(fresh, encoding="utf-8", newline="\n")
    elif fresh != page:
        sys.exit(f"{PAGE.name} is out of date: run python scripts/benchmark/report.py --write")


if __name__ == "__main__":
    main()
