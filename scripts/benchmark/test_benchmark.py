"""Tests of the read benchmark's scripts on made-up data. No downloads.

    python -m unittest discover -s scripts/benchmark
"""

import gzip
import hashlib
import http.server
import json
import pathlib
import random
import sys
import tempfile
import threading
import unittest
import zipfile

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import adapters
import cnr_cycle
import decoders
import error_kinds
import fetch
import inserts
import pairs
import report


def strand(seed, length):
    return "".join(random.Random(seed).choices("ACGT", k=length))


def write_fastq(path, reads):
    with gzip.open(path, "wt", newline="\n") as f:
        for i, read in enumerate(reads):
            f.write(f"@read{i}\n{read}\n+\n{'@' * len(read)}\n")


class Folder(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.raw = pathlib.Path(temporary.name)


class Manifest(unittest.TestCase):
    def test_every_file_is_pinned(self):
        for name, dataset in fetch.load_manifest().items():
            self.assertTrue(dataset["licence"] and dataset["source"], name)
            self.assertIn(dataset["redistributable"], (True, False))
            names = [f["name"] for f in dataset["files"]]
            self.assertEqual(len(names), len(set(names)), name)
            for f in dataset["files"]:
                self.assertTrue(f["url"].startswith("https://"), f["name"])
                self.assertGreater(f["size"], 0)
                self.assertTrue("md5" in f or "git_blob_sha1" in f, f["name"])

    def test_every_dataset_with_an_adapter_can_be_fetched(self):
        self.assertLessEqual(set(adapters.ADAPTERS), set(fetch.load_manifest()))


class Download(Folder):
    BODY = random.Random(1).randbytes(300_000)

    def serve(self):
        """A server that honours ranges but breaks off its first answer, as
        ENA's does: with an error message in the middle of the file."""
        asked = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                asked.append(self.headers.get("Range"))
                start = int(self.headers["Range"].removeprefix("bytes=").removesuffix("-")) if asked[-1] else 0
                self.send_response(206 if asked[-1] else 200)
                body = Download.BODY[start:]
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body if len(asked) > 1 else body[:200_000] + b"<Error>Premature end of message body</Error>")

            def log_message(self, *_):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}/file", asked

    def test_an_interrupted_download_resumes_and_is_checked(self):
        url, asked = self.serve()
        entry = {"name": "file", "url": url, "size": len(self.BODY), "md5": hashlib.md5(self.BODY).hexdigest()}
        fetch.fetch_and_check(entry, self.raw)
        self.assertEqual((self.raw / "file").read_bytes(), self.BODY)
        self.assertEqual(asked, [None, f"bytes={200_044 - fetch.DOUBTFUL}-"])

    def test_a_server_offering_another_size_is_refused(self):
        url, _ = self.serve()
        with self.assertRaises(SystemExit):
            fetch.download({"name": "file", "url": url, "size": 50}, self.raw / "file")
        self.assertEqual(list(self.raw.iterdir()), [])

    def test_a_wrong_checksum_is_named(self):
        path = self.raw / "file"
        path.write_bytes(b"abc")
        right = {"size": 3, "md5": "900150983cd24fb0d6963f7d28e17f72", "git_blob_sha1": "f2ba8f84ab5c1bce84a7b441cb1959cfc7093b7f"}
        self.assertEqual(fetch.problems(path, right), [])
        self.assertEqual(len(fetch.problems(path, {**right, "md5": "0" * 32})), 1)
        self.assertEqual(fetch.problems(path, {**right, "size": 4}), ["size 3, expected 4"])


