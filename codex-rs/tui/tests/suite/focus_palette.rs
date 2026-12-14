use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::fd::FromRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Child;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use anyhow::ensure;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

// Full startup continues after the composer first appears and can be slower under Rosetta in CI.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 30);
const FOCUS_INPUT_TIMEOUT: Duration = Duration::from_secs(/*secs*/ 5);
const FOCUS_PROBE_INPUT: &str = "focus-palette-24527";

#[path = "external_editor_tests.rs"]
mod external_editor;
#[path = "tui_mode_picker_tests.rs"]
mod tui_mode_picker;

#[test]
fn focus_gained_with_unanswered_palette_queries_preserves_immediate_input() -> Result<()> {
    let repo_root = codex_utils_cargo_bin::repo_root()?;
    let codex_home = tempfile::tempdir()?;
    write_test_config(codex_home.path(), &repo_root)?;

    let mut terminal = PtyCodex::start(&repo_root, codex_home, &["--no-alt-screen"])?;
    terminal.wait_for_startup()?;

    let startup_output_len = terminal.output.len();
    let focus_started = Instant::now();
    terminal.write_input(format!("\u{1b}[I{FOCUS_PROBE_INPUT}").as_bytes())?;
    terminal.wait_for_focus_input(FOCUS_PROBE_INPUT, focus_started, startup_output_len)?;

    let delayed_input = format!("{FOCUS_PROBE_INPUT}-delayed");
    let delayed_focus_started = Instant::now();
    terminal.write_input(b"\x1b[I")?;
    terminal.read_output(Duration::from_millis(/*millis*/ 20))?;
    terminal.write_input(delayed_input.as_bytes())?;
    terminal.wait_for_focus_input(&delayed_input, delayed_focus_started, startup_output_len)?;

    Ok(())
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interactive_startup_honors_codex_home_symlink_opt_out() -> Result<()> {
    use core_test_support::responses;
    use wiremock::matchers::body_string_contains;

    core_test_support::skip_if_sandbox!(Ok(()));
    let workspace = tempfile::tempdir()?;
    let workspace_path = workspace.path().canonicalize()?;
    let codex_home = tempfile::tempdir()?;
    let target = tempfile::tempdir()?;
    let visualizations = codex_home.path().join("visualizations");
    std::os::unix::fs::symlink(target.path(), &visualizations)?;
    write_test_config(codex_home.path(), &workspace_path)?;

    let server = responses::start_mock_server().await;
    // Automatic thread-title requests must not consume the tool responses.
    let _title_mock = responses::mount_sse_once_match(
        &server,
        body_string_contains(r#"\"thread_source\":\"system\""#),
        responses::sse(vec![
            responses::ev_assistant_message("title", r#"{"title":"Symlink probe"}"#),
            responses::ev_completed("title"),
        ]),
    )
    .await;
    let _write_mock = responses::mount_sse_once_match(
        &server,
        body_string_contains(r#"\"thread_source\":\"user\""#),
        responses::sse(vec![
            responses::ev_exec_command_call_with_args(
                "write",
                &serde_json::json!({
                    "cmd": "printf ready > ready.txt",
                    "workdir": visualizations,
                    "shell": "/bin/sh",
                    "login": false,
                }),
            ),
            responses::ev_completed("startup"),
        ]),
    )
    .await;
    let completion_mock = responses::mount_sse_once_match(
        &server,
        body_string_contains(r#"\"thread_source\":\"user\""#),
        responses::sse(vec![
            responses::ev_assistant_message("ready", "symlink-opt-out-ready"),
            responses::ev_completed("complete"),
        ]),
    )
    .await;
    let base_url = server.uri();
    let visualizations = toml::Value::String(visualizations.display().to_string());
    let config_path = codex_home.path().join("config.toml");
    let config = std::fs::read_to_string(&config_path)?;
    std::fs::write(
        config_path,
        format!(
            "allow_symlinked_codex_home = true\n\
             sandbox_mode = \"workspace-write\"\n\
             approval_policy = \"never\"\n\
             {config}\n\
             [sandbox_workspace_write]\nwritable_roots = [{visualizations}]\n\
             [model_providers.test]\nname = \"Mock\"\n\
             base_url = \"{base_url}/v1\"\nwire_api = \"responses\"\n\
             requires_openai_auth = false\nsupports_websockets = false\n"
        ),
    )?;

    // A fresh home has no daemon. Writing through the link exercises the embedded server's
    // local executor and its sandbox policy.
    let mut terminal = PtyCodex::start(
        &workspace_path,
        codex_home,
        &[
            "--no-alt-screen",
            "-c",
            "model_provider=\"test\"",
            "Write ready.txt",
        ],
    )?;
    terminal.wait_for_startup()?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        terminal.read_output(Duration::from_millis(/*millis*/ 50))?;
        if terminal.screen_contains("symlink-opt-out-ready") {
            let tool_output = completion_mock
                .function_call_output_text("write")
                .context("missing symlink write tool output")?;
            ensure!(
                tool_output.contains("Process exited with code 0"),
                "{tool_output}"
            );
            assert_eq!(std::fs::read(target.path().join("ready.txt"))?, b"ready");
            return Ok(());
        }
        if terminal.child.try_wait()?.is_some() {
            break;
        }
    }
    bail!(
        "interactive startup did not honor the symlink opt-out; screen:\n{}",
        terminal.screen_contents(),
    );
}

#[test]
fn fullscreen_transcript_can_opt_out_to_terminal_scrollback() -> Result<()> {
    let repo_root = codex_utils_cargo_bin::repo_root()?;
    let codex_home = tempfile::tempdir()?;
    write_test_config(codex_home.path(), &repo_root)?;
    let mut terminal = PtyCodex::start(
        &repo_root,
        codex_home,
        &["-c", "tui.fullscreen_transcript=false"],
    )?;
    terminal.wait_for_startup()?;
    terminal.wait_for_screen("GPT-5.6-Terra")?;
    ensure!(
        !terminal
            .output
            .windows(b"\x1b[?1049h".len())
            .any(|bytes| bytes == b"\x1b[?1049h"),
        "fullscreen opt-out entered the alternate screen"
    );
    Ok(())
}

/// Provider id the spawned Codex probes and selects, the same id the in-process test hook
/// registers (`codex_model_provider_info::TEST_LOCAL_ENDPOINT_ID`).
pub(super) const PTY_ENDPOINT_PROVIDER: &str = "local-test";

/// Model the fixture endpoint serves: the slug every fixture's `model = "gpt-5.6-terra"` names,
/// so the header keeps showing "GPT-5.6-Terra" after the endpoint picks the model.
pub(super) const PTY_SERVED_MODEL: &str = "gpt-5.6-terra";

/// Marks the two blocks this harness writes, so restarting a test with the same `CODEX_HOME`
/// replaces them instead of appending a second `[model_providers.local-test]` table.
const SELECTION_BEGIN: &str = "# >>> pty endpoint selection >>>";
const SELECTION_END: &str = "# <<< pty endpoint selection <<<";
const PROVIDER_BEGIN: &str = "# >>> pty endpoint <<<";
const PROVIDER_END: &str = "# <<< pty endpoint <<<";

/// A local OpenAI-compatible endpoint that answers `GET /v1/models`, which is what the startup
/// probe asks a configured provider before the session can begin.
///
/// boa-codex opens the "Select a model endpoint" picker at startup and does not continue until an
/// endpoint that is *up and serving a model* is picked, and with `oss_provider` naming one
/// endpoint it still requires that endpoint to answer ("the local endpoint is not serving a
/// model"). So the port 9 (discard) endpoint that a config-only test can get away with
/// (`cli/tests/common/mod.rs`) stops a PTY test before its first screen.
/// `core/tests/common/test_codex_exec.rs::serve_one_model` is the same fixture for `codex exec`.
pub(super) struct LocalEndpoint {
    address: std::net::SocketAddr,
    base_url: String,
    stop: Arc<AtomicBool>,
    server: Option<thread::JoinHandle<()>>,
}

impl LocalEndpoint {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .context("bind a local model endpoint for the spawned Codex")?;
        let address = listener.local_addr()?;
        let base_url = format!("http://{address}/v1");
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let body = format!(
                    "{{\"data\":[{{\"id\":\"{PTY_SERVED_MODEL}\",\"object\":\"model\"}}],\"models\":[]}}"
                );
                let length = body.len();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {length}\r\nConnection: close\r\n\r\n{body}"
                );
                while !stop.load(Ordering::Relaxed) {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return;
                    };
                    // Read the request before answering, so the client is not reset mid-request.
                    let mut byte = [0_u8; 1];
                    let mut header = Vec::new();
                    while let Ok(1) = stream.read(&mut byte) {
                        header.push(byte[0]);
                        if header.ends_with(b"\r\n\r\n") || header.len() > 8192 {
                            break;
                        }
                    }
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
            })
        };
        Ok(Self {
            address,
            base_url,
            stop,
            server: Some(server),
        })
    }

    /// The provider table the probe reads.
    fn provider_block(&self) -> String {
        let base_url = &self.base_url;
        format!(
            "{PROVIDER_BEGIN}\n[model_providers.{PTY_ENDPOINT_PROVIDER}]\n\
             name = \"Local test endpoint\"\nbase_url = \"{base_url}\"\n{PROVIDER_END}\n"
        )
    }
}

