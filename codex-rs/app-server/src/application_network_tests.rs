//! Checks that embedded transports follow the published application network policy.

use super::ConfigManager;
use anyhow::Result;
use codex_config::LoaderOverrides;
use codex_config::test_support::loader_overrides_with_system_requirements;
use pretty_assertions::assert_eq;
use tempfile::tempdir;

#[tokio::test]
async fn embedded_transports_stay_blocked_until_the_same_policy_is_published() -> Result<()> {
    use crate::in_process::EmbeddedNetworkPolicy;
    use codex_core::config::ConfigBuilder;
    use codex_http_client::ClientRouteClass;
    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::method;

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let home = tempdir()?;
    let requirements = home.path().join("requirements.toml");
    std::fs::write(&requirements, "[application.network]")?;
    let overrides = LoaderOverrides {
        system_requirements_path: Some(requirements.clone()),
        ..LoaderOverrides::without_managed_config_for_tests()
    };
    let mut config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .loader_overrides(overrides.clone())
        .build()
        .await?;
    config.chatgpt_base_url = server.uri();
    let policy = EmbeddedNetworkPolicy::load(&overrides).await;
    let application = policy
        .bind(config.http_client_factory())
        .build_client(&server.uri(), ClientRouteClass::Other)?;
    assert!(application.get(server.uri()).send().await.is_err());
    policy.activate(&mut config);
    let caller_factory = config.http_client_factory();
    let caller_client = caller_factory.build_client(&server.uri(), ClientRouteClass::Other)?;
    assert!(caller_client.get(server.uri()).send().await.is_err());
    assert!(
        caller_factory
            .network_policy()
            .acquire_for_unsupported_sdk()
            .is_err()
    );

    let manager = ConfigManager::new_for_tests(
        home.path().to_path_buf(),
        Vec::new(),
        overrides,
    )
    .with_embedded_network_policy(policy);
    drop(manager.refresh_application_network_policy().await?);
    assert!(application.get(server.uri()).send().await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());

    std::fs::remove_file(&requirements)?;
    let unrestricted = manager.refresh_application_network_policy().await?;
    caller_client.get(server.uri()).send().await?;
    assert!(
        caller_factory
            .network_policy()
            .acquire_for_unsupported_sdk()
            .is_ok()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    std::fs::write(&requirements, "[malformed")?;
    assert!(manager.refresh_application_network_policy().await.is_err());
    assert!(caller_client.get(server.uri()).send().await.is_err());
    assert!(
        caller_factory
            .network_policy()
            .acquire_for_unsupported_sdk()
            .is_err()
    );
    assert!(
        manager
            .check_application_policy_load(&unrestricted)
            .is_err()
    );
    std::fs::remove_file(requirements)?;
    let recovered = manager.refresh_application_network_policy().await?;
    manager.check_application_policy_load(&recovered)?;
    assert!(
        manager
            .check_application_policy_load(&unrestricted)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn embedded_caller_activation_uses_managed_requirements() -> Result<()> {
    use crate::in_process::EmbeddedNetworkPolicy;
    use codex_core::config::ConfigBuilder;

    let home = tempdir()?;
    let overrides = loader_overrides_with_system_requirements(home.path(), "[application.network]");
    let policy = EmbeddedNetworkPolicy::load(&overrides).await;
    let mut config = ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .loader_overrides(overrides)
        .build()
        .await?;
    policy.activate(&mut config);
    let factory = config.http_client_factory();
    assert!(
        factory
            .network_policy()
            .acquire_for_unsupported_sdk()
            .is_err()
    );
    let url = "https://denied.example".parse()?;
    assert!(factory.network_policy().acquire(&url).is_err());
    Ok(())
}
