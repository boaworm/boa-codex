#!/usr/bin/env python3
"""Strip Windows-only code from the codex-rs workspace (local patch tool).

Re-runnable and idempotent: run it on a fresh upstream checkout and it removes the
Windows code again, so upstream updates do not mean rebasing thousands of hand edits.

What it does, for every .rs file under codex-rs/:
  * Partially evaluates cfg predicates with "Windows is false". Atoms that can only be
    true on Windows (windows, target_os/target_family = "windows", target_env = "msvc" /
    "gnullvm") evaluate to false; every other atom is left alone.
      - #[cfg(P)]        P false -> delete the attribute AND the item it guards
                         P true  -> delete the attribute, keep the item
                         else    -> rewrite P in simplified form
      - #![cfg(P)]       P false -> delete the whole file (and the `mod` that loads it)
      - #[cfg_attr(P,a)] P false -> delete; P true -> #[a]; else -> simplified P
      - cfg!(P)          P false -> false; P true -> true; else -> cfg!(simplified P)
  * Deleting `mod x;` also deletes the file(s) it loads, recursively.
For every Cargo.toml: [target.'cfg(P)'...] sections with P false are deleted.
Also deletes Windows script files (*.ps1, *.psm1, *.bat, *.cmd).

Usage: python3 -I local/strip_windows.py <codex-rs dir> [--dry-run]
"""

from __future__ import annotations

import re
import sys
from dataclasses import dataclass
from pathlib import Path

# ----------------------------------------------------------------------------- lexer


@dataclass
class Tok:
    kind: str  # ws comment str char life ident num punct
    text: str
    start: int
    end: int


IDENT_START = re.compile(r"[A-Za-z_\u0080-\U0010ffff]")
IDENT_CONT = re.compile(r"[A-Za-z0-9_\u0080-\U0010ffff]")


def lex(src: str) -> list[Tok]:
    toks: list[Tok] = []
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        s = i
        if c.isspace():
            while i < n and src[i].isspace():
                i += 1
            toks.append(Tok("ws", src[s:i], s, i))
            continue
        if src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j
            toks.append(Tok("comment", src[s:i], s, i))
            continue
        if src.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if src.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif src.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            toks.append(Tok("comment", src[s:i], s, i))
            continue
        # raw strings: r"..", r#".."#, br#"..."#, cr"..."
        m = re.compile(r'(?:b|c)?r(#*)"').match(src, i)
        if m:
            close = '"' + m.group(1)
            j = src.find(close, m.end())
            i = n if j < 0 else j + len(close)
            toks.append(Tok("str", src[s:i], s, i))
            continue
        m = re.compile(r'(?:b|c)?"').match(src, i)
        if m:
            i = m.end()
            while i < n and src[i] != '"':
                i += 2 if src[i] == "\\" else 1
            i += 1
            toks.append(Tok("str", src[s:i], s, i))
            continue
        if c == "b" and src.startswith("b'", i):
            i += 2
            while i < n and src[i] != "'":
                i += 2 if src[i] == "\\" else 1
            i += 1
            toks.append(Tok("char", src[s:i], s, i))
            continue
        if c == "'":
            if i + 1 < n and src[i + 1] == "\\":
                i += 1  # now at the backslash; the loop consumes the escape pair
                while i < n and src[i] != "'":
                    i += 2 if src[i] == "\\" else 1
                i += 1
                toks.append(Tok("char", src[s:i], s, i))
                continue
            if i + 2 < n and src[i + 2] == "'":
                i += 3
                toks.append(Tok("char", src[s:i], s, i))
                continue
            i += 1
            while i < n and IDENT_CONT.match(src[i]):
                i += 1
            toks.append(Tok("life", src[s:i], s, i))
            continue
        if src.startswith("r#", i) and i + 2 < n and IDENT_START.match(src[i + 2]):
            i += 2
            while i < n and IDENT_CONT.match(src[i]):
                i += 1
            toks.append(Tok("ident", src[s:i], s, i))
            continue
        if IDENT_START.match(c):
            while i < n and IDENT_CONT.match(src[i]):
                i += 1
            toks.append(Tok("ident", src[s:i], s, i))
            continue
        if c.isdigit():
            while i < n and (src[i].isalnum() or src[i] == "_"):
                i += 1
            if i + 1 < n and src[i] == "." and src[i + 1].isdigit():
                i += 1
                while i < n and (src[i].isalnum() or src[i] == "_"):
                    i += 1
            toks.append(Tok("num", src[s:i], s, i))
            continue
        toks.append(Tok("punct", c, s, i + 1))
        i += 1
    return toks


