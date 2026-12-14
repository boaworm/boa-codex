// boa-codex: catalog and inference requests for an OpenAI destination are checked here against
// the runtime they would need. This build has no agent-registration service, so a runtime is never
// registered (runtime-agent-instance/src/registration.rs, cleanup 17) and the first-party paths
// stop with a clean refusal. Task 13 deleted the four tests that staged a registered runtime at a
// mock `/register` server: `provider_auth_rejects_selectors_that_do_not_match_the_registered_actor`,
// `model_requests_keep_the_selected_project_while_reusing_one_runtime`,
// `catalog_timeout_keeps_registration_alive_for_the_next_request` and
// `runtime_catalog_follows_redirects_without_forwarding_credentials_to_another_origin`.

use super::*;
use codex_features::RuntimeAuthMode;
use codex_http_client::OutboundProxyPolicy;
use codex_runtime_agent_instance::AgentHostAuthorization;
use codex_runtime_agent_instance::RuntimeAuthManager;
use codex_runtime_agent_instance::RuntimeRegistrationMetadata;
use codex_runtime_agent_instance::RuntimeRole;
use pretty_assertions::assert_eq;
use wiremock::MockServer;

#[tokio::test]
async fn first_party_runtime_requests_stop_without_a_registration_endpoint() {
    for mode in [RuntimeAuthMode::DualHeader, RuntimeAuthMode::AssertionOnly] {
        for destination in [Some("https://api.openai-staging.com/v1"), None] {
            // The catalog and the inference request use the same environment as the credential.
            let matching_destination = "https://api.openai.com/v1";
            let home = tempfile::tempdir().unwrap();
            // Keep external network access disabled even if destination validation regresses.
            let controller = codex_http_client::NetworkPolicyController::default();
            let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault)
                .with_network_policy(controller.policy());
            let credentials = AuthManager::from_api_key(
                "ambient-key",
                codex_login::AuthRuntimeConfig {
                    codex_home: home.path().to_path_buf(),
                    auth_route_config: codex_login::AuthRouteConfig::from_http_client_factory(
                        factory.clone(),
                    ),
                },
            );
            let runtime = Arc::new(RuntimeAuthManager::for_chatgpt(
                Arc::clone(&credentials),
                "00000000-0000-0000-0000-000000000000".into(),
                RuntimeRegistrationMetadata {
                    harness: None,
                    harness_version: None,
                    role: RuntimeRole::Orchestrator,
                },
            ));
            let error = crate::validate_runtime_registration(&runtime).unwrap_err();
            assert!(
                matches!(
                    error.details(),
                    codex_protocol::error::CodexErrorDetails::InvalidRequest(_)
                ),
                "a first-party runtime has no registration endpoint: {error}"
            );
            let info = ModelProviderInfo {
                experimental_bearer_token: Some("provider-key".into()),
                env_http_headers: None,
                ..ModelProviderInfo::create_openai_provider(destination.map(str::to_owned))
            };
            let provider = crate::provider::create_model_provider_with_runtime(
                info.clone(),
                Some(Arc::clone(&credentials)),
                Some((Arc::clone(&runtime), mode)),
            );
            let error = provider.request_auth(/*scope*/ None).await.err().unwrap();
            assert!(matches!(
                error.details(),
                codex_protocol::error::CodexErrorDetails::InvalidRequest(_)
            ));

            let mut catalog_info = info;
            if let Some(destination) = destination {
                catalog_info.base_url = Some(matching_destination.into());
                catalog_info.model_catalog_url = Some(format!("{destination}/models").into());
            }
            let catalog = OpenAiModelsEndpoint::new(
                catalog_info,
                Some(credentials),
                /*gateway_auth_manager*/ None,
            )
            .with_runtime_auth(Some((runtime, mode)));
            let error = catalog.list_models("0.0.0", factory).await.unwrap_err();
            assert!(matches!(
                error.details(),
                codex_protocol::error::CodexErrorDetails::InvalidRequest(_)
            ));
        }
    }
}

#[tokio::test]
async fn unsupported_openai_destinations_do_not_fall_back_to_bearer_auth() {
    for mode in [RuntimeAuthMode::DualHeader, RuntimeAuthMode::AssertionOnly] {
        let server = MockServer::start().await;
        let credentials = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("key-a"));
        let runtime = runtime_manager(&server, Arc::clone(&credentials));
        let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault);
        for destination in [
            "https://unknown.api.openai.com/v1",
            "http://api.openai.com/v1",
            "https://api.openai.com:8443/v1",
        ] {
            let info = ModelProviderInfo::create_openai_provider(Some(destination.into()));
            let provider = crate::provider::create_model_provider_with_runtime(
                info.clone(),
                Some(Arc::clone(&credentials)),
                Some((Arc::clone(&runtime), mode)),
            );
            let error = provider
                .request_auth(/*scope*/ None)
                .await
                .err()
                .expect("unsupported inference origin");
            assert!(
                error
                    .to_string()
                    .contains("does not support this OpenAI endpoint")
            );
            let mut catalog_info = info;
            catalog_info.base_url = Some("https://api.openai.com/v1".into());
            catalog_info.model_catalog_url = Some(format!("{destination}/models").into());
            let catalog = OpenAiModelsEndpoint::new(
                catalog_info,
                Some(Arc::clone(&credentials)),
                /*gateway_auth_manager*/ None,
            )
            .with_runtime_auth(Some((Arc::clone(&runtime), mode)));
            let error = catalog
                .list_models("0.0.0", factory.clone())
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("does not support this OpenAI endpoint")
            );
        }
        // An explicitly configured other provider retains its existing bearer auth.
        let info = ModelProviderInfo::create_openai_provider(Some(server.uri()));
        let provider = crate::provider::create_model_provider_with_runtime(
            info,
            Some(credentials),
            Some((runtime, mode)),
        );
        let resolved = provider.request_auth(/*scope*/ None).await.unwrap();
        let headers = resolved
            .auth
            .apply_auth_headers(http::HeaderMap::new())
            .await
            .unwrap();
        assert_eq!(headers["authorization"], "Bearer key-a");
        assert!(!headers.contains_key("x-openai-agent-assertion"));
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

fn runtime_manager(server: &MockServer, credentials: Arc<AuthManager>) -> Arc<RuntimeAuthManager> {
    Arc::new(RuntimeAuthManager::new(
        credentials,
        AgentHostAuthorization::InstallationId {
            installation_id: "00000000-0000-0000-0000-000000000000".parse().unwrap(),
        },
        RuntimeRegistrationMetadata {
            harness: None,
            harness_version: None,
            role: RuntimeRole::Orchestrator,
        },
        format!("{}/register", server.uri()).parse().unwrap(),
    ))
}
