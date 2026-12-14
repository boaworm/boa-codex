use super::*;
use crate::test_support::assert_test_codex_home;
use codex_core::config::ConfigBuilder;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionDataInit;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn hosted_plugin_runtime_removes_the_hosted_apps_server()
-> Result<(), Box<dyn std::error::Error>> {
    let codex_home = tempfile::tempdir()?;
    let config = ConfigBuilder::default()
        .codex_home(codex_home.path().to_path_buf())
        .fallback_cwd(Some(codex_home.path().to_path_buf()))
        .cli_overrides(vec![
            ("features.apps".to_string(), true.into()),
            ("chatgpt_base_url".to_string(), "https://chatgpt.com".into()),
        ])
        .build()
        .await?;
    assert_test_codex_home(&config);
    let thread_init = ExtensionDataInit::new();
    let thread_store = ExtensionData::new("thread");

    let contributions = HostedPluginRuntimeExtension
        .contribute(McpServerContributionContext::for_step(
            &config,
            &thread_init,
            &thread_store,
            "codex_work_desktop",
            /*ready_selected_capability_roots*/ &[],
            /*executor_capability_discovery*/ None,
            /*executor_capability_discovery_v2*/ None,
        ))
        .await;
    // boa-codex never contributes the ChatGPT-hosted apps server, even with apps enabled.
    let [McpServerContribution::Remove { name }] = contributions.as_slice() else {
        panic!("hosted plugin runtime should only remove the reserved server");
    };

    assert_eq!(name, CODEX_APPS_MCP_SERVER_NAME);

    Ok(())
}