class Adapters(Folder):
    def pool(self, dataset, name):
        """A pool, and its (reference, reads) pairs."""
        pool = adapters.ADAPTERS[dataset](self.raw)[name]()
        self.names, *pairs = zip(*pool.clusters)
        return pool, list(zip(*pairs))

    def test_cnr_keeps_strands_without_reads(self):
        (self.raw / "Centers.txt").write_text("ACGT\nCCCC\nGGTT\n")
        (self.raw / "Clusters.txt").write_text("=====\nACGT\nACG\n=====\n=====\nGGTT\n")
        pool, clusters = self.pool("cnr", "minion")
        self.assertEqual(clusters, [("ACGT", ["ACGT", "ACG"]), ("CCCC", []), ("GGTT", ["GGTT"])])
        self.assertIn("overlapping windows", pool.warning)
        (self.raw / "Centers.txt").write_text("ACGT\nCCCC\n")
        with self.assertRaises(ValueError):
            self.pool("cnr", "minion")

    def test_dnaformer_reads_blocks_and_knows_the_strands_that_are_missing(self):
        for part in ("random", "semantic"):
            (self.raw / f"sequences_{part}_file.txt").write_text("AAAA\nCCCC\nGGGG\nTTTT\n")
        (self.raw / "BinnedNanoporeTwoFlowcells_Random.txt").write_text(
            "GGGG\n*****************************\nGGG\nGGGG\n\n\nTTTT\n*****************************\n\n\nAAAA\n*****************************\nAAAT\n\n\n"
        )
        pool, clusters = self.pool("dnaformer", "nanopore_random")
        self.assertEqual(clusters, [("GGGG", ["GGG", "GGGG"]), ("TTTT", []), ("AAAA", ["AAAT"]), ("CCCC", [])])
        self.assertEqual([p.name for p in pool.source], ["rand_file.bin"])

    def test_erp173549_trims_places_and_counts_reads(self):
        a, b = strand(1, 129), strand(2, 129)
        (self.raw / "padded_indexed.fasta").write_text(f">hedges_0000\n{a[:80]}\n{a[80:]}\n>rs_max_0000\n{b}\n")
        adapter = "AGATCGGAAGAGCACACGTCTGA"
        wrong = b[:60] + ("A" if b[60] != "A" else "C") + b[61:]
        write_fastq(
            self.raw / "ERR15127740_1.fastq.gz",
            [a + adapter, wrong + adapter, a + adapter, a[:50] + "N" + a[51:] + adapter, strand(3, 129) + adapter],
        )
        pool, clusters = self.pool("erp173549", "lofi_5")
        self.assertEqual(clusters, [(a, [a, a]), (b, [wrong])])
        self.assertEqual(pool.counts, {"sequenced": 5, "with_n": 1, "unassigned": 1})
        self.assertEqual(self.names, ("hedges_0000", "rs_max_0000"))
        self.assertIn("low fidelity, 5 copies", pool.title)

    def test_mgcplus_reads_every_codec_from_the_archive(self):
        strands = {codec: [strand(10 * i + j, 130) for j in range(2)] for i, codec in enumerate(adapters.MGCPLUS_CODECS)}
        with zipfile.ZipFile(self.raw / adapters.MGCPLUS_ZIP, "w") as z:
            for codec, (a, b) in strands.items():
                z.writestr(f"Payloads/{codec}.fasta", f">{codec}_0\n{a}\n>{codec}_1\n{b}\n")
                write_fastq(self.raw / "reads", [b, a[:60] + a[61:], b, strand(99, 130)])
                # In the published Illumina reads the files of design A are swapped.
                swap = {"MGC+(A,filtered)": "MGC+(A,unfiltered)", "MGC+(A,unfiltered)": "MGC+(A,filtered)"}
                z.write(self.raw / "reads", f"Oxford Nanopore/dorado-fast/{swap.get(codec, codec)}.fastq.gz")
        pool, clusters = self.pool("mgcplus", "nanopore_fast")
        self.assertEqual(clusters, [c for a, b in strands.values() for c in ((a, [a[:60] + a[61:]]), (b, [b, b]))])
        self.assertEqual(self.names[-1], "Hedges_1")
        self.assertEqual(pool.counts, {"sequenced": 24, "unassigned": 6})

    def test_lcrc_merges_pairs_and_cuts_out_what_lies_between_the_primers(self):
        forward, reverse = adapters.LCRC_PRIMERS
        a, b = strand(1, 160), strand(2, 160)
        whole = [forward + x + reverse for x in (a, b)]
        (self.raw / "oligoPool_11.7K.fa").write_text(f">1\n{whole[0]}\n>2\n{whole[1]}\n")
        other_way = inserts.reverse_complement(whole[1])
        write_fastq(self.raw / "SRR33980963_1.fastq.gz", [whole[0][:150], other_way[:150], strand(5, 150)])
        write_fastq(self.raw / "SRR33980963_2.fastq.gz", [inserts.reverse_complement(whole[0])[:150], whole[1][:150], strand(6, 150)])
        pool, clusters = self.pool("lcrc", "hfs_illumina")
        self.assertEqual(clusters, [(a, [a]), (b, [b])])
        self.assertEqual(pool.counts, {"sequenced": 3, "pairs_not_merged": 1, "inserts_of_wrong_length": 0})
        write_fastq(self.raw / "SRR33980962_1.fastq.gz", ["TTAC" + whole[1] + "GG" + whole[0], a, forward + strand(7, 160) + reverse])
        pool, clusters = self.pool("lcrc", "hfs_minion_fast")
        self.assertEqual(clusters, [(a, [a]), (b, [b])])
        self.assertEqual(pool.counts, {"sequenced": 3, "without_both_primers": 1, "unassigned": 1, "inserts_of_wrong_length": 0})

    def test_ageing_cuts_the_adapter_and_turns_reads_round(self):
        a, b = strand(1, 108), strand(2, 108)
        (self.raw / "Twist_GCall.fasta").write_text(f">000000\n{a}\n\n>000001\n{b}\n\n")
        turned = inserts.reverse_complement(b)
        adapter, damaged, junk = "AGATCGGAAGAGCACACG", "AGATCGCAAGACACACG", "TCTTTTCTTCTGCACTGA"
        write_fastq(self.raw / "ERR12033813_1.fastq.gz", [a + adapter, turned + damaged, a[:100] + a[101:] + adapter, a + junk, strand(3, 108) + adapter])
        pool, clusters = self.pool("ageing", "2d_twist_gcall")
        self.assertEqual(clusters, [(a, [a, a[:100] + a[101:], a]), (b, [b])])
        self.assertEqual(pool.counts, {"sequenced": 5, "unassigned": 1})
        self.assertIn("aged 2 days", pool.title)

    def test_grouping_through_files_keeps_order_and_empty_strands(self):
        pairs = [(i * 7 % 100, f"{i}") for i in range(1000) if i * 7 % 100 != 3]
        for strands in (100, 101, 128):
            wanted = [[r for n, r in pairs if n == i] for i in range(strands)]
            self.assertEqual(list(adapters.grouped(iter(pairs), strands)), wanted)
        self.assertEqual(list(adapters.grouped(iter([(0, "A")]), 1)), [["A"]])

    def test_a_prepared_pool_is_used_again_until_the_adapters_change(self):
        raw = self.raw / "cnr" / "raw"
        raw.mkdir(parents=True)
        (raw / "Centers.txt").write_text("ACGT\n")
        (raw / "Clusters.txt").write_text("=====\nACGT\nACG\n")
        folder, record = adapters.prepare("cnr", "minion", self.raw)
        (raw / "Clusters.txt").write_text("=====\nACGT\n")
        self.assertEqual(adapters.prepare("cnr", "minion", self.raw), (folder, record))
        (folder / "made_by.txt").write_text("other code")
        self.assertEqual(adapters.prepare("cnr", "minion", self.raw)[1]["reads"]["assigned"], 1)

    def test_writing_gives_the_clustered_reads_layout(self):
        pool = adapters.Pool("p", "Title", [("x", "ACGT", ["ACGT", "ACNT", ""]), ("y", "CCCC", [])], "by hand", {"unassigned": 4}, source=[pathlib.Path("a/f.jpg")])
        record = adapters.write(pool, "made_up", self.raw / "out")
        self.assertEqual((self.raw / "out" / "Centers.txt").read_bytes(), b"ACGT\nCCCC\n")
        self.assertEqual((self.raw / "out" / "Clusters.txt").read_bytes(), b"=" * 20 + b"\nACGT\n" + b"=" * 20 + b"\n")
        self.assertEqual((self.raw / "out" / "Names.txt").read_text(), "x\ny\n")
        self.assertEqual(json.loads((self.raw / "out" / "dataset.json").read_text()), record)
        self.assertEqual(record["reads"], {"assigned": 1, "dropped_with_other_letters": 2, "unassigned": 4})
        self.assertEqual((record["strands"], record["strands_with_reads"], record["source_files"]), (2, 1, ["f.jpg"]))


