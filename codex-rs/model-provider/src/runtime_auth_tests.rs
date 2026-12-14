// boa-codex: the runtime-backed credential selection that used to be tested here needs a
// registered runtime, and this build has no agent-registration service
// (runtime-agent-instance/src/registration.rs, cleanup 17). Task 13 deleted
// `explicit_keys_and_commands_use_their_own_shared_runtime`,
// `explicit_provider_key_keeps_the_requested_project_scope` and
// `permanent_runtime_refresh_failure_preserves_sign_in_error`; the refusal itself is asserted by
// `first_party_runtime_requests_stop_without_a_registration_endpoint`.

use super::*;
use crate::ProviderAuthContext;
use codex_features::RuntimeAuthMode;
use codex_login::CodexAuth;
use codex_runtime_agent_instance::AgentHostAuthorization;
use codex_runtime_agent_instance::RuntimeAuthManager;
use codex_runtime_agent_instance::RuntimeRegistrationMetadata;
use codex_runtime_agent_instance::RuntimeRole;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::method;

async fn context(
    server: &MockServer,
    credentials: Arc<AuthManager>,
    mode: RuntimeAuthMode,
) -> ProviderAuthContext {
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| ResponseTemplate::new(200).set_body_json(json!({
            "runtime_agent_instance_id": request.headers["idempotency-key"].to_str().unwrap(),
            "agent_host_id": "host-a",
            "actor": {"kind": "platform", "user_id": "user-a", "organization_id": "org-a", "project_id": null},
        })))
        .mount(server).await;
    let runtime = RuntimeAuthManager::new(
        Arc::clone(&credentials),
        AgentHostAuthorization::InstallationId {
            installation_id: "00000000-0000-0000-0000-000000000000".parse().unwrap(),
        },
        RuntimeRegistrationMetadata {
            harness: None,
            harness_version: None,
            role: RuntimeRole::Orchestrator,
        },
        format!("{}/agent/register", server.uri()).parse().unwrap(),
    );
    ProviderAuthContext {
        credentials,
        runtime_auth: Some((Arc::new(runtime), mode)),
    }
}

#[tokio::test]
async fn runtime_denial_recovery_is_scoped_to_openai() {
    let server = MockServer::start().await;
    let credentials = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("actor-key"));
    let context = context(&server, credentials, RuntimeAuthMode::AssertionOnly).await;
    for (url, has_runtime) in [
        ("https://api.openai.com/v1", true),
        ("https://provider.example/v1", false),
    ] {
        let provider = context.model_provider(ModelProviderInfo::create_openai_provider(Some(
            url.to_string(),
        )));
        for code in ["invalid_agent_instance_assertion", "token_expired"] {
            let error = codex_api::TransportError::Http {
                status: http::StatusCode::UNAUTHORIZED,
                retry_after: None,
                url: Some(format!("{url}/responses")),
                headers: None,
                body: Some(json!({"error": {"code": code}}).to_string()),
            };
            assert_eq!(
                provider.is_recoverable_auth_error(&error),
                !has_runtime || code == "token_expired"
            );
        }
    }
}
