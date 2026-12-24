# TODO_STRIP: removing OpenAI/cloud/Windows code from Codex

Repo: `~/Software/openai/boa-codex`, branch **`local-tui`** (upstream tag `rust-v0.173.0` +
local commits). `local-tui` = `e1254ecc0b` + the stripped release profile. The branch
`strip-v1-no-tui` (= old `local`) holds the abandoned no-TUI attempt of 2026-12-04 (TUI and
app-server deleted, exec on core, line-mode interactive); kept for reference only, its
mapping reports (`TODO_STRIP_MAP-*.md`, `TODO_STRIP_VERIFY-RECS.md`) live there.
`~/Software/openai/codex` is a plain upstream checkout, not this project; do not edit it.

Goal (corrected 2026-12-04 by the owner): keep the **interactive TUI**, but inline in the
normal terminal scrollback: no fullscreen/alternate screen, no mouse capture, no own
selection/copy machinery, so native terminal selection and copy-paste work. No sign-up, no
paid services, no telemetry, no traffic to OpenAI; only the local vLLM endpoints (gh200-1,
spark). Removal must be surgical: every step keeps the TUI working (build + run it).

## STATE AT BUILD 20 (2026-12-08, commit `fb4a67a`)

Build 20 applied one review patch (1,173 files, about 178k lines removed). This section is
the current state; everything below it is older history and may name code that is gone.

**Removed in build 20**

- Crates: `chatgpt`, `aws-auth`, `backend-client` (+ `codex-backend-openapi-models`),
  `exec-server-cli`, `guardian-v3`, `app-server-test-client`, `ext/connectors`, `ext/agent`,
  `ext/agent-message-board`, `message-board*`, `agent-message-board*`, `code-mode-host`,
  `code-mode-runtime`, `v8-poc`, `plugin-host`, `otel-trace-websocket`, `bwrap` (+
  `vendor/bubblewrap`), `core-api`, `thread-manager-sample`, `utils/readiness`.
- Build and packaging: all Bazel files, `sdk/`, `codex-cli/` (npm wrapper), `tools/`,
  `patches/`, `third_party/v8`, npm/pnpm/prettier files, installers and packaging scripts.
- Commands and flags: `codex exec-server`, `codex debug app-server`, `/logout`, `/apps`,
  `/app`, `/usage`, `/setup-default-sandbox`, `--no-daemon`, `--analytics-default-enabled`.
- 17 dead feature flags moved to `Stage::Removed` (old configs still load).
- The startup `git ls-remote` of configured marketplaces.

**Security changes in build 20**

- Cargo: confined commands in a Rust project get `CARGO_HOME=<launch dir>/.cargo-home`;
  a `CARGO_HOME` set when Codex starts is used instead, with cache writes only for approved
  `cargo` network commands. `~/.cargo` stays readable, never writable by default.
- Git: `.git/config` and `.git/hooks` are read-only; `git push` / `pull` / `send-pack`,
  `git lfs push`, `git submodule foreach` ask every time, also inside `if …; then …; fi`.
- Network is never granted for a whole session, only per command.
- Approval memory: `curl`, `ssh`, `npx`, `docker run`, `npm run`, `cargo run` and similar
  are remembered with exact arguments (`shell-command/src/exact_scope.rs`).
- Secrets: `auth.json`, `.env`, `.credentials.json`, history and sessions in the Codex home
  are denied to commands; credential-shaped environment variables and the endpoint token are
  not inherited; rollout files are created 0600.
- Config: a project `.codex/config.toml` cannot add writable roots; `base_url` is required
  (no `api.openai.com` fallback); a token over plain http outside the local network is refused.
- The three env- or flag-gated calls to `auth.openai.com` / `api.openai.com` are disabled.

**Verified for build 20** (macOS only): release build; unit tests of the changed areas;
`codex sandbox` smoke test of the confinement. **Not verified:** Linux build and behaviour.

## AFTER BUILD 20: second patch (2026-12-08, on top of `fb4a67a`, no build number yet)

Reason for most of it: the fork is for self-hosted models only, so code that exists to reach
a first-party or cloud service is removed, not just disabled.

**Removed**

- Daybreak / cyber access programs: `/daybreak`, `exec --cyber-access-program`, the helper
  agent, the `cyber_access_programs` capability, the `gpt-daybreak-*` catalog models. Three
  flags moved to `Stage::Removed`. State migration `0054_threads_daybreak_enabled.sql` is
  untouched; the column stays NULL.
- Remote plugins: `core-plugins/src/remote*`, plugin sharing, plugin measurement, RPCs
  `plugin/share/*`, `plugin/skill/read`, `plugin/reconcile`, the TUI Workspace and Shared tabs,
  `codex-mcp/src/trusted_access.rs`. Flags `remote_plugin`, `plugin_sharing` removed.
- Cloud config: `config/src/cloud_config_bundle*`, `cloud_config_layers*`, `ConfigServer`, the
  `EnterpriseManaged` layer and requirement sources, the cloud hook sources.
- Crates `user-verification` and `workload-identity`, with the five `userVerification/*` RPCs.
- TUI backend banners and the Luna Reserve return notice.
- `network-proxy`: the AWS SigV4 signer. The config key `aws_sigv4` is now a load error.
- `otel`: all OTLP exporters (`otlp.rs`, `headers_helper.rs`, `network_policy.rs`).
  `core/src/otel_init.rs` builds no provider.
- Dependencies gone from `Cargo.lock`: `spiffe`, `aws-sigv4`, `aws-credential-types`,
  `aws-smithy*`, `opentelemetry-otlp`, `opentelemetry-http`, `opentelemetry-proto`,
  `tonic-types`.
- A `[model_providers.openai]` block in `config.toml` is refused: several first-party code
  paths switch on the provider id (`config/src/config_toml.rs`, `RETIRED_MODEL_PROVIDER_IDS`).

