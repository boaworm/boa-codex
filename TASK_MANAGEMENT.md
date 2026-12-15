# Task management: handing out and running sub-tasks

How to split a larger piece of work (a review's findings, a cleanup list, a port) into
tasks that independent agents can run in parallel, each confined to its own directory.
Written after the v30 security cleanup (`cleanup_tasks/`, 22 tasks), whose lessons are at
the end, and extended after the v34 test run (`test_tasks/`, 17 tasks in two rounds).

The procedure and tooling are in the global Claude Code skill `skill-subtasks-fanout`
(`~/.claude/skills/skill-subtasks-fanout/`: `SKILL.md`, `fanout.py`, `codex_driver.py`,
templates). It covers creating a task set, the clones and task files, launching and supervising
Codex sessions, verifying, merging and cleaning up. This file keeps the boa-codex rules and the
reasons behind them. Note: the skill numbers tasks `001, 002, ...`; the older sets
(`cleanup_tasks/`, `classifier_tasks/`, `test_tasks/`) use two digits.

## Layout

```
tasks/                    gitignored; never committed to this repository
  README.md               optional: index of tasks, who runs what, status
  NN/                     one directory per task, two digits: 01, 02, ...
    TASK.md               the instructions; the only thing the agent is given
    repo/                 standalone git clone, its own .git, branch task/NN
    tmp/                  scratch: reproductions, test homes, TMPDIR
    NOTES.md              written by the agent: the report
```

`$T` below is the absolute path of `tasks/NN`. Everything a task writes lands inside `$T`.

## Rules every task runs under

1. **Write only inside `$T`.** Code in `$T/repo`, everything else in `$T/tmp`. Reading the
   main checkout and other tasks is fine; writing there is not.
2. **One standalone clone per task, never a `git worktree`.** A linked work tree's `.git` is
   a pointer into the main checkout's `.git`: every `diff` reads it and every `commit`,
   `stash` or `branch` writes it, and the stash is shared by all work trees. A clone made
   with `git clone` (local, hard-linked objects, about 30 MB) keeps all git state in `$T`.
   Avoid `--shared` and `--reference`: they leave the clone reading the main object store.
3. **Commit locally only.** The agent commits on `task/NN` in `$T/repo`. No `push`, `fetch`
   or `pull`. The owner collects the work (see below).
4. **No global `~/.cargo` or `~/.git`, no real dotfiles.** `HOME=$T`, `CARGO_HOME` inside the
   task, `GIT_CONFIG_GLOBAL=/dev/null`. The only allowed use of `~/.cargo` is a one-time
   read-only copy that seeds the task's cargo home.
5. **No permission widening.** If something needs a path outside `$T`, the agent writes
   that down in `NOTES.md` and carries on without it, instead of asking for access.
6. **Report in `NOTES.md`:** what changed, the commits, the baseline and final test results,
   what is left open, anything the task file got wrong.
7. **Stay on this platform.** Name the machine's target triple in every task (here
   `aarch64-unknown-linux-gnu`). Agents build, test and fetch only for it, always with
   `--release`; never a plain `cargo fetch` (it downloads every platform's crates in
   `Cargo.lock`, including the Windows ones), never `rustup target add` or cross-compiling.
   They do not edit, build or test Windows or macOS code unless the task names it; a needed
   counterpart there goes into `NOTES.md` as a follow-up.
8. **Never `/tmp`, never around the sandbox.** No writes to `/tmp`, `/var/tmp`, `/dev/shm`. No
   `unshare`, `nsenter`, `bwrap`, `chroot`, `mount`, namespaces or wrapper scripts to get past
   a restriction, and no network or permission requests to get around a failure. A missing or
   read-only path is reported in `NOTES.md` and the agent stops.

