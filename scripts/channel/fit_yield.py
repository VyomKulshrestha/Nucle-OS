"""Fit how unevenly a synthesis makes its strands, as docs/channel.md tells it.

    python scripts/channel/fit_yield.py --data DIR

DIR holds the datasets as `scripts/benchmark/fetch.py` and `adapters.py`
leave them. Two numbers per synthesis: the spread of the logarithm of a
strand's amount, and the share of weak strands, whose amount is multiplied by
a uniform draw. The diluted runs of ERP173549 are fitted with the molecules
their reads show, never with how many strands they lack. The molecules are
counted here, by the `channel_check` example of `nucle_vfs`:

    cargo run --release -p nucle_vfs --example channel_check -- \
        --pool DIR/erp173549/prepared/hifi_5 --undiluted DIR/erp173549/prepared/hifi_1000

Needs numpy, and a Rust toolchain unless `--program` gives the example built.
"""

import argparse
import os
import pathlib
import re
import subprocess

import numpy as np

STRANDS = 40_000
# Spread of the logarithm of reads that PCR adds: a standard deviation of
# 0.005 in the efficiency of each of 30 cycles (Gimpel et al. 2023).
PCR_BIAS = 0.005 * 30
# Variance of a molecule's family size, copied 95% of the time in each cycle.
FAMILY = 0.05 / 1.95
# The runs of each pool, by the copies they are named for, and those that take
# part in the fit.
DILUTIONS = {"hifi": ([2, 5, 10, 25, 1000], [5, 25, 1000]), "lofi": ([5, 10, 25, 50, 1000], [5, 50, 1000])}
# The spread and weak share the profiles have (`nucle_synth::profiles`).
PROFILES = {"hifi": (0.25, 0.5), "lofi": (0.6, 1.0)}
ROOT = pathlib.Path(__file__).resolve().parents[2]
LABORATORIES = {
    "Gimpel et al. 2023, Twist": "ageing/0a_twist_gcall",
    "Bar-Lev et al. 2025 (DNAformer)": "dnaformer/illumina_random",
    "Srinivasavaradhan et al. 2021 (CNR)": "cnr/minion",
    "Gimpel et al. 2026, high fidelity": "erp173549/hifi_1000",
}
NEVER_FITTED = ["lcrc/hfs_illumina", "lcrc/hfs_minion_fast", "dnaformer/nanopore_random"]

draws = np.random.default_rng(12)
Z, U, V, E = draws.standard_normal(STRANDS), draws.random(STRANDS), draws.random(STRANDS), draws.standard_normal(STRANDS)


def simulated(spread, weak, copies, depth, seed):
    """Reads of each strand."""
    amount = np.exp(spread * Z) * np.where(V < weak, U, 1.0)
    rng = np.random.default_rng(seed)
    molecules = rng.poisson(copies * amount / amount.mean())
    size = np.where(molecules > 0, np.maximum(molecules + np.sqrt(FAMILY * molecules) * rng.standard_normal(STRANDS), 0.3), 0.0)
    share = size * np.exp(PCR_BIAS * E)
    return rng.poisson(depth * share / share.mean())


def misfit(real, model):
    """How far apart two distributions of reads per strand are, their ends
    and the strands without a read included."""
    log_odds = lambda share, n: np.log((share + 0.5 / n) / (1 - share + 0.5 / n))
    at = np.array([0.05, 0.1, 0.2, 0.3, 0.4, 0.6, 0.8, 1, 1.25, 1.5, 2, 2.5, 3])
    below = [log_odds((x[None, :] <= at[:, None] * x.mean()).mean(axis=1), len(x)) for x in (real, model)]
    none = [log_odds((x == 0).mean(), len(x)) for x in (real, model)]
    return ((below[0] - below[1]) ** 2).mean() + 2 * (none[0] - none[1]) ** 2


