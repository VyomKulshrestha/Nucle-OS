"""Fit how unevenly a synthesis makes its strands, as docs/channel.md tells it.

    python scripts/channel/fit_yield.py --data DIR

DIR holds the datasets as `scripts/benchmark/fetch.py` and `adapters.py`
leave them. Two numbers per synthesis: the spread of the logarithm of a
strand's amount, and the share of weak strands, whose amount is multiplied by
a uniform draw. The diluted runs of ERP173549 are fitted with the molecules
their reads show (`channel_check --undiluted`), never with how many strands
they lack. Needs numpy.
"""

import argparse
import os
import pathlib

import numpy as np

STRANDS = 40_000
# Spread of the logarithm of reads that PCR adds: a standard deviation of
# 0.005 in the efficiency of each of 30 cycles (Gimpel et al. 2023).
PCR_BIAS = 0.005 * 30
# Variance of a molecule's family size, copied 95% of the time in each cycle.
FAMILY = 0.05 / 1.95
# Copies per strand: molecules counted from shared insertions, and whether
# the run takes part in the fit.
DILUTIONS = {
    "hifi": {1000: (1000, True), 25: (38.7, True), 10: (11.2, False), 5: (6.8, True), 2: (3.2, False)},
    "lofi": {1000: (1000, True), 50: (20.9, True), 25: (17.7, False), 10: (7.5, False), 5: (5.4, True)},
}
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
    args = parser.parse_args()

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
    for name, runs in DILUTIONS.items():
        real = {run: counts(f"erp173549/{name}_{run}") for run in runs}
        fitted = [run for run, (_, takes_part) in runs.items() if takes_part]
        model = lambda pair, run: simulated(*pair, runs[run][0], real[run].mean(), run)
        best = min(numbers, key=lambda pair: np.mean([misfit(real[run], model(pair, run)) for run in fitted]))
        print(f"ERP173549, {name}: spread {best[0]}, weak {best[1]}")
        for run in sorted(runs):
            print(f"  {run} copies, {runs[run][0]} counted: {100 * (real[run] == 0).mean():.1f}% missing, model {100 * (model(best, run) == 0).mean():.1f}%{'' if run in fitted else ' (not fitted)'}")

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