**Added**

- Approval prompts show a `Permissions:` block grouped as network / read / write, and tag each
  entry `NEW`, `this command only`, `allowed earlier this session` or `allowed by default`
  (`core/src/tools/permission_origins.rs`, `protocol/src/permission_display.rs`).
- `~/.gitconfig` and the files it includes are readable by confined commands, unless the
  secret scan finds a credential in them (`protocol/src/git_config_scan.rs`); a blocked file
  gives a startup warning.
- A `.git` above the launch directory: the TUI asks once at startup. When granted, `config`
  and `hooks` inside it stay read-only. `codex exec` and the app-server never ask or grant.
- `git_remote` tool (`core/src/tools/git_remote.rs`): fetch and push run by Codex itself,
  outside the sandbox, with the user's credential helper. The model picks operation, remote
  and branch only. Push asks every time. The repository's `.git/config` is read strictly and
  the tool refuses on any key that can run a program or redirect the connection.

**Tests.** Run with the stack size the `justfile` uses, or the core test binary aborts with a
stack overflow: `RUST_MIN_STACK=8388608 cargo test -p codex-core --lib --no-fail-fast`.
Results on macOS, 2026-12-08, this tree (passed / failed):

| Target | Result | Failures |
|---|---|---|
| `codex-core --lib` | 2970 / 0 | |
| `codex-protocol` | 422 / 0 | |
| `codex-config` | 413 / 0 | |
| `codex-core-plugins` | 324 / 0 | |
| `codex-sandboxing` | 128 / 0 | |
| `codex-login` | 187 / 0 | |
| `codex-model-provider-info` | 25 / 0 | |
| `codex-models-manager` | 60 / 0 | |
| `codex-mcp` | 244 / 0 | |
| `codex-otel` | 60 / 0 | |
| `codex-network-proxy` | 356 / 0 | |
| `codex-app-server-protocol` | 303 / 0 | |
| `codex-cli` | 250 / 2 | open findings 1 and 2 |
| `codex-exec-server` | 551 / 4 | timing-dependent unit tests (`remote::*` reconnect, one capability watcher) |
| `codex-app-server --lib` | 321 / 1 | `thread_start_unloads_after_requesting_connection_closes_during_mcp_startup`; passes alone |
| `codex-tui --lib` | 5313 / 4 | open finding 5; three more pass alone and fail under the parallel run |
| `codex-tui` `tests/all` | 10 / 10 | open finding 9 |
| `codex-app-server` `tests/all` | 1093 / 16 | open findings 3, 4, 14, 16, 17; one test with a stale provider id (`provider_requirements_are_effective_and_read_only`); two that fail only because the scratch directory is inside a git repository |
| `codex-core` `tests/all` | 2563 / 1 | open finding 18 |

Every test target in the workspace compiles (`cargo check --workspace --tests`).

Tests of removed features were deleted, not ported. Known losses of coverage of live code:
4 tests in `exec-server/src/server/process_otel_tests.rs`, 84 `exec-server` integration tests
(they drove the removed `--listen` binary; an in-process harness could bring them back),
`account_enterprise_tests.rs` (MCP enterprise login), two `model_list` tests, one
`mcp_refresh` test. In `core/tests` and `app-server/tests`, tests that reached live behaviour only
through a removed feature (code-mode host, hosted Apps server, `exec-server --listen`,
analytics, account login) were deleted too: guardian reviewer compaction (5 cases) and
elastic budgeting, tool search (3), direct-only tool routing and MCP reconciliation (5),
executor cleanup hooks (5), mid-turn environment switch, executor discovery V2 grants,
multi-environment MCP inventory, GIF edit, hook refresh after a marketplace upgrade, required
provider switch in a running server. Guardian tests no longer assert metric buckets.

**Not verified:** any real model session with this tree; the new prompt layout and the
startup question on a real terminal; `git_remote` against a real HTTPS remote (Azure DevOps,
credential helper without a terminal, LFS transfer); Linux. `rustfmt` was not run.

**Open findings (not fixed)**

