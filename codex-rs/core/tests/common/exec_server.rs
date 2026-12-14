//! Shared native exec-server process fixture; dropping it stops the child process.

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use std::io;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::BufReader;
use tokio::process::Child;
use tokio::process::ChildStderr;
use tokio::process::ChildStdout;
use tokio::process::Command;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio::time::timeout;

const EXEC_SERVER_START_TIMEOUT: Duration = Duration::from_secs(30);
/// Grace period used to collect the child's last stderr lines before reporting them.
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// Bound on the stderr kept for startup diagnostics.
const MAX_CAPTURED_STDERR: usize = 64 * 1024;
/// Set at startup only: the fixture reads it once, when it builds its runtime paths.
#[cfg(target_os = "linux")]
const CODEX_LINUX_SANDBOX_EXE_ENV_VAR: &str = "CODEX_TEST_LINUX_SANDBOX_EXE";

pub struct ExecServerProcess {
    _codex_home: TempDir,
    child: Child,
    _stdout: BufReader<ChildStdout>,
    /// Tail of the child's stderr, kept so a failed startup can report why it exited.
    _stderr: StderrTranscript,
    /// Reader that keeps the child's stderr pipe empty while the process runs.
    stderr_reader: Option<JoinHandle<()>>,
    pub websocket_url: String,
}

impl ExecServerProcess {
    pub async fn start() -> Result<Self> {
        Self::start_with_env(&[]).await
    }

    pub async fn start_with_env(env: &[(&str, &str)]) -> Result<Self> {
        let codex_home = TempDir::new()?;
        let mut command = Command::new(exec_server_program()?);
        configure_linux_sandbox_exe(&mut command)?;
        command.envs(env.iter().copied());
        Self::start_command(command, codex_home).await
    }

    pub async fn start_with_version(version: &str) -> Result<Self> {
        Self::start_with_version_and_home(version, TempDir::new()?).await
    }

    pub async fn start_with_version_and_home(version: &str, codex_home: TempDir) -> Result<Self> {
        let package = codex_home.path().join("package");
        let bin = package.join("bin");
        std::fs::create_dir_all(&bin)?;
        let executable = bin.join(format!("exec-server{}", std::env::consts::EXE_SUFFIX));
        codex_utils_cargo_bin::copy_executable(&exec_server_program()?, &executable)?;
        std::fs::write(
            package.join("codex-package.json"),
            serde_json::to_vec(&serde_json::json!({"version": version}))?,
        )?;
        let mut command = Command::new(executable);
        configure_linux_sandbox_exe(&mut command)?;
        // V2 must not discover skills installed in the developer's home directory.
        command
            .env("HOME", codex_home.path())
            .env("USERPROFILE", codex_home.path());
        Self::start_command(command, codex_home).await
    }

    async fn start_command(mut command: Command, codex_home: TempDir) -> Result<Self> {
        let stderr = StderrTranscript::default();
        let mut child = command
            .env("CODEX_HOME", codex_home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let child_stderr = child
            .stderr
            .take()
            .context("exec-server stderr should be piped")?;
        let mut stderr_reader = Some(spawn_stderr_reader(child_stderr, stderr.clone()));
        let stdout = child
            .stdout
            .take()
            .context("exec-server stdout should be piped")?;
        let mut stdout = BufReader::new(stdout);
        let deadline = Instant::now() + EXEC_SERVER_START_TIMEOUT;
        let websocket_url = loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("timed out waiting for exec-server listen URL")?;
            let mut line = String::new();
            let bytes_read = match timeout(remaining, stdout.read_line(&mut line)).await {
                Ok(bytes_read) => bytes_read?,
                Err(_) => bail!(
                    "timed out reading exec-server listen URL: {}",
                    stderr.collected(stderr_reader.take()).await
                ),
            };
            if bytes_read == 0 {
                bail!(
                    "exec-server exited before printing its listen URL: {}",
                    stderr.collected(stderr_reader.take()).await
                );
            }
            let line = line.trim();
            if line.starts_with("ws://") {
                break line.to_string();
            }
        };

        Ok(Self {
            _codex_home: codex_home,
            child,
            _stdout: stdout,
            _stderr: stderr,
            stderr_reader,
            websocket_url,
        })
    }
}