# ----------------------------------------------------------------------- cfg predicates

FALSE_ATOMS = {
    "windows",
    'target_os = "windows"',
    'target_family = "windows"',
    'target_env = "msvc"',
    'target_env = "gnullvm"',
}


def parse_pred(sig: list[Tok], i: int):
    """Parse a cfg predicate starting at sig[i]. Returns (node, next_index)."""
    t = sig[i]
    if t.kind != "ident":
        raise ValueError(f"unexpected token {t.text!r} in cfg predicate")
    name = t.text
    if i + 1 < len(sig) and sig[i + 1].text == "(" and name in ("all", "any", "not"):
        j = i + 2
        kids = []
        while sig[j].text != ")":
            kid, j = parse_pred(sig, j)
            kids.append(kid)
            if sig[j].text == ",":
                j += 1
        return (name, kids), j + 1
    if i + 2 < len(sig) and sig[i + 1].text == "=" and sig[i + 2].kind == "str":
        return ("atom", f"{name} = {sig[i + 2].text}"), i + 3
    return ("atom", name), i + 1


def has_false_atom(node) -> bool:
    if node[0] == "atom":
        return node[1] in FALSE_ATOMS
    return any(has_false_atom(k) for k in node[1])


def simplify(node):
    """Returns True, False, or a simplified node."""
    kind = node[0]
    if kind == "atom":
        return False if node[1] in FALSE_ATOMS else node
    if kind == "not":
        v = simplify(node[1][0])
        if v is True:
            return False
        if v is False:
            return True
        return ("not", [v])
    kids = [simplify(k) for k in node[1]]
    if kind == "all":
        if any(k is False for k in kids):
            return False
        kids = [k for k in kids if k is not True]
        if not kids:
            return True
    else:  # any
        if any(k is True for k in kids):
            return True
        kids = [k for k in kids if k is not False]
        if not kids:
            return False
    return kids[0] if len(kids) == 1 else (kind, kids)


def show(node) -> str:
    if node[0] == "atom":
        return node[1]
    return f"{node[0]}({', '.join(show(k) for k in node[1])})"


# --------------------------------------------------------------------------- items


