//! Metadata publication must preserve derived caches until runtime inputs change.

use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn display_refresh_preserves_loaded_skills() {
    let codex_home = TempDir::new().unwrap();
    let marketplace_root = codex_home
        .path()
        .join("plugins/cache/openai-curated-remote");
    write_plugin(&marketplace_root, "sample/local", "sample");
    write_file(
        &codex_home.path().join(CONFIG_TOML_FILE),
        r#"[features]
plugins = true
remote_plugin = true

[plugins."sample@openai-curated-remote"]
enabled = true
"#,
    );
    let config = load_config(codex_home.path(), codex_home.path()).await;
    let manager = test_plugins_manager_with_options(
        codex_home.path().to_path_buf(),
        Some(Product::Codex),
        Some(AuthMode::Chatgpt),
    );
    let mut remote = remote_installed_plugin("sample");
    remote.active_bundle = Some(crate::remote::ActiveRemotePluginBundle {
        directory_version: "local".into(),
        remote_plugin_id: None,
    });
    remote.interface = Some(
        serde_json::from_value(serde_json::json!({
            "capabilities": [], "screenshots": [], "screenshotUrls": [],
            "logoUrl": "https://files.openai.com/logo.png?sig=old"
        }))
        .unwrap(),
    );
    assert!(manager.write_remote_installed_plugins_cache(vec![remote.clone()]));

    let loaded = manager.plugins_for_config(&config).await;
    let snapshots = manager.plugin_skill_snapshots_for_config(&config).unwrap();
    let roots = loaded.effective_plugin_skill_roots();
    assert_eq!(roots.len(), 1);
    assert_eq!(snapshots.get(&roots[0]).unwrap().skills.len(), 1);
    let loaded_generation = manager.loaded_plugins_cache_generation();

    let interface = remote.interface.as_mut().unwrap();
    interface.logo_url = Some("https://files.openai.com/logo.png?sig=new".to_string());
    interface.display_name = Some("Updated display name".to_string());
    interface.capabilities = vec!["Updated store badge".to_string()];
    assert!(!manager.write_remote_installed_plugins_cache(vec![remote.clone()]));
    assert_eq!(
        manager
            .remote_installed_plugins_cache
            .read()
            .unwrap()
            .plugins,
        Some(vec![remote.clone()])
    );
    assert_eq!(manager.loaded_plugins_cache_generation(), loaded_generation);
    assert_eq!(
        manager.plugin_skill_snapshots_for_config(&config),
        Some(snapshots.clone())
    );
    assert_eq!(manager.plugins_for_config(&config).await, loaded);

    remote.version = Some("2.0.0".to_string());
    assert!(!manager.write_remote_installed_plugins_cache(vec![remote.clone()]));
    assert_eq!(manager.loaded_plugins_cache_generation(), loaded_generation);

    remote.enabled = false;
    assert!(manager.write_remote_installed_plugins_cache(vec![remote]));
    assert_eq!(
        manager.loaded_plugins_cache_generation(),
        loaded_generation + 1
    );
    assert_eq!(manager.plugin_skill_snapshots_for_config(&config), None);
    manager.plugins_for_config(&config).await;
    assert_ne!(
        manager.plugin_skill_snapshots_for_config(&config),
        Some(snapshots)
    );
}
