"""Run published decoders on exactly the reads ours are scored on.

    python scripts/benchmark/decoders.py --program bbs=PATH [--program cpl=PATH ...]
        [--data DIR] [--runner EXE] [--caps all,10,5] [dataset[/pool] ...]

Each program is built by hand from its authors' repository, at the commit
given in `DECODERS`; docs/benchmark.md says how. None of their code is in
this repository. For each pool and cap this writes the reads the cap keeps
(the same ones, from the same seed), gives them and the strand length to the
program at its documented default settings, and has `read_benchmark` score
the answers by the rules it applies to ours. A program never gets a
reference strand. Rows are added to scripts/benchmark/results/; those that
are there already, from the same commit, are not run again.

Standard library only.
"""

import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time

import adapters
import pairs
from fetch import HERE, default_data_dir
from run import CARGO, POLITE, RESULTS, selected

THREADS = 4
ATTEMPTS = 3
# Other people's programs see no more of this machine's environment than
# they need to start.
ENVIRONMENT = {k: v for k, v in os.environ.items() if k.upper() in ("PATH", "SYSTEMROOT", "SYSTEMDRIVE", "TEMP", "TMP", "LANG")}

# Nor do they get at what is waiting on our standard input.
APART = {"stdin": subprocess.DEVNULL, **POLITE}


def blocks(path):
    """The reads of each strand in a file laid out like Clusters.txt."""
    return adapters.cnr_blocks(path)


def bbs(program, reads, length, folder):
    with open(folder / "answers.txt", "w") as out:
        # Warnings about strands it could not finish go to stderr.
        subprocess.run([*program, str(reads), "-l", str(length), "-t", str(THREADS)], stdout=out, stderr=subprocess.DEVNULL, check=True, env=ENVIRONMENT, **APART)
    return folder / "answers.txt"


def cpl(program, reads, length, folder):
    """The program wants the reference above each cluster, to report the
    distance to it. It gets a row of As of the right length instead."""
    placeholder = "A" * length
    parts = [folder / f"cpl{i}" for i in range(THREADS)]
    order, files = [], []
    for part in parts:
        part.mkdir()
        files.append(open(part / "in.txt", "w", newline="\n"))
        order.append([])
    strands = 0
    for number, group in enumerate(blocks(reads)):
        strands += 1
        if group:
            i = number % THREADS
            order[i].append(number)
            files[i].write("\n".join([placeholder, "*" * 29, *group]) + "\n\n\n")
    for f in files:
        f.close()
    running = [subprocess.Popen([*program, str(p / "in.txt"), str(p)], stdout=subprocess.DEVNULL, env=ENVIRONMENT, **APART) for p in parts]
    if any([r.wait() for r in running]):
        raise RuntimeError("cpl failed")
    answers = [""] * strands
    for part, numbers in zip(parts, order):
        for name in ("output-results-fail.txt", "output-results-success.txt"):
            report = adapters.lines(part / name)
            for line in report:
                if line.startswith("Cluster Num: "):
                    # Then come the reference, the answer and the distance.
                    next(report)
                    answers[numbers[int(line.removeprefix("Cluster Num: ")) - 1]] = next(report)
    path = folder / "answers.txt"
    path.write_text("\n".join(answers) + "\n", newline="\n")
    return path


def acor(program, reads, length, folder):
    data, results = folder / "data", folder / "results"
    data.mkdir()
    strands = 0
    with open(data / "reads.tsv", "w", newline="\n") as out:
        out.write("dataset_id\tcluster_id\tread_id\tread_sequence\toriginal_read_sequence\tread_quality\tdesign_length\n")
        for number, group in enumerate(blocks(reads)):
            strands += 1
            out.writelines(f"pool\t{number}\t{i}\t{read}\t{read}\t\t{length}\n" for i, read in enumerate(group))
    # The seed only orders the reads of a cluster; 32 hex digits are what it takes.
    command = [*program, "run", "--data", linux(data), "--no-aim", "--threads", str(THREADS), "--seeds", f"{2021:032x}", "--results", linux(results)]
    subprocess.run(command, stdout=subprocess.DEVNULL, check=True, env=ENVIRONMENT, **APART)
    # The runner keeps a copy of its own under .internal.
    (predictions,) = (p for p in results.rglob("pred.tsv") if ".internal" not in p.parts)
    answers = [""] * strands
    rows = (line.split("\t") for line in adapters.lines(predictions))
    header = next(rows)
    cluster, answer = header.index("cluster_id"), header.index("reconstructed_sequence")
    for row in rows:
        answers[int(row[cluster])] = row[answer]
    path = folder / "answers.txt"
    path.write_text("\n".join(answers) + "\n", newline="\n")
    return path


