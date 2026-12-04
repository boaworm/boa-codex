#!/usr/bin/env python3
"""Delete single-line `use` statements that cargo reports as unused.

Never acts on "unresolved import" errors: those can be transient (a module temporarily
compiled out) and deleting the import hides the real problem.

Usage: python3 -I fix_imports.py <cargo --message-format=short log> <codex-rs dir> [path-prefix...]
Only lines that are exactly one `use ...;` statement are removed; anything else is
printed for manual handling. Optional path prefixes restrict which files are edited.
"""
import re
import sys
from collections import defaultdict
from pathlib import Path

log, root = Path(sys.argv[1]), Path(sys.argv[2])
prefixes = sys.argv[3:]
pat = re.compile(r"^([^:\s]+\.rs):(\d+):\d+: warning: unused import: `([^`]+)`")
targets = defaultdict(set)
for line in log.read_text().splitlines():
    m = pat.match(line)
    if m and (not prefixes or m.group(1).startswith(tuple(prefixes))):
        targets[m.group(1)].add((int(m.group(2)), m.group(3).split("::")[-1]))
for rel, lines in sorted(targets.items()):
    p = root / rel
    src = p.read_text().splitlines(keepends=True)
    for n, name in sorted(lines, reverse=True):
        text = src[n - 1]
        if name.strip("{}*") not in text:
            print(f"MANUAL {rel}:{n}: `{name}` not on this line (stale log?): {text.rstrip()}")
            continue
        if re.fullmatch(r"\s*(pub(\([^)]*\))? )?use [^;{}]+;\s*", text):
            del src[n - 1]
        else:
            print(f"MANUAL {rel}:{n}: {text.rstrip()}")
    p.write_text("".join(src))
    print(f"edited {rel}: {len(lines)} line(s)")