class Inserts(unittest.TestCase):
    FORWARD, REVERSE = "AGCGTGCGTTACTTAGATAC", "TCACCGTATTGCGTAGTATG"

    def test_pairs_merge_whatever_the_fragment_length(self):
        adapter = strand(9, 150)
        for length in (40, 100, 150, 151, 200, 280):
            fragment = strand(length, length)
            first = (fragment + adapter)[:150]
            second = (inserts.reverse_complement(fragment) + adapter)[:150]
            quality = "I" * 150
            self.assertEqual(inserts.merge_pair(first, quality, second, quality), fragment, length)
        self.assertIsNone(inserts.merge_pair(strand(1, 150), "I" * 150, strand(2, 150), "I" * 150))

    def test_where_a_pair_disagrees_the_better_base_stands(self):
        fragment = strand(4, 200)
        second, quality = inserts.reverse_complement(fragment)[:150], "I" * 150
        wrong = fragment[:120] + fragment[120].translate(str.maketrans("ACGT", "CATG")) + fragment[121:]
        doubtful = "I" * 120 + "#" + "I" * 29
        self.assertEqual(inserts.merge_pair(wrong[:150], doubtful, second, quality), fragment)
        # Base 120 of the fragment is base 79 of the read from its other end.
        self.assertEqual(inserts.merge_pair(wrong[:150], quality, second, "I" * 79 + "#" + "I" * 70), wrong)

    def test_primers_are_found_with_errors_at_the_same_place_as_by_brute_force(self):
        def distance(a, b):
            row = list(range(len(b) + 1))
            for i, x in enumerate(a, 1):
                last, row[0] = row[0], i
                for j, y in enumerate(b, 1):
                    last, row[j] = row[j], min(row[j] + 1, row[j - 1] + 1, last + (x != y))
            return row[-1]

        pattern = strand(3, 10)
        finder = inserts.Finder(pattern, 2)
        for seed in range(30):
            text = strand(seed, 15) + pattern[:4] + strand(seed + 100, 1) + pattern[5:] + strand(seed + 200, 15) + pattern
            ends = [min(distance(pattern, text[s:e]) for s in range(e + 1)) for e in range(1, len(text) + 1)]
            wanted, best = [], 3
            for e, d in enumerate(ends, 1):
                if d < best:
                    wanted = wanted[: len(wanted) - (best < 3)] + [e]
                    best = d
                elif d > 2:
                    best = 3
            self.assertEqual(finder.ends(text), wanted)

    def test_inserts_are_cut_out_of_either_strand_and_of_chained_reads(self):
        a, b = strand(1, 130), strand(2, 130)
        cut = inserts.Inserts(self.FORWARD, self.REVERSE, 130, 10, 4)
        one = "TTGA" + self.FORWARD + a + self.REVERSE + "CCT"
        damaged = "TT" + self.FORWARD[:7] + self.FORWARD[8:] + b + self.REVERSE[:5] + "GG" + self.REVERSE[5:]
        self.assertEqual(cut.find(one), ([a], 0))
        self.assertEqual(cut.find(inserts.reverse_complement(one)), ([a], 0))
        self.assertEqual(cut.find(one + damaged), ([a, b], 0))
        self.assertEqual(cut.find(self.FORWARD + a[:100] + self.REVERSE), ([], 1))
        self.assertEqual(cut.find(a + b), ([], 0))

    def test_a_read_goes_to_the_strand_with_most_of_its_kmers(self):
        a, b = strand(1, 60), strand(2, 60)
        index = inserts.KmerIndex([a, b, b[:30] + a[30:]], k=12, least=10)
        self.assertEqual(index.strand(a), 0)
        self.assertEqual(index.strand(b[:25] + "A" + b[25:]), 1)
        self.assertIsNone(index.strand(a[32:]), "strands 0 and 2 share this end")
        self.assertIsNone(index.strand(a[:20]), "nine k-mers are too few")
        self.assertIsNone(index.strand(strand(3, 60)))


