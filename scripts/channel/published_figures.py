"""Measure every published figure that comes from the simulated channel.

    python scripts/channel/published_figures.py --out FOLDER [--data DIR] [--bin DIR] [--jobs N] [--only NAME ...]

Runs each command below, writes what it printed to FOLDER/<name>.txt with the
places that quote it, and lists the figures that failed. `--data` is where the
real pools are, for the comparison and the fit in docs/channel.md; without it
those two are left out. `--bin DIR` takes programs that are built already;
otherwise cargo builds them. The two measurements that are tests need cargo in
either case. Everything is seeded, so a second run gives the same figures. All
of it takes some hours on four cores. Standard library only (the fit needs
numpy).
"""

import argparse
import concurrent.futures
import os
import pathlib
import subprocess
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parents[2]
TEXT = "docs/examples/fixtures/small_text.txt"
# Written to --out: the 1 KB the parity plans in docs/architecture.md are for.
PAYLOAD = "payload_1k.bin"

RECOVERY = ["recovery", "--size", "1024"]
# Bytes, channel, reads per strand, and the codecs with their parity.
EXPECTED = [
    (1024, "illumina", 3, "hedges:12 ternary:8"),
    (1024, "illumina", 5, "hedges:4 ternary:8 yin-yang:4"),
    (1024, "illumina", 10, "hedges:2 ternary:2 yin-yang:2"),
    (1024, "nanopore", 10, "hedges:6 ternary:12 yin-yang:14"),
    (1024, "nanopore", 15, "ternary:8 yin-yang:10"),
    (4096, "illumina", 3, "ternary:16"),
    (4096, "illumina", 4, "hedges:20"),
    (4096, "illumina", 5, "hedges:12 ternary:12 yin-yang:9 yin-yang:12"),
    (4096, "illumina", 10, "hedges:4 ternary:4 ternary:5 yin-yang:4"),
    (4096, "nanopore", 10, "hedges:12"),
    (4096, "nanopore", 20, "ternary:12"),
    (8192, "illumina", 10, "ternary:4"),
    (20480, "illumina", 5, "ternary:16"),
    (20480, "illumina", 10, "hedges:6 hedges:8 ternary:4 ternary:6 ternary:8 yin-yang:8"),
    (20480, "nanopore", 10, "hedges:12"),
    (102400, "illumina", 10, "hedges:7 hedges:10 ternary:10 yin-yang:7 yin-yang:10"),
]
FOUNTAIN_SIZES = [
    *(("illumina", 5, size) for size in (1024, 5120, 10240, 20480, 51200, 102400)),
    *(("nanopore", 10, size) for size in (1024, 2048, 5120, 10240, 20480)),
    *(("nanopore", 20, size) for size in (10240, 20480)),
]
# Name, where it is quoted, and the command: a program and its arguments.
FIGURES = [
    ("benchmark_pristine", "README, `nucle benchmark`", ["nucle-cli", "benchmark", "--profile", "pristine", "-r", "4"]),
    ("benchmark_illumina", "README, `nucle benchmark`", ["nucle-cli", "benchmark", "-p", "illumina"]),
    ("benchmark_nanopore", "README, `nucle benchmark`; architecture.md, the story of the Nanopore failure", ["nucle-cli", "benchmark", "-p", "nanopore"]),
    ("benchmark_nanopore_12", "README and architecture.md, `-r 12`", ["nucle-cli", "benchmark", "-p", "nanopore", "-r", "12"]),
    ("bench", "README, `nucle bench`", ["nucle-cli", "bench"]),
    ("pipeline", "README, list of commands", ["nucle-cli", "pipeline", "-f", "100", "-s", "1024", "-p", "illumina", "-c", "10"]),
    ("simulate_once", "README, `nucle simulate`", ["nucle-cli", "simulate", TEXT, "-p", "illumina"]),
    ("simulate_ten", "README, Realistic Sequencing", ["nucle-cli", "simulate", TEXT, "-p", "illumina", "-c", "10"]),
    ("shelf_life", "README, storage in time", ["nucle-cli", "shelf-life", "--medium", "encapsulated", "--celsius", "25"]),
    # docs/architecture.md, HEDGES beside ternary, 16 parity strands; README, HEDGES.
    ("hedges_beside_ternary_6", "architecture.md, HEDGES in the VFS", [*RECOVERY, "--codec", "ternary,hedges", "--channel", "array-lofi,nanopore", "--reads", "6", "--parity", "16", "--runs", "100"]),
    ("hedges_beside_ternary_3", "architecture.md, HEDGES in the VFS", [*RECOVERY, "--codec", "ternary,hedges", "--channel", "array-lofi,array-hifi,illumina,nanopore", "--reads", "3", "--parity", "16", "--runs", "100"]),
    ("parity_layout_lofi", "architecture.md, Reed-Solomon over strand bases", [*RECOVERY, "--codec", "ternary", "--channel", "array-lofi", "--reads", "6,3", "--parity", "32,48", "--runs", "100"]),
    ("parity_layout_illumina", "architecture.md, Reed-Solomon over strand bases; README, Gao's decoder", [*RECOVERY, "--codec", "ternary", "--channel", "illumina", "--reads", "3", "--parity", "16,32,48", "--runs", "100"]),
    # docs/architecture.md, parity planning: the plan, then files at 16 and at the plan.
    *(
        (f"plan_{channel}_{reads}_{copies}", "architecture.md, Parity planning", ["nucle-cli", "parity", PAYLOAD, "-c", "hedges", "-p", channel, "--coverage", str(reads), "--copies", str(copies)])
        for channel, reads in (("array-lofi", 3), ("array-lofi", 6), ("array-hifi", 3), ("nanopore", 3))
        for copies in (1000, 10)
    ),
    ("plan_ternary_lofi", "architecture.md, Parity planning, what the ternary codec needs", ["nucle-cli", "parity", PAYLOAD, "-c", "ternary", "-p", "array-lofi", "--coverage", "6"]),
    ("planned_files_lofi", "architecture.md, Parity planning", [*RECOVERY, "--codec", "hedges", "--channel", "array-lofi", "--reads", "3,6", "--parity", "16,planned", "--runs", "100"]),
    ("planned_files_others", "architecture.md, Parity planning", [*RECOVERY, "--codec", "hedges", "--channel", "array-hifi,nanopore", "--reads", "3", "--parity", "16,planned", "--runs", "100"]),
    # docs/channel.md, what it means for a file, and what sorting costs.
    ("files_illumina_4", "channel.md, What it means for a file", [*RECOVERY, "--codec", "ternary", "--channel", "illumina", "--reads", "4", "--parity", "0,4,planned", "--runs", "100"]),
    ("files_illumina_10", "channel.md, What it means for a file", [*RECOVERY, "--codec", "ternary", "--channel", "illumina", "--reads", "10", "--parity", "0,3,4,planned", "--runs", "100"]),
    ("files_nanopore_10", "channel.md, What it means for a file", [*RECOVERY, "--codec", "ternary", "--channel", "nanopore", "--reads", "10", "--parity", "4,6,12,planned", "--runs", "100"]),
    ("sorted_by_content", "channel.md, How reads are sorted", [*RECOVERY, "--codec", "ternary,yin-yang,hedges", "--channel", "illumina,nanopore,nanopore-sup,array-lofi", "--reads", "10", "--parity", "4,16", "--runs", "60"]),
    ("sorted_by_labels", "channel.md, How reads are sorted", [*RECOVERY, "--codec", "ternary,yin-yang,hedges", "--channel", "illumina,nanopore,nanopore-sup,array-lofi", "--reads", "10", "--parity", "4,16", "--runs", "60", "--labelled"]),
    *(
        (f"fountain_{channel}_{reads}_{size}", "channel.md, How reads are sorted, Fountain by size", ["recovery", "--codec", "fountain", "--channel", channel, "--reads", str(reads), "--parity", "4", "--copies", "1000", "--size", str(size), "--runs", "20"])
        for channel, reads, size in FOUNTAIN_SIZES
    ),
    *(
        (f"expected_{size}_{channel}_{reads}_{codec}_{parity}", "channel.md, What a program is told", ["recovery", "--size", str(size), "--codec", codec, "--channel", channel, "--reads", str(reads), "--parity", parity, "--copies", "1000", "--runs", "100"])
        for size, channel, reads, stores in EXPECTED
        for codec, parity in (store.split(":") for store in stores.split())
    ),
    ("order_codecs", "hardware-providers.md, files of 1,000 random bytes in the codecs of an order", ["recovery", "--size", "1000", "--codec", "yin-yang-screened,ternary-screened,hedges,yin-yang,ternary", "--channel", "nanopore,illumina", "--reads", "10", "--parity", "4,8,16", "--copies", "10", "--runs", "100"]),
]
# Measurements that are tests: package, arguments, and what the environment
# has to say.
TESTS = [
    ("wrong_strands", "architecture.md, Reed-Solomon over strand bases, wrong strands", "nucle_vfs", ["--test", "wrong_strands", "--", "--ignored", "--nocapture", "measure_noisy_reads"], {}),
    # Writes nucle_lang/src/strand_outcomes.txt.
    ("strand_table", "E-STORE-UNLIKELY-RECOVERY; nucle_lang/src/strand_outcomes.txt", "nucle_lang", ["--lib", "strand_table"], {"NUCLE_WRITE_STRAND_TABLE": "1"}),
]
# From real pools: scripts that run `channel_check` themselves.
FROM_POOLS = [
    ("fit_yield", "channel.md, The numbers, Fewer copies", "fit_yield.py"),
    ("compare", "channel.md, Against real pools", "compare.py"),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--out", type=pathlib.Path, required=True)
    parser.add_argument("--data", type=pathlib.Path, default=os.environ.get("NUCLE_BENCH_DATA"))
    parser.add_argument("--bin", type=pathlib.Path, help="folder with nucle-cli, recovery and channel_check")
    parser.add_argument("--only", nargs="*", help="only these figures")
    parser.add_argument("--jobs", type=int, default=1, help="figures measured at once, with --bin; each program holds up to 0.8 GB")
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    payload = args.out.resolve() / PAYLOAD
    payload.write_bytes(bytes(((i * 2_654_435_761 & 0xFFFFFFFF) >> 13) & 0xFF for i in range(1024)))

    def program(name):
        if args.bin:
            return [str(next(args.bin.resolve().glob(f"{name}*")))]
        where = ["-p", "nucle-cli"] if name == "nucle-cli" else ["-p", "nucle_vfs", "--example", name]
        return ["cargo", "run", "--release", "-q", *where, "--"]

    jobs = [(name, where, {}, [*program(command[0]), *(str(payload) if part == PAYLOAD else part for part in command[1:])], " ".join(command)) for name, where, command in FIGURES]
    jobs += [(name, where, env, ["cargo", "test", "--release", "-q", "-p", package, *test], f"cargo test --release -p {package} {' '.join(test)}") for name, where, package, test, env in TESTS]
    if args.data:
        built = ["--program", program("channel_check")[0]] if args.bin else []
        for name, where, script in FROM_POOLS:
            jobs.append((name, where, {}, [sys.executable, str(ROOT / "scripts" / "channel" / script), "--data", str(args.data), *built], script))
    unknown = set(args.only or []) - {job[0] for job in jobs}
    if unknown:
        sys.exit(f"no such figure: {', '.join(sorted(unknown))}. There are: {', '.join(job[0] for job in jobs)}")
    wanted = [job for job in jobs if not args.only or job[0] in args.only]

    def measure(job):
        name, where, env, command, shown = job
        start = time.time()
        done = subprocess.run(command, cwd=ROOT, env={**os.environ, **env}, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8", errors="replace")
        (args.out / f"{name}.txt").write_text(f"{where}\n$ {shown}\n\n{done.stdout}", encoding="utf-8")
        print(f"{name}: {'done' if done.returncode == 0 else 'FAILED'} in {time.time() - start:.0f} s", flush=True)
        return done.returncode == 0

    # Those that cargo runs wait for each other: it builds one at a time, and
    # one of them writes a file of the repository.
    by_cargo = [job for job in wanted if job[3][0] == "cargo"]
    others = [job for job in wanted if job[3][0] != "cargo"]
    with concurrent.futures.ThreadPoolExecutor(max(1, args.jobs)) as side_by_side:
        done = list(side_by_side.map(measure, others)) + [measure(job) for job in by_cargo]
    failed = [job[0] for job, well in zip(others + by_cargo, done) if not well]
    if failed:
        sys.exit(f"failed: {', '.join(failed)}")


if __name__ == "__main__":
    main()
