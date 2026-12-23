"""Read each downloaded dataset as (reference strand, reads of that strand).

An adapter takes a dataset's raw folder and returns its pools by name, one
for each set of strands that was sequenced together, as functions that read
the `Pool` when called. A pool says how its reads were assigned to strands,
how many reads could not be, and which file the strands store, if the
publishers give one, so that decoding whole files can be added without
touching the adapters.

    python scripts/benchmark/adapters.py [--data DIR] <dataset> [pool ...]

writes DIR/<dataset>/prepared/<pool>/ with `Centers.txt` (one reference per
line), `Clusters.txt` (the reads of each reference, in the same order, in a
block under a line of `=`), `dataset.json`, and `Names.txt` where the
references have names: the layout of the Clustered
Nanopore Reads dataset, which `nucle reads`, NucleScript's `decode reads`
and `nucle_ecc`'s `read_benchmark` example all read.

Standard library only. Nothing that comes with a dataset is run.
"""

import argparse
import gzip
import importlib.util
import json
import pathlib
import sys
from collections import Counter

from fetch import HERE, default_data_dir

BASES = frozenset("ACGT")


class Pool:
    """One pool of strands and the reads assigned to them."""

    def __init__(self, name, title, references, reads, assignment, counts=None, names=None, source=(), warning=None):
        self.name = name
        self.title = title
        self.references = references
        # One list of reads per reference, in the same order.
        self.reads = reads
        # How a read was given its strand, in a sentence.
        self.assignment = assignment
        # What happened to the reads: at least `assigned` and `unassigned`.
        # `unassigned` is None where the publishers did not say.
        self.counts = counts or {}
        # The publishers' name for each reference, where they say something:
        # in a pool that mixes codecs, which one wrote the strand.
        self.names = names
        # The file or files the strands store, as paths.
        self.source = list(source)
        self.warning = warning

    def __iter__(self):
        return iter(zip(self.references, self.reads))


def lines(path):
    with open(path, encoding="ascii") as f:
        for line in f:
            yield line.strip()


def fasta(path):
    """(name, sequence) of every record."""
    name, parts = None, []
    for line in lines(path):
        if line.startswith(">"):
            if name is not None:
                yield name, "".join(parts)
            name, parts = line[1:], []
        elif line:
            parts.append(line.upper())
    if name is not None:
        yield name, "".join(parts)


def fastq(path):
    """The base calls of a gzipped FASTQ file."""
    with gzip.open(path, "rt", encoding="ascii") as f:
        for n, line in enumerate(f):
            if n % 4 == 1:
                yield line.strip()


# --- Clustered Nanopore Reads -------------------------------------------

CNR_WARNING = (
    "the 10,000 references are overlapping windows of one cyclic sequence of 262,144 bases, on average 26 bases "
    "apart, so parts of every strand also appear in its neighbours. A decoder that shares data between clusters, or a "
    "model trained on some of these strands and tested on others, scores too high here."
)


def cnr_clusters(path):
    """The blocks of a file in the Clustered Nanopore Reads layout."""
    blocks = []
    for line in lines(path):
        if line.startswith("="):
            blocks.append([])
        elif line:
            blocks[-1].append(line)
    return blocks


def cnr_pool(raw):
    references = [line for line in lines(raw / "Centers.txt") if line]
    reads = cnr_clusters(raw / "Clusters.txt")
    if len(reads) != len(references):
        raise ValueError(f"{len(references)} references but {len(reads)} clusters")
    return Pool(
        "minion",
        "Clustered Nanopore Reads, MinION",
        references,
        reads,
        "by the publishers, who clustered the reads and matched the clusters to the references",
        {"assigned": sum(map(len, reads)), "unassigned": None},
        warning=CNR_WARNING,
    )


def cnr(raw):
    return {"minion": lambda: cnr_pool(raw)}


# --- DNAformer -----------------------------------------------------------


def binned(path):
    """(reference, reads) from a file of DNAformer's binned reads: the
    reference, a line of `*`, its reads, then blank lines."""
    previous, reference, reads = None, None, []
    for line in lines(path):
        if line.startswith("*"):
            if previous is None:
                raise ValueError(f"{path.name}: a line of * without a reference above it")
            # The line above was the next block's reference, not a read.
            if reads:
                reads.pop()
            if reference is not None:
                yield reference, reads
            reference, reads = previous, []
        elif line:
            if reference is not None:
                reads.append(line)
            previous = line
    if reference is not None:
        yield reference, reads


DNAFORMER_SEQUENCERS = {
    "nanopore": ("BinnedNanoporeTwoFlowcells", "MinION R9.4.1, two flow cells"),
    "illumina": ("BinnedTestIllumina", "Illumina"),
}
DNAFORMER_FILES = {"random": "rand_file.bin", "semantic": "semantic_file.zip"}


def dnaformer_pool(raw, sequencer, part):
    file, label = DNAFORMER_SEQUENCERS[sequencer]
    references = [line for line in lines(raw / f"sequences_{part}_file.txt") if line]
    position = {r: i for i, r in enumerate(references)}
    if len(position) != len(references):
        raise ValueError("a reference is listed twice")
    reads = [[] for _ in references]
    for reference, group in binned(raw / f"{file}_{part.capitalize()}.txt"):
        reads[position[reference]].extend(group)
    return Pool(
        f"{sequencer}_{part}",
        f"DNAformer, {label}, {part} file",
        references,
        reads,
        "by the publishers: a read belongs to the strand whose 12-base index equals its first 12 bases, and is dropped if none does",
        {"assigned": sum(map(len, reads)), "unassigned": None},
        source=[raw / DNAFORMER_FILES[part]],
    )