impl Drop for LocalEndpoint {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address); // wake the parked `accept`
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// Drop a marked block written by an earlier run of this harness.
fn without_block(config: &str, begin: &str, end: &str) -> String {
    let mut kept = String::new();
    let mut inside = false;
    for line in config.lines() {
        if line == begin {
            inside = true;
        } else if line == end {
            inside = false;
        } else if !inside {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// Point the spawned Codex at an endpoint it may probe, keeping the test's own configuration.
///
/// `oss_provider` is what skips the picker (`tui/src/startup_orchestration.rs`), so it has to
/// name an endpoint that serves a model. A test that brings its own mock model server declares
/// `local-test` at that server and answers the probe with `serve_probe_model`; everything else
/// gets the harness endpoint. Root keys are written first and the provider table last, because
/// a key may not follow a table header and a table header ends whatever preceded it.
fn startup_endpoint_config(codex_home: &Path) -> Result<Option<LocalEndpoint>> {
    let path = codex_home.join("config.toml");
    let written = match std::fs::read_to_string(&path) {
        Ok(written) => written,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).context("read the Codex home of the spawned Codex"),
    };
    let test_owns_endpoint = without_block(&written, PROVIDER_BEGIN, PROVIDER_END)
        .contains(&format!("[model_providers.{PTY_ENDPOINT_PROVIDER}]"));
    let endpoint = if test_owns_endpoint {
        None
    } else {
        let endpoint = LocalEndpoint::start()?;
        std::fs::write(
            &path,
            format!(
                "{}\n{}",
                without_block(&written, PROVIDER_BEGIN, PROVIDER_END),
                endpoint.provider_block()
            ),
        )
        .context("append the harness model endpoint to the spawned Codex configuration")?;
        Some(endpoint)
    };
    let written = std::fs::read_to_string(&path)?;
    let selection = if written.contains("oss_provider") {
        String::new()
    } else {
        format!(
            "{SELECTION_BEGIN}\nlocal_endpoints = [\"{PTY_ENDPOINT_PROVIDER}\"]\n\
             oss_provider = \"{PTY_ENDPOINT_PROVIDER}\"\n{SELECTION_END}\n"
        )
    };
    if !selection.is_empty() {
        std::fs::write(
            &path,
            format!(
                "{selection}{}",
                without_block(&written, SELECTION_BEGIN, SELECTION_END)
            ),
        )
        .context("select the model endpoint for the spawned Codex")?;
    }
    Ok(endpoint)
}

/// Answer the startup probe from a test's own mock server, so `oss_provider` may name it. The
/// priority beats the empty `/models` answer `responses::start_mock_server()` mounts by default.
pub(super) async fn serve_probe_model(server: &wiremock::MockServer) {
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/v1/models"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{"id": PTY_SERVED_MODEL, "object": "model"}],
                "models": [],
            })),
        )
        .with_priority(/*p*/ 1)
        .mount(server)
        .await;
}