| # | Where | What |
|---|---|---|
| 2 | `cli/tests/worktree.rs` | `interactive_worktree_start_and_fork_bind_owner_before_turn` needs a rewrite. |
| 3 | `command/exec` clients | The model's shell tool no longer uses a login shell under the confinement (fixed after v24). A client that sends its own `sh -lc` through `command/exec` still gets `sh: ~/.profile: Operation not permitted` on stderr. |
| 5 | `tui/src/app/tests.rs:4160` | `handle_start_side_seeds_navigation_before_thread_started` fails: "New activity" label missing. Owned-transcript mode, which the fork does not start in. Not known whether it is a product bug. |
| 7 | `git_config_scan.rs` | The secret scan has four rules only. |
| 8 | `git_remote` | Refuses reftable repositories on push. A global URL rewrite in the user's own git config can change the real destination. Config sections that are not allow-listed are checked against a deny list only. |
| 9 | `tui/tests/all` | 10 pty tests stop at the endpoint picker; they need a harness that serves `/v1/models`. |
| 10 | `runtime-agent-instance` tests | 18 fail and one hangs. Not analysed. |
| 11 | `terminal_size_telemetry.rs:9` | Still treats `otlp-http` / `otlp-grpc` as enabled exporters; those config values still parse although nothing exports. |
| 13 | housekeeping | Dev-dependencies not pruned; `deny.toml` `allow-git` leftovers; orphaned `.snap` files of deleted app-server and core tests; about 25 TUI snapshots hard-code `v0.173.0`; the fixture generator's last step fails because `sdk/python` is gone (the JSON and TS schemas are written before it). |
| 14 | `:workspace_roots` | Fixed for `command/exec` with an explicit profile. Sessions and threads still bind `:workspace_roots` to the launch directory, on purpose: binding to the thread cwd would make only that subfolder writable. |
| 16 | Linux, unverified | Secret paths in the Codex home and `config` / `config.worktree` / `hooks` in `.git` are now denied whether or not they exist. On Linux a denied missing path inside a writable root is bound as an empty placeholder file while a command runs (read from `linux-sandbox/src/bwrap.rs`, never run); this could collide with Codex creating `sessions/` when the Codex home is inside the launch directory. A granted file or socket must still skip `.git` protection (v22 fix). |
| 18 | `core/tests` `wake_reservation` | `guardian_policy_refresh_blocks_turns_and_resumes_queued_work`: after a rejected policy refresh an empty settings update fails validation (`core/src/session/step_settings.rs:329-359`). Not known whether fork regression or already failing upstream. |
| 19 | session file approval | Seen in one test, not investigated: a file outside the launch directory approved for the session in turn 1 cannot be updated in turn 2 (`apply_patch verification failed … Operation not permitted`, no prompt). |
| 20 | tests write to `~/.codex` | The app-server test binary writes `tmp/arg0-macos/` and `mcp-oauth-locks/` under `$CODEX_HOME`, which defaults to `~/.codex`. Run tests with `CODEX_HOME` and `TMPDIR` set to scratch directories. |
| 21 | tests after `config.toml` (v21) | Not finished. `codex-exec` 7 failing (sandbox and project behaviour, never measured before v21); `codex-app-server` `tests/all` about 44, of which about 31 expect the old behaviour changed after v24 (`-lc` login shell, hosted image generation and web search offered) and need their expectations updated or deleted; `codex-tui --lib` 5 new; `codex-mcp` 1; `codex-sandboxing` 2 (suspected `TMPDIR` inside a repository). |
| 22 | tests and `TMPDIR` | `codex-config` `projectless_directory_tests` (3) and `git_info_tests::resolve_root_git_project_for_trust_returns_none_outside_repo` fail whenever `TMPDIR` is inside a git repository: the project-root walk ignores `GIT_CEILING_DIRECTORIES` (`config/src/loader/mod.rs:1605`). |
| 23 | `codex-model-provider` tests | 24 fail (auth, models endpoint, runtime auth; expect `chatgpt.com` URLs and an `OpenAI` provider). Not analysed; not known since when. |
| 24 | local endpoints | Hosted web search and image generation are never offered for a configured endpoint (after v24). The code is still there: candidate for removal. |
| 25 | Codex home as launch directory | Now writable under full access, secrets excepted; `config.toml` there is writable by confined commands. Accepted by the owner 2026-12-09. |

**Deferred to a later run (decided 2026-12-08)**

Line counts are all `.rs` lines in the crate directory, tests included, measured after this
patch. Reachability was reasoned from the source, not tested by running. Most of it is dead
because every ChatGPT-backed credential is refused when loaded
(`login/src/auth/manager.rs`, `ignore_stored_chatgpt_auth`), so the only credential left is an
API key.

| Area | Lines | State | What holds it in place |
|---|---|---|---|
| `login` | 18.0k | Live: API-key auth, `default_client` headers, credential export, gateway OAuth config. Dead: ChatGPT OAuth, device code, PAT, agent identity. | `CodexAuth` and `AuthManager` are in most core, `model-provider` and app-server signatures. |
| `otel` | 8.5k | No exporter left. | `SessionTelemetry` is called from about 44 files outside the crate. |
| `network-proxy` | 32.9k | Flag `network_proxy` is off; the fork's own network gate does not use it. | Its types and environment keys are in core, protocol, config and sandboxing. |
| `runtime-agent-instance` | 2.7k | Flag off; `register` returns an error. | `RuntimeAuthSlot` / `RuntimeAuthManager` run through core, `model-provider`, `codex-mcp`, `core-plugins`, app-server. |
| `agent-identity` | 1.0k | Needs an auth mode that is refused, or flag `use_agent_identity` (off). | `login`, `model-provider`, `runtime-agent-instance`, `ext/guardian-v2`. Goes with `login`. |
| `connectors` | 3.4k | No network code. Tool policy for `[apps]`, a tool cache, plugin app config. | `ConnectorRuntimeManager` is part of `codex-mcp`'s connection manager types. |
| Rate-limit state | not measured | Fed only by `x-codex-*` response headers, which a self-hosted server does not send. | `ChatWidget` and `App` state, the `/status` card, protocol types. |
| Remote plugin leftovers | small | Inert: `PluginIdentity::Remote`, `PluginSource::Remote`, remote-only fields on `PluginSummary` / `PluginDetail`, their rendering in `tui/src/chatwidget/plugin_catalog.rs`. | Wire types and saved data. |
| Luna Reserve model code | not measured | Kept. | Model catalog. |
| MCP user-verification elicitation | small | Kept in `rmcp-client`, `codex-mcp`, `protocol/src/approvals.rs`. | MCP protocol side, not the removed crate. |

Also: `DEFAULT_CHATGPT_BASE_URL` is still `https://chatgpt.com/backend-api/`
(`model-provider/src/chatgpt_base_url.rs`); comments that still say "cloud" were not swept.

## MILESTONES (decided 2026-12-04)

### M1 — usable, private TUI

