# boa-codex

## Builds

**Release only.** Always pass `--release` to `cargo build|check|clippy|test|run`, including
one-off verification. Never leave artifacts in `codex-rs/target/debug`: build with
`local/build.sh`, which builds release and then drops the debug tree. Cargo does not do
this for you — only the short forms `cargo b|r|t|cl` are pinned to `--release`, and the
built-in words `build`/`check`/`test`/`clippy`/`run` ignore alias overrides.

Details and the cleanup script: [`BUILDING.md`](BUILDING.md).

## Sub-tasks

Same rules as [`CLAUDE.md`](CLAUDE.md): one `tasks/NN/` directory per task with its own
`TASK.md`, a standalone git clone in `repo/` (never a `git worktree`), local commits only,
and no use of the global `~/.cargo` or `~/.git`. Keep the two files in sync when editing.
