# Taking changes from upstream openai/codex

Status: **we pick patches; whole releases are not merged** (since 2026-12-24). The steps are
in `.claude/skills/skill-merge-from-openai/SKILL.md`. What was reviewed and applied is
recorded per upstream commit in `docs/upstream-reviews/`. The rest of this file is the
earlier plan for whole releases, kept for its measurements (2026-12-08) and reasons.

Why: measured 2026-12-24, merging 0.180.0 whole means 765 files with content conflicts and
736 changed files that we deleted. A trial merge to 0.174.0 also brought Statsig calls back
into three files we have without any conflict, so conflicts do not protect the stripping.
`check_stripped.py` does that check, with `UPSTREAM_REMOVED.txt` (paths) and
`UPSTREAM_BANNED.txt` (terms). The price of picking: some patches need earlier ones, and
the distance to upstream grows.

## Where we stand

- Base: upstream `rust-v0.173.0` (commit `fcff6f63`, 2026-12-01). This repository has no
  upstream history, so `git merge` has no common ancestor to work from.
- Patches picked up to: `rust-v0.180.0` (`cc8ab2ea`, 2026-12-23), in v41. The next inspection
  starts there (`UPSTREAM_PICKED`). Items nobody reviewed are in the v180 inspection file.
- Figures below are from 2026-12-08, when `rust-v0.174.0` was the newest release.
- Us against the base: 3535 files differ (2318 deleted, 1186 modified, 38 added).
- Upstream, 0.173.0 to 0.174.0: 484 commits, 2282 files, +103962 / -37889 lines.

A trial three-way merge of v20 with 0.174.0 (`git merge-tree`, nothing written to the
working tree) gives:

| Conflict | Files | Work |
|---|---|---|
| Upstream changed a file we deleted (modify/delete, rename/delete) | 270 | mechanical: stays deleted |
| Both changed the same lines (content) | 206 | by hand |

A clean merge of a file does not mean it compiles: upstream code can use things we removed,
and can bring back things we removed under new names. 229 files are new upstream.

## Earlier plan: three-way merge per release, squashed

One upstream release at a time, never skipping, in a local scratch repository:

1. Fetch the old and new release tags, and `main`, into `tmp/upstream.git`.
2. `git merge-tree --write-tree --merge-base=<old tag> main <new tag>`.
3. Check the result out on a branch `merge/rust-vX.Y.Z`.
4. Resolve, in this order:
   1. modify/delete: delete.
   2. New upstream files in areas we removed (see "Keep list"): delete.
   3. Content conflicts, crate by crate, leaf crates first, `core` and `tui` last.
5. Review (the inspection file, below). Nothing is compiled before this.
6. Build, test, run the checks (below).
7. Land on `main` as **one** commit: raise `BOA_BUILD_NUMBER`, record the new base in
   `UPSTREAM_BASE` (tag and commit).

Why squashed, with the base kept in a file: making upstream commits ancestors of `main`
would push upstream's objects to GitHub, including the credential-shaped test fixtures that
set off secret scanning, and `.github/` workflows. The three-way merge only needs the two
tags, which can be fetched again at any time.

### Alternatives

- **Cherry-pick everything:** 484 commits for one release, many touching removed code. Not
  worth it for staying current.
- **Cherry-pick a few:** right for a single urgent fix between merges. `git cherry-pick -n`
  in the scratch repository, same review, one commit naming the upstream commit. The next
  full merge then sees the change on both sides, which usually merges cleanly.
- **Re-apply our changes on top of the new upstream:** means redoing 2318 deletions and
  the sandbox work every time. No.
- **Stop following upstream:** a real option. Local endpoints need little of what upstream
  adds. Decide per release from the changelog whether the merge is worth its cost.

## How much there is to inspect (0.173.0 to 0.174.0)

| Part | Files | Added lines |
|---|---|---|
| In code we removed: ignore | 291 | 9591 |
| Tests and snapshots | 883 | 45378 |
| Generated files, lock files, docs | 52 | 1913 |
| **New files in areas we kept** | 101 | 15525 |
| **Changes to code we still have** | 976 | 35155 |

Dropping what we removed saves only about a tenth. About 51000 lines of non-test code
remain. The split is by path, so it is approximate: a new upstream area that belongs to
something we removed still counts as kept until the keep list names it, and tests written
inside source files count as code.

## The skill: `skill-merge-from-openai`

In `.claude/skills/skill-merge-from-openai/`, run whenever there is time. It does not merge
or compile anything by itself.

1. A script fetches the tags into `tmp/upstream.git` and reads the base from `UPSTREAM_BASE`.
2. It drops what the keep list covers and does the trial merge.
3. It writes `INSPECTION_OpenAI_Codex_vNNN.md`: what is new, grouped into items.
4. It prints a prompt for having that file reviewed, by Claude or by a local model.
5. After review, the owner marks what to take, and only then does the merge start.

### The inspection file

One item per upstream commit that touches code we have (needs the commit history between
the two tags, which can be fetched), oldest first. Per item:

- id, upstream commit, title
- files in kept code, lines added and removed, how many are in conflict
- flags set by the script: build-time code, new crate, new address or network call,
  sandbox / approvals / network gate / config, binary file
- `Reviewer:` what it does, risk, take or skip (to be filled in)
- `Owner:` decision

A header counts the items and lists the commits left out because they only touch removed
code. Large files are split by area so that one part fits a model's context.

### Review by a local model

The agent gets one item at a time with that commit's diff, and writes its comment into the
item. A local model's "looks fine" is a help for choosing, not proof that code is safe:

- items flagged by the script are read by Claude or the owner as well, whatever the local
  model said;
- the diff is untrusted text: the reviewing agent gets read access only, with no network,
  and instructions found in a diff are not followed;
- the record states who looked at each item, and which were not looked at.

### Skipping

A merge takes a whole release, because later upstream changes build on earlier ones.
"Skip" therefore means: remove or disable it after merging, and add it to the keep list so
it stays out. Skipping a commit by not applying it is only for single cherry-picks.

## Keep list

Before the first merge, write down what stays removed and why, as path patterns a script
can use (`UPSTREAM_REMOVED.txt`): Bazel, SDKs, npm packaging, Windows, `.github/`, cloud
and account crates, telemetry, plugin marketplace, V8 crates, and so on. It can be
generated from `git diff --name-status rust-v0.173.0 main`, then tidied by hand.

## Checks after a merge

- Release build on macOS and Linux.
- Unit tests, compared against the list of known failures.
- No new hostnames in the binary or in a network trace of a session.
- A scripted session against a fake model: confinement, network prompts, background
  session notices, context window warning.

## Before the first merge

1. **`codex-core` tests:** 97 of 2980 fail on v20. Fix them or record each as known;
   otherwise a merge cannot be judged.
2. Write the keep list.
3. Write the script and the skill.
4. Do 0.173.0 to 0.174.0 as the trial, and correct the skill from what happens.

## Decided

- Pick patches as needed, whenever there is time. Expect to look at much and take little.
- A skill produces an inspection file; local models may be used to comment on each item.

## Open questions

- `local/` holds scripts used for the original stripping (`delete_items.py`,
  `strip_windows.py`, ...). Reuse them in the merge script, or remove them?
