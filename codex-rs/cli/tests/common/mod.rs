//! Shared by the integration tests that launch the `codex` binary with a temporary
//! `CODEX_HOME`.
#![allow(dead_code)]

use std::path::Path;

/// boa-codex: every command that loads a `Config` needs a model provider, and the only
/// source is a `[model_providers.<id>]` table. Port 9 (discard) is unroutable on
/// purpose, like the in-process test hook `set_test_local_endpoints`, so a test that
/// forgets to point at its own mock server fails fast instead of reaching something real.
const PROVIDER_TABLE: &str = "[model_providers.local-test]\nname = \"Local test endpoint\"\n\
     base_url = \"http://127.0.0.1:9/v1\"\n";

/// The same provider as a `-c` value, for a test that asserts on what the command leaves
/// in `config.toml`, or that rewrites the file between commands.
pub const PROVIDER_OVERRIDE: &str = "model_providers.local-test={name=\"Local test endpoint\",base_url=\"http://127.0.0.1:9/v1\"}";

/// Appends the provider to `$CODEX_HOME/config.toml`, once. Call it after the test has
/// written its own `config.toml`: a later `std::fs::write` of that file drops the
/// provider again.
pub fn write_provider_config(codex_home: &Path) -> std::io::Result<()> {
    let path = codex_home.join("config.toml");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    if existing.contains("[model_providers.local-test]") {
        return Ok(());
    }
    // A table header ends whatever table the test wrote last, so appending is safe.
    std::fs::write(path, format!("{existing}\n{PROVIDER_TABLE}"))
}
