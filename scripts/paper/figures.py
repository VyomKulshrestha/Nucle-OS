"""Draw the figures of paper/nuclescript.tex from what the repository measured.

    python scripts/paper/figures.py

`benchmark.pdf`: how many points NucleOS is ahead of BBS on every pool of the
read benchmark, from scripts/benchmark/results/*.json, by the intervals and the
rule of scripts/benchmark/report.py.
`benchmark_table.tex`: the rows of the paper's table of four decoders, from the
same results.
`channel.pdf`: what the simulated channel says of a pool beside what was counted
in it, from the tables of docs/channel.md.

Needs matplotlib 3.8 or later. The figures go to paper/figures/, at the width
of the paper's text, so that their letters are as large as its captions'.
"""

import re
import sys
from pathlib import Path

import matplotlib

matplotlib.use("pdf")
import matplotlib.pyplot as plt
from matplotlib.lines import Line2D

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts" / "benchmark"))
import report  # noqa: E402
from pairs import Z999  # noqa: E402

OUT = ROOT / "paper" / "figures"
WIDTH = 6.3  # inches, the paper's text width
OURS, THEIRS, INK, FAINT = "#0b5394", "#c55a11", "#222222", "#b8b8b8"

plt.rcParams.update({
    "font.family": "sans-serif",
    "font.sans-serif": ["Latin Modern Sans", "Helvetica", "Arial", "Liberation Sans", "DejaVu Sans"],
    "font.size": 9, "axes.labelsize": 9, "axes.titlesize": 9, "xtick.labelsize": 9, "ytick.labelsize": 9, "legend.fontsize": 9,
    "axes.edgecolor": INK, "axes.labelcolor": INK, "text.color": INK, "xtick.color": INK, "ytick.color": INK,
    "axes.linewidth": 0.6, "xtick.major.width": 0.6, "ytick.major.width": 0.6,
    "pdf.fonttype": 42, "axes.unicode_minus": True,
})

# The rows of the benchmark in the order of its page, as (group, [(row, label)]).
DAYS = [("0a", "not aged, 1"), ("0b", "not aged, 2"), ("2d", "2 days"), ("4d", "4 days"), ("7d", "7 days")]
GROUPS = [
    ("Clustered Nanopore Reads", [("cnr", "MinION")]),
    ("DNAformer", [("dnaformer nanopore", "MinION R9.4.1"), ("dnaformer illumina", "Illumina")]),
    ("ERP173549, by copies", [(f"erp173549.hifi_{c}", f"high fidelity, {c:,}") for c in (1000, 25, 10, 5, 2)] + [(f"erp173549.lofi_{c}", f"low fidelity, {c:,}") for c in (1000, 50, 25, 10, 5)]),
    ("DNA-MGC+", [("mgcplus.illumina", "Illumina"), ("mgcplus.nanopore_sup", "R10.4.1, super-accurate"), ("mgcplus.nanopore_hac", "R10.4.1, high-accuracy"), ("mgcplus.nanopore_fast", "R10.4.1, fast")]),
    ("LCRC", [("lcrc.hfs_illumina", "high fidelity, Illumina"), ("lcrc.hfs_minion_fast", "high fidelity, MinION fast"), ("lcrc.hfs_minion_fast_live", "same, real-time run"), ("lcrc.lcs_illumina", "low cost, Illumina"), ("lcrc.lcs_minion_sup", "low cost, MinION sup."), ("lcrc.lcs_aged_illumina", "low cost, aged, Illumina")]),
    ("Ageing, GenScript, any GC", [(f"ageing.{d}_genscript_gcall", text) for d, text in DAYS]),
    ("Ageing, GenScript, 50% GC", [(f"ageing.{d}_genscript_gcfix", text) for d, text in DAYS]),
    ("Ageing, Twist, any GC", [(f"ageing.{d}_twist_gcall", text) for d, text in DAYS]),
    ("Ageing, Twist, 50% GC", [(f"ageing.{d}_twist_gcfix", text) for d, text in DAYS]),
]