impl Drop for ExecServerProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        if let Some(reader) = self.stderr_reader.take() {
            reader.abort();
        }
    }
}

/// boa-codex has no `codex exec-server` subcommand, so a test starts the standalone
/// exec-server fixture, which listens on `ws://127.0.0.1:0` without any arguments.
fn exec_server_program() -> Result<PathBuf> {
    codex_utils_cargo_bin::cargo_bin("exec-server").context(
        "exec-server fixture is not built; run `cargo build -p codex-app-server --bin exec-server` \
         or test the whole workspace",
    )
}

/// Gives the fixture a Linux sandbox helper it can actually execute.
///
/// A restricted permission profile can only be enforced with one: with no helper the exec-server
/// fails while preparing the sandbox and answers `invalid input parameter` before reading or
/// writing anything, and with a helper that is not a helper - the test binary, which is what a
/// `current_exe()` fallback offers - the child runs libtest, dies on `--sandbox-policy-cwd`, and
/// the executor reports an unexplained I/O error instead. Hence
/// [`crate::child_linux_sandbox_exe`] rather than [`crate::find_codex_linux_sandbox_exe`]. Set
/// before the caller's environment, so `start_with_env` still wins.
#[cfg(target_os = "linux")]
fn configure_linux_sandbox_exe(command: &mut Command) -> Result<()> {
    if std::env::var_os(CODEX_LINUX_SANDBOX_EXE_ENV_VAR).is_none() {
        match crate::child_linux_sandbox_exe() {
            Some(exe) => {
                command.env(CODEX_LINUX_SANDBOX_EXE_ENV_VAR, exe);
            }
            None => eprintln!(
                "WARNING: no codex-linux-sandbox is available, so this exec-server cannot \
                 enforce a restricted permission profile and every sandboxed file operation it \
                 is asked for will fail"
            ),
        }
    }
    Ok(())
}

/// macOS enforces a permission profile in the exec-server process itself and needs no helper.
#[cfg(not(target_os = "linux"))]
fn configure_linux_sandbox_exe(_command: &mut Command) -> Result<()> {
    Ok(())
}

/// Drains the child's stderr so it cannot block, and keeps the tail for startup errors.
/// The child's logs still reach the test output, as they did with an inherited stderr.
fn spawn_stderr_reader(mut stderr: ChildStderr, transcript: StderrTranscript) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut buffer = vec![0_u8; 8 * 1024];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    transcript.record(&buffer[..read]);
                    let _ = io::stderr().write_all(&buffer[..read]);
                }
            }
        }
    })
}

#[derive(Clone, Default)]
struct StderrTranscript(Arc<Mutex<Vec<u8>>>);

impl StderrTranscript {
    fn record(&self, chunk: &[u8]) {
        let mut transcript = self.0.lock().expect("exec-server stderr transcript");
        transcript.extend_from_slice(chunk);
        let overflow = transcript.len().saturating_sub(MAX_CAPTURED_STDERR);
        transcript.drain(..overflow);
    }

    /// Waits briefly for the reader to finish, then reports what the child printed.
    async fn collected(&self, reader: Option<JoinHandle<()>>) -> String {
        if let Some(reader) = reader {
            let _ = timeout(STDERR_DRAIN_TIMEOUT, reader).await;
        }
        self.text()
    }

    fn text(&self) -> String {
        let transcript = self.0.lock().expect("exec-server stderr transcript");
        let text = String::from_utf8_lossy(&transcript);
        match text.trim() {
            text if text.is_empty() => "<no stderr>".to_string(),
            text => text.to_string(),
        }
    }
}
