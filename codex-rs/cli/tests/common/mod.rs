//! Shared by the integration tests that launch the `codex` binary with a temporary
//! `CODEX_HOME`.

use std::path::Path;

/// boa-codex: every command that loads a `Config` needs a model provider, and the only
/// source is `$CODEX_HOME/config.toml`. Port 9 (discard) is unroutable on
/// purpose, like the in-process test hook `set_test_local_endpoints`, so a test that
/// forgets to point at its own mock server fails fast instead of reaching something real.
pub fn write_boa_config(codex_home: &Path) -> std::io::Result<()> {
    // Keeps what a test already wrote: top-level keys must come before any table.
    let path = codex_home.join("config.toml");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(
        path,
        format!(
            "local_endpoints = [\"local-test\"]\n{existing}\n\
             [model_providers.local-test]\nname = \"Local test endpoint\"\n\
             base_url = \"http://127.0.0.1:9/v1\"\n"
        ),
    )
}