class Decoders(Folder):
    """The published programs, each played by a script that answers with the
    first read of every cluster it finds in the input the real one takes."""

    BBS = """
import sys
assert sys.argv[2:] == ["-l", "8", "-t", "4"]
blocks = open(sys.argv[1]).read().split("=" * 20 + "\\n")[1:]
print(*[b.split("\\n")[0] for b in blocks], sep="\\n")
"""
    CPL = """
import sys
cases = open(sys.argv[1]).read().split("\\n\\n\\n")[:-1]
fail, success = (open(sys.argv[2] + "/output-results-" + n + ".txt", "w") for n in ("fail", "success"))
for i, case in enumerate(cases, 1):
    reference, stars, *reads = case.split("\\n")
    assert reference == "A" * 8 and set(stars) == {"*"}
    print(f"Cluster Num: {i}", reference, reads[0], "Distance: 1", "", sep="\\n", file=success if reads[0] == reference else fail)
"""
    ACOR = """
import csv, os, pathlib, sys
option = dict(zip(sys.argv[2::1], sys.argv[3::1]))
assert sys.argv[1] == "run" and "--no-aim" in sys.argv and len(option["--seeds"]) == 32
local = lambda p: p[5] + ":" + p[6:] if os.name == "nt" else p
rows = csv.DictReader(open(local(option["--data"]) + "/reads.tsv"), delimiter="\\t")
first = {}
for r in rows:
    assert r["design_length"] == "8"
    first.setdefault(r["cluster_id"], r["read_sequence"])
folder = pathlib.Path(local(option["--results"])) / "session" / "t4"
(folder / ".internal").mkdir(parents=True)
(folder / ".internal" / "pred.tsv").write_text("not this one")
with open(folder / "pred.tsv", "w") as out:
    print("row_key", "cluster_id", "reconstructed_sequence", "status", sep="\\t", file=out)
    for c, s in reversed(first.items()):
        print("x", c, s, "OK", sep="\\t", file=out)
"""

    def test_each_program_gets_its_own_format_and_its_answers_come_back_in_order(self):
        firsts = ["ACGTACGT", "", "AAAAAAAA", "TTTT", "", "GGGGCCCC", "CATG"]
        reads = self.raw / "reads.txt"
        reads.write_text("".join("=" * 20 + "\n" + (f"{r}\nACGA\n" if r else "") for r in firsts), newline="\n")
        for name, script in (("bbs", self.BBS), ("cpl", self.CPL), ("acor", self.ACOR)):
            (self.raw / f"{name}.py").write_text(script)
            work = self.raw / name
            work.mkdir()
            answers = decoders.DECODERS[name]["run"]([sys.executable, str(self.raw / f"{name}.py")], reads, 8, work)
            self.assertEqual(answers.read_text().split("\n")[: len(firsts)], firsts, name)