**Put the hard rules where the agent's tool reads them.** Claude Code reads `CLAUDE.md`; Codex
reads `AGENTS.md` (`$CODEX_HOME/AGENTS.md`, then every `AGENTS.md` from the project root down to
its working directory). Rules in `~/.claude/CLAUDE.md` are invisible to a Codex agent. Keep a
short `tasks/AGENTS.md` with the hard rules (it applies to every `tasks/NN/`), and restate them
in each `TASK.md`. Running sessions do not re-read either file: tell them.

**Do not approve "for this session" while supervising.** A session approval is remembered by the
command's leading words; agents start every command with the same `source env.sh; cd ...`, so one
session approval can cover very different commands later.

## Creating a task

From the main checkout:

```bash
N=05 BASE=$(git rev-parse HEAD) T=$PWD/tasks/$N
mkdir -p "$T/tmp"
git clone -q --no-checkout "$PWD" "$T/repo"
git -C "$T/repo" switch -q -c task/$N "$BASE"
git -C "$T/repo" config user.name  "$(git config user.name)"
git -C "$T/repo" config user.email "$(git config user.email)"
git -C "$T/repo" remote remove origin      # makes "no push" a fact, not only a rule
# write $T/TASK.md (template below)
```

The author is set in the clone's own config because the task environment ignores
`~/.gitconfig`.

Optional, to save the first build: copy a warm `codex-rs/target/` into
`$T/repo/codex-rs/target/` (about 7 GB; `--release` builds then take about a minute).

## Collecting the work

```bash
git fetch tasks/NN/repo task/NN:task/NN     # read-only on the clone
git log --oneline main..task/NN
git diff main...task/NN
```

Review and merge like any other branch. Delete `tasks/NN` when it is merged or abandoned.

## What goes into `TASK.md`

The agent sees only this file. It must be self-contained, correct for the machine it runs
on, and say what "done" means. Sections, in order:

1. **Title:** `# TASK NN: <one-line problem> (P0..P3)`.
2. **Origin:** where it was split from, base commit, date, "effort NN of MM". Other tasks are
   referred to by number; their files are `tasks/<NN>/TASK.md`.
3. **Rules and environment.** The eight rules above with `$T` spelled out, and this block,
   checked on the target machine (toolchain name, paths):

   ```bash
   export T=/home/henrik/src/boa-codex/tasks/NN
   export HOME=$T
   export RUSTUP_HOME=/home/henrik/.rustup              # read-only use
   export RUSTUP_TOOLCHAIN=1.99.1-aarch64-unknown-linux-gnu
   export PATH=$RUSTUP_HOME/toolchains/$RUSTUP_TOOLCHAIN/bin:/usr/local/bin:/usr/bin:/bin
   export CARGO_HOME=$T/repo/.cargo-home               # gitignored
   export CODEX_HOME=$T/tmp/test-home
   export TMPDIR=$T/tmp/test-tmp
   export GIT_CEILING_DIRECTORIES=$T                    # git in $T/tmp must not find the main repo
   export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
   mkdir -p "$CODEX_HOME" "$TMPDIR"
   [ -d "$CARGO_HOME/registry" ] || { mkdir -p "$CARGO_HOME" &&
     cp -a /home/henrik/.cargo/registry /home/henrik/.cargo/git "$CARGO_HOME/"; }
   ```

   Say that `~` in the task text means `$HOME = $T`, so `~/.codex/...` is `$T/.codex/...`.
4. **Background (shared by all tasks).** Copied into every file rather than linked:
   - Evidence labels: CHECKED (re-read by the lead), REPORTED (not re-read: verify before
     changing code), INFERRED (depends on run-time behaviour not tested), TESTED (run).
   - Priorities: P0 code runs outside the sandbox or credentials leave without a prompt; P1 a
     prompt is skipped or misleading; P2 data exposure and leftovers; P3 hardening.
   - Line numbers are for the base commit and drift; paths are relative to `codex-rs/`.
   - How to run tests (from `$T/repo/codex-rs`):
     `RUST_MIN_STACK=8388608 cargo test --release -p <crate> --lib --no-fail-fast`. Run the
     baseline first and record it; known sandbox-only failures are baseline, not bugs.
   - How to check the sandbox for real: the binary built in `$T/repo`, `codex sandbox --
     <cmd>`, launch directory under `$T/tmp`, and which platform the result is for
     (bubblewrap/Landlock on Linux, Seatbelt on macOS).
