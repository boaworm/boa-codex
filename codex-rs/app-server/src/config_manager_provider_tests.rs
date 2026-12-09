//! Checks retained providers against managed policy and the current provider selection.

use super::*;
use anyhow::Result;
use codex_config::test_support::loader_overrides_with_system_requirements;
use pretty_assertions::assert_eq;
use tempfile::tempdir;
use test_case::test_case;

// Local patch (M1.10 item 6): these cases pinned fields of the built-in openai /
// amazon-bedrock / gcp providers, whose ids config validation now rejects outright. Managed
// requirements still pin the definition of a user-defined provider, so the same check is
// exercised against one of those.
#[test_case("base_url = 'https://models.example.com/v1'", "https://models.example.com/v1", "https://other.example.com/v1"; "base_url")]
#[test_case("base_url = 'https://models.example.com/v1'\nrequest_max_retries = 5", "request_max_retries = 5", "request_max_retries = 9"; "request_max_retries")]
#[test_case("base_url = 'https://models.example.com/v1'\nsupports_websockets = true", "supports_websockets = true", "supports_websockets = false"; "supports_websockets")]
#[tokio::test]
async fn provider_requirements_reject_changed_provider_definitions(
    provider_config: &str,
    original: &str,
    replacement: &str,
) -> Result<()> {
    let home = tempdir()?;
    let workspace = tempdir()?;
    let requirements = format!(
        "model_provider = 'strict'\n[model_providers.strict]\nname = 'Strict'\n{provider_config}"
    );
    let manager = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        loader_overrides_with_system_requirements(home.path(), &requirements),
    );
    let current = manager
        .load_latest_config(Some(workspace.path().to_path_buf()))
        .await?;
    manager.check_thread_model_provider(&current).await?;

    let changed = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        loader_overrides_with_system_requirements(
            home.path(),
            requirements.replace(original, replacement),
        ),
    );
    assert_eq!(
        changed
            .check_thread_model_provider(&current)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied,
    );
    Ok(())
}
#[tokio::test]
async fn provider_requirements_ignore_system_defaults_but_reject_requirement_changes() -> Result<()>
{
    let home = tempdir()?;
    let system_config_path = home.path().join("system-config.toml");
    let requirements_path = home.path().join("requirements.toml");
    let managed_config_path = home.path().join("managed-config.toml");
    let mut overrides = LoaderOverrides::without_managed_config_for_tests();
    overrides.system_config_path = Some(system_config_path.clone());
    overrides.system_requirements_path = Some(requirements_path.clone());
    overrides.managed_config_path = Some(managed_config_path.clone());
    let manager = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        overrides,
    );
    let current = manager.load_latest_config(/*fallback_cwd*/ None).await?;

    std::fs::write(&system_config_path, "invalid toml !!!")?;
    manager.check_thread_model_provider(&current).await?;

    std::fs::write(&requirements_path, "model_provider = 'other'")?;
    assert_eq!(
        manager
            .check_thread_model_provider(&current)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied,
    );

    std::fs::write(&requirements_path, "invalid toml !!!")?;
    assert_eq!(
        manager
            .check_thread_model_provider(&current)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData,
    );

    std::fs::write(
        &requirements_path,
        "[model_providers.gateway]\nbase_url = 'https://example.test'",
    )?;
    assert_eq!(
        manager
            .check_thread_model_provider(&current)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData,
    );
    std::fs::remove_file(requirements_path)?;

    std::fs::write(managed_config_path, "invalid toml !!!")?;
    assert_eq!(
        manager
            .check_thread_model_provider(&current)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::InvalidData,
    );
    Ok(())
}

#[tokio::test]
async fn provider_requirement_load_errors_reject_input() -> Result<()> {
    let home = tempdir()?;
    let previous = ConfigManager::without_managed_config_for_tests(home.path().to_path_buf())
        .load_latest_config(/*fallback_cwd*/ None)
        .await?;
    let manager = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        loader_overrides_with_system_requirements(home.path(), "invalid toml !!!"),
    );
    assert!(
        manager
            .check_thread_model_provider(&previous)
            .await
            .is_err()
    );
    Ok(())
}

/// A managed startup selection must disappear when its policy is removed.
#[tokio::test]
async fn catalog_reload_uses_latest_model_provider() -> Result<()> {
    let home = tempdir()?;
    let manager = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        loader_overrides_with_system_requirements(
            home.path(),
            "model_provider = 'gateway'\n[model_providers.gateway]\nname = 'Gateway'\nbase_url = 'https://example.test'",
        ),
    );
    let startup = manager.load_non_project_config().await?;
    assert_eq!(startup.model_provider_id, "gateway");
    std::fs::remove_file(home.path().join("requirements.toml"))?;
    let refreshed = manager
        .load_startup_config(/*fallback_cwd*/ None)
        .await?
        .config;
    // Local patch (M1.10 item 6): with the requirement gone there is no built-in default, so
    // the route becomes the endpoint registered for tests.
    assert_eq!(refreshed.model_provider_id, "local-test");
    Ok(())
}
