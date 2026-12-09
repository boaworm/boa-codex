//! Test-only helpers exposed for cross-crate integration tests.
//!
//! Production code should not depend on this module.

use crate::LoaderOverrides;
use std::path::Path;

/// Writes `contents` as `requirements.toml` in `dir` and returns loader overrides
/// that read it as the system requirements file, with host-managed inputs disabled.
pub fn loader_overrides_with_system_requirements(
    dir: &Path,
    contents: impl AsRef<[u8]>,
) -> LoaderOverrides {
    let file = dir.join("requirements.toml");
    std::fs::write(&file, contents).expect("write system requirements fixture");
    LoaderOverrides {
        system_requirements_path: Some(file),
        ..LoaderOverrides::without_managed_config_for_tests()
    }
}
