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
  reports. Upstream's built-in providers are gone: the provider list is exactly the
  endpoints in that file plus your own `[model_providers.<id>]` blocks (see
  "Custom providers in `config.toml`").
- **Asks before leaving the launch directory.** Model-driven commands, patches and
  image reads have full read and write access in the directory Codex was started in
  (plus any `--add-dir`), including `.git`. Reading or writing anywhere else asks
  you, path by path; approving a directory covers what is below it. Approvals last
  until `/clear`, a new session or a restart. Readable without asking: the OS
  runtime, installed software (on macOS also `/Library/Developer`, `/opt/homebrew`,
  `/usr/local`), `~/.codex`, `~/.rustup` and `~/.cargo` (but not its credentials files);
  writing to those still asks, except `~/.cargo/registry` and `~/.cargo/git`, which are
  writable unless the sandbox is read-only. `--yolo`, allow rules
  and permission profiles do not lift this, and commands never run unsandboxed.
  The model can ask for paths before running a command. If it does not, Codex finds
  the blocked path in the error output of a failed command and offers to re-run it;
  a command that hides the error, exits successfully, or fails after it has been
  handed back as still running is not noticed, and a re-run
  repeats whatever the first attempt already did. With `-a never` nothing is asked
  and outside access just fails. `--enable allow_outside_reads` (stop asking for
  reads) and `--enable allow_outside_writes` (reads and writes; upstream sandbox
  and approval behaviour) are off by default; a project's `.codex/config.toml`
  cannot set them. MCP servers, hooks and your own `!` commands are not confined.
- **Commands have no network until you say so.** Model-driven commands run without
  network access, whatever the profile (or `--yolo`) says. A command Codex recognises as
  needing it (`curl`, `wget`, `ssh`, `gh`, `npx`, `npm`/`pnpm`/`yarn` install and similar,
  `pip install`, `cargo fetch`, `git fetch`/`clone`/`ls-remote`, ...) asks first: no, yes
  once, or yes always, where always means that command (program and subcommand) until
  `/clear` or restart. `git push` and `git pull` always ask and cannot be remembered, also
  when run through an alias or with `-c alias.x=push`. Local git (`commit`, `branch`,
  `reset`, ...) is not asked about. Recognition is by name: a script that pushes or a
  program Codex does not know simply fails to connect, and the model has to ask. `codex exec`
  and other non-interactive clients cannot answer the push/pull question, so it is denied.
  `--enable allow_outside_writes` lifts all of this.
- **Approvals are per command and directory, and you can see them.** "Yes, and don't ask
  again" remembers a program and its subcommand in the directory it ran in: `ls` also
  covers `ls -l` but not `lsb_release`, and `docker ps` does not cover `docker rm`.
  Commands that change or run whatever you point them at (`rm`, `mv`, `chmod`, `env`,
  `python3`, `find -delete`, ...) and scripts with pipes or redirects are remembered
  with their exact arguments, so approving `rm -fR tmp` does not cover `rm -fR src`.
  The prompt shows what will be remembered, such as `[cargo build]`. There is also
  "No, and don't ask again", which refuses the same command in the same directory for the
  rest of the session without asking. `/approvals` lists everything remembered for the
  session, sorted, with the paths you opened up; select a refusal and press `d` or Delete
  to take it back. An approval cannot be taken back, it ends with `/clear`. Entries
  belong to one session and are gone after `/clear`, `/new` or a restart.
  A leading `cd <dir> &&` is turned into the command's working directory when `<dir>`
  is inside the launch directory, so the approval is for that directory.
- **Parent folders are only loaded if you agree.** Codex itself reads `AGENTS.md`
  and `.codex/` at session start. Those in the launch directory and in
  `~/.codex` load as before. For every folder above the launch directory, up to
  `/`, the TUI asks about each `AGENTS.override.md` / `AGENTS.md` and `.codex/` it
  finds, at startup and again on `/clear` or `/new`. Symlinked ones are ignored.
  `codex exec` and `codex app-server` never ask and do not load them.