5. **The task:**
   - **Promise broken:** the README or doc sentence that is not true today, quoted.
   - **Problem:** what goes wrong, concretely, as a short attack or failure sequence.
   - **Evidence:** file:line citations, each with its label.
   - **Change:** numbered steps. Where there is a real choice, give the options and say who
     decides; do not leave the agent to guess.
   - **How to test:** unit tests to add, and manual or sandbox checks with exact commands.
   - **Success criteria:** checkable statements; when all hold, the task is done.
6. **What held up:** properties verified during the review that the change must keep true,
   with citations. This stops one fix from undoing another.
7. **Out of scope:** neighbouring problems owned by other task numbers.

Before handing it out, read it once as the agent would: every path exists on this machine,
every referenced scratch file exists (or the file says to rebuild it), every command can run
inside `$T` without new permissions.

## Running the tasks

- One agent per task directory, started with its working directory at `$T` and the prompt
  "Do `TASK.md`." Do not let one agent run several tasks.
- Start dependent tasks after the task they depend on is merged, or say in both files which
  one owns the shared code.
- Check in by reading `NOTES.md` and `git -C tasks/NN/repo log`, not by asking the agent.
- If a task file was wrong, fix the file (and its siblings, if the error was in shared text)
  before restarting the agent, and note the fix in the task's `NOTES.md`.

## Lessons from `cleanup_tasks/` (v30 security cleanup, 2026-12)

- **Work trees are the wrong tool for isolation.** Tasks 01-04 ran in linked work trees and
  could not diff or commit without touching the main `.git`. Tasks 05-22 were converted to
  standalone clones. Clones from the start.
- **Write access to `~/.cargo` broke the sandbox.** One agent asked for, and got, write
  access to the read-only `~/.cargo`. The granted root became a writable root, its
  `.git/config` and `.git/hooks` carve-outs were added although `~/.cargo/.git` does not
  exist, and bubblewrap could not create the mount target on a read-only file system: every
  later command failed with an error that did not name the cause
  (`cleanup_tasks/01/BUILD_ENV.md`). Hence rules 4 and 5.
- **Task files were written on another machine.** They said `/Users/henrik/...` and pointed
  at review scratch files (`tmp/secreview/`) that only existed there. Check paths on the
  machine that runs the tasks.
- **Set `HOME` to the task directory.** Tasks that read or write `~/.codex` or `~/.aws` then
  work on copies inside `$T` instead of the user's real files.
- **Platform matters.** The review cited Seatbelt (macOS); the tasks ran on Linux under
  bubblewrap. Ask for the platform with every sandbox result.
- **`TMPDIR` inside a git repository makes a few tests fail**, and so does binding sockets
  inside the agent sandbox. Record a baseline first so these are not mistaken for
  regressions.
- **Agents work around their sandbox.** Inside boa-codex's sandbox `/tmp` does not exist, and
  Codex's bwrap helper and some tests assume it. The task 01 agent (qwen) built
  `unshare -rm sh -c 'mkdir -p /tmp && ...'` wrappers to get past it, and asked for network for
  the same runs, instead of stopping. Nothing reached the host `/tmp`, but it is exactly what
  rule 5 forbids. The rules lived only in `~/.claude/CLAUDE.md` and the task file, neither of
  which said "no `/tmp`, no namespaces"; Codex never reads `CLAUDE.md`. Hence rule 8 and
  `tasks/AGENTS.md`.
- **Agents wander off-platform.** One agent ran a plain `cargo fetch` and downloaded the
  Windows crates in `Cargo.lock`, then ran a debug `cargo test`. Hence rule 7: name the
  target triple and `--release` in the task, and say that other platforms are out of scope.