| # | Requirement | Status (from source, 2026-12-04; NOT yet verified by running) |
|---|---|---|
| 1 | Startup shows the configured local endpoints and models from `boa-config.json`, lets you pick | believed done: `c406a0ef36`, `b1caf11947` (inline), `0ab81fecb1`, `03b2718186`. Verify by running. |
| 2 | Terminal behaviour plain: no cursor/mouse grabbing, no special selection/copy-paste handling | partly: `626ad030df` (no alt screen, `captures_mouse()` = false). Still present: TUI's own selection/clipboard code (`tui/src/transcript_view/selection.rs`, `tui/src/clipboard_copy/`, `chatwidget/clipboard.rs`), link hover/pointer shapes (`tui/src/tui/link_pointer*`). Check what is still active in inline mode and remove it. |
| 3 | No calls to paid services | largely done (ChatGPT login `f7aaa90577`, cloud `d0be6a66c1`/`38046feff0`, apps MCP `80dfbb36fb`, realtime voice fully deleted `76efb05ba7`..`446094ee29`). Verify with strace. |
| 4 | No telemetry | largely done (Statsig `b7a8eec0ac`, analytics `9ecf2ed4cb`, Sentry `cc82a34e77`, update checks `0cc28acc5f`). Remaining: otel init paths (`tui/src/lib.rs:1760` metrics counter) — check they cannot export. Verify with strace. |
| 5 | No tips, no feedback | tips mostly done (`340bce351b`); `tui/src/tooltips.rs`, `tui/src/app/turn_tips.rs` still exist — check. Feedback: `/feedback` slash command still present (`tui/src/slash_command.rs:73`, `bottom_pane/feedback_note_view.rs`). Remove. |
| 6 | Remote-control features disabled | `/rc` + CLI subcommand gone (daemon removal `0dfe4070de`). App-server still resolves a persisted remote-control mode at startup (`app-server/src/lib.rs:492,879,912`, `RemoteControlStartupMode::ResolvePersisted`). Force it off for the in-process app-server. |

**Baseline test 2026-12-04 (tag `m1-baseline`, release build 19.5 min, 12 GB max RSS, binary
312 MB):** pty run (120x40, fresh CODEX_HOME): picker lists gh200-1/qwen and spark/Nemotron,
trust dialog, reply `pong`, `/quit` exit 0. Escape sequences seen: only `?1004` focus, `?2004`
bracketed paste, `?2026` synchronized update, `?25` cursor; no `?1049`, no mouse modes, no
OSC 8/22/52. strace connect(): gh200-1 (52.60.193.126:443), spark (192.168.1.143:8000), DNS,
127.0.0.1:38047 (not identified, loopback), journal/nscd/D-Bus session bus. Owner's brief
manual check: copy-paste "much better". Open: M1.5, M1.6; "Agent command center" view
(`← for agents`) exists — owner to decide.

| 7 | **Approvals: no prompt storms.** (owner, 2026-12-04, while running agent job 3) Allowed without asking: (a) file edits, reads, grep/rg/sed etc. anywhere in the session CWD and its subdirectories; (b) managing (stop/kill/wait) processes the agent itself spawned. Ask only for anything outside the CWD subtree, or other processes. Today every edit and every `sed -i` asks again, and "don't ask again" is useless because it matches the exact command string. | open. Observed: agent started in `boa-codex` working in sibling worktree `boa-codex-wt/feedback` -> every file edit (`apply_patch`) and shell write prompted. Cause CONFIRMED 2026-12-04: the worktree was outside the agent's CWD/writable roots; after restarting the agent with its CWD in the worktree the prompts stopped. Plan: `~/Software/openai/tmp/jobs/APPROVALS.md` (reviewed). DONE 2026-12-04 (compiled, not yet run): c1+c3 session "don't ask again" per program+subcommand (`a67b9ba190`), b1 `terminate_process` tool (`54d97aff85`), a2 forced rm inside sandbox (this commit's parent chain). Deferred: c2+c4 patch approvals (no apply_patch for local models yet, see M1.8), a3 sandboxed widened retry (measure first), a1 `.git`/`.codex` writable (owner chose to keep protected for now). Original to-do: (2) make the CWD subtree writable + auto-approved by default (no config option needed for the owner); (3) replace exact-string "don't ask again" with something that covers the CWD subtree; (4) allow the agent to signal/kill only its own child processes without approval. Avoidance: no worktrees (see Rules learned the hard way); agents work in their own CWD. |

| 8 | **Local models get real model metadata** (no "Model metadata for `qwen` not found" fallback) | open. Plan: `~/Software/openai/tmp/jobs/MODEL-METADATA.md` (agent job, reviewed 2026-12-04). Local providers have no model catalog (`model-provider-info/src/lib.rs:1007`), so every local model gets `model_info_from_slug` fallback (`models-manager/src/model_info.rs:98`): **no `apply_patch` tool** (`apply_patch_tool_type: None`; registered only if set, `core/src/tools/spec_plan.rs:1387`) -> the model edits files via shell `sed -i`/heredocs (likely part of the approval storms), tool output truncated at 10 KB bytes instead of 10k tokens, context window capped at 272k, model not listed in `/model`, mid-turn model switch refused, Guardian budget capped. Fix (3 hunks): `local_model_info(slug, context_window)` in models-manager, a one-entry catalog for the selected local endpoint in `core/src/config/local_endpoint_catalog.rs`, wired at `core/src/config/mod.rs` (`model_catalog.or_else(...)`). Model origin becomes ExplicitConfig, so the warning and all Synthetic gates go away. |

| 9 | **Status line shows the endpoint host.** Today: `qwen3.8-flash-next default · ~/dir · …`, where `default` is the reasoning-effort label for "no effort set" (`tui/src/chatwidget/status_controls.rs:472`, composed in `status_surfaces.rs:1004-1010`). Wanted: the host of the selected provider's `base_url`, as the first DNS label (`gh200-1`, `luxor`) or the IP when there is no name (`192.168.1.143`). Drop the meaningless `default` for local models. **Also show the current context size**, e.g. `22k/256k ctx` (tokens now in context / endpoint window), in the default status line, not only via `/statusline` (existing items: `context-used` %, `context-remaining` %, `context-window-size`, `used-tokens` = session total; default items `tui/src/chatwidget.rs:480`). Target: `qwen3.8-flash-next · gh200-1 · 22k/256k ctx · ~/dir · <thread>`. | open (owner 2026-12-04). Do together with M1.8 (window comes from the probe). |

