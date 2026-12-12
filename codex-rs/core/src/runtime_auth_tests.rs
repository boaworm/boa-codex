//! Verifies the registration boundary that every runtime-backed request has to cross.

#![cfg(test)]

use super::*;
use codex_model_provider::validate_runtime_registration;

#[test]
fn a_first_party_runtime_has_no_registration_endpoint() {
    let runtime = RuntimeAuthManager::for_codex(
        AuthManager::from_auth_for_testing(codex_login::CodexAuth::from_api_key("test-key")),
        &uuid::Uuid::nil().to_string(),
    );

    let error = validate_runtime_registration(&runtime)
        .expect_err("this build has no agent-registration service to name");

    assert!(
        matches!(
            error.details(),
            codex_protocol::error::CodexErrorDetails::InvalidRequest(message)
                if message.contains("agent-registration service")
        ),
        "{error}"
    );
}
