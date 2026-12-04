#!/usr/bin/env python3
"""Delete items rustc reports as dead code (struct/enum/fn/const/static/type/trait).

Usage: python3 -I local/remove_dead.py <cargo short log> <codex-rs dir> local [path-prefix...]
Run it ONLY on the log of a check that succeeded: while the tree is broken, live code can
look dead (e.g. a module cfg-ed out) and would be deleted.
Handles warnings of the form
  file.rs:L:C: warning: (struct|enum|function|constant|static|type alias|trait|associated function|method) `X` is never (used|constructed)
Deletes the whole item including attached attributes and doc comments.
Multi-name warnings (`methods a, b are never used`) and field warnings are printed for manual handling.
"""
import re
import sys
from collections import defaultdict
from pathlib import Path

log, root, tooldir = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
prefixes = sys.argv[4:]
sys.path.insert(0, tooldir)
from strip_windows import Stripper, apply_edits, item_end, lex  # noqa: E402

pat = re.compile(
    r"^([^:\s]+\.rs):(\d+):(\d+): warning: (?:struct|enum|function|constant|static|type alias|trait|"
    r"associated function|method|associated constant|union) `([^`]+)` is never (?:used|constructed|read)"
)
orphan_impl = re.compile(r"^([^:\s]+\.rs):(\d+):(\d+): error\[E04(?:12|25)\]: cannot find (?:type|value) `([^`]+)` in this scope")
other = re.compile(r"^([^:\s]+\.rs):(\d+):\d+: warning: .*(never used|never constructed|never read)")
KW = {"pub", "crate", "super", "in", "self", "(", ")", "struct", "enum", "fn", "const", "static", "type",
      "trait", "async", "unsafe", "extern", "union", "mut"}
targets = defaultdict(list)
for line in log.read_text().splitlines():
    if prefixes and not line.startswith(tuple(prefixes)):
        continue
    m = pat.match(line)
    if m:
        targets[m.group(1)].append((int(m.group(2)), int(m.group(3)), m.group(4)))
    elif (mi := orphan_impl.match(line)):
        targets[mi.group(1)].append((int(mi.group(2)), int(mi.group(3)), "IMPL:" + mi.group(4)))
    elif other.match(line):
        print("MANUAL", line)
helper = Stripper(root, dry=False)
for rel, locs in sorted(targets.items()):
    p = root / rel
    src = p.read_text()
    toks = lex(src)
    sig = [t for t in toks if t.kind not in ("ws", "comment")]
    line_starts = [0] + [i + 1 for i, ch in enumerate(src) if ch == "\n"]
    edits = []
    for ln, col, name in locs:
        pos = line_starts[ln - 1] + col - 1
        k = next((i for i, t in enumerate(sig) if t.start == pos), None)
        if name.startswith("IMPL:") and k is not None:
            # error inside an item that refers to a deleted type: delete the enclosing
            # top-level `impl` only when the error is on the impl header line itself
            h = k
            while h > 0 and sig[h].start >= line_starts[ln - 1]:
                h -= 1
            h += 1
            if sig[h].text != "impl":
                print(f"MANUAL {rel}:{ln}: `{name[5:]}` not on an impl header")
                continue
            e = item_end(sig, h)
            edits.append((helper.attached_start(src, toks, sig[h].start), sig[e].end, ""))
            continue
        if k is None or sig[k].text != name:
            print(f"MANUAL {rel}:{ln}: could not locate `{name}`")
            continue
        s = k - 1
        while s >= 0 and sig[s].text in KW:
            s -= 1
        s += 1
        try:
            e = item_end(sig, s)
        except Exception as exc:  # noqa: BLE001
            print(f"MANUAL {rel}:{ln}: {exc}")
            continue
        start = helper.attached_start(src, toks, sig[s].start)
        edits.append((start, sig[e].end, ""))
    p.write_text(apply_edits(src, edits))
    print(f"edited {rel}: {len(edits)} item(s)")