pub(super) struct PtyCodex {
    master: File,
    // Held so the pseudo-terminal stays open for as long as the reader does.
    _slave: File,
    child: Child,
    parser: vt100::Parser,
    output: Vec<u8>,
    cursor_answered: bool,
    palette_answered: bool,
    keyboard_answered: bool,
    /// The parent-folder question currently on screen, and what the harness already did about it.
    parent_item_question: Option<OpenParentItemQuestion>,
    _codex_home: TempDir,
    /// Kept for as long as the child, which probes it at startup.
    _endpoint: Option<LocalEndpoint>,
}

/// How long a parent-folder question must stay on screen before the harness answers it. Opening
/// the question drops whatever input typed before it appeared, and that drain keeps reading
/// while input keeps arriving (`tui/src/tui/input_boundary.rs`), so an answer typed at once can
/// be thrown away. The drain ends about 10 ms after stdin goes quiet.
const PARENT_ITEM_ANSWER_AFTER: Duration = Duration::from_millis(/*millis*/ 150);

/// Answers the harness will send for one question before it gives up. Without an upper bound a
/// question the harness mis-reads would keep typing `n` into the composer later in the test.
const PARENT_ITEM_MAX_ANSWERS: u8 = 3;

/// The parent-folder question the harness is waiting on.
struct OpenParentItemQuestion {
    /// What question this is: which item, and of how many. A redraw of the same question keeps
    /// the same signature, the next item does not get a second answer by accident.
    signature: String,
    first_seen: Instant,
    answers: u8,
    /// Output length when the harness last answered, so a retry waits for the child to draw.
    output_len_at_answer: usize,
}

