#!/usr/bin/env bash
# Build this checkout in release mode, then tidy the target dir.
#
# Everything stays inside the repo: artifacts land in codex-rs/target/release and
# the debug tree is dropped afterwards by local/prune_target.py. Extra arguments
# are appended to the cargo build line.
#
#   local/build.sh                     # cargo build --release -p codex-cli --bin codex
#   local/build.sh -p codex-tui        # add packages
#   SKIP_PRUNE=1 local/build.sh        # build only, no cleanup
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$repo_root/codex-rs"

cargo build --release -p codex-cli --bin codex "$@"

if [[ -z "${SKIP_PRUNE:-}" ]]; then
  python3 "$repo_root/local/prune_target.py" --apply --drop-profile debug "$repo_root/codex-rs/target"
fi
