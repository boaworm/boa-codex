# boa-codex

## Sub-tasks

When splitting work into tasks for separate agents, or running one of them, follow
[`TASK_MANAGEMENT.md`](TASK_MANAGEMENT.md): one `tasks/NN/` directory per task with its own
`TASK.md`, a standalone git clone in `repo/` (never a `git worktree`), local commits only,
and no use of the global `~/.cargo` or `~/.git`.
