use codex_login::CODEX_API_KEY_ENV_VAR;
use std::path::Path;
use tempfile::TempDir;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;
use wiremock::matchers::path;

pub struct TestCodexExecBuilder {
    home: TempDir,
    cwd: TempDir,
}

impl TestCodexExecBuilder {
    pub fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = assert_cmd::Command::new(
            codex_utils_cargo_bin::cargo_bin("codex-exec")
                .expect("should find binary for codex-exec"),
        );
        cmd.current_dir(self.cwd.path())
            // A suite can run many CLI processes. Each only needs a small runtime.
            .env("TOKIO_WORKER_THREADS", "2")
            .env("CODEX_HOME", self.home.path())
            .env("CODEX_SQLITE_HOME", self.home.path())
            .env(CODEX_API_KEY_ENV_VAR, "dummy");
        cmd
    }
    pub fn cmd_with_server(&self, server: &MockServer) -> assert_cmd::Command {
        // boa-codex: there is no built-in provider and `openai_base_url` selects nothing.
        // `codex exec` probes `GET <base_url>/models` of every `[model_providers.<id>]`
        // that has a `base_url` and uses the first one that serves a model
        // (`exec/src/lib.rs`, "headless runs use the first local endpoint that serves a
        // model"), so declare the mock server as a provider and let it serve one model.
        let mut cmd = self.cmd();
        cmd.arg("-c").arg(provider_override(server));
        // boa-codex (task 16): declaring a block is not permission to dial it. The startup
        // probe contacts only the ids listed in `local_endpoints`, so the harness lists the
        // provider it just declared; without this the run stops with "no endpoint may be
        // probed". A test that names its own provider overrides this with a later `-c`.
        cmd.arg("-c").arg(LOCAL_ENDPOINTS_OVERRIDE);
        cmd
    }

    pub fn cwd_path(&self) -> &Path {
        self.cwd.path()
    }
    pub fn home_path(&self) -> &Path {
        self.home.path()
    }
}

/// The `-c` value that declares `server` as the provider `local-test`, for a test that
/// has to place the flag itself. Also makes the server answer the startup probe.
pub fn provider_override(server: &MockServer) -> String {
    serve_one_model(server);
    let base = format!("{}/v1", server.uri());
    format!(
        "model_providers.local-test={{name=\"Local test endpoint\",base_url={}}}",
        toml_string_literal(&base)
    )
}

/// The `-c` value that lets the startup probe contact `local-test`, the provider id
/// [`provider_override`] declares. Send it next to that flag in a test that places the
/// flags itself; `-c local_endpoints=["<id>"]` again later wins, so a test that declares a
/// provider of its own names that id instead.
pub const LOCAL_ENDPOINTS_OVERRIDE: &str = "local_endpoints=[\"local-test\"]";

/// Model id that the mock server reports to the startup probe.
pub const TEST_EXEC_SERVED_MODEL: &str = "gpt-5.5";

/// Mounts `GET /v1/models` for the endpoint probe. The body also carries an empty
/// `models` list for the model-catalog client, which reads the same path.
///
/// `cmd_with_server` is synchronous and is called from inside tokio tests, so the mount
/// runs on a short-lived runtime of its own.
fn serve_one_model(server: &MockServer) {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build runtime for the models mock")
                    .block_on(
                        Mock::given(method("GET"))
                            .and(path("/v1/models"))
                            .respond_with(ResponseTemplate::new(200).set_body_json(
                                serde_json::json!({
                                    "data": [{"id": TEST_EXEC_SERVED_MODEL, "object": "model"}],
                                    "models": [],
                                }),
                            ))
                            .with_priority(/*p*/ 1)
                            .mount(server),
                    );
            })
            .join()
            .expect("mount the models mock");
    });
}

fn toml_string_literal(value: &str) -> String {
    serde_json::to_string(value).expect("serialize TOML string literal")
}

pub fn test_codex_exec() -> TestCodexExecBuilder {
    TestCodexExecBuilder {
        home: TempDir::new().expect("create temp home"),
        cwd: TempDir::new().expect("create temp cwd"),
    }
}
