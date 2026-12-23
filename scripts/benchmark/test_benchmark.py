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

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

import adapters
import cnr_cycle
import fetch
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
    BODY = random.Random(1).randbytes(5000)

    def serve(self):
        """A server that breaks off the first answer halfway and honours ranges."""
        asked = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                asked.append(self.headers.get("Range"))
                start = int(self.headers["Range"].removeprefix("bytes=").removesuffix("-")) if asked[-1] else 0
                self.send_response(206 if asked[-1] else 200)
                body = Download.BODY[start:]
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body[: 2000 if len(asked) == 1 else len(body)])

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
        self.assertEqual(asked, [None, "bytes=2000-"])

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
        return adapters.ADAPTERS[dataset](self.raw)[name]()

    def test_cnr_keeps_strands_without_reads(self):
        (self.raw / "Centers.txt").write_text("ACGT\nCCCC\nGGTT\n")
        (self.raw / "Clusters.txt").write_text("=====\nACGT\nACG\n=====\n=====\nGGTT\n")
        pool = self.pool("cnr", "minion")
        self.assertEqual(list(pool), [("ACGT", ["ACGT", "ACG"]), ("CCCC", []), ("GGTT", ["GGTT"])])
        self.assertIn("overlapping windows", pool.warning)

    def test_dnaformer_reads_blocks_and_knows_the_strands_that_are_missing(self):
        for part in ("random", "semantic"):
            (self.raw / f"sequences_{part}_file.txt").write_text("AAAA\nCCCC\nGGGG\nTTTT\n")
        (self.raw / "BinnedNanoporeTwoFlowcells_Random.txt").write_text(
            "GGGG\n*****************************\nGGG\nGGGG\n\n\nTTTT\n*****************************\n\n\nAAAA\n*****************************\nAAAT\n\n\n"
        )
        pool = self.pool("dnaformer", "nanopore_random")
        self.assertEqual(list(pool), [("AAAA", ["AAAT"]), ("CCCC", []), ("GGGG", ["GGG", "GGGG"]), ("TTTT", [])])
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
        pool = self.pool("erp173549", "lofi_5")
        self.assertEqual(list(pool), [(a, [a, a]), (b, [wrong])])
        self.assertEqual(pool.counts, {"sequenced": 5, "with_n": 1, "unassigned": 1})
        self.assertEqual(pool.names, ("hedges_0000", "rs_max_0000"))
        self.assertIn("low fidelity, 5 copies", pool.title)

    def test_writing_gives_the_clustered_reads_layout(self):
        pool = adapters.Pool("p", "Title", ["ACGT", "CCCC"], [["ACGT", "ACNT", ""], []], "by hand", {"unassigned": 4}, names=["x", "y"], source=[pathlib.Path("a/f.jpg")])
        record = adapters.write(pool, "made_up", self.raw / "out")
        self.assertEqual((self.raw / "out" / "Centers.txt").read_bytes(), b"ACGT\nCCCC\n")
        self.assertEqual((self.raw / "out" / "Clusters.txt").read_bytes(), b"=" * 20 + b"\nACGT\n" + b"=" * 20 + b"\n")
        self.assertEqual((self.raw / "out" / "Names.txt").read_text(), "x\ny\n")
        self.assertEqual(json.loads((self.raw / "out" / "dataset.json").read_text()), record)
        self.assertEqual(record["reads"], {"assigned": 1, "dropped_with_other_letters": 2, "unassigned": 4})
        self.assertEqual((record["strands"], record["strands_with_reads"], record["source_files"]), (2, 1, ["f.jpg"]))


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


class Report(unittest.TestCase):
    def test_pools_sequenced_together_add_up(self):
        def part(assigned, exact, raw):
            score = {"decoder": "vote", "cap": None, "strands": 10, "strands_with_reads": 8, "reads": assigned, "exact": exact, "edits": 3, "bases": 80, "decode_seconds": 1.5, "wall_seconds": 1}
            return {"dataset": {"reads": {"assigned": assigned}}, "raw_error": raw, "shared_16mers": 0.0, "scores": [score]}

        row = report.merge([part(30, 4, 0.1), part(10, 6, 0.3)])
        self.assertEqual(row["scores"]["vote", None], {"strands": 20, "strands_with_reads": 16, "reads": 40, "exact": 10, "edits": 6, "bases": 160, "decode_seconds": 3.0})
        self.assertAlmostEqual(row["raw_error"], 0.15)

    def test_the_page_shows_the_committed_results(self):
        page = report.PAGE.read_text(encoding="utf-8")
        self.assertIn(report.tables(), page, "run python scripts/benchmark/report.py --write")


if __name__ == "__main__":
    unittest.main()