- **The agent's own sandbox hides the toolchain.** Under boa-codex's confinement a command
  sees only the working directory and system paths: `~/.rustup` and `~/.cargo` do not exist
  from inside. Copy the toolchain into the task (`$T/toolchain`, about 600 MB) and put
  `$T/toolchain/bin` on `PATH` instead of `RUSTUP_HOME`. Codex's own home must sit outside
  the task directory: inside it, bwrap fails to start the session (it mounts `.codex`
  read-only and then cannot create the missing `.credentials.json` mount target).
- **Debug builds rebuild everything.** Only the release profile had a warm cache; use
  `--release`, or copy a warm `target/` into the clone.

## Lessons from `test_tasks/` (v34 failing tests, 2026-12)

1,076 failing tests (5 hangs) in 11 tasks, Codex sessions (qwen on the local vLLM endpoint) in
boa-codex's own sandbox, up to 5 at a time; a second round of 6 tasks built on round 1's branches.

- **Group by cause, not by crate.** Most failures were tests never updated for deliberate
  boa-codex choices (`local_endpoints`, no default provider, absolute MCP paths, the cwd
  confinement); one helper fix covered dozens of tests. Grouping failures needs each test
  binary's own `failures:` summary and a package map (`cargo test --no-run
  --message-format=json`, `cargo metadata`); a regex over test names misattributed them.
- **Say what is deliberate**, in every task file, so the agent changes the test and not the
  product, and **label evidence**. Two task files had a wrong premise or path; the agents found
  and reported it because the file asked them to.
- **Agents cannot verify everything.** Inside the sandbox, socket binding and nested
  bubblewrap fail. The lead re-runs each task's tests outside the sandbox, in the task's clone,
  release build, and records before/after in `STATUS.md`. The numbers there are the lead's,
  not the agent's.
- **Check agents' claims about their own actions against the event log.** One agent said
  "something outside this session" made a commit; `events.jsonl` showed its own `git commit`.
- **Drivers take absolute paths.** A relative `CODEX_HOME` made every driver exit at once.
- **Monitor on the driver's own markers** (`TURN COMPLETED`, `ERROR`, `APPROVAL NEEDED`),
  never on words like "approval": agents type them in commands and flood the stream.
- **An agent sees only its own task directory.** Under boa-codex's confinement the task
  set's root shows just `NN/` and `drivers/`: the root `AGENTS.md`, other tasks' `NOTES.md` and
  repos, and the main checkout do not exist for it (reported by task 13, matching every agent's
  failed `cat AGENTS.md`). Restate the hard rules in the prompt and each TASK file, and copy
  anything from another task (notes, a commit as a patch, logs) into `$T/tmp/evidence/`
  before launch. A path to another task in a TASK file is useless to the agent.
- **Later rounds start from earlier branches**, not from `main`, when they depend on that
  work. Commits from another branch reach a task as patches exported by the lead into
  `$T/tmp` (`git format-patch`, then `git am` by the agent): agents never fetch.
- **Owner decisions go into the task file verbatim** (delete vs. ignore, keep a feature for
  later). Branches that touch the same shared helper (`core/tests/common`) need a careful
  merge; say so in `STATUS.md`.
- **Machine artifacts leak into tests:** a stray `/tmp/.codex` made tests stop at a "load this
  folder?" prompt when `TMPDIR` was `/tmp`. Give tasks `TMPDIR` under `$T`.
- **A known boa-codex bug can stop a session at start** (`bwrap: Can't find source path
  .../.agents`); a relaunch worked. Being worked on in `test_tasks/15`.
- **Disk:** each task's `target/` grew 3-9 GB; check `df` before a round.
- **Build environments:** Ubuntu 24.04 aarch64 with AppArmor
  `apparmor_restrict_unprivileged_userns = 1` (this machine), macOS 27, Ubuntu 26.04 (AppArmor
  state unknown). Host-dependent tests decide at run time, not by OS name.