class Cycle(unittest.TestCase):
    def test_windows_of_a_cycle_give_the_cycle_back(self):
        whole = strand(5, 400)
        wrapped = whole + whole
        windows = [wrapped[i : i + 60] for i in range(0, 400, 25)]
        found = cnr_cycle.cycle(windows)
        self.assertEqual((len(found), found in wrapped), (400, True))
        self.assertIsNone(cnr_cycle.cycle([strand(i, 60) for i in range(5)]))

    def test_counts_and_turns(self):
        self.assertEqual(cnr_cycle.kmer_counts("AACC", 2), {1: 4})
        self.assertEqual(cnr_cycle.kmer_counts("ACAC", 2), {2: 2})
        self.assertEqual(cnr_cycle.turn("AACC", 2), {"A": "C", "C": "A"})
        self.assertIsNone(cnr_cycle.turn("AACC", 1))

    def test_strands_that_overlap_are_told_from_those_that_do_not(self):
        whole = strand(5, 400)
        windows = [(whole + whole)[i : i + 60] for i in range(0, 400, 25)]
        after = lambda by: {(i, (i + step) % 16) for i in range(16) for step in by}
        self.assertEqual(set(cnr_cycle.overlapping(windows, whole, 35)), after([1]))
        self.assertEqual(set(cnr_cycle.overlapping(windows, whole, 1)), after([1, 2]))

    def test_neighbours_that_fail_together_widen_the_interval(self):
        # Strands in pairs: every fifth pair is wrong, both of it.
        a, b = "1" * 1000, "0011111111" * 100
        close = [(i, i + 1) for i in range(0, 1000, 2)]
        self.assertAlmostEqual(cnr_cycle.wrong_together(close, b), 5.0)
        alone, together = cnr_cycle.lead([], a, b), cnr_cycle.lead(close, a, b)
        self.assertAlmostEqual((together[1] - together[0]) / (alone[1] - alone[0]), 2**0.5)
        self.assertAlmostEqual(sum(together) / 2, 0.2)


