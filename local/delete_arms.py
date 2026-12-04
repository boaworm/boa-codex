#!/usr/bin/env python3
"""Delete `match` arms whose pattern names an enum variant that no longer exists.

Usage: python3 -I local/delete_arms.py <cargo short log> <codex-rs dir> local [path-prefix...]
Acts on `error[E0599]: no variant ... named `X` found for enum ...` when the error is inside
the PATTERN of a match arm (before its `=>`). Deletes the whole arm (with attributes and
directly attached comment lines). Arms with alternatives (`A | B =>`) are printed for manual
handling, as are errors that are not in an arm pattern.
"""
import re
import sys
from collections import defaultdict
from pathlib import Path

log, root, tooldir = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
prefixes = sys.argv[4:]
sys.path.insert(0, tooldir)
from strip_windows import Stripper, apply_edits, item_end, lex, matching  # noqa: E402

pat = re.compile(r"^([^:\s]+\.rs):(\d+):(\d+): error\[E0599\]: no variant[^`]*`([^`]+)` found for enum")
targets = defaultdict(set)
for line in log.read_text().splitlines():
    m = pat.match(line)
    if m and (not prefixes or m.group(1).startswith(tuple(prefixes))):
        targets[m.group(1)].add((int(m.group(2)), int(m.group(3)), m.group(4)))
helper = Stripper(root, dry=False)
for rel, locs in sorted(targets.items()):
    p = root / rel
    src = p.read_text()
    toks = lex(src)
    sig = [t for t in toks if t.kind not in ("ws", "comment")]
    line_starts = [0] + [i + 1 for i, ch in enumerate(src) if ch == "\n"]
    edits = []
    for ln, col, name in sorted(locs):
        pos = line_starts[ln - 1] + col - 1
        k = next((i for i, t in enumerate(sig) if t.start == pos), None)
        if k is None or sig[k].text != name:
            print(f"MANUAL {rel}:{ln}: could not locate `{name}`")
            continue
        # walk back to the start of the arm: previous `,` / `{` / `}` at depth 0
        # `(`/`[` with nothing open belong to the pattern itself (e.g. `Some(E::X(..))`);
        # only `,` `{` `}` outside any group end the previous arm.
        depth, s = 0, k - 1
        while s >= 0:
            t = sig[s].text
            if t in ")]":
                depth += 1
            elif t in "([":
                depth = max(depth - 1, 0)
            elif depth == 0 and t in (",", "{", "}"):
                break
            s -= 1
        s += 1
        # skip attributes that belong to the arm
        while sig[s].text == "#" and sig[s + 1].text == "[":
            s = matching(sig, s + 1) + 1
        # pattern must be followed by `=>` before any `{`-block of a body at depth 0
        j, depth, arrow, alt = s, 0, None, False
        while j < len(sig):
            t = sig[j].text
            if t in "([{":
                j = matching(sig, j) + 1
                continue
            if t == "|":
                alt = True
            if t == "=" and sig[j + 1].text == ">":
                arrow = j
                break
            # a closing bracket here means we are inside a call/macro argument (e.g.
            # `matches!(x, Pat)`), not in an arm pattern: stop
            if t in (",", ";", "}", ")", "]"):
                break
            j += 1
        if arrow is None:
            print(f"MANUAL {rel}:{ln}: `{name}` is not in a match-arm pattern")
            continue
        if alt:
            print(f"MANUAL {rel}:{ln}: arm for `{name}` has alternatives: " + src[sig[s].start:sig[arrow].start].strip())
            continue
        e = item_end(sig, s)
        start = helper.attached_start(src, toks, sig[s].start)
        edits.append((start, sig[e].end, ""))
    if edits:
        p.write_text(apply_edits(src, edits))
    print(f"edited {rel}: {len(edits)} arm(s)")
