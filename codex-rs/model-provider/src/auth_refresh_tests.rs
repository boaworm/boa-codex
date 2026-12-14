//! Verifies that concurrent rejections share one credential rotation, and that the OpenAI
//! account (ChatGPT) token refresh this build no longer has stays refused.

use super::auth_provider_from_auth_manager;
use codex_login::AuthCredentialsStoreMode;
use codex_login::AuthHeaders;
use codex_login::AuthKeyringBackendKind;
use codex_login::AuthManager;
use codex_login::CodexAuth;
use codex_login::ExternalAuth;
use codex_login::RefreshTokenError;
use codex_login::auth::RefreshTokenFailedError;
use codex_login::auth::RefreshTokenFailedReason;
use http::HeaderMap;
use http::HeaderValue;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::task::Poll;
use tempfile::TempDir;
use tokio::sync::Barrier;

/// Removal check for the ChatGPT token refresh that cleanup 17 deleted. The account login it
/// rotated is never loaded either (cleanup 16), so this build can neither rotate a stored
/// credential nor reach the issuer that used to hand out a new one. Dedup of one rotation for a
/// credential source this build does support stays covered by
/// `concurrent_external_rejections_share_one_refresh`.
#[tokio::test]
async fn chatgpt_token_refresh_is_refused_in_boa_codex() {
    let stored_home = TempDir::new().expect("temp codex home");
    // An account login left behind by an older Codex, naming the issuer its refresh would have
    // called. The address is loopback and unreachable, so a regression could not take a real
    // token authority with it.
    let issuer = "http://127.0.0.1:1";
    std::fs::write(
        stored_home.path().join("auth.json"),
        serde_json::to_vec(&json!({
            "tokens": {
                "id_token": "e30.eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsiY2hhdGdwdF91c2VyX2lkIjoib3JpZ2luYWwtdXNlciIsImNoYXRncHRfYWNjb3VudF9pZCI6Im9yaWdpbmFsLWFjY291bnQifX0.sig",
                "access_token": "initial-token",
                "refresh_token": "initial-refresh-token",
                "account_id": "original-account",
                "oauth_provenance": {"issuer": issuer, "client_id": "refresh-refusal-test"},
            },
            // Long expired, so a login that was loaded would refresh on its first use.
            "last_refresh": "2000-01-01T00:00:00Z",
        }))
        .expect("serialize auth.json"),
    )
    .expect("write auth.json");
    let stored = AuthManager::new(
        stored_home.path().to_path_buf(),
        /*enable_codex_api_key_env*/ false,
        AuthCredentialsStoreMode::File,
        /*forced_chatgpt_workspace_id*/ None,
        /*chatgpt_base_url*/ None,
        AuthKeyringBackendKind::default(),
        codex_login::test_support::transport_default_auth_route_config(),
    )
    .await;
    assert!(
        stored.auth().await.is_none(),
        "a stored account login is never loaded (cleanup 16)"
    );
    assert!(stored.auth_cached().is_none());

    // A ChatGPT credential a caller still holds can attempt the refresh itself. The attempt is
    // refused where the issuer exchange used to be, and permanently rather than transiently.
    let account_home = TempDir::new().expect("temp codex home");
    let account_auth = CodexAuth::create_dummy_chatgpt_auth_for_testing();
    let manager = AuthManager::from_auth_for_testing_with_home(
        account_auth.clone(),
        account_home.path().to_path_buf(),
    );
    let error = match manager.refresh_token_from_authority().await {
        Ok(()) => panic!("an OpenAI account token refresh must not succeed in this build"),
        Err(error) => error,
    };
    let RefreshTokenError::Permanent(failure) = &error else {
        panic!("the refusal must be permanent, not {error:?}");
    };
    assert_eq!(failure.reason, RefreshTokenFailedReason::Other);
    assert_eq!(
        failure.message,
        "Your access token could not be refreshed because OpenAI account authentication is not \
         available in this build. Please remove the stored credentials."
    );
    assert_eq!(error.to_string(), failure.message);

    // The refusal is remembered for that credential, so request-time recovery does not try again
    // and a request keeps the credential it already had.
    assert_eq!(
        manager
            .refresh_failure_for_auth(&account_auth)
            .map(|failure| failure.message),
        Some(failure.message.clone())
    );
    let provider = auth_provider_from_auth_manager(manager, &account_auth);
    let rejected = provider.to_auth_headers().expect("account headers");
    assert!(!rejected.is_empty());
    assert!(
        !provider.refresh_after_unauthorized(rejected.clone()).await,
        "a 401 must not rotate an OpenAI account credential"
    );
    assert_eq!(
        provider
            .to_auth_headers()
            .expect("unchanged account headers"),
        rejected
    );
}

struct RotatingExternalAuth {
    refreshes: AtomicUsize,
    barrier: Barrier,
}

impl ExternalAuth for RotatingExternalAuth {
    fn resolve(&self) -> codex_login::ExternalAuthFuture<'_, CodexAuth> {
        Box::pin(async {
            let token = if self.refreshes.load(Ordering::SeqCst) == 0 {
                "Bearer initial"
            } else {
                "Bearer replacement"
            };
            Ok(CodexAuth::Headers(AuthHeaders::new(HeaderMap::from_iter(
                [(http::header::AUTHORIZATION, HeaderValue::from_static(token))],
            ))))
        })
    }

    fn refresh(
        &self,
        _context: codex_login::ExternalAuthRefreshContext,
    ) -> codex_login::ExternalAuthFuture<'_, CodexAuth> {
        Box::pin(async {
            if self.refreshes.fetch_add(1, Ordering::SeqCst) != 0 {
                return Err(std::io::Error::other("redundant refresh rejected"));
            }
            self.barrier.wait().await;
            self.resolve().await
        })
    }

    fn classify_error(&self, error: std::io::Error) -> RefreshTokenError {
        RefreshTokenError::Permanent(RefreshTokenFailedError::new(
            RefreshTokenFailedReason::Other,
            error.to_string(),
        ))
    }
}

#[tokio::test]
async fn concurrent_external_rejections_share_one_refresh() {
    let external = Arc::new(RotatingExternalAuth {
        refreshes: AtomicUsize::new(0),
        barrier: Barrier::new(2),
    });
    let initial = external.resolve().await.unwrap();
    let manager = AuthManager::from_auth_for_testing(initial.clone());
    manager.set_external_auth(external.clone()).await.unwrap();
    let provider = auth_provider_from_auth_manager(manager, &initial);
    let rejected = provider.to_auth_headers().unwrap();
    let mut first = provider.refresh_after_unauthorized(rejected.clone());
    let mut second = provider.refresh_after_unauthorized(rejected.clone());
    std::future::poll_fn(|cx| {
        assert!(first.as_mut().poll(cx).is_pending());
        assert!(second.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    external.barrier.wait().await;
    assert_eq!(tokio::join!(first, second), (true, true));
    assert!(provider.refresh_after_unauthorized(rejected).await);
    assert_eq!(external.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(
        provider.apply_auth_headers(HeaderMap::new()).await.unwrap()[http::header::AUTHORIZATION],
        "Bearer replacement"
    );
}
