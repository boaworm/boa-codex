#!/usr/bin/env python3
"""Delete named top-level items (struct/enum/fn/impl-for-name/const/type) from a Rust file.
Usage: python3 -I delete_items.py <tooldir> <file.rs> Name [Name...]"""
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from strip_windows import Stripper, apply_edits, item_end, lex, matching  # noqa: E402
path = Path(sys.argv[2]); args = sys.argv[3:]
names = {a for a in args if not a.startswith("fn:")}
fn_names = {a[3:] for a in args if a.startswith("fn:")}  # methods/functions at any depth
src = path.read_text(); toks = lex(src); sig = [t for t in toks if t.kind not in ("ws", "comment")]
helper = Stripper(path.parent, dry=False)
KW = {"struct", "enum", "fn", "const", "static", "type", "trait", "union"}
edits, found, k = [], set(), 0
while k < len(sig):
    t = sig[k]
    hit = None
    if t.text == "fn" and k + 1 < len(sig) and sig[k + 1].text in fn_names:
        hit = "fn:" + sig[k + 1].text
    elif t.text in ("{", "(", "["):
        # top-level names only; but descend into impl/mod/trait bodies when looking for fns
        if fn_names and t.text == "{":
            k += 1
            continue
        k = matching(sig, k) + 1
        continue
    elif t.text in KW and k + 1 < len(sig) and sig[k + 1].text in names:
        hit = sig[k + 1].text
    elif t.text == "impl":
        j = k + 1
        while sig[j].text != "{" and sig[j].text != ";":
            if sig[j].text in names and sig[j - 1].text in ("for", "impl", ">") :
                hit = sig[j].text
            j += 1
    if hit:
        s = k
        while s > 0 and sig[s - 1].text in ("pub", "crate", "(", ")", "super", "async", "unsafe"):
            s -= 1
        e = item_end(sig, s)
        edits.append((helper.attached_start(src, toks, sig[s].start), sig[e].end, ""))
        found.add(hit)
        k = e + 1
        continue
    k += 1
path.write_text(apply_edits(src, edits))
print(f"{path}: deleted {len(edits)} item(s); not found: {sorted((names | {'fn:' + f for f in fn_names}) - found)}")
