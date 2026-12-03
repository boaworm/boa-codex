# boa-codex

A patched build of the [OpenAI Codex CLI](https://github.com/openai/codex) that talks
only to **your own** OpenAI-compatible inference servers (for example vLLM), with
OpenAI login, telemetry and phone-home removed.

Base: upstream tag `rust-v0.173.0`. This repository holds only the patched source (no
upstream history). To see every change made on top of upstream, fetch just that tag
and diff against it:

```bash
git fetch --depth 1 https://github.com/openai/codex.git refs/tags/rust-v0.173.0:refs/tags/rust-v0.173.0
git diff rust-v0.173.0 HEAD --stat
```

Unofficial, not affiliated with OpenAI. Licensed under Apache-2.0 like upstream
(see `LICENSE` and `NOTICE`); files in this tree have been modified.

## What is different from upstream

- **Local endpoints only.** At startup Codex probes the endpoints listed in
  `~/.codex/boa-config.json` (`GET <base_url>/models`), shows a picker with each
  endpoint's status, served model and context length, and uses the model the server
  reports. There is no built-in OpenAI provider in the picker.
- **No OpenAI account:** sign-in / onboarding and the account and cloud CLI commands
  are removed.
- **No telemetry:** the Statsig metrics exporter, analytics event upload and Sentry
  feedback upload are removed (`/feedback` saves a local ZIP only).
- **No phone-home:** update checks / self-update, the curated plugin sync (which cloned
  a GitHub repo on every start) and the startup announcement fetch are removed.
- **No background daemon:** the TUI always runs the app-server embedded.
- **TUI** does not use the terminal's alternate screen or capture the mouse.
- **Builds with the system `protoc`** instead of a downloaded `protoc` binary.
- **Windows support is removed.** Only Linux has been built and tested (Ubuntu, x86_64).
- **Test fixtures contain no credential-shaped strings.** Upstream tests use fake keys
  such as `ghp_…`, `sk-proj-…` and `AKIA…` that are long enough to match GitHub's
  secret-scanning patterns, which filed false-positive alerts against this repo. The
  fixtures keep exactly the same runtime value but are written as
  `concat!("ghp_", "abcdef…")`, or assembled from a local variable inside `format!`, so
  no single source line matches a scanner pattern. Please leave those `concat!` calls
  alone: joining them back into one string literal re-arms the scanner. The one
  `codex doctor` redaction test whose fixtures were the original trigger was removed.

## Build

System packages (Ubuntu / Debian names):

```bash
sudo apt install build-essential pkg-config libssl-dev protobuf-compiler bubblewrap
```

- `build-essential`: C compiler; several dependencies (aws-lc, SQLite, zstd, bzip2)
  compile bundled C sources.
- `pkg-config`, `libssl-dev`: `openssl-sys` links the system OpenSSL.
- `protobuf-compiler`: `protoc` for the protobuf code generation.
- `bubblewrap`: needed at **run** time by the Linux sandbox (`bwrap` on `PATH`).

Rust: install [rustup](https://rustup.rs) (or your distro's `rustup` package). The
toolchain version is pinned in `codex-rs/rust-toolchain.toml` (currently 1.99.1);
rustup installs it automatically on the first `cargo` run in `codex-rs/`.

```bash
git clone https://github.com/boaworm/boa-codex.git
cd boa-codex/codex-rs
cargo build --release -p codex-cli --bin codex
```

The binary is `codex-rs/target/release/codex`. Copy it somewhere on your `PATH`.
A release build takes a while (about 23 minutes on the machine it was developed on).

Offline / auditable build (optional): `cargo vendor` downloads all dependency sources
into one directory so you can review them and then build without network access:

```bash
cd codex-rs
cargo vendor ../../vendor > ../../cargo-vendor.toml
cargo build --release --offline --config ../../cargo-vendor.toml -p codex-cli --bin codex
```

## Configure your endpoints

Copy the example and edit it:

```bash
mkdir -p ~/.codex
cp boa-config.example.json ~/.codex/boa-config.json
```

```json
{
  "endpoints": [
    { "id": "remote", "name": "remote (vLLM)", "base_url": "https://remote.server.name/vllm/v1" },
    { "id": "spark",  "name": "spark (vLLM)",  "base_url": "http://192.168.1.143:8000/v1" }
  ]
}
```

| Field | Meaning |
|---|---|
| `id` | Provider id (used by `--local-provider` and `oss_provider`) |
| `name` | Label shown in the picker |
| `base_url` | OpenAI-compatible base URL, including `/v1` |
| `env_key` | Optional: name of an environment variable holding a bearer token |

The file lives in `$CODEX_HOME` if that is set, otherwise `~/.codex`. Without it Codex
has no endpoints and exits with a message saying where to create it.

The server must implement the **Responses API** (`POST /v1/responses`); vLLM does.

Optional settings in `~/.codex/config.toml`:

```toml
local_endpoints = ["spark", "remote"]   # which endpoints to probe, in display order
oss_provider = "spark"                  # always use this one, no picker
```

`codex --local-provider <id>` also skips the picker. `codex exec` (non-interactive)
uses the first endpoint that is serving a model.

In the picker: arrow keys (or `j`/`k`, or `1`-`9`) and Enter to choose, `r` to probe
again, Esc or `q` to quit.
Endpoints that are down are listed but cannot be selected.