class ErrorKinds(unittest.TestCase):
    def test_bases_wrong_lost_and_gained_are_told_apart(self):
        whole = "ACGTTGCATCAGGATC"
        self.assertEqual(error_kinds.edits(whole, whole), (0, 0, 0))
        self.assertEqual(error_kinds.edits(whole, "ACGTTGCTTCAGGATC"), (1, 0, 0))
        self.assertEqual(error_kinds.edits(whole, "ACGTTATCAGGATC"), (0, 2, 0))
        self.assertEqual(error_kinds.edits(whole, "ACGTTGCATCCAGGATC"), (0, 0, 1))


class Pairs(Folder):
    def result(self, **exact):
        scores = [{"decoder": d, "version": "v1", "cap": None, "strands": 6, "strands_with_reads": 5, "exact": e} for d, e in exact.items()]
        (self.raw / "result.json").write_text(json.dumps({"scores": scores}))
        return self.raw / "result.json"

    def test_strands_that_only_one_decoder_gets_right_are_counted(self):
        (self.raw / "bbs-v1-all.txt").write_text("1101-1\n")
        (self.raw / "vote-v1-all.txt").write_text("1010-0\n")
        result = self.result(bbs=4, vote=2)
        pairs.add_pairs(result, self.raw)
        self.assertEqual(json.loads(result.read_text())["pairs"], [{"cap": None, "a": "bbs", "b": "vote", "only_a": 3, "only_b": 1}])
        # A file that is not the one the row was counted from is left out.
        result = self.result(bbs=5, vote=2)
        pairs.add_pairs(result, self.raw)
        self.assertEqual(json.loads(result.read_text())["pairs"], [])

    def test_the_interval_covers_the_true_difference_19_times_in_20(self):
        # A is right on 97% of strands and B on 96%, mostly the same ones.
        r = random.Random(1)
        covered = 0
        for _ in range(400):
            only_a = only_b = 0
            for x in (r.random() for _ in range(2000)):
                only_a += x < 0.02
                only_b += 0.02 <= x < 0.03
            low, high = pairs.interval(only_a, only_b, 2000)
            covered += low < 0.01 < high
        self.assertTrue(370 <= covered <= 392, covered)
        low, high = pairs.interval(0, 0, 1000)
        self.assertTrue(low < 0 < high < 0.003)

    def test_a_lead_takes_more_than_a_95_percent_interval(self):
        score = lambda exact: {"strands_with_reads": 1000, "exact": exact}
        row = {"scores": {("vote_and_polish", None): score(900), ("bbs", None): score(950), ("cpl", None): score(949)}}
        row["apart"] = {("bbs", "vote_and_polish", None): [60, 10], ("cpl", "vote_and_polish", None): [59, 10], ("bbs", "cpl", None): [17, 5]}
        three = ("vote_and_polish", "bbs", "cpl")
        self.assertEqual(report.standing(row, "bbs", "vote_and_polish", None), "lead")
        self.assertIsNone(report.standing(row, "vote_and_polish", "bbs", None))
        self.assertEqual(report.standing(row, "bbs", "cpl", None), "marginal")
        self.assertIsNone(report.ahead_of_all(row, three, None))
        row["apart"]["bbs", "cpl", None] = [40, 4]
        self.assertEqual(report.ahead_of_all(row, three, None), "bbs")
        self.assertEqual(report.against_ours(row, "bbs", None, "bbs"), "**95.00** (+3.37 to +6.61)")
        self.assertEqual(report.against_ours(row, "vote_and_polish", None, "bbs"), "90.00")

    def test_what_cpl_moves_from_run_to_run_is_no_lead(self):
        # About 0.06 to 0.15 points ahead, where CPL moves by 0.07.
        score = {"strands_with_reads": 109_976, "exact": 108_000}
        row = {"scores": {(d, None): score for d in ("vote_and_polish", "bbs", "cpl")}}
        row["apart"] = {("cpl", "vote_and_polish", None): [380, 262], ("bbs", "vote_and_polish", None): [380, 262]}
        self.assertEqual(report.standing(row, "bbs", "vote_and_polish", None), "lead")
        self.assertIsNone(report.standing(row, "cpl", "vote_and_polish", None))

    def test_a_lead_is_decided_before_rounding(self):
        # The aged pool of LCRC: a 99.9% interval from 0.003 points up.
        score = {"strands_with_reads": 11_477, "exact": 10_000}
        row = {"scores": {(d, None): score for d in ("vote_and_polish", "bbs")}, "apart": {("bbs", "vote_and_polish", None): [245, 177]}}
        low, _ = report.difference(row, "bbs", "vote_and_polish", None, pairs.Z999)
        self.assertEqual(round(low, 2), 0.0)
        self.assertEqual(report.standing(row, "bbs", "vote_and_polish", None), "lead")


class Report(unittest.TestCase):
    def test_pools_sequenced_together_add_up(self):
        def part(assigned, exact, raw):
            score = {"decoder": "vote", "cap": None, "strands": 10, "strands_with_reads": 8, "reads": assigned, "exact": exact, "edits": 3, "bases": 80, "decode_seconds": 1.5}
            return {"dataset": {"reads": {"assigned": assigned}}, "raw_error": raw, "shared_16mers": 0.0, "idle_machine": raw < 0.2, "scores": [score]}

        row = report.merge([part(30, 4, 0.1), part(10, 6, 0.3)])
        self.assertEqual(row["scores"]["vote", None], {"strands": 20, "strands_with_reads": 16, "reads": 40, "exact": 10, "edits": 6, "bases": 160, "decode_seconds": 3.0})
        self.assertAlmostEqual(row["raw_error"], 0.15)
        self.assertFalse(row["idle"], "one of the two was timed on a busy machine")

    def test_the_page_shows_the_committed_results(self):
        page = report.PAGE.read_text(encoding="utf-8")
        self.assertTrue(report.tables() in page, "stale tables: run python scripts/benchmark/report.py --write")


if __name__ == "__main__":
    unittest.main()
