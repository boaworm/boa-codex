#!/usr/bin/env python3
"""Reclaim disk from a Cargo target dir by dropping superseded build caches.

Cargo never deletes these two things:
  * <profile>/incremental/<crate>-<hash>/  - one dir per unit fingerprint, so every
    feature/profile/dependency change leaves another copy behind. Pure cache: losing
    one costs a recompile of that crate, never correctness.
  * <profile>/deps/                        - stale test/binary links pile up.

Dry-run by default; pass --apply to delete.

Two kinds of cleanup:
  --drop-profile debug   delete a whole profile tree (a release-only workflow
                         never needs target/debug)
  default                superseded incremental dirs + stale deps/ executables

Examples:
  local/prune_target.py                                    # report only
  local/prune_target.py --apply                            # prune
  local/prune_target.py --apply -q --min-interval-minutes 60   # after each build
  local/prune_target.py --apply --drop-profile debug       # also delete target/debug
  local/prune_target.py ../boa-codex-wt/foo/codex-rs/target --apply
"""

from __future__ import annotations

import argparse
import os
import shutil
import sys
import time
from collections import defaultdict

GIB = 1024**3
STAMP = ".prune_target.stamp"
NON_EXECUTABLE_SUFFIXES = (".rlib", ".rmeta", ".d", ".o", ".so", ".a", ".dylib", ".dll", ".c")


def human(nbytes: float) -> str:
    return f"{nbytes / GIB:.2f} GiB"


def dir_size_and_newest(path: str) -> tuple[int, float]:
    total = 0
    newest = 0.0
    for root, _, files in os.walk(path, followlinks=False):
        for name in files:
            item = os.path.join(root, name)
            try:
                st = os.stat(item, follow_symlinks=False)
            except OSError:
                continue
            if not os.path.islink(item):
                total += st.st_size
            newest = max(newest, st.st_mtime)
    return total, newest


def is_target_dir(path: str) -> bool:
    if not os.path.isdir(path):
        return False
    for profile in os.listdir(path):
        if os.path.isdir(os.path.join(path, profile, "deps")) and os.path.isdir(os.path.join(path, profile, ".fingerprint")):
            return True
    return False


def profiles(path: str) -> list[str]:
    return sorted(p for p in os.listdir(path) if os.path.isdir(os.path.join(path, p, "deps")))


def unit_stem(name: str) -> str:
    """`codex_core-1u7axzfqyk2w9` -> `codex_core`."""
    return name.rsplit("-", 1)[0] if "-" in name else name


def collect_incremental(target: str, profile: str) -> list[dict]:
    base = os.path.join(target, profile, "incremental")
    if not os.path.isdir(base):
        return []
    entries = []
    for name in os.listdir(base):
        path = os.path.join(base, name)
        if os.path.islink(path) or not os.path.isdir(path):
            continue
        size, newest = dir_size_and_newest(path)
        entries.append({"path": path, "size": size, "mtime": newest, "stem": unit_stem(name)})
    return entries


def collect_stale_executables(target: str, profile: str, now: float, exe_days: float) -> list[dict]:
    base = os.path.join(target, profile, "deps")
    if not os.path.isdir(base):
        return []
    entries = []
    for name in os.listdir(base):
        if name.endswith(NON_EXECUTABLE_SUFFIXES):
            continue
        path = os.path.join(base, name)
        try:
            st = os.stat(path, follow_symlinks=False)
        except OSError:
            continue
        if os.path.islink(path) or not os.path.isfile(path) or not os.access(path, os.X_OK):
            continue
        if now - st.st_mtime <= exe_days * 86400:
            continue
        entries.append({"path": path, "size": st.st_size, "mtime": st.st_mtime})
    return entries


def pick_incremental_victims(entries: list[dict], keep_per_crate: int, max_bytes: int) -> tuple[list[dict], list[dict]]:
    by_stem: dict[str, list[dict]] = defaultdict(list)
    for entry in entries:
        by_stem[entry["stem"]].append(entry)

    victims: list[dict] = []
    survivors: list[dict] = []
    for group in by_stem.values():
        group.sort(key=lambda e: -e["mtime"])
        survivors.extend(group[:keep_per_crate])
        victims.extend(group[keep_per_crate:])

    total = sum(e["size"] for e in survivors)
    if max_bytes and total > max_bytes:
        survivors.sort(key=lambda e: e["mtime"])
        while survivors and total > max_bytes:
            evicted = survivors.pop(0)
            total -= evicted["size"]
            victims.append(evicted)
    return victims, survivors


def under(path: str, root: str) -> bool:
    return path == root or path.startswith(root + os.sep)


def delete(path: str, root: str, is_dir: bool, args) -> bool:
    real = os.path.realpath(path)
    if not under(real, root):
        print(f"  SKIP (outside target root): {path}", file=sys.stderr)
        return False
    if args.verbose:
        print(f"  rm {'-rf ' if is_dir else ''}{path}")
    if not args.apply:
        return True
    try:
        if is_dir:
            shutil.rmtree(real)
        else:
            os.unlink(real)
    except OSError as exc:
        print(f"  FAILED {path}: {exc}", file=sys.stderr)
        return False
    return True


