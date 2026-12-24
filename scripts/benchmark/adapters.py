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
references have names: the layout of the Clustered Nanopore Reads dataset,
which `nucle reads`, NucleScript's `decode reads` and `nucle_ecc`'s
`read_benchmark` example all read. Everything is streamed from file to file.

Standard library only. Nothing that comes with a dataset is run.
"""

import argparse
import functools
import gzip
import hashlib
import importlib.util
import json
import pathlib
import sys
import tempfile
import zipfile
from collections import Counter

from fetch import HERE, default_data_dir
from inserts import Finder, Inserts, KmerIndex, merge_pair, reverse_complement

BASES = frozenset("ACGT")


class Pool:
    """One pool of strands and the reads assigned to them."""

    def __init__(self, name, title, clusters, assignment, counts=None, source=(), warning=None):
        self.name = name
        self.title = title
        # Gives (strand name or None, reference, reads) once per strand,
        # those without a read included. Datasets are larger than memory
        # should have to be, so this may only be gone through once. In a
        # pool that mixes codecs the name says which one wrote the strand.
        self.clusters = clusters
        # How a read was given its strand, in a sentence.
        self.assignment = assignment
        # What happened to the reads that were not assigned, complete once
        # `clusters` is exhausted. `unassigned` is None where the publishers
        # did not say.
        self.counts = counts if counts is not None else Counter()
        # The file or files the strands store, as paths.
        self.source = list(source)
        self.warning = warning


BUCKETS = 32


def grouped(assigned, strands):
    """Reads by strand, from (strand number, read) pairs in any order.

    Goes through files on disk, so that only one part in 32 of the reads is
    in memory at a time. Reads of one strand keep their order.
    """
    with tempfile.TemporaryDirectory(prefix="read-benchmark-") as folder:
        paths = [pathlib.Path(folder) / f"{i}.txt" for i in range(BUCKETS)]
        width = strands // BUCKETS + 1
        files = [open(p, "w", encoding="ascii", newline="\n") for p in paths]
        try:
            for number, read in assigned:
                files[number // width].write(f"{number} {read}\n")
        finally:
            for f in files:
                f.close()
        for i, path in enumerate(paths):
            reads = [[] for _ in range(i * width, min((i + 1) * width, strands))]
            for line in lines(path):
                number, read = line.split(" ")
                reads[int(number) - i * width].append(read)
            path.unlink()
            yield from reads


def lines(path):
    with open(path, encoding="ascii") as f:
        for line in f:
            yield line.strip()


def fasta(path):
    """(name, sequence) of every record."""
    return fasta_records(lines(path))


def fasta_records(text):
    name, parts = None, []
    for line in text:
        if line.startswith(">"):
            if name is not None:
                yield name, "".join(parts)
            name, parts = line[1:], []
        elif line:
            parts.append(line.upper())
    if name is not None:
        yield name, "".join(parts)


def fastq(path):
    """The base calls of a gzipped FASTQ file, given by path or opened."""
    with gzip.open(path, "rt", encoding="ascii") as f:
        for n, line in enumerate(f):
            if n % 4 == 1:
                yield line.strip()


def with_qualities(path):
    """(bases, qualities) from a gzipped FASTQ file."""
    with gzip.open(path, "rt", encoding="ascii") as f:
        for _ in f:
            bases, _, qualities = next(f).strip(), next(f), next(f).strip()
            yield bases, qualities


def merged_pairs(first, second, counts):
    """One sequence for each pair of reads that overlaps."""
    for a, b in zip(with_qualities(first), with_qualities(second), strict=True):
        counts["sequenced"] += 1
        merged = merge_pair(*a, *b)
        if merged is None:
            counts["pairs_not_merged"] += 1
        else:
            yield merged


def single_reads(path, counts):
    for read in fastq(path):
        counts["sequenced"] += 1
        yield read


BY_PRIMERS = (
    "by us: what lies between the two primers, found with up to {errors} errors each on either strand of the read, goes to "
    "the strand most of its 12-mers come from, if at least 10 do and no other strand has as many; inserts more than "
    "{slack} bases longer or shorter than ordered are left out"
)


def by_primers(reads, inserts, index, counts):
    """(strand number, insert) for every insert that finds a strand."""
    for read in reads:
        found, other_lengths = inserts.find(read)
        counts["inserts_of_wrong_length"] += other_lengths
        if not found and not other_lengths:
            counts["without_both_primers"] += 1
        for insert in found:
            if "N" in insert:
                counts["with_n"] += 1
            elif (strand := index.strand(insert)) is None:
                counts["unassigned"] += 1
            else:
                yield strand, insert


# --- Clustered Nanopore Reads -------------------------------------------

CNR_WARNING = (
    "the 10,000 references are overlapping windows of one cyclic sequence of 262,144 bases, on average 26 bases "
    "apart, so parts of every strand also appear in its neighbours. A decoder that shares data between clusters, or a "
    "model trained on some of these strands and tested on others, scores too high here."
)


def cnr_blocks(path):
    """The blocks of a file in the Clustered Nanopore Reads layout."""
    block = None
    for line in lines(path):
        if line.startswith("="):
            if block is not None:
                yield block
            block = []
        elif line:
            block.append(line)
    if block is not None:
        yield block


# For decoders too slow for the whole set. Trellis BMA learned its error
# rates from strands 1 to 2,000, so these come after them.
CNR_SAMPLE = range(2000, 3000)


def cnr_pool(raw, name, strands, title):
    references = (line for line in lines(raw / "Centers.txt") if line)
    pairs = zip(references, cnr_blocks(raw / "Clusters.txt"), strict=True)
    return Pool(
        name,
        title,
        ((None, r, reads) for i, (r, reads) in enumerate(pairs) if strands is None or i in strands),
        "by the publishers, who clustered the reads and matched the clusters to the references",
        {"unassigned": None},
        warning=CNR_WARNING,
    )


def cnr(raw):
    title = "Clustered Nanopore Reads, MinION"
    return {
        "minion": lambda: cnr_pool(raw, "minion", None, title),
        "minion_sample": lambda: cnr_pool(raw, "minion_sample", CNR_SAMPLE, title + ", strands 2,001 to 3,000"),
    }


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


def dnaformer_clusters(binned_reads, references):
    """The binned strands in file order, then those that have no reads."""
    missing = dict.fromkeys(line for line in lines(references) if line)
    for reference, reads in binned(binned_reads):
        # Also stops at a strand that is unknown or comes twice.
        del missing[reference]
        yield None, reference, reads
    for reference in missing:
        yield None, reference, []


def dnaformer_pool(raw, sequencer, part):
    file, label = DNAFORMER_SEQUENCERS[sequencer]
    return Pool(
        f"{sequencer}_{part}",
        f"DNAformer, {label}, {part} file",
        dnaformer_clusters(raw / f"{file}_{part.capitalize()}.txt", raw / f"sequences_{part}_file.txt"),
        "by the publishers: a read belongs to the strand whose 12-base index equals its first 12 bases, and is dropped if none does",
        {"unassigned": None},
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
    counts = Counter()
    # Many reads are the same string; look each of the common ones up once.
    assign = functools.lru_cache(1 << 16)(lambda insert: rules.assign(insert, index))

    def assigned():
        for read in fastq(raw / f"{ERP173549_RUNS[name]}_1.fastq.gz"):
            counts["sequenced"] += 1
            insert, _ = rules.trim(read)
            if "N" in insert:
                counts["with_n"] += 1
            elif (strand := assign(insert)) is None:
                counts["unassigned"] += 1
            else:
                yield strand, insert

    fidelity, copies = name.split("_")
    return Pool(
        name,
        f"ERP173549, {'high' if fidelity == 'hifi' else 'low'} fidelity, {copies} copies per strand",
        zip(names, references, grouped(assigned(), len(references)), strict=True),
        "by us: read 1, cut at the adapter, goes to the strand most of its 12-mers come from, if at least 20 do and no other strand has as many",
        counts,
    )


def erp173549(raw):
    return {name: lambda name=name: erp173549_pool(raw, name) for name in ERP173549_RUNS}


# --- DNA-MGC+ ------------------------------------------------------------

MGCPLUS_ZIP = "DNA-MGC+ in vitro experiment data.zip"
MGCPLUS_CODECS = ("MGC+(A,filtered)", "MGC+(A,unfiltered)", "MGC+(B,filtered)", "MGC+(B,unfiltered)", "DNAAeon", "Hedges")
MGCPLUS_READS = {
    "illumina": ("Illumina", "Illumina"),
    "nanopore_fast": ("Oxford Nanopore/dorado-fast", "PromethION R10.4.1, fast calls"),
    "nanopore_hac": ("Oxford Nanopore/dorado-hac", "PromethION R10.4.1, high-accuracy calls"),
    "nanopore_sup": ("Oxford Nanopore/dorado-sup", "PromethION R10.4.1, super-accurate calls"),
}


def mgcplus_clusters(archive, folder, counts):
    """The strands of the six codecs, one codec after the other.

    The reads come in one file per codec, sorted by a tag at the end of each
    strand, but the file names are not relied on: in the Illumina reads those
    of the filtered and the unfiltered design A are swapped.
    """
    with zipfile.ZipFile(archive) as z:
        names, references = [], []
        for codec in MGCPLUS_CODECS:
            with z.open(f"Payloads/{codec}.fasta") as f:
                for name, reference in fasta_records(line.decode("ascii").strip() for line in f):
                    names.append(name)
                    references.append(reference)
        index = KmerIndex(references)

        def assigned():
            for codec in MGCPLUS_CODECS:
                with z.open(f"{folder}/{codec}.fastq.gz") as f:
                    for read in single_reads(f, counts):
                        if (strand := index.strand(read)) is None:
                            counts["unassigned"] += 1
                        else:
                            yield strand, read

        yield from zip(names, references, grouped(assigned(), len(references)), strict=True)


def mgcplus_pool(raw, name):
    folder, label = MGCPLUS_READS[name]
    counts = Counter()
    return Pool(
        name,
        f"DNA-MGC+ in vitro, six codecs, {label}",
        mgcplus_clusters(raw / MGCPLUS_ZIP, folder, counts),
        "in two parts. The publishers merged read pairs, cut the primers and kept inserts of 120 to 140 bases (130 ordered) that "
        "end in one of the six codecs' tags. We gave each read to the strand most of its 12-mers come from, if at least 10 do and "
        "no other strand has as many",
        counts,
        source=[raw / MGCPLUS_ZIP / "Source file" / "udhr_4.zlib"],
    )


def mgcplus(raw):
    return {name: lambda name=name: mgcplus_pool(raw, name) for name in MGCPLUS_READS}


# --- LCRC ----------------------------------------------------------------

LCRC_PRIMERS = "ATAATTGGCTCCTGCTTGCA", "AATGTAGGCGGAAAGTGCAA"
# HFS is the high-fidelity synthesis, LCS the low-cost one. Both are of the
# same 11,745 strands: 3,986 of the first 4,000 Illumina reads of the LCS pool
# share a 16-mer with the design file the publishers give for HFS.
LCRC_RUNS = {
    "hfs_illumina": ("SRR33980963", "high-fidelity synthesis, Illumina"),
    "hfs_minion_fast": ("SRR33980962", "high-fidelity synthesis, MinION, fast calls"),
    "hfs_minion_fast_live": ("SRR33980961", "high-fidelity synthesis, MinION, fast calls, real-time run"),
    "lcs_illumina": ("SRR33980960", "low-cost synthesis, Illumina"),
    "lcs_minion_sup": ("SRR33980959", "low-cost synthesis, MinION, super-accurate calls"),
    "lcs_aged_illumina": ("SRR33980958", "low-cost synthesis after accelerated ageing, Illumina"),
}


def lcrc_pool(raw, name):
    forward, reverse = LCRC_PRIMERS
    run, label = LCRC_RUNS[name]
    names, references = zip(*fasta(raw / "oligoPool_11.7K.fa"))
    if not all(r.startswith(forward) and r.endswith(reverse) for r in references):
        raise ValueError("a strand does not have the expected primers")
    references = [r[len(forward) : -len(reverse)] for r in references]
    counts = Counter()
    if "illumina" in name:
        reads = merged_pairs(raw / f"{run}_1.fastq.gz", raw / f"{run}_2.fastq.gz", counts)
    else:
        reads = single_reads(raw / f"{run}_1.fastq.gz", counts)
    inserts = Inserts(forward, reverse, len(references[0]), slack=10, most_errors=4)
    return Pool(
        name,
        f"LCRC, {label}",
        zip(names, references, grouped(by_primers(reads, inserts, KmerIndex(references), counts), len(references)), strict=True),
        BY_PRIMERS.format(errors=4, slack=10),
        counts,
        source=[raw / n for n in ("Grand_Canyon.jpg", "Mount_Everest.jpg", "Tang_Poem.txt")],
    )


def lcrc(raw):
    return {name: lambda name=name: lcrc_pool(raw, name) for name in LCRC_RUNS}


# --- Ageing series -------------------------------------------------------

AGEING_DAYS = {"0a": "not aged, first library", "0b": "not aged, second library", "2d": "aged 2 days", "4d": "aged 4 days", "7d": "aged 7 days"}
AGEING_POOLS = ("Genscript_GCall", "Genscript_GCfix", "Twist_GCall", "Twist_GCfix")
# The runs' library names go through the pools within each day.
AGEING_RUNS = {
    f"{day}_{pool.lower()}": (f"ERR{12033803 + i}", day, pool)
    for i, (day, pool) in enumerate((day, pool) for day in AGEING_DAYS for pool in AGEING_POOLS)
}
# Where both of Illumina's adapters begin the same way.
ILLUMINA_ADAPTER = "AGATCGGAAGAGC"


def cut_adapter(read, length, finder):
    """The read up to the adapter, if one starts within 20 bases of the
    ordered length, and otherwise up to the ordered length."""
    tail = read[length - 20 : length + 20 + finder.length]
    # Reading backwards, the adapter's match ends where the insert does.
    ends = finder.ends(tail[::-1])
    return read[: length - 20 + len(tail) - ends[-1]] if ends else read[:length]


def ageing_pool(raw, name):
    run, day, pool = AGEING_RUNS[name]
    names, references = zip(*fasta(raw / f"{pool}.fasta"))
    length = len(references[0])
    index = KmerIndex(references, least=20)
    adapter = Finder(ILLUMINA_ADAPTER[::-1], 3)
    counts = Counter()

    def assigned():
        for read in single_reads(raw / f"{run}_1.fastq.gz", counts):
            insert = cut_adapter(read, length, adapter)
            if "N" in insert:
                counts["with_n"] += 1
                continue
            # Some of the libraries were read from the strands' other end.
            for way in (insert, reverse_complement(insert)):
                if (strand := index.strand(way)) is not None:
                    yield strand, way
                    break
            else:
                counts["unassigned"] += 1

    maker, design = pool.split("_")
    return Pool(
        name,
        f"Ageing series, {maker.replace('Genscript', 'GenScript')}, {'any GC content' if design == 'GCall' else '50% GC'}, {AGEING_DAYS[day]}",
        zip(names, references, grouped(assigned(), len(references)), strict=True),
        "by us: read 1, cut at the adapter (up to 3 errors in its first 13 bases) or else at the ordered length, in whichever "
        "direction it was read, goes to the strand most of its 12-mers come from, if at least 20 do and no other strand has as many",
        counts,
    )


def ageing(raw):
    return {name: lambda name=name: ageing_pool(raw, name) for name in AGEING_RUNS}


ADAPTERS = {"cnr": cnr, "dnaformer": dnaformer, "erp173549": erp173549, "mgcplus": mgcplus, "lcrc": lcrc, "ageing": ageing}


# --- Writing -------------------------------------------------------------


def write(pool, dataset, folder):
    """Write a pool in the layout described above; return its record."""
    folder.mkdir(parents=True, exist_ok=True)
    strands = with_reads = kept = dropped = 0
    paths = [folder / n for n in ("Centers.txt", "Clusters.txt", "Names.txt")]
    with open(paths[0], "w", newline="\n") as centers, open(paths[1], "w", newline="\n") as clusters, open(paths[2], "w", newline="\n") as names:
        for name, reference, reads in pool.clusters:
            if not reference or not BASES.issuperset(reference):
                raise ValueError(f"{pool.name}: a reference holds something other than A, C, G and T")
            clean = [r for r in reads if r and BASES.issuperset(r)]
            centers.write(reference + "\n")
            clusters.write("=" * 20 + "\n")
            clusters.writelines(r + "\n" for r in clean)
            if name is not None:
                names.write(name + "\n")
            strands += 1
            with_reads += bool(clean)
            kept += len(clean)
            dropped += len(reads) - len(clean)
    if not paths[2].stat().st_size:
        paths[2].unlink()
    counts = {**pool.counts, "assigned": kept}
    if dropped:
        counts["dropped_with_other_letters"] = dropped
    record = {
        "dataset": dataset,
        "pool": pool.name,
        "title": pool.title,
        "strands": strands,
        "strands_with_reads": with_reads,
        "assignment": pool.assignment,
        "reads": {k: counts[k] for k in sorted(counts)},
        "source_files": [p.name for p in pool.source],
        "warning": pool.warning,
    }
    (folder / "dataset.json").write_text(json.dumps(record, indent=1) + "\n", newline="\n")
    return record


def made_by():
    """Names the code that decides what a prepared folder holds."""
    code = [HERE / "adapters.py", HERE / "inserts.py", HERE.parent / "erp173549" / "prepare.py"]
    return hashlib.sha256(b"".join(p.read_bytes() for p in code)).hexdigest()


def prepare(dataset, name, data):
    """Read one pool and write it; return its folder and record. A folder
    that this same code has written already is used as it is."""
    folder = data / dataset / "prepared" / name
    stamp = folder / "made_by.txt"
    if stamp.exists() and stamp.read_text() == made_by():
        return folder, json.loads((folder / "dataset.json").read_text())
    stamp.unlink(missing_ok=True)
    record = write(ADAPTERS[dataset](data / dataset / "raw")[name](), dataset, folder)
    stamp.write_text(made_by())
    return folder, record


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