impl PtyCodex {
    pub(super) fn start(
        repo_root: &Path,
        codex_home: TempDir,
        extra_args: &[&str],
    ) -> Result<Self> {
        let codex = codex_utils_cargo_bin::cargo_bin("codex-tui")
            .or_else(|_| codex_utils_cargo_bin::cargo_bin("codex"))?;
        Self::start_binary(
            &codex, repo_root, codex_home, extra_args, /*editor*/ None,
        )
    }

    /// Include the CLI dispatch futures when testing production stack headroom.
    pub(super) fn start_cli(
        repo_root: &Path,
        codex_home: TempDir,
        extra_args: &[&str],
    ) -> Result<Self> {
        let codex = codex_utils_cargo_bin::cargo_bin("codex")
            .context("build codex-cli and set CARGO_BIN_EXE_codex to its executable")?;
        Self::start_binary(
            &codex, repo_root, codex_home, extra_args, /*editor*/ None,
        )
    }

    fn start_binary(
        codex: &Path,
        repo_root: &Path,
        codex_home: TempDir,
        extra_args: &[&str],
        editor: Option<&Path>,
    ) -> Result<Self> {
        let mut master_fd = -1;
        let mut slave_fd = -1;
        let mut window_size = libc::winsize {
            ws_row: 32,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };

        // SAFETY: `openpty` initializes both file descriptors on success, and the supplied window
        // size remains valid for the duration of the call.
        let result = unsafe {
            libc::openpty(
                &mut master_fd,
                &mut slave_fd,
                /*name*/ std::ptr::null_mut(),
                /*termp*/ std::ptr::null_mut(),
                &raw mut window_size,
            )
        };
        if result == -1 {
            return Err(std::io::Error::last_os_error()).context("open focus-test pseudo-terminal");
        }

        // SAFETY: a successful `openpty` transfers ownership of both unique file descriptors.
        let master = File::from(unsafe { OwnedFd::from_raw_fd(master_fd) });
        // SAFETY: `slave_fd` is the second unique descriptor initialized by `openpty`.
        let slave = File::from(unsafe { OwnedFd::from_raw_fd(slave_fd) });
        let stdin = slave.try_clone().context("clone pseudo-terminal stdin")?;
        let stdout = slave.try_clone().context("clone pseudo-terminal stdout")?;

        // The spawned binary reads its model endpoints from `$CODEX_HOME/config.toml`, which the
        // test has already written: extend that file, never replace it, or every setting the test
        // chose (model, project trust, `[tui]`, MCP servers) disappears before startup.
        let endpoint = startup_endpoint_config(codex_home.path())?;

        let mut command = Command::new(codex);
        if let Some(editor) = editor {
            command.env("VISUAL", editor);
        }
        let child = command
            .args(extra_args)
            .arg("-C")
            .arg(repo_root)
            .env("TERM", "xterm-256color")
            // This PTY answers its own capability probes; it is not inside the caller's mux.
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("STY")
            .env("TERM_PROGRAM", "kitty")
            .env_remove("TERM_PROGRAM_VERSION")
            // Exercise the fixture's login state even on hosts configured with workload identity.
            .env_remove(codex_protocol::shell_environment::OPENAI_FEDERATION_RULE_ID_ENV_VAR)
            .env_remove(codex_protocol::shell_environment::OPENAI_IDENTITY_TOKEN_FILE_ENV_VAR)
            .env("OPENAI_API_KEY", "focus-palette-test")
            .env("CODEX_HOME", codex_home.path())
            .stdin(stdin)
            .stdout(stdout)
            .stderr(slave.try_clone()?)
            .spawn()
            .context("start Codex in focus-test pseudo-terminal")?;

        Ok(Self {
            master,
            _slave: slave,
            child,
            parser: vt100::Parser::new(
                /*rows*/ 32, /*cols*/ 120, /*scrollback_len*/ 0,
            ),
            output: Vec::new(),
            cursor_answered: false,
            palette_answered: false,
            keyboard_answered: false,
            parent_item_question: None,
            _codex_home: codex_home,
            _endpoint: endpoint,
        })
    }

