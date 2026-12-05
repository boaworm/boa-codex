//! Exercise modern and legacy plugin requests with a shared, late-initialized runtime.

use super::*;
use codex_features::RuntimeAuthMode;
use codex_http_client::OutboundProxyPolicy;
use codex_login::AuthManager;
use codex_runtime_agent_instance::AgentHostAuthorization;
use codex_runtime_agent_instance::RuntimeAuthManager;
use codex_runtime_agent_instance::RuntimeAuthSlot;
use codex_runtime_agent_instance::RuntimeRegistrationMetadata;
use codex_runtime_agent_instance::RuntimeRole;
use pretty_assertions::assert_eq;
use serde_json::json;
use uuid::Uuid;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::path;

#[tokio::test]
async fn custom_plugin_backend_keeps_legacy_auth_with_runtime_enabled() {
    for mode in [RuntimeAuthMode::DualHeader, RuntimeAuthMode::AssertionOnly] {
        let server = MockServer::start().await;
        Mock::given(path("/backend-api/plugins/featured"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let config = RemotePluginServiceConfig::new_with_runtime_auth(
            format!("{}/backend-api", server.uri()),
            HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
            /*product_sku*/ None,
            (RuntimeAuthSlot::default(), mode),
        );
        let auth = CodexAuth::create_dummy_chatgpt_auth_for_testing();
        crate::remote_legacy::fetch_remote_featured_plugin_ids(
            &config,
            Some(&auth),
            /*product*/ None,
        )
        .await
        .unwrap();
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].headers["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Bearer ")
        );
        assert!(!requests[0].headers.contains_key("x-openai-agent-assertion"));
        server.verify().await;
    }
}

#[tokio::test]
async fn unsupported_openai_plugin_backend_fails_before_registration() {
    for mode in [RuntimeAuthMode::DualHeader, RuntimeAuthMode::AssertionOnly] {
        let server = MockServer::start().await;
        let auth = CodexAuth::from_api_key("key-a");
        let runtime = (
            Arc::new(std::sync::OnceLock::from(Arc::new(
                RuntimeAuthManager::new(
                    AuthManager::from_auth_for_testing(auth.clone()),
                    AgentHostAuthorization::InstallationId {
                        installation_id: Uuid::nil(),
                    },
                    RuntimeRegistrationMetadata {
                        harness: Some("codex".into()),
                        harness_version: None,
                        role: RuntimeRole::Orchestrator,
                    },
                    format!("{}/register", server.uri()).parse().unwrap(),
                ),
            ))),
            mode,
        );
        let config = RemotePluginServiceConfig::new_with_runtime_auth(
            "https://future.openai.com/backend-api".to_string(),
            HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
            /*product_sku*/ None,
            runtime,
        );
        assert!(
            config
                .authenticated_request(
                    Method::GET,
                    "https://future.openai.com/backend-api/plugins/featured",
                    &auth,
                )
                .await
                .is_err()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
