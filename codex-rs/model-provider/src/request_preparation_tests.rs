use super::prepare_provider_request;
use crate::create_model_provider;
use crate::provider_uses_first_party_auth_path;
use base64::Engine;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_login::ExternalAuth;
use codex_login::ExternalAuthFuture;
use codex_model_provider_info::ModelProviderInfo;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::sync::RwLock;
use tempfile::TempDir;

/// The session's credential, switched out from under a running request.
///
/// boa-codex (cleanup 16) never loads a stored account credential, so this is how a test moves
/// a session to another workspace: the credential source is asked again, it is not re-read from
/// disk.
#[derive(Default)]
struct SwitchableSource {
    current: RwLock<Option<CodexAuth>>,
}

impl ExternalAuth for SwitchableSource {
    fn resolve(&self) -> ExternalAuthFuture<'_, CodexAuth> {
        Box::pin(async {
            self.current
                .read()
                .expect("credential source lock")
                .clone()
                .ok_or_else(|| std::io::Error::other("no credential in the source"))
        })
    }

    fn refresh(
        &self,
        _context: codex_login::ExternalAuthRefreshContext,
    ) -> ExternalAuthFuture<'_, CodexAuth> {
        self.resolve()
    }
}

#[tokio::test]
async fn explicit_provider_token_survives_a_workspace_switch_during_setup() {
    let home = TempDir::new().unwrap();
    let claims = json!({"https://api.openai.com/auth": {"chatgpt_user_id": "user-a"}});
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
    let token = format!("header.{payload}.signature");
    let initial = CodexAuth::from_external_chatgpt_tokens(
        &token,
        "workspace-a",
        /*chatgpt_plan_type*/ None,
    )
    .unwrap();
    let manager =
        AuthManager::from_auth_for_testing_with_home(initial.clone(), home.path().to_path_buf());
    let source = Arc::new(SwitchableSource {
        current: RwLock::new(Some(initial)),
    });
    manager
        .set_external_auth(Arc::clone(&source) as Arc<dyn ExternalAuth>)
        .await
        .expect("install the credential source");
    // boa-codex: the provider block names the endpoint its token travels to.
    let mut info =
        ModelProviderInfo::create_openai_provider(Some("https://api.openai.com/v1".into()));
    info.experimental_bearer_token = Some("provider-token".into());
    let provider = create_model_provider(info, Some(manager.clone()));

    let mut attempts = 0;
    let resolved = prepare_provider_request(
        provider.as_ref(),
        provider_uses_first_party_auth_path(provider.info()),
        |_| {
            attempts += 1;
            async {
                let (_, resolved) = provider.request_provider_and_auth(/*scope*/ None).await?;
                *source.current.write().expect("credential source lock") =
                    Some(CodexAuth::from_external_chatgpt_tokens(
                        &token,
                        "workspace-b",
                        /*chatgpt_plan_type*/ None,
                    )?);
                manager.reload().await;
                Ok(resolved)
            }
        },
    )
    .await
    .unwrap();

    assert_eq!(
        manager.auth_cached().unwrap().get_account_id().as_deref(),
        Some("workspace-b")
    );
    assert_eq!(attempts, 1);
    let mut headers = http::HeaderMap::new();
    resolved.auth.add_auth_headers(&mut headers).unwrap();
    assert_eq!(
        resolved.credential.as_ref().and_then(CodexAuth::api_key),
        Some("provider-token")
    );
    assert_eq!(
        headers[http::header::AUTHORIZATION],
        "Bearer provider-token"
    );
}