def benchmark():
    found = {key: row for key, _, row in report.rows()}
    assert sorted(found) == sorted(key for _, rows in GROUPS for key, _ in rows), "a pool has no place in the figure"
    lines, y = [], 0.0
    for group, rows in GROUPS:
        lines.append((y, group, None))
        y += 1
        for key, label in rows:
            lines.append((y, label, found[key]))
            y += 1
        y += 0.35
    fig, axes = plt.subplots(1, 2, figsize=(WIDTH, 8.35), sharey=True)
    for ax, cap, title, lim in ((axes[0], None, "All reads", (-5.4, 2.4)), (axes[1], 3, "At most 3 reads per strand", (-11.5, 13.5))):
        ax.axvline(0, color=INK, lw=0.7, zorder=1)
        for at, _, row in lines:
            if row is None:
                continue
            low, high = report.difference(row, report.POLISH, "bbs", cap, Z999)
            middle = (low + high) / 2
            assert lim[0] < low and high < lim[1]
            ahead = report.standing(row, report.POLISH, "bbs", cap) == "lead"
            behind = report.standing(row, "bbs", report.POLISH, cap) == "lead"
            colour = OURS if ahead else THEIRS if behind else INK
            ax.plot([low, high], [at, at], color=colour, lw=1.3, solid_capstyle="butt", zorder=2)
            ax.plot(middle, at, marker="o" if ahead else "s" if behind else "o", ms=4.6 if ahead else 4.3, mfc=colour if ahead or behind else "white", mec=colour, mew=0.9, zorder=3)
        ax.set_xlim(lim)
        ax.set_title(title)
        ax.grid(axis="x", color=FAINT, lw=0.35)
        ax.set_axisbelow(True)
        for side in ("top", "right", "left"):
            ax.spines[side].set_visible(False)
        ax.tick_params(axis="y", length=0)
    axes[0].set_ylim(y - 0.2, -0.8)
    axes[0].set_yticks([at for at, _, _ in lines], [label for _, label, _ in lines])
    for tick, (_, _, row) in zip(axes[0].get_yticklabels(), lines):
        if row is None:
            tick.set_fontweight("bold")
            tick.set_ha("left")
            tick.set_x(-0.86)
    fig.supxlabel("Strands rebuilt exactly, NucleOS minus BBS, in percentage points, with 99.9% intervals", fontsize=9, y=0.035)
    handles = [Line2D([], [], color=OURS, marker="o", ms=4.6, lw=1.3), Line2D([], [], color=THEIRS, marker="s", ms=4.3, lw=1.3), Line2D([], [], color=INK, marker="o", ms=4.6, mfc="white", lw=1.3)]
    fig.legend(handles, ["NucleOS ahead", "BBS ahead", "neither"], loc="lower center", ncols=3, frameon=False, bbox_to_anchor=(0.5, -0.006), columnspacing=2.2)
    fig.subplots_adjust(left=0.30, right=0.985, top=0.972, bottom=0.085, wspace=0.07)
    fig.savefig(OUT / "benchmark.pdf", metadata={"CreationDate": None})


def decoders():
    """The pools on which four decoders were run, as rows of a LaTeX table: a
    figure is bold if its decoder leads all others in the row, and has + or -
    if it leads NucleOS or NucleOS leads it."""
    found = {key: row for key, _, row in report.rows()}
    four = (report.POLISH, "bbs", "cpl", "acor")
    names = {"Clustered Nanopore Reads": "CNR", "ERP173549, by copies": "ERP173549"}
    out = []
    for group, rows in GROUPS:
        for key, label in rows:
            row = found[key]
            if any((d, None) not in row["scores"] for d in four):
                continue
            cells = []
            for cap in (None, 3):
                best = report.ahead_of_all(row, four, cap)
                for d in four:
                    text = f"{report.share(row, d, cap):.2f}"
                    text = f"\\textbf{{{text}}}" if d == best else text
                    ahead = d != report.POLISH and report.standing(row, d, report.POLISH, cap) == "lead"
                    behind = d != report.POLISH and report.standing(row, report.POLISH, d, cap) == "lead"
                    cells.append(text + ("\\ahead" if ahead else "\\behind" if behind else "\\level"))
            out.append(f"{names.get(group, group)}: {label} & " + " & ".join(cells) + r" \\")
    (OUT / "benchmark_table.tex").write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")


SHARE = re.compile(r"([\d.]+) \(([\d.]+)-([\d.]+)\)")


def shares(cell):
    return [tuple(map(float, found)) for found in SHARE.findall(cell)]


def table_after(text, words):
    """The first Markdown table after `words`, as rows of cells."""
    lines = iter(text[text.index(words):].splitlines())
    line = next(line for line in lines if line.startswith("|"))
    body = []
    while line.startswith("|"):
        body.append([cell.strip() for cell in line.strip("|").split("|")])
        line = next(lines, "")
    return body[0], body[2:]


def bars(ax, x, y, **style):
    """A point with its 95% intervals both ways."""
    ax.plot([x[1], x[2]], [y[0], y[0]], color=style["mec"], lw=0.8, zorder=2)
    ax.plot([x[0], x[0]], [y[1], y[2]], color=style["mec"], lw=0.8, zorder=2)
    ax.plot(x[0], y[0], ls="", zorder=3, mew=0.9, **style)


