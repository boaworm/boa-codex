## Sandbox & approvals

For information about Codex sandboxing and approvals, see [this documentation](https://developers.openai.com/codex/security).

## GPU access

A sandboxed command sees no GPU. The Linux sandbox gives every command a fresh minimal `/dev`,
so `/dev/nvidia*` and `/dev/dri/*` do not exist inside it. Naming a family - the
`sandbox_gpu` list in `config.toml`, or `--sandbox-gpu nvidia` for one run - passes that
family's device nodes and nothing else: `nvidia` for `/dev/nvidia*`, `dri` for `/dev/dri`
(Intel, Iris Xe included, and AMD). Only you set it: a project's `.codex/config.toml` is
outside the key's allowlist, and no tool call or permission profile from the model carries a
GPU family. The nodes, the driver files a restricted-read policy adds, the trade-off and how
to check it are in [sandbox_gpu.md](sandbox_gpu.md).
