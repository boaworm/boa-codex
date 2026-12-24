# boa-codex

## Builds

**Release only.** Always pass `--release` to `cargo build|check|clippy|test|run`, including
one-off verification, and never leave artifacts in `codex-rs/target/debug`. Build with
`local/build.sh`, which builds release and drops the debug tree afterwards. Details:
[`BUILDING.md`](BUILDING.md) (also mirrored in [`AGENTS.md`](AGENTS.md)).

## Sub-tasks

When splitting work into tasks for separate agents, or running one of them, follow
[`TASK_MANAGEMENT.md`](TASK_MANAGEMENT.md): one `tasks/NN/` directory per task with its own
`TASK.md`, a standalone git clone in `repo/` (never a `git worktree`), local commits only,
and no use of the global `~/.cargo` or `~/.git`.
