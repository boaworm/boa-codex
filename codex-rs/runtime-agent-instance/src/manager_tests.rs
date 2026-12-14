//! The agent-registration service is gone (cleanup 17); this is the removal check it leaves.
//!
//! The suite here used to drive the registration state machine against a mock registration server:
//! shared bootstrap, one runtime per project, retry and revocation recovery, the per-request
//! assertion headers, captured-credential rules and file-upload routing. Each of those needs a
//! registered runtime, which this build cannot obtain: `RuntimeRegistrationClient::register`
//! (registration.rs) answers `RegistrationError::Disabled` before it sends anything, so the tests
//! that waited for their mock server to see a POST hung instead of failing. Task 13 deleted them
//! instead of leaving them ignored. The endpoint rules and the assertion a finished registration
//! would sign remain covered by `registration_tests`, and the request path stops in
//! `model-provider`'s `first_party_runtime_requests_stop_without_a_registration_endpoint`.

use super::*;
use crate::RuntimeRole;
use pretty_assertions::assert_eq;
use uuid::Uuid;

const REFUSAL: &str = "no runtime registration endpoint is available: this build has no \
                       agent-registration service";

fn metadata() -> RuntimeRegistrationMetadata {
    RuntimeRegistrationMetadata {
        harness: Some("codex".to_string()),
        harness_version: None,
        role: RuntimeRole::OrchestratorAndExecutor,
    }
}

fn registration_refusal(error: &RuntimeAuthError) -> bool {
    matches!(
        error,
        RuntimeAuthError::Registration(RegistrationError::Disabled)
    )
}

/// Asking for a registered runtime - the hosted account path - fails cleanly here: the documented
/// error, no request that could carry the actor credential, and no change to the caller's login.
#[tokio::test]
async fn agent_registration_is_refused_in_boa_codex() {
    let credentials = AuthManager::from_auth_for_testing(CodexAuth::from_api_key("actor-secret"));

    // Configuration may still name a registration endpoint, and the endpoint rules still apply to
    // it; only the request is gone.
    let hosted = RuntimeAuthManager::new(
        Arc::clone(&credentials),
        AgentHostAuthorization::InstallationId {
            installation_id: Uuid::nil(),
        },
        metadata(),
        "https://register.example.com/agent/register"
            .parse()
            .unwrap(),
    );
    assert_eq!(
        hosted.registration_url().map(|url| url.to_string()).ok(),
        Some("https://register.example.com/agent/register".to_string()),
        "the validated endpoint is still reported, so the refusal is the request itself"
    );

    // The refusal is permanent: a second request repeats it rather than trying again.
    for attempt in ["first", "second"] {
        let error = match hosted.auth().await {
            Ok(_) => panic!("attempt to register a runtime must not succeed ({attempt})"),
            Err(error) => error,
        };
        assert!(registration_refusal(&error), "{attempt} attempt: {error:?}");
        assert_eq!(error.to_string(), REFUSAL);
    }

    // A selected organization and project reach the same refusal, not a different failure.
    let selected = match hosted
        .auth_with_selection(&PlatformResourceSelection {
            organization_id: Some("org-a".to_string()),
            project_id: Some("project-a".to_string()),
        })
        .await
    {
        Ok(_) => panic!("a selected project cannot register a runtime"),
        Err(error) => error,
    };
    assert!(registration_refusal(&selected), "{selected:?}");
    assert_eq!(selected.to_string(), REFUSAL);

    // A first-party runtime has no registration endpoint to name at all.
    let first_party = RuntimeAuthManager::for_chatgpt(
        Arc::clone(&credentials),
        "00000000-0000-0000-0000-000000000000".to_string(),
        metadata(),
    );
    assert!(matches!(
        first_party.registration_url(),
        Err(RegistrationError::Disabled)
    ));
    let unregistered = match first_party.auth().await {
        Ok(_) => panic!("a first-party runtime has no registration endpoint"),
        Err(error) => error,
    };
    assert!(registration_refusal(&unregistered), "{unregistered:?}");
    assert_eq!(unregistered.to_string(), REFUSAL);

    // All of that left the caller's own credential alone.
    assert_eq!(
        credentials
            .auth_cached()
            .and_then(|auth| auth.api_key().map(str::to_string)),
        Some("actor-secret".to_string())
    );
}