    pub(super) fn wait_for_startup(&mut self) -> Result<()> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        while Instant::now() < deadline {
            self.read_output(Duration::from_millis(/*millis*/ 50))?;
            self.answer_startup_queries()?;

            if self.palette_answered && self.screen_contains("Boa-Codex") {
                return Ok(());
            }

            if let Some(status) = self.child.try_wait()? {
                bail!(
                    "Codex exited before the focus test started ({status}); screen:\n{}",
                    self.screen_contents(),
                );
            }
        }

        bail!(
            "Codex did not initialize within {:?}; screen:\n{}",
            STARTUP_TIMEOUT,
            self.screen_contents(),
        );
    }

    fn wait_for_focus_input(
        &mut self,
        input: &str,
        focus_started: Instant,
        startup_output_len: usize,
    ) -> Result<()> {
        while focus_started.elapsed() < FOCUS_INPUT_TIMEOUT {
            self.read_output(Duration::from_millis(/*millis*/ 20))?;
            let focus_output = &self.output[startup_output_len..];
            ensure!(
                !contains_bytes(focus_output, b"\x1b]10;?")
                    && !contains_bytes(focus_output, b"\x1b]11;?"),
                "focus regain queried terminal colors after the startup palette was cached",
            );
            if self.screen_contains(input) {
                return Ok(());
            }
        }

        bail!(
            "focus-time palette refresh blocked or discarded {input:?} for more than {:?}; \
             screen:\n{}",
            FOCUS_INPUT_TIMEOUT,
            self.screen_contents(),
        );
    }

    fn answer_startup_queries(&mut self) -> Result<()> {
        if !self.cursor_answered && contains_bytes(&self.output, b"\x1b[6n") {
            self.write_input(b"\x1b[1;1R")?;
            self.cursor_answered = true;
        }

        if !self.keyboard_answered && contains_bytes(&self.output, b"\x1b[c") {
            if contains_bytes(&self.output, b"\x1b[?u") {
                self.write_input(b"\x1b[?7u")?;
            }
            self.write_input(b"\x1b[?1;2c")?;
            self.keyboard_answered = true;
        }

        if !self.palette_answered
            && contains_bytes(&self.output, b"\x1b]10;?")
            && contains_bytes(&self.output, b"\x1b]11;?")
        {
            self.write_input(b"\x1b]10;rgb:ffff/ffff/ffff\x1b\\\x1b]11;rgb:0000/0000/0000\x1b\\")?;
            self.palette_answered = true;
        }

        Ok(())
    }

    pub(super) fn read_output(&mut self, timeout: Duration) -> Result<()> {
        self.read_terminal_output(timeout)?;
        // Every wait goes through here, so the parent-folder question is answered however the
        // test reads the terminal.
        self.answer_parent_item_question()
    }

    fn read_terminal_output(&mut self, timeout: Duration) -> Result<()> {
        let timeout_ms = timeout.as_millis().min(libc::c_int::MAX as u128) as libc::c_int;
        let mut descriptor = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };

        // SAFETY: `descriptor` points to one initialized poll descriptor.
        let ready = unsafe {
            libc::poll(&mut descriptor, /*nfds*/ 1, timeout_ms)
        };
        if ready == -1 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(error).context("poll focus-test pseudo-terminal");
        }
        if ready == 0 || descriptor.revents & libc::POLLIN == 0 {
            return Ok(());
        }

        let mut chunk = [0_u8; 8192];
        let count = self.master.read(&mut chunk)?;
        self.output.extend_from_slice(&chunk[..count]);
        self.parser.process(&chunk[..count]);
        Ok(())
    }

    pub(super) fn write_input(&mut self, bytes: &[u8]) -> Result<()> {
        self.master.write_all(bytes)?;
        self.master.flush()?;
        Ok(())
    }

    pub(super) fn screen_contains(&self, text: &str) -> bool {
        self.parser.screen().contents().contains(text)
    }

    pub(super) fn screen_contents(&self) -> String {
        self.parser.screen().contents()
    }

    /// Answers the parent-folder question with `n`, once per question.
    ///
    /// boa-codex asks before it loads a `.codex` folder or an `AGENTS.md` found above the cwd
    /// (`tui/src/parent_items.rs`), and a PTY test's temp dirs sit under whatever the machine has
    /// above them (`/tmp/.codex` on one host, `~/.codex` on another, and nothing on a third), so
    /// without an answer the startup screen the test waits for never appears and the result
    /// depends on the host. Nothing here belongs to the test, so the harness answers `n`: the
    /// same thing the product records when nobody answers. The question is still asked, and a
    /// test that wants an item loaded answers `y` itself.
    fn answer_parent_item_question(&mut self) -> Result<()> {
        let Some(signature) = parent_item_question_on_screen(&self.parser.screen().contents())
        else {
            self.parent_item_question = None;
            return Ok(());
        };
        let output_len = self.output.len();
        let open = || OpenParentItemQuestion {
            signature: signature.clone(),
            first_seen: Instant::now(),
            answers: 0,
            output_len_at_answer: 0,
        };
        let answer_now = match &mut self.parent_item_question {
            // A different question is a different item: the answer to the previous one landed.
            Some(question) if question.signature == signature => {
                let due = parent_item_answer_is_due(
                    question.first_seen.elapsed(),
                    question.answers,
                    output_len > question.output_len_at_answer,
                );
                if due {
                    question.answers += 1;
                    question.output_len_at_answer = output_len;
                }
                due
            }
            slot => {
                *slot = Some(open());
                false
            }
        };
        if answer_now {
            self.write_input(b"n")?;
        }
        Ok(())
    }

    pub(super) fn wait_for_screen(&mut self, text: &str) -> Result<()> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        while Instant::now() < deadline {
            self.read_output(Duration::from_millis(/*millis*/ 50))?;
            self.answer_startup_queries()?;
            if self.screen_contains(text) {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                bail!("Codex exited while waiting for {text:?} ({status})");
            }
        }
        bail!("missing {text:?}; screen:\n{}", self.screen_contents())
    }

    pub(super) fn ensure_running(&mut self) -> Result<()> {
        ensure!(
            self.child.try_wait()?.is_none(),
            "Codex exited unexpectedly; screen:\n{}",
            self.screen_contents()
        );
        Ok(())
    }
}

