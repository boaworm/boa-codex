//! Shared by the three test binaries of this crate: the unit-test binary (`#[cfg(test)]`
//! include in `lib.rs`) and the two integration tests (`tests/hosted_apps_mcp.rs`,
//! `tests/plugin_mcp.rs`), so the guard below exists once. It cannot live in `tests/`,
//! because cargo builds every top-level `tests/*.rs` as a test target of its own.
#![allow(dead_code)]

use codex_core::config::Config;
use std::path::Path;
use std::path::PathBuf;

/// Local patch: fails when a `Config` sits on the codex home of the machine running the
/// tests, which is `$CODEX_HOME` when it is set and `$HOME/.codex` otherwise.
///
/// A test `Config` must sit in its own `tempfile::TempDir`: on the user's home it reads that
/// user's `config.toml` (so the result depends on someone else's configuration), and it can
/// write into their `auth.json`, plugin state or session logs.
#[track_caller]
pub(crate) fn assert_test_codex_home(config: &Config) {
    let codex_home = config.codex_home.as_path();
    if let Some(setting) = machine_codex_home(codex_home) {
        panic!(
            "this test builds its Config on the codex home it runs in: {codex_home:?} is \
             {setting}. Pass a tempfile::TempDir to ConfigBuilder::codex_home()."
        );
    }
}

/// Which setting of this machine `codex_home` is, or `None` when it is a directory of its own.
/// Paths are only compared here, never opened, so this does not read the user's configuration.
fn machine_codex_home(codex_home: &Path) -> Option<&'static str> {
    let actual = resolved(codex_home);
    machine_codex_homes()
        .into_iter()
        .map(|(setting, forbidden)| (setting, resolved(&forbidden)))
        .find(|(_, forbidden)| actual == *forbidden || actual.starts_with(forbidden))
        .map(|(setting, _)| setting)
}

/// The two ways a test process can reach a real user's configuration.
fn machine_codex_homes() -> Vec<(&'static str, PathBuf)> {
    let mut homes = Vec::new();
    if let Some(codex_home) = std::env::var_os("CODEX_HOME") {
        let codex_home = PathBuf::from(codex_home);
        if !codex_home.as_os_str().is_empty() {
            homes.push(("$CODEX_HOME", codex_home));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if !home.as_os_str().is_empty() {
            homes.push(("$HOME/.codex", home.join(".codex")));
        }
    }
    homes
}

/// Compare the real path, so a symlinked temporary directory is still recognised.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Every test in this crate builds a `Config` with an empty codex home, which only works
/// because the test binary registered a local endpoint. When a target forgets that link,
/// each of its tests fails with "no model provider is configured"; this names the cause in
/// one test instead. The link is `use codex_test_provider_support as _;`, see
/// `test-provider-support`.
#[tokio::test]
async fn default_config_resolves_the_local_test_endpoint() {
    let codex_home = tempfile::tempdir().expect("temporary codex home");
    let config = codex_core::config::ConfigBuilder::default()
        .codex_home(codex_home.path().to_path_buf())
        .fallback_cwd(Some(codex_home.path().to_path_buf()))
        .build()
        .await
        .expect(
            "a test Config with an empty codex home must resolve an endpoint: link \
             `codex_test_provider_support` into this test target",
        );

    assert!(!config.model_provider_id.is_empty());
    assert_test_codex_home(&config);
}

/// The guard has to reject what it names and accept a temporary directory. The candidate
/// paths are only compared, so nothing here reads or writes the real codex home.
#[test]
fn guard_accepts_a_temporary_codex_home_and_rejects_the_machine_one() {
    for (setting, codex_home) in machine_codex_homes() {
        assert_eq!(
            machine_codex_home(&codex_home),
            Some(setting),
            "{codex_home:?} must not pass as a test codex home"
        );
    }

    let codex_home = tempfile::tempdir().expect("temporary codex home");
    assert_eq!(machine_codex_home(codex_home.path()), None);
}
