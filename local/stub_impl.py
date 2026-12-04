#!/usr/bin/env python3
"""Turn the `impl <Type>` blocks of a Rust file into no-op stubs.

Usage: python3 -I local/stub_impl.py <Type> <file.rs> [<file.rs> ...]

In every `impl <Type> { ... }` block: methods with a visibility (`pub`, `pub(crate)`,
`pub(super)`) keep their signature and get a default body; private methods are deleted
(with their doc comments and attributes). Default bodies by return type: none -> `{}`,
`bool` -> `false`, `Option<..>` -> `None`, `Vec<..>`/`VecDeque<..>`/`HashMap<..>` ->
`::new()`, `String` -> `String::new()`; anything else is reported and left unchanged so
it can be handled by hand. The impl gets `#[allow(unused_variables, clippy::unused_self)]`.
Callers keep compiling; the machinery behind the methods can then be deleted.
"""
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from strip_windows import lex, matching  # noqa: E402

COLLECTIONS = re.compile(r"^(?:std::collections::)?(Vec|VecDeque|HashMap|HashSet|BTreeMap|BTreeSet)\b")


def default_body(ret: str):
    if ret == "()":
        return "{}"
    if ret == "bool":
        return "{\n        false\n    }"
    if ret.startswith("Option<"):
        return "{\n        None\n    }"
    m = COLLECTIONS.match(ret)
    if m:
        return "{\n        " + m.group(1) + "::new()\n    }"
    if ret == "String":
        return "{\n        String::new()\n    }"
    return None


def stub_file(type_name: str, path: Path) -> None:
    src = path.read_text()
    sig = [t for t in lex(src) if t.kind not in ("ws", "comment")]
    edits, manual = [], []
    i = 0
    while i < len(sig) - 1:
        if sig[i].text == "impl" and sig[i + 1].text == type_name and sig[i + 2].text == "{":
            ob = i + 2
            cl = matching(sig, ob)
            k = ob + 1
            while k < cl:
                if sig[k].text != "fn":
                    k = matching(sig, k) + 1 if sig[k].text in "([{" else k + 1
                    continue
                s = k
                while True:
                    prev = sig[s - 1].text
                    if prev in ("async", "const", "unsafe", "pub"):
                        s -= 1
                    elif prev == ")":
                        # `pub(crate)`, `pub(super)`, `pub(in path::to::mod)`
                        depth, m = 0, s - 1
                        while m >= 0:
                            if sig[m].text == ")":
                                depth += 1
                            elif sig[m].text == "(":
                                depth -= 1
                                if depth == 0:
                                    break
                            m -= 1
                        if m >= 1 and sig[m - 1].text == "pub":
                            s = m - 1
                        else:
                            break
                    else:
                        break
                j = k
                while sig[j].text != "{":
                    if sig[j].text in "([":
                        j = matching(sig, j)
                    j += 1
                bc = matching(sig, j)
                header = " ".join(src[sig[s].start:sig[j].start].split())
                ret = header.split("->")[-1].strip() if "->" in header else "()"
                name = sig[k + 1].text
                if sig[s].text == "pub":
                    body = default_body(ret)
                    if body is None:
                        manual.append(f"{path}: {name} -> {ret}")
                    else:
                        edits.append((sig[j].start, sig[bc].end, body))
                else:
                    start = src.rfind("\n", 0, sig[s].start) + 1
                    while True:
                        prev = src.rfind("\n", 0, max(start - 1, 0)) + 1
                        if start > 0 and src[prev:start].strip().startswith(("///", "#[")):
                            start = prev
                        else:
                            break
                    nl = src.find("\n", sig[bc].end)
                    edits.append((start, len(src) if nl < 0 else nl + 1, ""))
                k = bc + 1
            i = cl
        i += 1
    for s, e, r in sorted(edits, reverse=True):
        src = src[:s] + r + src[e:]
    src = src.replace(
        f"impl {type_name} {{",
        f"#[allow(unused_variables, clippy::unused_self)]\nimpl {type_name} {{",
    )
    path.write_text(src)
    print(f"{path}: {len(edits)} method(s) stubbed or removed")
    for m in manual:
        print("MANUAL", m)


if __name__ == "__main__":
    for f in sys.argv[2:]:
        stub_file(sys.argv[1], Path(f))