| 10 | **Remaining egress closed** (M1.3 follow-up). Audit: `~/Software/openai/tmp/jobs/EGRESS.md` (agent job, reviewed 2026-12-04). Owner decision 2026-12-04: purge or block all of these. **(1)+(2): delete `codex doctor` entirely** (owner: "a dumb feature anyway"; `cli/src/doctor.rs`, `cli/src/doctor/`, its subcommand, tests and snapshots; check for other users of the doctor report first). Details: (1) `codex doctor` update check -> api.github.com / formulae.brew.sh (`cli/src/doctor/updates.rs:35-36`, `cli/src/doctor.rs:452`); (2) `codex doctor` reachability fallback -> chatgpt.com/backend-api (`cli/src/doctor.rs:2633-2643`); (3) `/pets` feature, downloads from persistent.oaistatic.com (`tui/src/pets/`) — delete the feature; (4) MCP file upload to `<chatgpt_base_url>/files` (`core/src/mcp_openai_file.rs:267`) — refuse; (5) bundled sample skills whose scripts fetch developers.openai.com / api.github.com / api.openai.com — drop them; (6) built-in openai / amazon-bedrock / gcp providers and the `"openai"` provider-id fallback (`core/src/config/mod.rs:4278`, `model-provider-info/src/lib.rs:474-492`) — remove, fallback becomes an error; (8) visualization HTML loading scripts from unpkg.com — strip. **Keep** (7): `gh` for status-line PR/branch items (opt-in, useful). | 2026-12-04: (1)+(2) DONE `0f387df1b8` (doctor deleted, agent job + match-arm fix). (4) DONE `48ed506f03`, (5) DONE `58e17e94c9`, (8) DONE `0e23972d62` (agent job, compiled here). (3) `/pets` DONE `3150c70bd9` (agent job, compiled here). **(6) providers: NOT done** — agent documented it (`~/Software/openai/boa-codex-wt/EGRESS-FIX.md`): 92 `built_in_model_providers` refs in 25 files, and `load_default_config_for_test` (72 call sites) relies on the `"openai"` fallback, so making it an error breaks config loading in tests; also a 4th built-in `amazon-bedrock-runtime` exists. Needs its own plan. Leftovers: `Session::openai_file_upload_client_pool` now never read (warning); two insta snapshots list the removed skills (core skill_catalog_deltas, app-server thread_sample). `codex-core --lib --tests` has pre-existing errors in other files (windows_sandbox, config_tests, code_mode, ...): add to M2.0b. 2026-12-04: **(6) providers DONE** (agent job M, commits C1-C6 on `job/providers`, **NOT compiled** — report `~/Software/openai/boa-codex-wt/PROVIDERS.md`). `built_in_model_providers()` is now exactly the `boa-config.json` endpoints, and the `"openai"` provider-id fallback is gone from **five** sites, not three: `core/src/config/mod.rs`, `app-server/src/config_manager.rs` (the `unwrap_or("openai")` the plan found), `app-server/src/config_manager_service_model_providers.rs` (`default_provider_id` becomes `""`), `tui/src/app_server_session/account.rs`, `tui/src/app_server_session/provider_selection.rs` + `tui/src/app/agents_overview.rs`. A config with no endpoint and no `[model_providers]` now fails to load. Closed the name-based hole no earlier document mentioned: `is_openai()` / `is_amazon_bedrock()` / `is_gcp()` switch on the provider **display name**, so `[model_providers.<id>].name` and `boa-config.json` endpoint names may no longer be `OpenAI` / `Amazon Bedrock` / `Amazon Bedrock Runtime` / `Google Cloud Vertex AI`, and `provider.aws` is rejected on every provider. LEFT for M2 (the stacks, not the registry entries): `model-provider/src/{amazon_bedrock,gcp}/*`, `aws-auth`, `login/src/auth/bedrock_*`, `config/src/model_provider_defaults.rs`, features `BedrockSetupWizard`/`GcpSetupWizard`/`IncrementalToolsLegacy{,Gcp}`, `ProviderSettings::{OpenAi,Bedrock,Gcp}` + `BedrockProviderId`/`GcpProviderId` (kept for wire compatibility), `apply_default_gcp_auth`, and the bedrock/gcp test files (`app-server/tests/suite/v2/{bedrock_setup,bedrock_gov_cloud_tests,bedrock_service_tier_tests,gcp_setup_tests,account_gcp}.rs`, the AWS cases in `app-server/tests/suite/v2/account.rs`, `config_requirements_login.rs`, `plugin_list.rs`, `model_list_requirements_tests.rs`, `tui/tests/suite/gov_cloud_guidance_tests.rs`, `cli/tests/login.rs`, `core/tests/suite/builtin_model_catalog.rs`). Also: every test that spawns the real binary with a temp `CODEX_HOME` (31 files in `cli/tests`, plus `app-server/tests/suite/v2`) needs a `boa-config.json` written into that home now. |
| 11 | **`local_endpoints()` caches `boa-config.json` for the whole process** (`model-provider-info/src/lib.rs`, `OnceLock`). A unit test that reads it before redirecting `CODEX_HOME` sees the developer's real `~/.codex/boa-config.json`, and editing the file needs a restart. The test hook added for M1.10(6) (`set_test_local_endpoints` + the `codex-test-provider-support` crate) makes tests independent of the file but does not fix the cache itself. | open |

M1 is done when: release build of `codex` runs the TUI against gh200-1/spark with the picker,
a multi-turn conversation works, text can be selected/copied natively in the terminal, and an
strace run (`connect()`) shows only DNS, gh200-1, spark and loopback.

### M2 — trim further (only after M1)