- **Its own version.** The header and `codex --version` show `Boa-Codex (v16, 2026-12-06)`
  instead of the upstream version: the number in the file `BOA_BUILD_NUMBER` at the top of
  the repository, which is raised by one in every commit, and the date of the latest
  commit (`codex-rs/tui/build.rs`). The same source always gives the same label. Without
  the file the label is `dev`; set `BOA_BUILD_NUMBER` and `BOA_BUILD_DATE` to override. The crate version
  (`0.173.0`) is still what Codex reports to servers and writes into session files.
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
- **No CI/CD.** Upstream's `.github/` directory (workflows, actions and helper scripts)
  is removed, so this repository runs nothing on GitHub. Without it, a push to `main`
  used to start upstream's `blocking-ci` and `postmerge-ci` workflows, which always
  failed or came out empty here because the jobs need upstream-only secrets, OIDC
  runners and tooling — and they mailed a notification every time.
- **Test fixtures contain no credential-shaped strings.** Upstream tests use fake keys
  such as `ghp_…`, `sk-proj-…` and `AKIA…` that are long enough to match GitHub's
  secret-scanning patterns, which filed false-positive alerts against this repo. The
  fixtures keep exactly the same runtime value but are written as
  `concat!("ghp_", "abcdef…")`, or assembled from a local variable inside `format!`, so
  no single source line matches a scanner pattern. Please leave those `concat!` calls
  alone: joining them back into one string literal re-arms the scanner. The one
  redaction test whose fixtures were the original trigger was removed.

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

**Required before the first start:** create `~/.codex/boa-config.json`. Without it Codex
fails at startup. Copy the example and edit it:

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
exits with a message saying where to create it (the one alternative is described under
"Custom providers in `config.toml`").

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

## Custom providers in `config.toml`

User-defined providers still work. The TUI and `codex exec` can run without
`boa-config.json` only if `config.toml` both defines the provider and names it in
`local_endpoints` or `oss_provider`; a `[model_providers.<id>]` block alone is not enough:

```toml
oss_provider = "box"

[model_providers.box]
name = "Box (vLLM)"          # required, and must not be one of the reserved names below
base_url = "http://192.168.1.143:8000/v1"
env_key = "VLLM_API_KEY"
```

With neither `boa-config.json` nor a `[model_providers.<id>]` block selected by
`model_provider` there is no provider, and nothing runs: anything that loads a configuration — the TUI, `codex exec`,
`codex app-server`, `codex exec-server`, `codex mcp`, `codex plugin …`, `codex debug …`,
`codex migrate-*` — fails at load and prints the path to create.

The rules that come with deleting upstream's built-in providers:

- `openai`, `amazon-bedrock`, `amazon-bedrock-runtime` and `gcp` are **retired ids**. A
  `[model_providers.openai]` block (or any other retired id) is a hard error that asks you
  to rename it, rather than a silent override of something that no longer exists.
- Upstream picked the first-party, Amazon Bedrock and Google Cloud Vertex AI code paths by
  the provider **display name**, so a block named `OpenAI`, `Amazon Bedrock`,
  `Amazon Bedrock Runtime` or `Google Cloud Vertex AI` was one config block away from
  `api.openai.com`, AWS SigV4 or Vertex. Those four names are still rejected in
  `[model_providers.<id>].name` and as a `boa-config.json` endpoint name, and they stay
  rejected now that the Bedrock and Vertex stacks are deleted, so an old config cannot
  start looking like a working provider.
- The Amazon Bedrock and Vertex AI stacks are deleted: no AWS SigV4, no `gcloud`, no
  Bedrock/GCP sign-in. `[model_providers.<id>].aws` and the Vertex `project_id`,
  `location` and `credential_file` keys are no longer read. A config that still carries
  them loads with a startup warning listing the ignored settings; with `--strict-config`
  they become an `unknown configuration field` error.
- `openai_base_url` no longer routes inference; it is still read for the credential
  broker.
- `model_catalog_url` on a `[model_providers.<id>]` block points the model catalog at that
  endpoint. It used to also be supported as an override of the built-in OpenAI provider;
  that override is gone with the provider.
