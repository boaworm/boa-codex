#!/usr/bin/env python3
"""List (and optionally remove) dependencies a crate's Cargo.toml declares but its sources
never mention.

Usage: python3 -I local/unused_deps.py <crate dir> [--remove]
A dependency counts as used if its crate name (with `-` -> `_`, honouring `package =`
renames) appears as a word anywhere under src/, build.rs, tests/, benches/ or examples/.
Only `[dependencies]` and `[dev-dependencies]` (including target-specific ones) are checked.
`--remove` deletes the declaration, including multi-line `{ ... }` tables. Verify with a
cargo check afterwards: macro-only or feature-only uses can be false positives.
"""
import re
import sys
import tomllib
from pathlib import Path

crate = Path(sys.argv[1])
remove = "--remove" in sys.argv
manifest = crate / "Cargo.toml"
toml = tomllib.loads(manifest.read_text())
sources = "\n".join(
    p.read_text(errors="replace")
    for sub in ("src", "tests", "benches", "examples")
    for p in (crate / sub).rglob("*.rs")
) + ((crate / "build.rs").read_text() if (crate / "build.rs").exists() else "")

sections = [("dependencies", toml.get("dependencies", {})), ("dev-dependencies", toml.get("dev-dependencies", {}))]
for cfg, tgt in toml.get("target", {}).items():
    for kind in ("dependencies", "dev-dependencies"):
        sections.append((f"target.{cfg}.{kind}", tgt.get(kind, {})))

unused = []
for section, deps in sections:
    for key, spec in deps.items():
        names = {key.replace("-", "_")}
        if isinstance(spec, dict) and "package" in spec:
            names.add(spec["package"].replace("-", "_"))
        if not any(re.search(r"\b" + re.escape(n) + r"\b", sources) for n in names):
            unused.append((section, key))
for section, key in unused:
    print(f"{crate}: [{section}] {key} UNUSED")

if remove and unused:
    text = manifest.read_text()
    for _, key in unused:
        m = re.search(r"^" + re.escape(key) + r"\s*=\s*", text, flags=re.M)
        if not m:
            print(f"MANUAL could not find `{key}` in {manifest}")
            continue
        end = m.end()
        if text[end] == "{":
            depth, i = 0, end
            while True:
                if text[i] == "{":
                    depth += 1
                elif text[i] == "}":
                    depth -= 1
                    if depth == 0:
                        break
                i += 1
            end = text.index("\n", i) + 1
        else:
            end = text.index("\n", end) + 1
        text = text[: m.start()] + text[end:]
    manifest.write_text(text)
    print(f"removed {len(unused)} declaration(s) from {manifest}")