impl Drop for PtyCodex {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn contains_bytes(buffer: &[u8], needle: &[u8]) -> bool {
    buffer.windows(needle.len()).any(|window| window == needle)
}

/// The parent-folder question on the screen, as `"<which> of <total> <path>"`, or `None` while no
/// question is open. `tui/src/parent_items.rs` draws the count on the first line and the path on
/// the next non-empty line; both change from one item to the next, and neither changes when the
/// same question is redrawn.
fn parent_item_question_on_screen(screen: &str) -> Option<String> {
    const HEAD: &str = "Found in a parent folder (";
    let mut lines = screen.lines();
    let head = lines.find(|line| line.contains(HEAD))?;
    let count = head
        .split_once(HEAD)?
        .1
        .split(')')
        .next()
        .filter(|count| !count.is_empty())?
        .to_string();
    let path = lines
        .map(str::trim)
        .find(|line| !line.is_empty())?
        .to_string();
    Some(format!("{count} {path}"))
}

/// Whether the harness may answer now: `elapsed` since the question first appeared, `answers`
/// sent for it so far, and whether the child drew anything since the last answer.
///
/// Opening a question drops input typed before it appeared, and that drain keeps reading while
/// input keeps arriving (`tui/src/tui/input_boundary.rs`), so the first answer waits the drain
/// out. A retry needs a fresh draw: a question that is still on screen after the child has drawn
/// again was not answered, and one that is unchanged since the answer needs nothing.
fn parent_item_answer_is_due(
    elapsed: Duration,
    answers: u8,
    drawn_since_answer: bool,
) -> bool {
    if answers >= PARENT_ITEM_MAX_ANSWERS {
        return false;
    }
    let wait = PARENT_ITEM_ANSWER_AFTER * u32::from(answers + 1);
    elapsed >= wait && (answers == 0 || drawn_since_answer)
}

#[test]
fn parent_item_question_is_answered_once_after_the_input_drain() {
    let question = "Found in a parent folder (1 of 2):\n\n  /tmp/.codex\n\nwarning\n\nanswer\n";
    assert_eq!(
        parent_item_question_on_screen(question),
        Some("1 of 2 /tmp/.codex".to_string())
    );
    // A redraw of the same item is the same question, the next item is not.
    assert_eq!(
        parent_item_question_on_screen(&question.replace("(1 of 2)", "(2 of 2)")),
        Some("2 of 2 /tmp/.codex".to_string())
    );
    assert_eq!(parent_item_question_on_screen("Boa-Codex\nready"), None);

    // Not before the input drain ends, once after it, and at most `PARENT_ITEM_MAX_ANSWERS` times.
    assert!(!parent_item_answer_is_due(
        Duration::from_millis(/*millis*/ 50),
        /*answers*/ 0,
        /*drawn_since_answer*/ false
    ));
    assert!(parent_item_answer_is_due(
        PARENT_ITEM_ANSWER_AFTER,
        /*answers*/ 0,
        /*drawn_since_answer*/ false
    ));
    // A retried answer waits for the child to draw, so an answer that did land is not repeated.
    assert!(!parent_item_answer_is_due(
        Duration::from_millis(/*millis*/ 600),
        /*answers*/ 1,
        /*drawn_since_answer*/ false
    ));
    assert!(parent_item_answer_is_due(
        Duration::from_millis(/*millis*/ 600),
        /*answers*/ 1,
        /*drawn_since_answer*/ true
    ));
    assert!(!parent_item_answer_is_due(
        Duration::from_secs(/*secs*/ 60),
        PARENT_ITEM_MAX_ANSWERS,
        /*drawn_since_answer*/ true
    ));
}


pub(super) fn write_test_config_with_bundled_models(
    codex_home: &Path,
    repo_root: &Path,
) -> Result<()> {
    write_test_config(codex_home, repo_root)?;
    // Model fetches must not delay the startup screens this PTY is waiting for.
    let catalog = codex_home.join("models.json");
    std::fs::write(
        &catalog,
        serde_json::to_vec(&codex_models_manager::bundled_models_response()?)?,
    )?;
    let catalog = serde_json::to_string(&catalog)?;
    let path = codex_home.join("config.toml");
    let config = std::fs::read_to_string(&path)?;
    std::fs::write(path, format!("model_catalog_json = {catalog}\n{config}"))?;
    Ok(())
}

pub(super) fn write_test_config(codex_home: &Path, repo_root: &Path) -> Result<()> {
    let repo_root = repo_root.display();
    let config = format!(
        "model = \"gpt-5.6-terra\"\nmodel_provider = \"openai\"\n\
         suppress_unstable_features_warning = true\nanalytics.enabled = false\n\
         features.daemon_auto_start = false\n\
         notice.model_migrations.\"gpt-5.6-terra\" = \"gpt-6-sol\"\n\n\
         [projects.\"{repo_root}\"]\ntrust_level = \"trusted\"\n"
    );
    std::fs::write(codex_home.join("config.toml"), config)
        .context("write focus-test Codex configuration")?;
    std::fs::write(
        codex_home.join("auth.json"),
        r#"{"OPENAI_API_KEY":"focus-palette-test","tokens":null,"last_refresh":null}"#,
    )
    .context("write focus-test API-key authentication")
}

#[test]
fn no_daemon_skips_startup_and_discovery() -> Result<()> {
    for running in [false, true] {
        let workspace = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        write_test_config(home.path(), workspace.path())?;
        let config = home.path().join("config.toml");
        let contents = std::fs::read_to_string(&config)?;
        std::fs::write(
            config,
            contents.replace("features.daemon_auto_start = false\n", ""),
        )?;
        let socket_path = codex_app_server_client::app_server_control_socket_path(home.path())?;
        std::fs::create_dir_all(socket_path.as_path().parent().unwrap())?;
        let listener = if running {
            let listener = std::os::unix::net::UnixListener::bind(socket_path.as_path())?;
            listener.set_nonblocking(true)?;
            Some(listener)
        } else {
            None
        };
        let mut terminal = PtyCodex::start(workspace.path(), home, &[])?;
        terminal.wait_for_startup()?;
        terminal.write_input(b"/status")?;
        terminal.wait_for_screen("show current session configuration")?;
        terminal.read_output(Duration::from_millis(/*millis*/ 200))?;
        terminal.write_input(b"\r")?;
        terminal.wait_for_screen("Model:")?;
        ensure!(
            !terminal
                ._codex_home
                .path()
                .join("app-server-daemon")
                .exists()
        );
        if let Some(listener) = listener {
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
        ensure!(
            !String::from_utf8_lossy(&terminal.output)
                .contains("Running without the shared background server")
        );
    }
    Ok(())
}

