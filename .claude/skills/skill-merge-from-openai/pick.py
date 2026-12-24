#!/usr/bin/env python3
"""Apply one reviewed upstream commit to the working tree, without undoing the stripping.

    python3 .claude/skills/skill-merge-from-openai/pick.py <upstream commit> [--dry-run]

Each file is merged three ways as plain text, so no upstream git object enters this
repository. Files boa-codex deleted, and new files under removed paths, are left out and
listed. Conflicts are left as markers in the file. Nothing is staged, committed or compiled.
"""

import importlib.util
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("upstream_inspect", HERE / "inspect.py")
upstream = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(upstream)
ROOT = upstream.ROOT


blob, merge = upstream.blob, upstream.merge


def main():
    dry = "--dry-run" in sys.argv
    args = [a for a in sys.argv[1:] if a != "--dry-run"]
    if len(args) != 1:
        sys.exit(__doc__)
    commit = upstream.git("rev-parse", "--verify", args[0] + "^{commit}").strip()
    base = (ROOT / "UPSTREAM_BASE").read_text().split()[0]
    kept = upstream.Kept(base)
    print(commit[:10], upstream.git("log", "-1", "--format=%s", commit).strip())
    conflicted = 0
    changed = upstream.git("diff-tree", "-r", "--no-renames", "--name-status", f"{commit}^", commit)
    for line in changed.splitlines():
        status, path = line.split("\t", 1)
        target = ROOT / path
        if kept.kind(path) == "removed":
            print(f"  left out  {path} (removed from boa-codex)")
            continue
        old, new = blob(f"{commit}^", path), blob(commit, path)
        if status == "A":
            if target.exists():
                print(f"  BY HAND   {path} (new upstream, but exists here)")
                conflicted += 1
                continue
            result, count, word = new, 0, "added"
        elif not target.exists():
            # Added upstream after the base by a commit that was not picked.
            print(f"  BY HAND   {path} (not in this tree; needs an earlier upstream commit)")
            conflicted += 1
            continue
        elif status == "D":
            if target.read_bytes() != old:
                print(f"  BY HAND   {path} (deleted upstream, differs here)")
                conflicted += 1
                continue
            result, count, word = None, 0, "deleted"
        elif b"\0" in old or b"\0" in new:
            print(f"  BY HAND   {path} (binary)")
            conflicted += 1
            continue
        else:
            result, count = merge(target.read_bytes(), old, new)
            word = "merged"
            if result == target.read_bytes():
                word = "no change"
        if count:
            word = f"CONFLICT x{count}"
            conflicted += 1
        print(f"  {word:<9} {path}")
        if not dry:
            if result is None:
                target.unlink()
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(result)
    print(f"{conflicted} file(s) need work by hand" + (" (dry run)" if dry else ""))
    sys.exit(1 if conflicted else 0)


if __name__ == "__main__":
    main()