def matching(sig: list[Tok], i: int) -> int:
    """Index of the bracket closing sig[i]."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack = [pairs[sig[i].text]]
    j = i + 1
    while stack:
        t = sig[j].text
        if sig[j].kind == "punct":
            if t in pairs:
                stack.append(pairs[t])
            elif t in ")]}":
                stack.pop()
        j += 1
    return j - 1


ITEM_KWS = {"fn", "impl", "mod", "struct", "enum", "trait", "union", "macro_rules", "extern"}
SEMI_KWS = {"use", "static", "type", "let"}
QUALIFIERS = {"pub", "async", "unsafe", "default", "crate"}
CONTINUE_AFTER_BLOCK = set(".?+-*/%&|^<>=") | {"else", "as"}


def skip_attrs(sig: list[Tok], i: int) -> int:
    while i < len(sig) and sig[i].text == "#" and i + 1 < len(sig) and sig[i + 1].text == "[":
        i = matching(sig, i + 1) + 1
    return i


AUDIT: list[int] = []  # sig indices of items whose end needed the ambiguous continuation


def item_end(sig: list[Tok], i: int) -> int:
    """Given sig[i] = first token of an item/statement/field/arm, return the index of
    its last token (inclusive)."""
    j = i
    # skip visibility and qualifiers
    while j < len(sig):
        t = sig[j].text
        if t == "pub" and j + 1 < len(sig) and sig[j + 1].text == "(":
            j = matching(sig, j + 1) + 1
        elif t in QUALIFIERS:
            j += 1
        else:
            break
    head = sig[j].text
    if head == "const":
        nxt = sig[j + 1].text
        head = "fn" if nxt in ("fn", "unsafe", "async", "extern") else "use"  # const item: ends at ;
    kind = "item" if head in ITEM_KWS else "semi" if head in SEMI_KWS else "expr"
    # macro invocation, possibly through a path: `name!`, `tokio::select!`, `::a::b!`
    m = j
    while m + 2 < len(sig) and sig[m].text == ":" and sig[m + 1].text == ":":
        m += 2
    while m + 3 < len(sig) and sig[m].kind == "ident" and sig[m + 1].text == ":" and sig[m + 2].text == ":":
        m += 3
    is_macro = sig[m].kind == "ident" and m + 1 < len(sig) and sig[m + 1].text == "!"
    block_stmt = head in ("if", "for", "while", "loop", "match", "unsafe", "{") or is_macro
    saw_arrow = False
    # `name: Type<A, B>,` (struct field / fn parameter): commas inside generics
    # must not end the item, so track angle brackets in type position.
    typed_field = (
        kind == "expr"
        and sig[j].kind == "ident"
        and j + 2 < len(sig)
        and sig[j + 1].text == ":"
        and sig[j + 2].text != ":"
    )
    angle = 0
    k = i
    while k < len(sig):
        t = sig[k]
        if typed_field and t.kind == "punct":
            if t.text == "<":
                angle += 1
            elif t.text == ">" and angle and sig[k - 1].text not in ("-", "="):
                angle -= 1
            elif t.text == "=" and angle == 0:
                typed_field = False  # default value: expression context from here on
            if angle:
                if t.text in "([{":
                    k = matching(sig, k) + 1
                    continue
                k += 1
                continue
        if t.kind == "punct" and t.text in "([{":
            close = matching(sig, k)
            if t.text == "{":
                nxt = sig[close + 1].text if close + 1 < len(sig) else ""
                if kind == "item":
                    return close + 1 if nxt == ";" else close
                if kind == "expr":
                    if nxt == ",":
                        return close + 1
                    if nxt == ";":
                        return close + 1
                    if block_stmt:
                        # a block-like statement (`{..}`, if/match/for/while/loop/unsafe, m!{..})
                        # ends at its closing brace; only `else` continues it. A following
                        # `*x` / `-x` / `&x` is a NEW statement, not a binary operator.
                        if nxt == "else":
                            k = close + 1
                            continue
                        return close
                    if nxt in CONTINUE_AFTER_BLOCK:
                        k = close + 1
                        continue
                    if block_stmt or saw_arrow or nxt in ("}", ")", "]") or nxt == "":
                        return close
                    # Continuing past a closed block into what may be a new statement is
                    # ambiguous: record it so the run reports it for manual review.
                    AUDIT.append(i)
            k = close + 1
            continue
        if t.kind == "punct" and t.text in ")]}":
            return k - 1  # closes the enclosing scope
        if t.kind == "punct" and t.text == ";":
            return k
        if t.kind == "punct" and t.text == "," and kind == "expr":
            return k
        if t.kind == "punct" and t.text == "=" and k + 1 < len(sig) and sig[k + 1].text == ">":
            saw_arrow = True
        k += 1
    raise ValueError("item runs to end of file")


# -------------------------------------------------------------------------- files


def mod_rs_like(path: Path, crate_dir: Path) -> bool:
    if path.name in ("lib.rs", "main.rs", "mod.rs", "build.rs"):
        return True
    rel = path.relative_to(crate_dir).parts
    # crate roots: tests/x.rs, benches/x.rs, examples/x.rs, src/bin/x.rs
    return (len(rel) == 2 and rel[0] in ("tests", "benches", "examples")) or (
        len(rel) == 3 and rel[:2] == ("src", "bin")
    )


def crate_dir_of(path: Path) -> Path:
    for p in path.parents:
        if (p / "Cargo.toml").exists():
            return p
    return path.parent


def resolve_mod(path: Path, name: str, path_attr: str | None) -> list[Path]:
    if path_attr is not None:
        return [path.parent / path_attr]
    crate_dir = crate_dir_of(path)
    base = path.parent if mod_rs_like(path, crate_dir) else path.parent / path.stem
    name = name.removeprefix("r#")
    return [base / f"{name}.rs", base / name / "mod.rs"]


def mod_decls(path: Path) -> list[tuple[str, str | None]]:
    """All `mod name;` declarations in a file (with #[path] if any)."""
    sig = [t for t in lex(path.read_text()) if t.kind not in ("ws", "comment")]
    out = []
    for k, t in enumerate(sig):
        if t.text == "mod" and k + 2 < len(sig) and sig[k + 1].kind == "ident" and sig[k + 2].text == ";":
            out.append((sig[k + 1].text, path_attr_before(sig, k)))
    return out


def path_attr_before(sig: list[Tok], k: int) -> str | None:
    # walk back over visibility to attributes
    j = k - 1
    while j >= 0 and sig[j].text in ("pub", ")", "crate", "super", "in", "(", "self"):
        j -= 1
    while j >= 0 and sig[j].text == "]":
        # find the '[' opening this attribute
        depth, m = 0, j
        while m >= 0:
            if sig[m].text == "]":
                depth += 1
            elif sig[m].text == "[":
                depth -= 1
                if depth == 0:
                    break
            m -= 1
        if m >= 1 and sig[m - 1].text == "#" and sig[m + 1].text == "path" and sig[m + 2].text == "=":
            return eval_str(sig[m + 3].text)
        j = m - 2
    return None


def eval_str(lit: str) -> str:
    if lit.startswith("r"):
        return lit.lstrip("r").strip("#")[1:-1]
    return lit[1:-1].encode().decode("unicode_escape")


class Stripper:
    def __init__(self, root: Path, dry: bool):
        self.root = root
        self.dry = dry
        self.delete_files: set[Path] = set()
        self.warnings: list[str] = []
        self.stats = {"items": 0, "attrs_dropped": 0, "attrs_rewritten": 0, "cfg_macro": 0,
                      "cfg_attr": 0, "files": 0, "toml_sections": 0}

    # -- pass 1: files whose inner #![cfg] is false
    def inner_false(self, path: Path) -> bool:
        sig = [t for t in lex(path.read_text()) if t.kind not in ("ws", "comment")]
        k = 0
        while k + 2 < len(sig) and sig[k].text == "#" and sig[k + 1].text == "!" and sig[k + 2].text == "[":
            close = matching(sig, k + 2)
            if sig[k + 3].text == "cfg" and sig[k + 4].text == "(":
                node, _ = parse_pred(sig, k + 5)
                if has_false_atom(node) and simplify(node) is False:
                    return True
            k = close + 1
        return False

    def mark_file_deleted(self, path: Path):
        path = path.resolve()
        if path in self.delete_files or not path.exists():
            return
        self.delete_files.add(path)
        for name, pa in mod_decls(path):
            for cand in resolve_mod(path, name, pa):
                if cand.exists():
                    self.mark_file_deleted(cand)
                    break

    def run(self):
        rs_files = sorted(p for p in self.root.rglob("*.rs") if "target" not in p.parts)
        for p in rs_files:
            if self.inner_false(p):
                self.mark_file_deleted(p)
        # iterate to a fixed point: deleting items can delete more files
        changed = True
        while changed:
            before = len(self.delete_files)
            for p in rs_files:
                if p.resolve() not in self.delete_files:
                    self.process_file(p, write=False)
            changed = len(self.delete_files) != before
        for p in rs_files:
            if p.resolve() not in self.delete_files:
                self.process_file(p, write=True)
        for p in sorted(self.delete_files):
            self.stats["files"] += 1
            if not self.dry:
                p.unlink()
        # files still embedded by surviving code (include_str!/include_bytes!) must stay
        embedded = set()
        inc = re.compile(r'include_(?:str|bytes)!\(\s*"((?:[^"\\]|\\.)*)"\s*\)')
        for p in rs_files:
            if p.resolve() in self.delete_files or not p.exists():
                continue
            for m in inc.finditer(p.read_text()):
                embedded.add((p.parent / eval_str(f'"{m.group(1)}"')).resolve())
        for pat in ("*.ps1", "*.psm1", "*.bat", "*.cmd"):
            for p in self.root.rglob(pat):
                if p.resolve() in embedded:
                    continue
                self.stats["files"] += 1
                if not self.dry:
                    p.unlink()
        for p in sorted(self.root.rglob("Cargo.toml")):
            if "target" not in p.parts:
                self.process_toml(p)
        # remove now-empty directories
        if not self.dry:
            for d in sorted((d for d in self.root.rglob("*") if d.is_dir()), key=lambda d: -len(d.parts)):
                if "target" not in d.parts and not any(d.iterdir()):
                    d.rmdir()

    def process_file(self, path: Path, write: bool):
        src = path.read_text()
        if "windows" not in src and "msvc" not in src and "gnullvm" not in src and "mod " not in src:
            return
        toks = lex(src)
        sig = [t for t in toks if t.kind not in ("ws", "comment")]
        edits: list[tuple[int, int, str]] = []
        covered_until = -1  # char offset; skip anything inside a deleted range
        k = 0
        local_stats = dict.fromkeys(self.stats, 0)
        while k < len(sig):
            t = sig[k]
            if t.start < covered_until:
                k += 1
                continue
            # attributes
            if t.text == "#" and k + 1 < len(sig) and sig[k + 1].text in ("[", "!"):
                inner = sig[k + 1].text == "!"
                lb = k + 2 if inner else k + 1
                if lb >= len(sig) or sig[lb].text != "[":
                    k += 1
                    continue
                rb = matching(sig, lb)
                name = sig[lb + 1].text
                if name in ("cfg", "cfg_attr") and sig[lb + 2].text == "(":
                    try:
                        node, after = parse_pred(sig, lb + 3)
                    except (ValueError, IndexError) as e:
                        self.warnings.append(f"{path}: unparsed cfg at offset {t.start}: {e}")
                        k = rb + 1
                        continue
                    if has_false_atom(node):
                        v = simplify(node)
                        attr_s, attr_e = t.start, sig[rb].end
                        if name == "cfg":
                            if v is False and not inner:
                                s_idx = skip_attrs(sig, rb + 1)
                                try:
                                    AUDIT.clear()
                                    e_idx = item_end(sig, s_idx)
                                    if AUDIT and write:
                                        self.warnings.append(
                                            f"{path}:{line_of(src, t.start)}: deleted item continued past a "
                                            f"closing brace (ends line {line_of(src, sig[e_idx].end)}); review it")
                                except (ValueError, IndexError) as e:
                                    self.warnings.append(f"{path}:{line_of(src, t.start)}: {e}")
                                    k = rb + 1
                                    continue
                                start = self.attached_start(src, toks, t.start)
                                self.maybe_delete_mod(path, sig, s_idx, e_idx)
                                edits.append((start, sig[e_idx].end, ""))
                                covered_until = sig[e_idx].end
                                local_stats["items"] += 1
                                k = e_idx + 1
                                continue
                            if v is True:
                                edits.append((attr_s, attr_e, ""))
                                local_stats["attrs_dropped"] += 1
                            elif v is not False:
                                bang = "!" if inner else ""
                                edits.append((attr_s, attr_e, f"#{bang}[cfg({show(v)})]"))
                                local_stats["attrs_rewritten"] += 1
                        else:  # cfg_attr(P, attrs...)
                            rest = src[sig[after].end: sig[rb - 1].start].strip()  # after the comma
                            bang = "!" if inner else ""
                            if v is False:
                                edits.append((attr_s, attr_e, ""))
                                # #[cfg_attr(windows, path = "x.rs")] selects a Windows-only file
                                pm = re.fullmatch(r'path\s*=\s*("(?:[^"\\]|\\.)*")', rest)
                                if pm:
                                    self.mark_file_deleted(path.parent / eval_str(pm.group(1)))
                            elif v is True:
                                parts = split_top_commas(rest)
                                indent = line_indent(src, attr_s)
                                edits.append((attr_s, attr_e, ("\n" + indent).join(f"#{bang}[{p}]" for p in parts)))
                            else:
                                edits.append((attr_s, attr_e, f"#{bang}[cfg_attr({show(v)}, {rest})]"))
                            local_stats["cfg_attr"] += 1
                k = rb + 1
                continue
            # cfg!(...)
            if t.text == "cfg" and k + 2 < len(sig) and sig[k + 1].text == "!" and sig[k + 2].text == "(":
                close = matching(sig, k + 2)
                try:
                    node, _ = parse_pred(sig, k + 3)
                except (ValueError, IndexError):
                    k = close + 1
                    continue
                if has_false_atom(node):
                    v = simplify(node)
                    rep = "false" if v is False else "true" if v is True else f"cfg!({show(v)})"
                    edits.append((t.start, sig[close].end, rep))
                    local_stats["cfg_macro"] += 1
                k = close + 1
                continue
            # `mod x;` whose file is deleted (inner #![cfg] false)
            if t.text == "mod" and k + 2 < len(sig) and sig[k + 1].kind == "ident" and sig[k + 2].text == ";":
                pa = path_attr_before(sig, k)
                cands = resolve_mod(path, sig[k + 1].text, pa)
                target = next((c for c in cands if c.exists()), None)
                if target is not None and target.resolve() in self.delete_files:
                    # find the start of this item (visibility + attributes)
                    s = k
                    while s > 0 and sig[s - 1].text in ("pub", ")", "crate", "super", "(", "in", "self"):
                        s -= 1
                    start = self.attached_start(src, toks, sig[s].start)
                    edits.append((start, sig[k + 2].end, ""))
                    local_stats["items"] += 1
                k += 3
                continue
            k += 1
        if not write:
            return
        if not edits:
            return
        for key, v in local_stats.items():
            self.stats[key] += v
        out = apply_edits(src, edits)
        if not self.dry:
            path.write_text(out)

    def maybe_delete_mod(self, path: Path, sig, s_idx: int, e_idx: int):
        j = s_idx
        while sig[j].text in ("pub", "crate", "super", "(", ")", "in", "self"):
            j += 1
        if sig[j].text == "mod" and sig[j + 1].kind == "ident" and sig[j + 2].text == ";":
            pa = path_attr_before(sig, j)
            for cand in resolve_mod(path, sig[j + 1].text, pa):
                if cand.exists():
                    self.mark_file_deleted(cand)
                    return
            self.warnings.append(f"{path}: mod {sig[j + 1].text}: file not found")

    def attached_start(self, src: str, toks: list[Tok], pos: int) -> int:
        """Extend a deletion start backwards over attributes and comment lines that are
        directly attached (no blank line in between) to the item."""
        idx = next(i for i, t in enumerate(toks) if t.start == pos)
        start = pos
        i = idx - 1
        while i >= 0:
            t = toks[i]
            if t.kind == "ws":
                if t.text.count("\n") > 1:
                    break
                i -= 1
                continue
            if t.kind == "comment" and t.text.startswith("//"):
                # only whole-line comments
                line_start = src.rfind("\n", 0, t.start) + 1
                if src[line_start:t.start].strip():
                    break
                start = t.start
                i -= 1
                continue
            if t.kind == "punct" and t.text == "]":
                # an attribute? find '#[' start
                depth, m = 0, i
                while m >= 0:
                    if toks[m].text == "]":
                        depth += 1
                    elif toks[m].text == "[":
                        depth -= 1
                        if depth == 0:
                            break
                    m -= 1
                if m >= 1 and toks[m - 1].text == "#":
                    start = toks[m - 1].start
                    i = m - 2
                    continue
                if m >= 2 and toks[m - 1].text == "!" and toks[m - 2].text == "#":
                    break  # inner attribute of the enclosing scope
            break
        return start

    def process_toml(self, path: Path):
        lines = path.read_text().splitlines(keepends=True)
        out, skipping, changed, skipped = [], False, False, []
        hdr = re.compile(r"""^\s*\[target\.'cfg\((.*)\)'(.*)\]\s*$""")
        for line in lines:
            if skipping and not line.lstrip().startswith("["):
                skipped.append(line)
                continue
            if line.lstrip().startswith("["):
                if skipping:
                    # comment lines directly above this header belong to it, not to the
                    # section being removed
                    keep = []
                    while skipped and skipped[-1].lstrip().startswith("#"):
                        keep.insert(0, skipped.pop())
                    out.extend(keep)
                    skipped = []
                skipping = False
                m = hdr.match(line)
                if m:
                    sig = [t for t in lex(m.group(1)) if t.kind not in ("ws", "comment")]
                    node, _ = parse_pred(sig, 0)
                    if has_false_atom(node):
                        v = simplify(node)
                        changed = True
                        self.stats["toml_sections"] += 1
                        if v is False:
                            skipping = True
                            continue
                        if v is True:
                            line = f"[{m.group(2).lstrip('.')}]\n"
                        else:
                            line = f"[target.'cfg({show(v)})'{m.group(2)}]\n"
            if not skipping:
                out.append(line)
        if changed and not self.dry:
            text = re.sub(r"\n{3,}", "\n\n", "".join(out))
            path.write_text(text)


def split_top_commas(s: str) -> list[str]:
    parts, depth, cur = [], 0, ""
    for ch in s:
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur.strip())
    return parts


