"""Score the decoders on the fetched datasets and keep the counts.

    python scripts/benchmark/run.py [--data DIR] [--runner EXE] [dataset[/pool] ...]

For each pool this prepares the reads (adapters.py), runs `nucle_ecc`'s
`read_benchmark` example on them in release mode, writes
`scripts/benchmark/results/<dataset>.<pool>.json`, and deletes the prepared
copy. `report.py` turns the results into the tables of docs/benchmark.md.
After a change to the vote or the polish, one command brings all of our rows
and what is said of their differences from other decoders up to date:

    python scripts/benchmark/run.py --keep --write

Rows of an existing result are replaced or added to, so a pool can be scored
a few caps at a time.

Standard library only.
"""

import argparse
import pathlib
import shutil
import subprocess
import sys

import adapters
import pairs
import report
from fetch import HERE, default_data_dir

RESULTS = HERE / "results"
# Hours of work: let everything else on the machine go first.
POLITE = {"creationflags": subprocess.BELOW_NORMAL_PRIORITY_CLASS} if sys.platform == "win32" else {}
CARGO = ["cargo", "run", "--release", "--quiet", "-p", "nucle_ecc", "--example", "read_benchmark", "--"]


def selected(targets, data):
    """(dataset, pool) for every target; a bare dataset means all its pools."""
    for target in targets or adapters.ADAPTERS:
        dataset, _, pool = target.partition("/")
        if dataset not in adapters.ADAPTERS:
            sys.exit(f"unknown dataset {dataset}; expected any of {', '.join(adapters.ADAPTERS)}")
        pools = adapters.ADAPTERS[dataset](data / dataset / "raw")
        if pool and pool not in pools:
            sys.exit(f"unknown pool {pool}; {dataset} has {', '.join(pools)}")
        yield from ((dataset, name) for name in ([pool] if pool else pools))


def checked_out():
    """The commit of this checkout, marked if the decoders differ from it."""
    git = lambda *a: subprocess.run(["git", *a], cwd=HERE.parents[1], check=True, capture_output=True, text=True).stdout.strip()
    return git("rev-parse", "--short=12", "HEAD") + ("-changed" if git("status", "--porcelain", "--", "nucle_ecc", "nucle_codec") else "")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("targets", nargs="*", metavar="dataset[/pool]", help="all of them if none is given")
    parser.add_argument("--data", type=pathlib.Path, default=default_data_dir(), help="where fetch.py put the data (default: %(default)s)")
    parser.add_argument("--runner", type=pathlib.Path, help="a built read_benchmark, instead of running cargo; needs --version")
    parser.add_argument("--version", help="the commit the decoders come from (default: this checkout's)")
    parser.add_argument("--threads", type=int, default=4, help="decoding threads (default: %(default)s)")
    parser.add_argument("--idle", action="store_true", help="nothing else is running, so the times are worth quoting")
    parser.add_argument("--caps", help="only these caps, such as all,5,10; other rows of an existing result stay")
    parser.add_argument("--write", action="store_true", help="then put the new tables in docs/benchmark.md")
    parser.add_argument("--keep", action="store_true", help="keep the prepared copy; the next run of the same adapters uses it")
    args = parser.parse_args()
    if args.runner and not args.version:
        parser.error("--runner needs --version, the commit it was built from")
    version = args.version or checked_out()
    RESULTS.mkdir(exist_ok=True)

    for dataset, pool in selected(args.targets, args.data):
        folder, record = adapters.prepare(dataset, pool, args.data)
        print(f"{dataset}/{pool}: {record['reads']}", flush=True)
        result, fates = RESULTS / f"{dataset}.{pool}.json", pairs.folder(args.data, dataset, pool)
        command = [str(args.runner.resolve())] if args.runner else CARGO
        command += [str(folder.resolve()), "--out", str(result), "--fates", str(fates.resolve())]
        command += ["--version", version, "--threads", str(args.threads)] + (["--idle"] if args.idle else [])
        command += ["--caps", args.caps] if args.caps else []
        subprocess.run(command, check=True, cwd=HERE.parents[1], **({} if args.idle else POLITE))
        pairs.add_pairs(result, fates)
        if not args.keep:
            shutil.rmtree(folder)
    if args.write:
        report.write()


if __name__ == "__main__":
    main()