def trellis_bma(program, reads, length, folder):
    shares = [folder / f"{i}.txt" for i in range(THREADS)]
    # One thread each: the numerical libraries would otherwise take them all.
    environment = {**ENVIRONMENT, "OMP_NUM_THREADS": "1", "OPENBLAS_NUM_THREADS": "1", "NUMBA_NUM_THREADS": "1", "MPLCONFIGDIR": str(folder)}
    python, source = program
    running = [subprocess.Popen([python, str(HERE / "trellis_bma.py"), source, str(reads), str(length), str(i), str(THREADS), str(s)], env=environment, **APART) for i, s in enumerate(shares)]
    if any([r.wait() for r in running]):
        raise RuntimeError("trellis_bma failed")
    each = [list(adapters.lines(s)) for s in shares]
    path = folder / "answers.txt"
    path.write_text("".join(each[i % THREADS][i // THREADS] + "\n" for i in range(sum(map(len, each)))), newline="\n")
    return path


def linux(path):
    """A Windows path as WSL sees it; any other path as it is."""
    path = path.resolve()
    return f"/mnt/{path.drive[0].lower()}{path.as_posix()[2:]}" if path.drive else str(path)


# What each program is, and how it is called.
DECODERS = {
    "bbs": {
        "run": bbs,
        "title": "BBS",
        "source": "https://github.com/GZHoffie/bbs",
        "commit": "2690d13e2810bea088985cd8dd914ccf7865d0f9",
        "settings": "version 0.3.0, defaults: k from 4 to 62, beam width 20, alpha 3.0, both directions",
    },
    "cpl": {
        "run": cpl,
        "title": "CPL",
        "source": "https://github.com/itaiorr/Deep-DNA-based-storage",
        "commit": "167a68261719ea458e79c40fcc485ae768c1a64a",
        "settings": "folder CPL, defaults: R = 1, at most 32 reads per strand, drawn by the program with a seed of its own that changes from run to run",
    },
    "acor": {
        "run": acor,
        "title": "ACOR",
        "source": "https://github.com/Jarvis5272/ACOR-Real-Time",
        "commit": "93a00d8dcdc004c364bfe87141dbee2ef93abcbd",
        "settings": "version 0.2.0, defaults: k = 9, beam width 16, read order from seed 2021",
    },
    "trellis_bma": {
        "run": trellis_bma,
        "title": "Trellis BMA",
        "source": "https://github.com/microsoft/TrellisBMA",
        "commit": "77cb3d3965548e0ff63a37ff5de13f96fa15f5a8",
        "settings": "as in Experiment1.ipynb for real reads: no code, look-ahead, drift 15, error rates learned from strands 1 to 2,000 of the Clustered Nanopore Reads set",
    },
}


def version(name):
    return DECODERS[name]["commit"][:12]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("targets", nargs="*", metavar="dataset[/pool]", help="all of them if none is given")
    parser.add_argument("--again", action="store_true", help="also run what already has a row from the same commit")
    parser.add_argument("--keep", action="store_true", help="keep the prepared copy")
    parser.add_argument("--program", action="append", default=[], metavar="NAME=COMMAND", help=f"a built program, any of {', '.join(DECODERS)}; words of a longer command are separated by |. For trellis_bma: a Python with its imports|its folder")
    parser.add_argument("--data", type=pathlib.Path, default=default_data_dir(), help="where fetch.py put the data (default: %(default)s)")
    parser.add_argument("--runner", type=pathlib.Path, help="a built read_benchmark, instead of running cargo")
    parser.add_argument("--caps", default="all,20,10,5,3,2,1", help="default: %(default)s")
    args = parser.parse_args()
    if not args.program:
        parser.error("name at least one --program")
    programs = {}
    for item in args.program:
        name, _, command = item.partition("=")
        if name not in DECODERS or not command:
            parser.error(f"--program {item}: expected NAME=COMMAND with a name from {', '.join(DECODERS)}")
        programs[name] = command.split("|")
    runner = [str(args.runner.resolve())] if args.runner else CARGO

    def benchmark(*options):
        subprocess.run([*runner, *map(str, options)], check=True, cwd=HERE.parents[1], stdout=subprocess.DEVNULL, **POLITE)

    for dataset, pool in selected(args.targets, args.data):
        result = RESULTS / f"{dataset}.{pool}.json"
        if not result.exists():
            sys.exit(f"score our own decoders on {dataset}/{pool} first: run.py {dataset}/{pool}")
        folder, _ = adapters.prepare(dataset, pool, args.data)
        lengths = {len(line) for line in adapters.lines(folder / "Centers.txt")}
        if len(lengths) != 1:
            sys.exit(f"{dataset}/{pool} has strands of several lengths; these programs take one")
        fates = pairs.folder(args.data, dataset, pool)
        on_file = lambda s: (fates / f"{s['decoder']}-{s['version']}-{s['cap'] or 'all'}.txt").exists()
        done = {(s["decoder"], s["version"], s["cap"]) for s in json.loads(result.read_text(encoding="utf-8"))["scores"] if on_file(s)}
        for cap in args.caps.split(","):
            missing = {n: c for n, c in programs.items() if args.again or (n, version(n), None if cap == "all" else int(cap)) not in done}
            if not missing:
                continue
            with tempfile.TemporaryDirectory(prefix="read-benchmark-", dir=args.data) as temporary:
                temporary = pathlib.Path(temporary)
                benchmark(folder, "--caps", cap, "--export", temporary / "reads.txt")
                for name, command in missing.items():
                    # A run of hours should not end because WSL was shut down.
                    for attempt in range(ATTEMPTS):
                        work = temporary / f"{name}{attempt}"
                        work.mkdir()
                        start = time.monotonic()
                        try:
                            answers = DECODERS[name]["run"](command, temporary / "reads.txt", min(lengths), work)
                            break
                        except subprocess.CalledProcessError as error:
                            print(f"{dataset}/{pool}, {cap} reads, {name}: exit code {error.returncode}", flush=True)
                            if attempt == ATTEMPTS - 1:
                                raise
                            time.sleep(30)
                    seconds = (time.monotonic() - start) * THREADS
                    benchmark(folder, "--caps", cap, "--answers", answers, "--decoder", name, "--version", version(name), "--seconds", f"{seconds:.1f}", "--out", result, "--fates", fates.resolve())
                    print(f"{dataset}/{pool}, {cap} reads, {name}: {seconds:.0f} thread-seconds at most", flush=True)
            pairs.add_pairs(result, fates)
        if not args.keep:
            shutil.rmtree(folder)


if __name__ == "__main__":
    main()