def line_indent(src: str, pos: int) -> str:
    ls = src.rfind("\n", 0, pos) + 1
    return re.match(r"[ \t]*", src[ls:]).group(0)


def line_of(src: str, pos: int) -> int:
    return src.count("\n", 0, pos) + 1


def apply_edits(src: str, edits: list[tuple[int, int, str]]) -> str:
    edits.sort()
    out, pos = [], 0
    for s, e, rep in edits:
        if s < pos:
            continue  # nested in an earlier deletion
        if rep == "":
            # widen to whole lines when the deletion covers them
            ls = src.rfind("\n", 0, s) + 1
            le = src.find("\n", e)
            le = len(src) if le < 0 else le
            tail = src[e:le]
            if not src[ls:s].strip() and (not tail.strip() or tail.strip().startswith("//")):
                s, e = ls, min(le + 1, len(src))
                # keep blank-line structure tidy (what rustfmt would do):
                prev_ls = src.rfind("\n", 0, max(s - 1, 0)) + 1
                prev_line = src[prev_ls:s].strip() if s > 0 else ""
                nxt_le = src.find("\n", e)
                nxt_line = src[e: len(src) if nxt_le < 0 else nxt_le].strip()
                if nxt_line == "" and e < len(src) and (prev_line == "" or prev_line.endswith("{")):
                    e = len(src) if nxt_le < 0 else nxt_le + 1  # drop the duplicate blank line
                elif prev_line == "" and s > 0 and nxt_line.startswith(("}", ")", "]")):
                    s = prev_ls  # no blank line before a closing bracket
        out.append(src[pos:s])
        out.append(rep)
        pos = e
    out.append(src[pos:])
    return "".join(out)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    dry = "--dry-run" in sys.argv
    if len(args) != 1:
        print(__doc__)
        sys.exit(2)
    root = Path(args[0]).resolve()
    s = Stripper(root, dry)
    s.run()
    print(("DRY RUN " if dry else "") + "strip_windows:", s.stats)
    for w in s.warnings:
        print("WARNING:", w)


if __name__ == "__main__":
    main()
