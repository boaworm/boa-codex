use super::*;

use base64::Engine;
use codex_config::types::AuthKeyringBackendKind;
use codex_exec_server::EnvironmentManager;
use codex_features::RuntimeAuthMode;
use codex_http_client::DestinationPolicy;
use codex_http_client::HttpClientFactory;
use codex_http_client::NetworkPolicyController;
use codex_http_client::OutboundProxyPolicy;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthManager;
use codex_login::AuthRouteConfig;
use codex_runtime_agent_instance::AgentHostAuthorization;
use codex_runtime_agent_instance::RuntimeAuthManager;
use codex_runtime_agent_instance::RuntimeRegistrationMetadata;
use codex_runtime_agent_instance::RuntimeRole;
use pretty_assertions::assert_eq;
use serde_json::json;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::path;

struct RotatingAuth(std::sync::RwLock<CodexAuth>);

impl codex_login::ExternalAuth for RotatingAuth {
    fn resolve(&self) -> codex_login::ExternalAuthFuture<'_, CodexAuth> {
        Box::pin(async { Ok(self.0.read().unwrap().clone()) })
    }

    fn refresh(
        &self,
        _: codex_login::ExternalAuthRefreshContext,
    ) -> codex_login::ExternalAuthFuture<'_, CodexAuth> {
        self.resolve()
    }
}

#[tokio::test]
async fn deferred_connection_rejects_openai_destinations_and_never_registers() -> anyhow::Result<()> {
    for mode in [RuntimeAuthMode::DualHeader, RuntimeAuthMode::AssertionOnly] {
        let server = MockServer::start().await;
        Mock::given(path("/agent/register"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "runtime_agent_instance_id": "runtime-mcp", "agent_host_id": "host-a",
                "actor": {"kind": "chatgpt", "user_id": "user-a", "account_id": "workspace-a"},
            })))
            .mount(&server)
            .await;
        let home = tempfile::tempdir()?;
        let oauth = |session, token| {
            let claims = json!({
                "iss": "https://auth.openai.com/", "session_id": session, "jti": token,
                "https://api.openai.com/auth": {"user_id": "user-a", "chatgpt_account_id": "workspace-a"}
            });
            let payload =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
            CodexAuth::from_external_chatgpt_tokens(
                &format!("header.{payload}.signature"),
                "workspace-a",
                /*chatgpt_plan_type*/ None,
            )
            .unwrap()
        };
        let initial = oauth("session-a", "initial");
        let source = Arc::new(RotatingAuth(std::sync::RwLock::new(initial.clone())));
        let controller = NetworkPolicyController::default();
        let policy = controller.policy();
        let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault)
            .with_network_policy(policy.clone());
        let credentials = Arc::new(
            AuthManager::new(
                home.path().to_path_buf(),
                /*enable_codex_api_key_env*/ false,
                AuthCredentialsStoreMode::Ephemeral,
                /*forced_chatgpt_workspace_id*/ None,
                /*chatgpt_base_url*/ None,
                AuthKeyringBackendKind::Direct,
                AuthRouteConfig::from_http_client_factory(factory.clone()),
            )
            .await,
        );
        credentials.set_external_auth(source).await?;
        assert!(controller.publish(policy.revision(), DestinationPolicy::Unrestricted));
        let runtime = (
            Arc::new(std::sync::OnceLock::from(Arc::new(
                RuntimeAuthManager::new(
                    Arc::clone(&credentials),
                    AgentHostAuthorization::InstallationId {
                        installation_id: uuid::Uuid::nil(),
                    },
                    RuntimeRegistrationMetadata {
                        harness: Some("codex".into()),
                        harness_version: None,
                        role: RuntimeRole::Orchestrator,
                    },
                    format!("{}/agent/register", server.uri()).parse()?,
                ),
            ))),
            mode,
        );
        let context = McpRuntimeContext::new(
            Arc::new(EnvironmentManager::without_environments(factory)),
            home.path().to_path_buf(),
        );
        let deferred = McpAuthProvider::runtime(runtime, initial);
        assert!(server.received_requests().await.unwrap().is_empty());
        let error = deferred
            .resolve(context.clone(), "https://future.openai.com/mcp")
            .await
            .err()
            .expect("unsupported OpenAI destination must fail before registration");
        assert!(
            error
                .downcast_ref::<codex_protocol::error::CodexErr>()
                .is_some_and(|error| matches!(
                    error.details(),
                    codex_protocol::error::CodexErrorDetails::UnsupportedOperation(_)
                ))
        );
        assert!(server.received_requests().await.unwrap().is_empty());
        // boa-codex: runtime registration never posts a credential, so a deferred
        // connection to an otherwise acceptable destination fails without any request.
        let error = deferred
            .resolve(context, &server.uri())
            .await
            .err()
            .expect("runtime registration is disabled in this build");
        // cleanup 17: the build has no registration endpoint at all.
        assert_eq!(
            error.to_string(),
            "no runtime registration endpoint is available: this build has no agent-registration service"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
    Ok(())
}
