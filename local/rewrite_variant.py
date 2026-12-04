#!/usr/bin/env python3
"""Rewrite code that tests for an enum variant which no longer exists.

Usage: python3 -I local/rewrite_variant.py <Enum>::<Variant> <file.rs> [<file.rs> ...]

The variant can never match, so:
  * `matches!(expr, ...Enum::Variant...)` -> `false`; `!matches!(...)` -> `true`
    (only when the variant is the whole pattern, optionally with a guard; patterns with
    alternatives are reported, not rewritten)
  * `if <cond> { A } else { B }` whose condition chain contains `let <...Enum::Variant...> = e`
    -> `{ B }`; with `else if ...` -> `if ...`; without else -> `{}`
Everything else naming the variant (let-else, tuple patterns, constructors) is reported.
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from strip_windows import lex, matching  # noqa: E402


def names_variant(sig, a, b, enum, variant):
    """Whether tokens a..b (inclusive) contain `Enum::Variant`."""
    for i in range(a, b - 2):
        if sig[i].text == enum and sig[i + 1].text == ":" and sig[i + 2].text == ":" and sig[i + 3].text == variant:
            return True
    return False


def rewrite(path: Path, enum: str, variant: str) -> None:
    src = path.read_text()
    changed = 0
    while True:
        sig = [t for t in lex(src) if t.kind not in ("ws", "comment")]
        edit = None
        for i, t in enumerate(sig):
            # matches!(...)
            if t.text == "matches" and i + 2 < len(sig) and sig[i + 1].text == "!" and sig[i + 2].text == "(":
                close = matching(sig, i + 2)
                if not names_variant(sig, i + 2, close, enum, variant):
                    continue
                inner = src[sig[i + 2].end:sig[close].start]
                if "|" in inner.split(",", 1)[-1].split(" if ")[0]:
                    print(f"MANUAL {path}: matches! with alternatives: {' '.join(inner.split())[:100]}")
                    continue
                neg = i > 0 and sig[i - 1].text == "!"
                start = sig[i - 1].start if neg else t.start
                edit = (start, sig[close].end, "true" if neg else "false")
                break
            # if-let chains
            # the variant must be in THIS let's own pattern (tokens up to its `=`)
            if t.text == "let":
                q, pat_end = i + 1, None
                while q < len(sig):
                    if sig[q].text in "([{":
                        q = matching(sig, q) + 1
                        continue
                    if sig[q].text == "=" and sig[q + 1].text not in ("=", ">"):
                        pat_end = q
                        break
                    if sig[q].text in (";",):
                        break
                    q += 1
                if pat_end is None or not names_variant(sig, i, pat_end, enum, variant):
                    continue
                # find the enclosing `if` of this condition chain
                j, depth = i - 1, 0
                while j >= 0:
                    x = sig[j].text
                    if x in ")]}":
                        depth += 1
                    elif x in "([{":
                        if depth == 0:
                            break
                        depth -= 1
                    elif depth == 0 and (x == "if" or x in (";",)):
                        break
                    j -= 1
                if j < 0 or sig[j].text != "if":
                    print(f"MANUAL {path}:{src.count(chr(10), 0, t.start) + 1}: `let ... {variant}` not in an if-condition")
                    continue
                # body brace: the first `{` at depth 0 that is not inside a `let` pattern
                k, in_pattern = j + 1, False
                while True:
                    x = sig[k].text
                    if x == "let":
                        in_pattern = True
                    elif in_pattern and x == "=" and sig[k + 1].text not in ("=", ">"):
                        in_pattern = False
                    elif x == "{" and not in_pattern:
                        break
                    if x in "([{":
                        k = matching(sig, k) + 1
                        continue
                    k += 1
                body_close = matching(sig, k)
                end = sig[body_close].end
                repl = "{}"
                if body_close + 1 < len(sig) and sig[body_close + 1].text == "else":
                    nxt = body_close + 2
                    if sig[nxt].text == "{":
                        else_close = matching(sig, nxt)
                        repl = src[sig[nxt].start:sig[else_close].end]
                        end = sig[else_close].end
                    else:  # else if ...
                        repl = ""
                        end = sig[body_close + 1].end  # drop `{body} else`, keep `if ...`
                edit = (sig[j].start, end, repl)
                break
        if edit is None:
            break
        s, e, r = edit
        src = src[:s] + r + src[e:]
        changed += 1
    path.write_text(src)
    print(f"{path}: {changed} rewrite(s)")
    remaining = [n + 1 for n, line in enumerate(src.split("\n")) if f"{enum}::{variant}" in line]
    if remaining:
        print(f"MANUAL {path}: still names {enum}::{variant} on lines {remaining}")


if __name__ == "__main__":
    enum, variant = sys.argv[1].rsplit("::", 1)
    for f in sys.argv[2:]:
        rewrite(Path(f), enum, variant)