def channel():
    page = (ROOT / "docs" / "channel.md").read_text(encoding="utf-8")
    header, pools = table_after(page, "## Against real pools")
    _, dilutions = table_after(page, "**With `--copies` set to what a tube was diluted to")
    fig, (left, right) = plt.subplots(1, 2, figsize=(WIDTH, 3.45))

    # Strands without a read. A pool counts as used if the fit of the amounts
    # saw it, since that is what decides how many strands are lost.
    fitted = dict(marker="s", ms=4.6, mfc=INK, mec=INK)
    held = dict(marker="o", ms=5.2, mfc="white", mec=OURS)
    strict = dict(marker="x", ms=4.8, mfc=THEIRS, mec=THEIRS)
    seen = {"fitted": 0, "held": 0, "strict": 0}
    for row in pools:
        real, simulated = shares(row[1])
        if "copies" in row[0] and "1,000" not in row[0]:
            continue  # drawn from the table of the dilutions, below
        used = "amounts" in row[0].split(";")[1]
        seen["fitted" if used else "held"] += 1
        # A share that rounds to nothing is drawn at the edge.
        bars(left, [max(v, 0.03) for v in real], [max(v, 0.03) for v in simulated], **(fitted if used else held))
    for name, copies, _, real, simulated, others, _ in dilutions:
        if copies == "1,000":
            continue
        used = "not fitted" not in name
        seen["fitted" if used else "held"] += 1
        bars(left, shares(real)[0], shares(simulated)[0], **(fitted if used else held))
        if not used:
            seen["strict"] += 1
            left.plot(shares(real)[0][0], float(others.rstrip("%")), ls="", mew=1.3, zorder=4, **strict)
    left.set_xscale("log")
    left.set_yscale("log")
    left.set_xlim(0.025, 30)
    left.set_ylim(0.025, 30)
    ticks = [0.03, 0.1, 0.3, 1, 3, 10, 30]
    for axis in (left.xaxis, left.yaxis):
        axis.set_ticks(ticks, [f"{t:g}" for t in ticks])
        axis.set_minor_locator(matplotlib.ticker.NullLocator())
    left.set_title("(a) Strands without a read, %")

    # Strands rebuilt from at most five reads.
    five = header.index("5")
    groups = {"illumina": dict(marker="s", ms=4.6, mfc=INK, mec=INK), "nanopore": dict(marker="o", ms=5.2, mfc="white", mec=OURS)}
    for row in pools:
        nanopore = "MinION" in row[0] or "PromethION" in row[0]
        bars(right, *shares(row[five]), **groups["nanopore" if nanopore else "illumina"])
    named = {"LCRC high fidelity, MinION": ("LCRC, MinION, fast", (-2.6, -4.6), "left"), "DNA-MGC+, PromethION, fast": ("DNA-MGC+, fast", (-3.5, 4.2), "center"), "DNAformer, MinION": ("DNAformer, MinION", (0, -4.6), "center")}
    for row in pools:
        for start, (text, (dx, dy), side) in named.items():
            if row[0].startswith(start):
                real, simulated = shares(row[five])
                right.text(real[0] + dx, simulated[0] + dy, text, ha=side, va="center", bbox=dict(fc="white", ec="none", pad=0.6))
    right.set_xlim(39, 103)
    right.set_ylim(39, 103)
    right.set_xticks(range(40, 101, 10))
    right.set_yticks(range(40, 101, 10))
    right.set_title("(b) Strands right from at most 5 reads, %")
    for ax, (low, high) in ((left, (0.025, 30)), (right, (39, 103))):
        ax.plot([low, high], [low, high], color=FAINT, lw=0.8, zorder=1)
        ax.set_xlabel("counted in the real pool")
        ax.set_aspect("equal")
        for side in ("top", "right"):
            ax.spines[side].set_visible(False)
    left.set_ylabel("simulated")
    left.legend([Line2D([], [], ls="", **fitted), Line2D([], [], ls="", **held), Line2D([], [], ls="", mew=1.3, **strict)], ["amounts fitted on it", "not fitted", "not fitted, molecules\nfrom the other runs"], loc="upper left", frameon=False, handletextpad=0.2, borderpad=0, labelspacing=0.35, bbox_to_anchor=(0.0, 1.0))
    right.legend([Line2D([], [], ls="", **groups["illumina"]), Line2D([], [], ls="", **groups["nanopore"])], ["Illumina", "nanopore"], loc="lower right", frameon=False, handletextpad=0.2, borderpad=0, labelspacing=0.35)
    fig.subplots_adjust(left=0.085, right=0.99, top=0.93, bottom=0.135, wspace=0.17)
    fig.savefig(OUT / "channel.pdf", metadata={"CreationDate": None})
    print("channel, panel a:", seen)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    benchmark()
    decoders()
    channel()
    print("wrote", *(path.name for path in sorted(OUT.iterdir())))
