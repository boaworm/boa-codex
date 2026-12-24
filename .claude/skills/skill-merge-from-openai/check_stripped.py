#!/usr/bin/env python3
"""Fail if the working tree brings back something boa-codex stripped.

    python3 .claude/skills/skill-merge-from-openai/check_stripped.py [reference, default main]

Compares the working tree (untracked files included) with the reference commit:
- no path from the upstream base that the reference lacks, and none that UPSTREAM_REMOVED.txt names;
- no term in UPSTREAM_BANNED.txt may occur more often in any file than it did;
- no new host name in Rust, TOML or JSON, no new package in Cargo.lock without it being listed;
- no conflict markers.
Passing means these patterns were not found, not that the tree is safe.
"""

import fnmatch
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRATCH = ROOT / "tmp" / "upstream.git"
HOST = re.compile(r"(?:https?|wss?)://([A-Za-z0-9.-]+)")
PACKAGE = re.compile(r'^name = "([^"]+)"$', re.MULTILINE)


def git(*args, folder=ROOT):
    done = subprocess.run(
        ["git", "-C", str(folder), "-c", "core.quotePath=false", *args], capture_output=True
    )
    if done.returncode != 0:
        sys.exit(f"git {' '.join(args)} failed:\n{done.stderr.decode(errors='replace')}")
    return done.stdout.decode(errors="replace")


def listing(name):
    lines = (ROOT / name).read_text().splitlines()
    return [line.strip() for line in lines if line.strip() and not line.startswith("#")]


def main():
    reference = sys.argv[1] if len(sys.argv) > 1 else "main"
    base = (ROOT / "UPSTREAM_BASE").read_text().split()[0]
    before = set(git("ls-tree", "-r", "--name-only", reference).splitlines())
    upstream_files = set(git("ls-tree", "-r", "--name-only", base, folder=SCRATCH).splitlines())
    globs, banned = listing("UPSTREAM_REMOVED.txt"), listing("UPSTREAM_BANNED.txt")
    changed = set(git("diff", "--no-renames", "--name-only", reference).splitlines())
    changed |= set(git("ls-files", "--others", "--exclude-standard").splitlines())
    changed = {p for p in changed if not p.startswith("tmp/") and (ROOT / p).is_file()}

    problems, notes = [], []
    for path in sorted(changed):
        if path not in before:
            if path in upstream_files:
                problems.append(f"{path}: was stripped, is back")
            elif any(fnmatch.fnmatchcase(path, glob) for glob in globs):
                problems.append(f"{path}: matches UPSTREAM_REMOVED.txt")
        if not path.startswith("codex-rs/"):
            continue
        now = (ROOT / path).read_bytes().decode(errors="replace")
        was = git("show", f"{reference}:{path}") if path in before else ""
        for term in banned:
            count = [len(re.findall(term, side, re.IGNORECASE)) for side in (now, was)]
            grown = count[0] - count[1]
            if grown > 0:
                problems.append(f"{path}: '{term}' occurs {grown} more time(s)")
        if re.search(r"^(<{7} |>{7} |\|{7} )", now, re.MULTILINE):
            problems.append(f"{path}: conflict markers")
        if path.endswith((".rs", ".toml", ".json")):
            for host in sorted(set(HOST.findall(now)) - set(HOST.findall(was))):
                notes.append(f"{path}: new host {host}")
        if path.endswith("Cargo.lock"):
            for package in sorted(set(PACKAGE.findall(now)) - set(PACKAGE.findall(was))):
                notes.append(f"{path}: new package {package}")
    print(f"{len(changed)} changed file(s) against {reference}")
    for note in notes:
        print("LOOK AT ", note)
    for problem in problems:
        print("STRIPPED", problem)
    print("FAILED" if problems else "ok: nothing stripped came back")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
