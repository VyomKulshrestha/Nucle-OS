"""Set the simulated channel beside real pools, as docs/channel.md shows it.

    python scripts/channel/compare.py --data DIR [pool ...]

DIR holds the datasets as `scripts/benchmark/fetch.py` and `adapters.py`
leave them (`<dataset>/prepared/<pool>/`). Runs the `channel_check` example
of `nucle_vfs` on each pool and prints its table, then one line per pool for
the figures that matter most. Molecules per strand of the diluted runs are
counted from their reads first. Standard library only.
"""

import argparse
import os
import pathlib
import re
import subprocess

ROOT = pathlib.Path(__file__).resolve().parents[2]

# Pool, how it was made, how it was read, and the part it had in the fit. A
# pool diluted from another is counted against that one.
POOLS = {
    "dnaformer/illumina_random": ("twist", "illumina", "errors, yield"),
    "dnaformer/illumina_semantic": ("twist", "illumina", "none"),
    "lcrc/hfs_illumina": ("twist", "illumina", "none"),
    "cnr/minion": ("twist", "nanopore", "errors, yield"),
    "dnaformer/nanopore_random": ("twist", "nanopore", "none"),
    "lcrc/hfs_minion_fast": ("twist", "nanopore", "none"),
    "mgcplus/nanopore_fast": ("twist", "nanopore", "none"),
    "mgcplus/nanopore_sup": ("twist", "nanopore-sup", "errors"),
    "lcrc/lcs_minion_sup": ("twist", "nanopore-sup", "none"),
    "erp173549/hifi_1000": ("array-hifi", "array-hifi", "errors, yield"),
    "erp173549/hifi_25": ("array-hifi", "array-hifi", "yield"),
    "erp173549/hifi_10": ("array-hifi", "array-hifi", "none"),
    "erp173549/hifi_5": ("array-hifi", "array-hifi", "yield"),
    "erp173549/hifi_2": ("array-hifi", "array-hifi", "none"),
    "erp173549/lofi_1000": ("array-lofi", "array-lofi", "errors, yield"),
    "erp173549/lofi_50": ("array-lofi", "array-lofi", "yield"),
    "erp173549/lofi_25": ("array-lofi", "array-lofi", "none"),
    "erp173549/lofi_10": ("array-lofi", "array-lofi", "none"),
    "erp173549/lofi_5": ("array-lofi", "array-lofi", "yield"),
}
SUMMARY = ["strands without a read", "at most 1 reads", "at most 3 reads", "at most 5 reads", "at most 10 reads", "at most 30 reads"]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("pools", nargs="*", help="only these pools")
    parser.add_argument("--data", type=pathlib.Path, default=os.environ.get("NUCLE_BENCH_DATA"), help="where the datasets are (default: $NUCLE_BENCH_DATA)")
    parser.add_argument("--program", help="a channel_check already built; otherwise cargo builds it")
    args = parser.parse_args()
    if not args.data:
        parser.error("--data says where the datasets are")
    program = [args.program] if args.program else ["cargo", "run", "--release", "-q", "-p", "nucle_vfs", "--example", "channel_check", "--"]

    def run(*options):
        done = subprocess.run([*program, *map(str, options)], cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8", check=True)
        return done.stdout

    lines = []
    for pool in args.pools or POOLS:
        made, read, part = POOLS[pool]
        dataset, name = pool.split("/")
        folder = args.data / dataset / "prepared" / name
        copies, shown = "1000", "1,000"
        if dataset == "erp173549" and not name.endswith("_1000"):
            whole = args.data / dataset / "prepared" / (name.split("_")[0] + "_1000")
            counted = run("--pool", folder, "--undiluted", whole)
            copies, shown = re.search(r": ([\d.]+) molecules per strand (\(.*\))", counted).groups()
            shown = f"{copies} {shown}"
        table = run("--pool", folder, "--made", made, "--read", read, "--copies", copies)
        print(table, flush=True)
        rows = [[cell.strip() for cell in line.split("|")[1:-1]] for line in table.splitlines() if line.startswith("| ")]
        cells = [next(f"{row[1]} / {row[2]}" for row in rows if key in row[0]) for key in SUMMARY]
        lines.append(f"| {pool} | {shown} | {part} | " + " | ".join(cells) + " |")
    print("Real / simulated, %, with 95% intervals:\n")
    print("| Pool | Copies | Part in the fit | No read | Right from 1 read | 3 | 5 | 10 | 30 |")
    print("|---|---:|---|---:|---:|---:|---:|---:|---:|")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
