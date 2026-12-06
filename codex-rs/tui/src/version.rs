/// The current Codex CLI version as embedded at compile time.
pub const CODEX_CLI_VERSION: &str = env!("CARGO_PKG_VERSION");

/// This fork's build, shown instead of the upstream version: `v12, 2026-12-06`, the number of
/// commits in the checkout and the date of the latest one (see `build.rs`).
pub const BOA_BUILD_LABEL: &str = env!("BOA_BUILD_LABEL");

/// What the header shows for `version`. The upstream crate version is replaced by the build
/// label; tests and any other version string keep the plain `v<version>` form.
pub(crate) fn display_version(version: &str) -> String {
    if cfg!(test) || version != CODEX_CLI_VERSION {
        format!("v{version}")
    } else {
        BOA_BUILD_LABEL.to_string()
    }
}