def prune(target: str, args, now: float) -> tuple[int, int, float]:
    root = os.path.realpath(target)
    reclaimed = 0
    removed = 0
    newest_seen = 0.0

    for profile in profiles(root):
        if profile in args.drop_profiles:
            profile_dir = os.path.join(root, profile)
            size, newest = dir_size_and_newest(profile_dir)
            if now - newest < args.busy_window_secs:
                print(f"[{profile}] busy (newest artifact {now - newest:.0f} s old); leaving the tree alone", file=sys.stderr)
                continue
            if not args.quiet:
                print(f"[{profile}] dropping the whole profile tree: {human(size)}")
            if delete(profile_dir, root, True, args):
                reclaimed += size
                removed += 1
            continue

        entries = collect_incremental(root, profile)
        newest_seen = max([e["mtime"] for e in entries], default=newest_seen)
        victims, survivors = pick_incremental_victims(entries, args.keep_per_crate, int(args.max_incremental_gb * GIB))
        if not args.quiet:
            print(
                f"[{profile}] incremental {len(entries)} dirs / {human(sum(e['size'] for e in entries))}"
                f" -> keep {len(survivors)} / {human(sum(e['size'] for e in survivors))}, drop {len(victims)}"
            )
        for entry in sorted(victims, key=lambda e: -e["size"]):
            if delete(entry["path"], root, True, args):
                reclaimed += entry["size"]
                removed += 1

        stale_exes = collect_stale_executables(root, profile, now, args.exe_days)
        newest_seen = max([e["mtime"] for e in stale_exes], default=newest_seen)
        for entry in sorted(stale_exes, key=lambda e: -e["size"]):
            if delete(entry["path"], root, False, args):
                reclaimed += entry["size"]
                removed += 1
        if stale_exes and not args.quiet:
            print(f"[{profile}] deps: {len(stale_exes)} executables older than {args.exe_days:g} d, {human(sum(e['size'] for e in stale_exes))}")

    return reclaimed, removed, newest_seen


def main() -> int:
    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    default_target = os.path.join(repo_root, "codex-rs", "target")

    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("target", nargs="*", default=[default_target], help="Cargo target dir(s). Default: %(default)s")
    parser.add_argument("--drop-profile", dest="drop_profiles", action="append", default=[], metavar="NAME", help="delete this profile tree outright (repeatable), e.g. debug")
    parser.add_argument("--keep-per-crate", type=int, default=2, help="newest incremental dirs to keep per crate (default 2)")
    parser.add_argument("--max-incremental-gb", type=float, default=12.0, help="evict oldest past this per-profile total, 0 disables (default 12)")
    parser.add_argument("--exe-days", type=float, default=7.0, help="drop deps/ executables untouched this long (default 7)")
    parser.add_argument("--min-interval-minutes", type=float, default=0.0, help="exit early if this dir was pruned within the window")
    parser.add_argument("--busy-window-secs", type=float, default=120.0, help="warn if an artifact was written this recently (build running)")
    parser.add_argument("--apply", action="store_true", help="actually delete (default: report only)")
    parser.add_argument("-v", "--verbose", action="store_true", help="list every deletion")
    parser.add_argument("-q", "--quiet", action="store_true", help="summary line only")
    args = parser.parse_args()

    now = time.time()
    grand_total = 0
    for target in args.target:
        if not is_target_dir(target):
            print(f"refusing: {target} does not look like a Cargo target dir", file=sys.stderr)
            return 2
        stamp = os.path.join(target, STAMP)
        if args.min_interval_minutes > 0 and os.path.exists(stamp):
            age_min = (now - os.stat(stamp).st_mtime) / 60
            if age_min < args.min_interval_minutes:
                if not args.quiet:
                    print(f"skipped {target}: pruned {age_min:.0f} min ago")
                continue

        reclaimed, removed, newest_seen = prune(target, args, now)
        grand_total += reclaimed
        print(
            f"{target}: {'reclaimed' if args.apply else 'reclaimable'} {human(reclaimed)}"
            f" from {removed} entr{'y' if removed == 1 else 'ies'}"
            + ("" if args.apply else "  (dry run; add --apply)")
        )
        if args.apply:
            if now - newest_seen < args.busy_window_secs:
                print(f"note: target dir looks busy (newest artifact {now - newest_seen:.0f} s old)", file=sys.stderr)
            with open(stamp, "w") as handle:
                handle.write(time.strftime("%Y-%m-%dT%H:%M:%S") + "\n")

    if len(args.target) > 1 and not args.quiet:
        print(f"total {'reclaimed' if args.apply else 'reclaimable'}: {human(grand_total)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
