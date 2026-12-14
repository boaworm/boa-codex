//! Shared by the integration tests that launch the `codex` binary with a temporary
//! `CODEX_HOME`.
#![allow(dead_code)]

use std::path::Path;

use tempfile::TempDir;

/// A temporary `CODEX_HOME` that does not live inside the process temp dir.
///
/// A release build of `codex` refuses to create its `apply_patch` PATH alias under the temp
/// dir (`arg0/src/lib.rs`) and prints `WARNING: proceeding, even though we could not create
/// PATH aliases: ...` when `$CODEX_HOME` is there - which is where `TempDir::new` puts it.
/// The line carries a machine-specific path and lands in every stderr a test compares
/// verbatim. Cargo's scratch dir for integration tests is writable and is not the temp dir,
/// so the alias is created quietly.
pub fn test_codex_home() -> std::io::Result<TempDir> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(root)?;
    TempDir::new_in(root)
}

/// boa-codex: every command that loads a `Config` needs a model provider, and the only
/// source is a `[model_providers.<id>]` table. Port 9 (discard) is unroutable on
/// purpose, like the in-process test hook `set_test_local_endpoints`, so a test that
/// forgets to point at its own mock server fails fast instead of reaching something real.
const PROVIDER_TABLE: &str = "[model_providers.local-test]\nname = \"Local test endpoint\"\n\
     base_url = \"http://127.0.0.1:9/v1\"\n";

/// boa-codex (task 16): a `[model_providers.<id>]` block is not yet a choice. Only an id the
/// user listed in `local_endpoints` may become the provider a session runs on, so a home with
/// the block alone still fails with "no model provider is configured". This is the line that
/// error message asks for.
const LOCAL_ENDPOINTS: &str = "local_endpoints = [\"local-test\"]\n";

/// The same provider as a `-c` value, for a test that asserts on what the command leaves
/// in `config.toml`, or that rewrites the file between commands.
pub const PROVIDER_OVERRIDE: &str =
    "model_providers.local-test={name=\"Local test endpoint\",base_url=\"http://127.0.0.1:9/v1\"}";

/// [`LOCAL_ENDPOINTS`] as a `-c` value; [`PROVIDER_OVERRIDE`] alone is not enough, see above.
pub const LOCAL_ENDPOINTS_OVERRIDE: &str = "local_endpoints=[\"local-test\"]";

/// Both `-c` pairs as one argument list: `cmd.args(common::PROVIDER_ARGS)`.
pub const PROVIDER_ARGS: [&str; 4] = ["-c", LOCAL_ENDPOINTS_OVERRIDE, "-c", PROVIDER_OVERRIDE];

/// Appends the provider to `$CODEX_HOME/config.toml`, once. Call it after the test has
/// written its own `config.toml`: a later `std::fs::write` of that file drops the
/// provider again.
pub fn write_provider_config(codex_home: &Path) -> std::io::Result<()> {
    let path = codex_home.join("config.toml");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut text = existing.clone();
    if !text.contains("[model_providers.local-test]") {
        // A table header ends whatever table the test wrote last, so appending is safe.
        text.push_str(&format!("\n{PROVIDER_TABLE}"));
    }
    if !text.contains("local_endpoints") {
        // A top-level key has to precede every table header, so this one goes on top.
        text = format!("{LOCAL_ENDPOINTS}{text}");
    }
    if text == existing {
        return Ok(());
    }
    std::fs::write(path, text)
}
