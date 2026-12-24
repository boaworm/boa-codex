# Build rules (boa-codex)

**Release only. Never leave anything in `codex-rs/target/debug`.**

This checkout ships the release binary. Cargo defaults every command that does not say
`--release` to the `dev` profile, so a bare `cargo build` / `check` / `clippy` / `test` /
`run` writes a whole second artifact tree: `target/debug` reached 48.7 GiB here, 32.2 GiB
of it incremental state for fingerprints that no longer exist.

- Build: `local/build.sh` — release build plus the cleanup step. Or
  `cargo build --release -p codex-cli --bin codex`, then `just prune` / the pruner below.
- Verify: always `--release`, even for one-off checks — `cargo clippy --release --tests`,
  `RUST_MIN_STACK=8388608 cargo test --release -p <crate> --lib --no-fail-fast`.
- `cargo b` / `r` / `t` / `cl` are pinned to `--release` in `.cargo/config.toml`. The full
  words are not: cargo silently ignores `[alias]` entries named `build`/`check`/`test`/
  `clippy`/`run` (verified on 1.99.1), so nothing adds `--release` for you. Type it.
- Cleanup: `python3 local/prune_target.py --drop-profile debug` reports; add `--apply` to
  delete. It also drops incremental dirs past the newest two per crate and `deps/`
  executables older than a week. Dry run by default.
- `build.incremental = false` in `.cargo/config.toml` stops the 30 GiB incremental pile from
  ever coming back, but it does not stop `target/debug` from being created.

Debug builds are not free to rebuild either: a cold release build is about 23 minutes
(README), and a cold debug build is the same crate graph over again.