0b. **DONE 2026-12-04** (`51048ecdf2`, `573429dcab` agent jobs + Statsig assertion fix): `cargo check --all-targets` passes for codex-tui, codex-cli, codex-feedback, and `-p codex-core --lib --tests` passes. Tests not run. Was: **`codex-cli` and `codex-feedback` test targets still do not compile** (pre-existing, found
   2026-12-04): cli/src/main.rs tests (`AbsolutePathBuf`, `Subcommand::RemoteControl`,
   `GenerateTsCommand.prettier`), cli/tests/login.rs, cli/tests/worktree.rs (`backend`), and
   feedback/src/*_tests.rs (Sentry/upload leftovers: `sentry`, `upload_feedback_with_dsn`,
   `UPLOAD_TIMEOUT`, ...). Same fix pattern as M2.0.
0. **DONE 2026-12-04 (`5183b40a53` agent + `113b0705af`): `cargo check -p codex-tui --all-targets` passes, no test warnings. Tests not run (needs a test build).** Was: the `codex-tui` test suite does not compile (found 2026-12-04): `cargo check -p codex-tui
   --all-targets` gives 240 errors, all in tests left behind by the Dec 3 removals (realtime voice
   ~130, Codex Cloud ~60, update checks, ChatGPT login). Until fixed, tests are no safety net for
   TUI changes. Fix: delete the tests of removed features, keep the rest compiling.

1. Plugin deletions (recommendations/install nagging first; see `TODO_STRIP_VERIFY-RECS.md`
   on branch `strip-v1-no-tui`, line numbers there are for that branch).
2. Remote-control features deleted from the code (app-server remote control, remote client,
   remote transports; exec-server remote/server parts per `TODO_STRIP_MAP-EXECSERVER.md` on
   `strip-v1-no-tui`, but the app-server now stays, so its uses must be patched too).

Each M2 step: one commit, `cargo check` + release build + TUI run, before the next.

## SUPERSEDED 2026-12-04: the CLI-only plan below was abandoned (owner wants the TUI). Kept for history.

## PLAN: CLI only (decided 2026-12-03)

Target architecture:

```
codex (cli) -> exec frontend -> core -> local vLLM endpoint
                                     -> exec-server library (LOCAL only: files, processes)
```

Goes: the TUI, the app-server (+ client, transport, remote client, test client), remote
mode (`--remote`), the exec-server *server* (JSON-RPC transport, remote environments,
`codex exec-server` subcommand, `exec-server-cli`). Debug builds: not used; build release only.

Facts this plan rests on (measured 2026-12-03 at `a0b2ea5e81`, non-test `.rs` lines):

| Crate | Lines | Depended on by (Cargo.toml) |
|---|---|---|
| `tui` | 430k | `cli` |
| `core` | 291k | (keep) |
| `app-server` | 70k | `cli`, `exec-server-cli`, `app-server-client` |
| `app-server-protocol` | 39k | `core` (5 files), `thread-store`, `core-plugins`, `core-api`, `analytics`, `external-agent-migration`, `exec`, `cli`, `tui`, app-server crates |
| `app-server-transport` | 17k | `app-server` |
| `app-server-client` | 2.6k | `cli`, `tui`, `exec` |
| `exec-server` | 52k | `core` (67 files), `apply-patch`, `arg0`, `rmcp-client`, `codex-mcp`, `core-plugins`, `ext/*`, `utils/plugins`, ... |
| `exec` | 7k | `cli` |

- `exec` today runs the agent through an in-process app-server
  (`exec/src/lib.rs`: `InProcessAppServerClient::start`), and `--remote` connects to a
  remote app-server instead (`exec/src/lib.rs:271`, `exec/src/remote*`).
- `exec` already reads `boa-config.json` endpoints.
- `core` uses `exec-server` as its file/process layer (`EnvironmentManager`,
  `LOCAL_ENVIRONMENT_ID`, `LOCAL_FS`, `ExecProcess`, ...), so the exec-server **library**
  stays. Only its server/remote/CLI parts are candidates for removal. How cleanly the
  local part separates from the remote part is NOT yet verified: check in step 6.

Steps (one commit each, each gated on `cargo check -p codex-cli --bin codex` succeeding,
plus `--all-targets` for the touched crates; review every tool-generated diff first):

1. **Delete the TUI.** `git rm -r codex-rs/tui` (+ any TUI-only helper crates found via
   reverse deps), drop it from workspace members / `[workspace.dependencies]` / `cli`.
   `codex` with no subcommand runs the exec frontend. Remove CLI subcommands that only
   existed for the TUI (resume picker, etc. — list them in the commit message).
2. **Remove remote mode.** `--remote`, `--remote-auth-token-env`, `exec/src/remote*`,
   `app-server-remote-client`, `resolve_remote_endpoint`.
3. **Rewire `exec` onto `core` directly.** Replace `AppServerClient` / `AppServerEvent`
   with core's own thread/turn API and event stream; approvals become plain `y/n`
   prompts on the terminal. Port only what `exec` actually uses. Biggest step: read how
   `app-server` drives `core` (thread start, turn submit, event loop, approvals, shutdown)
   and do the same calls from `exec`.
4. **Delete the app-server.** `app-server`, `app-server-client`, `app-server-transport`,
   `app-server-test-client`, `app-server` subcommands in `cli`, `exec-server-cli`'s
   app-server parts.
5. **Remove `app-server-protocol` from the remaining users.** `core` uses few types from it
   (`TurnStatus`, `ThreadItemPayload`, `ThreadHistoryBuilder`, `build_turns_from_rollout_items`,
   `ServerNotification`, `ThreadArchivedNotification`): move what is still needed into
   `core`/`protocol` or delete the callers; then same for `thread-store`, `core-plugins`,
   `core-api`, `analytics`, `external-agent-migration`. Delete the crate (+
   `app-server-protocol-noop-macros`) when nothing uses it.
6. **Shrink exec-server to local-only.** Delete `exec-server-cli`, the `codex exec-server`
   subcommand, the JSON-RPC server/transport, remote environments (`REMOTE_ENVIRONMENT_ID`,
   relay, noise_relay, remote fs streams). Keep only what `core` needs to touch the local
   machine. If a part turns out to be strictly needed, keep it and write down why here.
7. **Interactive loop (optional, ask owner first):** `> ` prompt, stream reply, loop.
   Without it `codex "prompt"` is one-shot.
8. **Measure.** Clean release build with `cargo build --release --timings`, binary size,
   `cargo tree` package count; record before/after here. Then strace runtime test (below).

Not decided / later: the "Remaining crates to remove" list below (chatgpt, aws-auth,
agent-identity, workload-identity, backend-client, connectors) and `login`.

## Build hygiene

- No debug builds. `target/debug` was deleted 2026-12-03 (35 GB) and was 48.7 GiB again on
  2026-12-24, in four bursts (Dec 14 19:00, Dec 15 07:00, Dec 23 15:00-18:00) matching the
  `cargo test` / `clippy` logs in `tmp/`. Cargo defaults every command without `--release`
  to the dev profile, and 32.2 GiB of that tree was incremental state for fingerprints that
  no longer exist. Enforced now, see [`BUILDING.md`](BUILDING.md): `build.incremental =
  false` plus `--release`-pinned `b`/`r`/`t`/`cl` aliases in `.cargo/config.toml`,
  release-only `just` recipes, and `local/build.sh` (release build, then
  `local/prune_target.py --apply --drop-profile debug`). Full-word commands still need
  `--release` typed by hand; cargo ignores alias overrides for `build`/`check`/`test`/
  `clippy`/`run`.
- Deleted 2026-12-24 as inherited upstream debris: `.vscode/` (settings, launch, extension
  recommendations) and `scripts/debug-codex.sh`, which came in with `e63f56d6ca`. No editor
  is installed on this machine and the fork never builds debug, so nothing could run them.
  `.gitignore` still carries `.vscode/`, so they stay out if an editor recreates them.
- Runtime tests use the release binary (`cargo build --release -p codex-cli --bin codex`).
- `target/release` was 24 GB with a 1.6 GB `codex` binary (built before V8 was dropped);
  measured 7.9 GB on 2026-12-24.

## History: state before the CLI-only plan (2026-12-03)

- 34 commits since the tag `rust-v0.173.0`, 13 of them on top of `local`
  (`git rev-list --count rust-v0.173.0..HEAD`); every committed step compiles.
- Linux dependency graph: 1040 packages (upstream: 1097). Deleting `app-server-daemon`
  removed no third-party crate from the graph, only the workspace crate itself.
- Last full runtime test (debug build, throwaway `CODEX_HOME`, strace) was after the Codex
  Cloud removal: picker shown, model replies in TUI and `codex exec`, no alternate screen,
  no mouse capture, network only to DNS, gh200-1, the spark probe and loopback.
- After the daemon removal only an offline smoke test ran (that shell had no LAN access):
  TUI starts, the picker lists both endpoints down, Esc exits with
  `Error: no model endpoint selected`, no `app-server-daemon` state appears in
  `CODEX_HOME`, and `codex app-server --help` no longer lists daemon/proxy. Re-run the
  strace test below where gh200-1 and spark are reachable before trusting this build.

### Done: app-server daemon removal

- `git rm -r app-server-daemon`; dropped from the workspace members, `[workspace.dependencies]`
  and `cli/`, `app-server/`, `tui/` Cargo.toml (Cargo.lock updated by cargo).
- CLI: `app-server daemon`/`proxy` subcommands, `app_server_proxy.rs`, `daemon_install.rs`,
  `daemon_telemetry.rs`, `daemon_update_tests.rs`, `maintain_stderr_log`, `run_update_action`
  and the `cli_executable` argument of `handle_app_exit` are gone; `handle_app_exit` now only
  prints exit messages.
- CLI doctor: the whole `app_server.status` row (`cli/src/doctor/background.rs`) deleted with
  its registration in `doctor.rs` and its snapshot.
- TUI: `daemon_startup.rs`, `daemon_recovery.rs`, `daemon_telemetry.rs`, `app/daemon_menu.rs`,
  `app/remote_control.rs`, `update_action.rs` (+ tests) deleted; `/daemon` and `/rc` slash
  commands, daemon/remote-control AppEvents, `AppExitInfo.update_action`, the
  `Cli::daemon_cli_executable`/`App::daemon_cli_executable` plumbing and the warnings-view
  "use /daemon to restart it" hint are gone; startup stays hard-wired to embedded.
- `app-server`: the two tracing writers and `emit_state_db_backup_warning` use
  `std::io::stderr` instead of the daemon log writer.
- Tests that exercised the daemon are gone: `cli/tests/daemon_startup.rs`,
  `cli/tests/daemon_telemetry.rs`, `cli/tests/app_server_daemon*` (plus the `[[test]]` and
  Bazel targets), `tui/tests/suite/daemon_compatibility.rs`, the focus-palette
  auto-start-failure test, and the `"daemon"` backend variant of `cli/tests/worktree.rs`,
  with their snapshots.
- Kept on purpose, for a later pass: the `--no-daemon` flag (now always on),
  `features.daemon_auto_start`, app-server's `--managed-daemon` plus `daemon_recovery`
  shutdown snapshots, `feedback::daemon_log_attachments`, the `app-server-daemon` directory
  names in `app-server-transport`, and the `"codex_app_server_daemon"` client-name string in
  `initialize_processor.rs`.

## Remaining crates to remove

See "Deferred to a later run" near the top for the current list. `workload-identity` and
`user-verification` were removed after build 20.

Also still in the tree:
- Bedrock / GCP model providers (`model-provider-info` built-ins, config validation)
- Realtime voice (OpenAI Realtime API) deleted from `76efb05ba7` through `446094ee29`: TUI state
  machine and keymap, Core engine and session plumbing, app-server RPCs and wire types, `codex-api`
  websocket/WebRTC transports, thread-store frame history, config keys, feature flags. Kept on
  purpose: rollout lines tagged `realtime_item` and the `realtime_active` /
  `realtime_session_end_input` markers plus `tui/src/chatwidget/realtime.rs`, so sessions recorded
  while voice existed still read back. Generated schemas still name the deleted types; see
  `../REALTIME-DELETE.md`.
- Windows enum variants and config (`SandboxType::WindowsRestrictedToken/WindowsMxc`,
  `WindowsSandboxLevel`, `windows_sandbox_*` fields) and `if false { ... }` stubs left by
  `strip_windows.py`
- App-server protocol types for removed RPCs (account/login/cloud): kept as data types on
  purpose; removing them changes the generated JSON/TS schemas

## How to work (tools in `local/`, all run from the repo root)

| Tool | Use |
|---|---|
| `strip_windows.py codex-rs` | regenerate the Windows strip (idempotent) |
| `delete_arms.py <log> codex-rs local [prefix..]` | delete match arms for removed enum variants |
| `rewrite_variant.py Enum::Variant <files>` | turn tests for a removed variant (`matches!`, if-let chains) into constants |
| `stub_impl.py Type <files>` | keep public method signatures, no-op bodies, delete private helpers |
| `delete_items.py local <file> Name fn:method` | delete named items/methods with docs and attributes |
| `fix_imports.py <log> codex-rs [prefix..]` | delete `use` lines reported as unused |
| `remove_dead.py <log> codex-rs local [prefix..]` | delete items reported as never used/constructed |
| `unused_deps.py <crate> [--remove]` | find/remove Cargo deps the crate's sources never mention |

Check command (from `codex-rs/`):
```bash
RUSTUP_TOOLCHAIN=1.99.1 cargo check --offline --config ~/Software/openai/cargo-vendor.toml \
  -p codex-cli --bin codex --message-format=short > ~/Software/openai/tmp/s.log 2>&1
```

Cascade loop: fixed number of rounds of check -> fix_imports -> check -> remove_dead, stopping
only on a compile error. Run `remove_dead.py` ONLY on the log of a check that succeeded.

Runtime test: release build (`cargo build --release -p codex-cli --bin codex`; no debug
builds), then run `codex` under `strace -f -e trace=connect` with a throwaway `CODEX_HOME`
under `~/Software/openai/tmp/run/`. Verify the reply in
`<CODEX_HOME>/sessions/**/rollout-*.jsonl`. Network must only go to DNS, gh200-1, the spark
probe and loopback.

## Rules learned the hard way

- **Worktrees only with the agent's CWD inside them** (owner, 2026-12-04; see "Git worktrees"
  in `~/.claude/CLAUDE.md`). Agents started in `boa-codex` but editing `boa-codex-wt/*` got an
  approval prompt for every edit and command. Default for edit jobs: a branch in the main checkout
  (`git switch -c job/<name>`), one edit job at a time. If a worktree is needed: start the agent
  with `codex -C <worktree>`, and remember each worktree has its own cold `target/`.
  Read-only jobs may run in parallel.

- REVIEW every diff a tool produced before compiling. Bugs found that way:
  `strip_windows.py` swallowing statements after macro blocks; `delete_arms.py`
  deleting a pattern inside `matches!(...)`; `rewrite_variant.py` matching the wrong
  `let` and deleting ~20 lines of unrelated logic.
- When deleting a line, also delete the `#[cfg]`/attribute line above it.
- `git rm` stages immediately. Commit tool changes and code changes separately, and check
  `git diff --cached --stat` before each commit. (Commit `29e9cb1` on `local` contains
  82 crate deletions that belong to the commit before it.)
- Keep >= 25 GB free (`df -h /`); a full disk makes cargo stall silently. Watch long builds
  (last log line, rustc CPU, free disk) instead of assuming they are busy.
- Gate commits on the check: `cargo check ... && git commit ...`, never `;`.
- `cargo check -p codex-cli --bin codex` never compiles test code, so deleting an API leaves
  test callers and dangling `#[path = "..."] mod x;` lines behind silently. After a removal,
  also run `cargo check --all-targets` for the touched crates and fix what your step broke.
- Pre-existing test breakage from earlier commits is still in the tree, so `--all-targets`
  fails for reasons unrelated to the current step: `CloudClient`/`CloudCommand`/`CloudOperation`
  (Codex Cloud), `login_with_api_key`/`REFRESH_TOKEN_URL_OVERRIDE_ENV_VAR` (login strip),
  `UpdateAvailableHistoryCell`/`UpdateAction` (update strip), `windows_mxc_available`
  (Windows strip), `OtelExporterKind::Statsig`. Do not "fix" these by deleting tests unless the
  task is that cleanup.
- Never mass-delete (tests or anything else) on a dirty tree. Commit or stash first, so a bad
  deletion is one `git restore` away. On 2026-12-03 another session deleted 2670 files and
  modified 1565 uncommitted ("remove tests"), including ~66 non-test source files; it was
  discarded with `git restore` back to `a0b2ea5e81`. Test removal, if wanted, is done per
  crate together with the strip step that touches that crate.

## After the strip

1. Release build, strace verification, install. Each release is copied to
   `~/.local/bin/codex-vNN` (NN = `BOA_BUILD_NUMBER`), and the symlink `~/.local/bin/codex`
   is then pointed at that copy:
   `cp codex-rs/target/release/codex ~/.local/bin/codex-vNN && ln -sfn ~/.local/bin/codex-vNN ~/.local/bin/codex`.
2. Update README.md ("What is different from upstream", Build section) for the CLI-only tool.
3. Update `~/Software/openai/.claude/skills/codex-local/SKILL.md` with the final commit series.