def dnaformer(raw):
    return {
        f"{sequencer}_{part}": lambda sequencer=sequencer, part=part: dnaformer_pool(raw, sequencer, part)
        for sequencer in DNAFORMER_SEQUENCERS
        for part in DNAFORMER_FILES
    }


# --- ERP173549 -----------------------------------------------------------

# Copies of each strand, on average, that went into the PCR before sequencing.
ERP173549_RUNS = {
    "hifi_2": "ERR15127735",
    "hifi_5": "ERR15127736",
    "hifi_10": "ERR15127737",
    "hifi_25": "ERR15127738",
    "hifi_1000": "ERR15127739",
    "lofi_5": "ERR15127740",
    "lofi_10": "ERR15127741",
    "lofi_25": "ERR15127742",
    "lofi_50": "ERR15127743",
    "lofi_1000": "ERR15127744",
}


def erp173549_prepare():
    """scripts/erp173549/prepare.py, whose trimming and assignment this
    adapter shares."""
    spec = importlib.util.spec_from_file_location("erp173549_prepare", HERE.parent / "erp173549" / "prepare.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def erp173549_pool(raw, name):
    rules = erp173549_prepare()
    names, references = zip(*fasta(raw / "padded_indexed.fasta"))
    index = rules.kmer_index(references)
    reads = [[] for _ in references]
    counts = Counter()
    # Many reads are the same string: place and store each one once.
    known = {}
    for read in fastq(raw / f"{ERP173549_RUNS[name]}_1.fastq.gz"):
        counts["sequenced"] += 1
        insert, _ = rules.trim(read)
        if "N" in insert:
            counts["with_n"] += 1
            continue
        if insert not in known:
            known[insert] = insert, rules.assign(insert, index)
        insert, strand = known[insert]
        if strand is None:
            counts["unassigned"] += 1
        else:
            reads[strand].append(insert)
    fidelity, copies = name.split("_")
    return Pool(
        name,
        f"ERP173549, {'high' if fidelity == 'hifi' else 'low'} fidelity, {copies} copies per strand",
        references,
        reads,
        "by us: read 1, cut at the adapter, goes to the strand most of its 12-mers come from, if at least 20 do and no other strand has as many",
        counts,
        names=names,
    )


def erp173549(raw):
    return {name: lambda name=name: erp173549_pool(raw, name) for name in ERP173549_RUNS}


ADAPTERS = {"cnr": cnr, "dnaformer": dnaformer, "erp173549": erp173549}


# --- Writing -------------------------------------------------------------


def write(pool, dataset, folder):
    """Write a pool in the layout described above; return its record."""
    counts = Counter(pool.counts)
    kept = []
    for reference, group in pool:
        if not set(reference) <= BASES:
            raise ValueError(f"{pool.name}: a reference holds something other than A, C, G and T")
        clean = [r for r in group if r and set(r) <= BASES]
        counts["dropped_with_other_letters"] += len(group) - len(clean)
        kept.append(clean)
    counts["assigned"] = sum(map(len, kept))
    if not counts["dropped_with_other_letters"]:
        del counts["dropped_with_other_letters"]
    record = {
        "dataset": dataset,
        "pool": pool.name,
        "title": pool.title,
        "strands": len(pool.references),
        "strands_with_reads": sum(map(bool, kept)),
        "assignment": pool.assignment,
        "reads": {k: counts[k] for k in sorted(counts)},
        "source_files": [p.name for p in pool.source],
        "warning": pool.warning,
    }
    folder.mkdir(parents=True, exist_ok=True)
    with open(folder / "Centers.txt", "w", newline="\n") as f:
        f.writelines(r + "\n" for r in pool.references)
    with open(folder / "Clusters.txt", "w", newline="\n") as f:
        for group in kept:
            f.write("=" * 20 + "\n")
            f.writelines(r + "\n" for r in group)
    if pool.names:
        with open(folder / "Names.txt", "w", newline="\n") as f:
            f.writelines(n + "\n" for n in pool.names)
    (folder / "dataset.json").write_text(json.dumps(record, indent=1) + "\n", newline="\n")
    return record


def prepare(dataset, name, data):
    """Read one pool and write it; return its folder and record."""
    folder = data / dataset / "prepared" / name
    return folder, write(ADAPTERS[dataset](data / dataset / "raw")[name](), dataset, folder)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("dataset", choices=ADAPTERS)
    parser.add_argument("pools", nargs="*", help="only these pools")
    parser.add_argument("--data", type=pathlib.Path, default=default_data_dir(), help="where fetch.py put the data (default: %(default)s)")
    args = parser.parse_args()
    for name in args.pools or ADAPTERS[args.dataset](args.data / args.dataset / "raw"):
        folder, record = prepare(args.dataset, name, args.data)
        print(folder)
        print(f"  {record['strands_with_reads']} of {record['strands']} strands have a read; reads: {json.dumps(record['reads'])}", flush=True)
        if record["warning"]:
            print(f"WARNING: {record['warning']}", file=sys.stderr)


if __name__ == "__main__":
    main()
