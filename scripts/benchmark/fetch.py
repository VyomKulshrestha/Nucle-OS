"""Download the benchmark's public datasets.

Every file is pinned in `datasets.json` by URL, size and checksum: the md5
its publisher gives (Zenodo, ENA) or its git blob id (GitHub), and a SHA-256
taken when the benchmark was first run. A file that does not match is
refused. Interrupted downloads resume.

    python scripts/benchmark/fetch.py --list
    python scripts/benchmark/fetch.py [--data DIR] [dataset ...]

The data goes to DIR/<dataset>/raw/. Keep DIR outside the repository: two
of the datasets come with reference strands that may not be redistributed
under this project's licence (see docs/benchmark.md).

Standard library only.
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
import pathlib
import shutil
import sys
import time
import urllib.error
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
CHUNK = 1 << 20
# Leave this much of the disk free, whatever is asked for.
KEEP_FREE = 15 * 10**9
ATTEMPTS = 8
# When ENA's server loses a file halfway it writes an error message into the
# answer before it hangs up. So the end of a broken download is not trusted.
DOUBTFUL = 1 << 16


def load_manifest():
    return json.loads((HERE / "datasets.json").read_text(encoding="utf-8"))


def default_data_dir():
    return pathlib.Path(os.environ.get("NUCLE_BENCH_DATA", HERE.parents[1].parent / "nucle-bench-data"))


def wanted(dataset, everything=False):
    return [f for f in dataset["files"] if everything or not f.get("optional")]


def checksums(path, size):
    """md5, SHA-256 and git blob id of a file, in one pass."""
    md5, sha256, blob = hashlib.md5(), hashlib.sha256(), hashlib.sha1(b"blob %d\0" % size)
    with open(path, "rb") as f:
        while chunk := f.read(CHUNK):
            for h in (md5, sha256, blob):
                h.update(chunk)
    return {"md5": md5.hexdigest(), "sha256": sha256.hexdigest(), "git_blob_sha1": blob.hexdigest()}


def problems(path, entry):
    """What is wrong with a downloaded file, if anything."""
    size = path.stat().st_size
    if size != entry["size"]:
        return [f"size {size}, expected {entry['size']}"]
    found = checksums(path, size)
    return [f"{kind} {found[kind]}, expected {entry[kind]}" for kind in found if kind in entry and entry[kind] != found[kind]]


def download(entry, path):
    partial = path.with_name(path.name + ".part")
    for attempt in range(ATTEMPTS):
        have = partial.stat().st_size if partial.exists() else 0
        if have == entry["size"]:
            break
        if have:
            have = max(0, have - DOUBTFUL)
            os.truncate(partial, have)
        request = urllib.request.Request(entry["url"], headers={"User-Agent": "read-benchmark-fetch/1"})
        if have:
            request.add_header("Range", f"bytes={have}-")
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                resumed = have > 0 and response.status == 206
                length = response.headers.get("Content-Length")
                if length is not None and (have if resumed else 0) + int(length) != entry["size"]:
                    sys.exit(f"{entry['name']}: the server offers {length} bytes, expected {entry['size']}; stopping")
                with open(partial, "ab" if resumed else "wb") as out:
                    shutil.copyfileobj(response, out, CHUNK)
        except (urllib.error.URLError, OSError) as error:
            # ENA now and then answers 403 for a file it serves a minute later.
            if isinstance(error, urllib.error.HTTPError) and error.code in (401, 404, 410):
                raise
            print(f"  {entry['name']}: {error}; retrying", flush=True)
            time.sleep(min(60, 2**attempt))
    if not partial.exists() or partial.stat().st_size != entry["size"]:
        sys.exit(f"{entry['name']}: incomplete after {ATTEMPTS} attempts; run again to resume")
    os.replace(partial, path)


def fetch_and_check(entry, folder):
    path = folder / entry["name"]
    if not path.exists():
        download(entry, path)
    if wrong := problems(path, entry):
        sys.exit(f"  {entry['name']}: {'; '.join(wrong)}. Delete it and run again.")
    return f"{entry['name']} ({entry['size'] / 1e6:,.1f} MB)"


def describe(name, dataset, files):
    size = sum(f["size"] for f in files) / 1e6
    shared = "may be redistributed" if dataset["redistributable"] else "do not redistribute"
    print(f"{name}: {dataset['title']}, {len(files)} files, {size:,.0f} MB")
    print(f"  licence: {dataset['licence']} ({shared})")
    print(f"  source:  {dataset['source']}", flush=True)


def main():
    manifest = load_manifest()
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("datasets", nargs="*", metavar="dataset", help=f"any of {', '.join(manifest)}; all if none is given")
    parser.add_argument("--data", type=pathlib.Path, default=default_data_dir(), help="where the data goes (default: %(default)s)")
    parser.add_argument("--list", action="store_true", help="print sizes and licences, and download nothing")
    parser.add_argument("--jobs", type=int, default=4, help="files to download at once (default: %(default)s)")
    parser.add_argument("--all-files", action="store_true", help="also fetch the files the benchmark does not read")
    args = parser.parse_args()
    if unknown := [d for d in args.datasets if d not in manifest]:
        parser.error(f"unknown dataset {', '.join(unknown)}; expected any of {', '.join(manifest)}")

    for name in args.datasets or manifest:
        dataset = manifest[name]
        files = wanted(dataset, args.all_files)
        describe(name, dataset, files)
        if args.list:
            continue
        folder = args.data / name / "raw"
        folder.mkdir(parents=True, exist_ok=True)
        missing = [f for f in files if not (folder / f["name"]).exists()]
        needed = sum(f["size"] for f in missing)
        free = shutil.disk_usage(folder).free
        if free - needed < KEEP_FREE:
            sys.exit(f"  {needed / 1e9:.1f} GB to download and {free / 1e9:.1f} GB free; {KEEP_FREE / 1e9:.0f} GB must stay free")
        with concurrent.futures.ThreadPoolExecutor(max(1, args.jobs)) as pool:
            for done in concurrent.futures.as_completed([pool.submit(fetch_and_check, entry, folder) for entry in files]):
                print(f"  ok {done.result()}", flush=True)


if __name__ == "__main__":
    main()
