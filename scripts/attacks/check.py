"""Run the programs written to get around NucleScript's checker on a build of `nucle`.

    python scripts/attacks/check.py target/release/nucle-cli
    python scripts/attacks/check.py target/release/nucle-cli --all --jobs 8 --show

Prints a column of the paper's Table 1 for that build. README.md says what the
rows mean and how long it takes. Standard library only.
"""

import argparse
import gzip
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path, PurePosixPath

PROGRAMS = Path(__file__).resolve().parent / "programs.txt.gz"
HEAD = re.compile(rb"==== (\d+) (table|later|file) ([^\n]+)\n")
LIMIT = 40  # seconds for each command


def entries(data):
    """What the archive holds, as (mark, name, bytes): a head line with the
    length, the mark and the name, then that many bytes and a line end."""
    at = 0
    while at < len(data):
        head = HEAD.match(data, at)
        if head is None:
            sys.exit(f"{PROGRAMS.name} is damaged at byte {at}")
        end = head.end() + int(head[1])
        yield head[2].decode(), head[3].decode("utf-8"), data[head.end():end]
        at = end + 1


def unpack(folder):
    """Write everything below `folder` and return the programs, marked."""
    programs = []
    for mark, name, content in entries(gzip.decompress(PROGRAMS.read_bytes())):
        path = PurePosixPath(name)
        if path.is_absolute() or ".." in path.parts or ":" in name:
            sys.exit(f"{name} would be written outside of the folder")
        target = folder.joinpath(*path.parts)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
        if mark != "file":
            programs.append((mark, name))
    return programs


class Build:
    def __init__(self, exe, folder):
        self.exe, self.folder = exe, folder
        # A program is run on pools in memory, whatever this shell is set to.
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("NUCLEOS_")}

    def command(self, verb, program):
        """The exit code, or None past the time limit, and what was printed."""
        try:
            ran = subprocess.run([self.exe, verb, program.name], cwd=program.parent, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, timeout=LIMIT)
        except subprocess.TimeoutExpired:
            return None, ""
        return ran.returncode, (ran.stdout + ran.stderr).decode("utf-8", "replace")

    def look_at(self, name):
        """The rows of the table that a program counts in."""
        program = self.folder.joinpath(*PurePosixPath(name).parts)
        if re.search(r"error \[", self.command("check", program)[1]):
            return set()
        code, ran = self.command("run", program)
        rows = {"accepted"}
        if code is None or "internal error" in ran:
            rows.add("hung")
        if "fault of the checker" in ran:
            rows.add("stopped")
        if "removed '" in ran:
            reported = [line for line in self.items("explain", program) if "function '" not in line and "Destructive" in line]
            planned = [line for line in self.items("plan", program) if "delete" in line.lower()]
            rows |= {"unreported"} if not reported else set()
            rows |= {"unplanned"} if not planned else set()
        return rows

    def items(self, verb, program):
        """The items of the lists that `explain` and `plan` print."""
        return [line for line in self.command(verb, program)[1].splitlines() if line.startswith("- ")]


ROWS = [
    ("unreported", "Programs with a delete that ran and was not reported"),
    ("unplanned", "Programs with a delete that ran and was not in the plan"),
    ("hung", "Programs that hung or ended in an internal error"),
    ("accepted", "Programs accepted"),
    ("stopped", "Programs that the guard stopped"),
]


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("exe", help="the `nucle` to look at")
    parser.add_argument("--all", action="store_true", help="the later programs too, which are not in Table 1")
    parser.add_argument("--jobs", type=int, default=4, metavar="N", help="programs at a time (4)")
    parser.add_argument("--show", action="store_true", help="name the programs in the first three rows and the last")
    args = parser.parse_args()
    exe = shutil.which(args.exe) or shutil.which(str(Path(args.exe).resolve()))
    if exe is None:
        sys.exit(f"there is no program {args.exe}")
    with tempfile.TemporaryDirectory(prefix="nucle-attacks-", ignore_cleanup_errors=True) as folder:
        names = [name for mark, name in unpack(Path(folder)) if args.all or mark == "table"]
        with ThreadPoolExecutor(max(args.jobs, 1)) as pool:
            seen = list(pool.map(Build(str(Path(exe).resolve()), Path(folder)).look_at, names))
    counts = Counter(row for rows in seen for row in rows)
    for row, words in [(None, "Programs")] + ROWS:
        print(f"{words:<56}{len(names) if row is None else counts[row]:>6}")
    if args.show:
        for row, words in ROWS:
            if row != "accepted" and counts[row]:
                print(f"\n{words}:", *(name for name, rows in zip(names, seen) if row in rows), sep="\n  ")
    sys.exit(1 if counts["unreported"] or counts["unplanned"] else 0)


if __name__ == "__main__":
    main()