def missing(reads, depth):
    """The share of strands without a read if the pool is read this deep."""
    return ((1 - depth / reads.mean()) ** reads).mean()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--data", type=pathlib.Path, default=os.environ.get("NUCLE_BENCH_DATA"))
    parser.add_argument("--program", help="a channel_check already built; otherwise cargo builds it")
    args = parser.parse_args()
    program = [args.program] if args.program else ["cargo", "run", "--release", "-q", "-p", "nucle_vfs", "--example", "channel_check", "--"]

    def molecules(name, run):
        if run == 1000:
            return 1000.0
        folder = args.data / "erp173549" / "prepared"
        counted = subprocess.run([*program, "--pool", str(folder / f"{name}_{run}"), "--undiluted", str(folder / f"{name}_1000")], cwd=ROOT, stdout=subprocess.PIPE, encoding="utf-8", check=True).stdout
        print(counted.strip().replace("\\", "/").split("prepared/")[-1], flush=True)
        return float(re.search(r": ([\d.]+) molecules", counted).group(1))

    def counts(pool):
        dataset, name = pool.split("/")
        reads = []
        with open(args.data / dataset / "prepared" / name / "Clusters.txt", encoding="ascii") as lines:
            for line in lines:
                if line.startswith("="):
                    reads.append(0)
                elif line.strip():
                    reads[-1] += 1
        return np.array(reads)

    numbers = [(s, w) for s in np.arange(0, 0.85, 0.05).round(2) for w in (0.01, 0.02, 0.03, 0.05, 0.08, 0.1, 0.15, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0)]
    for name, (runs, fitted) in DILUTIONS.items():
        real = {run: counts(f"erp173549/{name}_{run}") for run in runs}
        counted = {run: molecules(name, run) for run in runs}
        model = lambda pair, run, copies=None: simulated(*pair, copies or counted[run], real[run].mean(), run)
        fits = sorted((np.mean([misfit(real[run], model(pair, run)) for run in fitted]), pair) for pair in numbers)
        best = fits[0][1]
        print(f"ERP173549, {name}: spread {best[0]}, weak {best[1]}; next best {', '.join(f'{s}, {w}' for _, (s, w) in fits[1:4])}")
        diluted = [run for run in runs if run != 1000]
        for run in runs:
            line = f"  {run} copies: {100 * (real[run] == 0).mean():.1f}% missing; from {counted[run]} molecules, {100 * (model(best, run) == 0).mean():.1f}%"
            if run in diluted:
                # From the copies the run is named for, by the relation the other runs have.
                others = [other for other in diluted if other != run]
                slope, level = np.polyfit(np.log(others), np.log([counted[other] for other in others]), 1)
                expected = float(np.exp(level + slope * np.log(run)))
                line += f"; from the {expected:.1f} that the other runs' relation gives, {100 * (model(best, run, expected) == 0).mean():.1f}%"
                line += f"; from {run}, with the profile's amounts, {100 * (model(PROFILES[name], run, run) == 0).mean():.1f}%"
            print(line + ("" if run in fitted else " (not in the fit of the amounts)"))

    real = {name: counts(pool) for name, pool in LABORATORIES.items()}
    apart = {name: {pair: misfit(reads, simulated(*pair, 1000, reads.mean(), 99)) for pair in numbers} for name, reads in real.items()}
    depths = (3, 5, 10)
    percent = lambda values: ", ".join(f"{100 * v:.1f}%" for v in values)
    for left_out in [*real, None]:
        used = [name for name in real if name != left_out]
        best = min(numbers, key=lambda pair: np.mean([apart[name][pair] for name in used]))
        predicted = percent((simulated(*best, 1000, depth, 98) == 0).mean() for depth in depths)
        shown = f"; it lacks {percent(missing(real[left_out], d) for d in depths)}" if left_out else ""
        print(f"{'without ' + left_out if left_out else 'all four'}: spread {best[0]}, weak {best[1]}, missing at {depths} reads {predicted}{shown}")
    for pool in NEVER_FITTED:
        print(f"{pool}: lacks {percent(missing(counts(pool), d) for d in depths)}")


if __name__ == "__main__":
    main()
