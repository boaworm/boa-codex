set working-directory := "codex-rs"
set positional-arguments
export CODEX_REPO_ROOT := justfile_directory()
export JUST_SHELL := justfile_directory() / "scripts/just-shell.py"
set shell := ["python3", "-c", 'import os, runpy; runpy.run_path(os.environ["JUST_SHELL"], run_name="__main__")']

rust_min_stack := "8388608" # 8 MiB

python := "python3"

# Display help
help:
    just -l

# Build the release `codex` binary, then tidy the target dir.
#
# Local (boa-codex): every recipe here builds release, so target/debug is dead
# weight and the prune step drops it.
build:
    cargo build --release -p codex-cli --bin codex
    {{ python }} {{ justfile_directory() }}/local/prune_target.py --apply -q --drop-profile debug

# Drop superseded build caches: incremental dirs past the newest two per crate,
# stale deps/ executables, and the whole debug tree. Dry run without --apply.
prune:
    {{ python }} {{ justfile_directory() }}/local/prune_target.py --apply --drop-profile debug

# `codex`
alias c := codex
codex *args:
    cargo run --release --bin codex -- {args}

# `codex exec`
exec *args:
    cargo run --release --bin codex -- exec {args}

# Run the CLI version of the file-search crate.
file-search *args:
    cargo run --release --bin codex-file-search -- {args}

# Format the Rust code.
fmt:
    cargo fmt --all

# Check formatting without modifying files.
fmt-check:
    cargo fmt --all -- --check

fix *args:
    cargo clippy --release --fix --tests --allow-dirty {args}

clippy *args:
    cargo clippy --release --tests {args}

install:
    rustup show active-toolchain
    cargo fetch

# Run nextest with --no-fail-fast so all tests are run.
#
# Run `cargo install --locked cargo-nextest` if you don't have it installed.
test *args:
    RUST_MIN_STACK={{ rust_min_stack }} NEXTEST_PROFILE=local cargo nextest run --release --no-fail-fast "$@"

# Run explicit workspace benchmark targets.
bench *args:
    cargo bench --workspace --bench '*' {args}

# Run benchmark targets once to ensure they start successfully.
bench-smoke:
    just bench -- --test

# Regenerate the json schema for config.toml from the current config types.
write-config-schema:
    cargo run --release -p codex-config-schema --bin codex-write-config-schema

# Regenerate app-server protocol schemas.
write-app-server-schema *args:
    {{ python }} app-server-protocol/scripts/write_schema_fixtures.py {args}

[no-cd]
write-hooks-schema:
    cargo run --release --manifest-path {{ justfile_directory() }}/codex-rs/Cargo.toml -p codex-hooks --bin write_hooks_schema_fixtures

# Tail logs from the state SQLite database
log *args:
    if [ "${1:-}" = "--" ]; then shift; fi; cargo run --release -p codex-cli --bin logs_client -- "$@"
