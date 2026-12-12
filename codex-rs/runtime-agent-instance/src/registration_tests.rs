//! Endpoint rules and the assertion signed by a finished registration, without a live server.

use super::*;
use crate::AgentHostAuthorization;
use crate::AuthenticatedActorAuthorization;
use crate::RuntimeAgentInstance;
use crate::RuntimeRegistrationMetadata;
use crate::RuntimeRole;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::Signature;
use ed25519_dalek::VerifyingKey;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use uuid::Uuid;

fn pending() -> RuntimeRegistration {
    RuntimeRegistration::new(
        AuthenticatedActorAuthorization::PlatformApiKey {
            selection: Default::default(),
            credential: "actor-secret".into(),
        },
        AgentHostAuthorization::InstallationId {
            installation_id: Uuid::nil(),
        },
        RuntimeRegistrationMetadata {
            harness: Some("codex".into()),
            harness_version: Some("1.0.0".into()),
            role: RuntimeRole::OrchestratorAndExecutor,
        },
    )
    .unwrap()
}

fn registered() -> RuntimeRegistrationResponse {
    serde_json::from_value(json!({
        "runtime_agent_instance_id": "agent-instance-test",
        "agent_host_id": "host-test",
        "actor": {
            "kind": "platform",
            "user_id": "user-test",
            "organization_id": "org-test",
            "project_id": "proj-test"
        }
    }))
    .unwrap()
}

#[tokio::test]
async fn every_endpoint_is_refused_without_a_request() {
    // A refused endpoint cannot carry the actor credential anywhere, so no policy or proxy
    // decision is ever consulted for a registration.
    for endpoint in [
        "https://register.example/agent/register",
        "http://127.0.0.1:9/agent/register",
    ] {
        let client = RuntimeRegistrationClient::new(endpoint.parse().unwrap()).unwrap();

        assert!(
            matches!(
                client.register(&pending()).await,
                Err(RegistrationError::Disabled)
            ),
            "{endpoint} must not be registered with"
        );
    }
}

#[test]
fn registration_rejects_unsafe_endpoints() {
    for endpoint in [
        "http://register.example.com/register",
        "https://user:secret@register.example.com/register",
        "https://register.example.com/register?token=secret",
    ] {
        assert!(matches!(
            RuntimeRegistrationClient::new(endpoint.parse().unwrap()),
            Err(RegistrationError::InvalidEndpoint)
        ));
    }
}

#[test]
fn registration_keeps_the_loopback_endpoint_it_was_given() {
    let client =
        RuntimeRegistrationClient::new("http://127.0.0.1:43700/agent/register".parse().unwrap())
            .expect("loopback registration endpoint");

    assert_eq!(
        client.endpoint().as_str(),
        "http://127.0.0.1:43700/agent/register"
    );
}

#[test]
fn new_initializations_use_new_keys_and_retry_ids() {
    let first = pending();
    let second = pending();
    assert_ne!(first.initialization_id, second.initialization_id);
    assert_ne!(first.request.public_key, second.request.public_key);
}

#[test]
fn a_finished_registration_signs_assertions_for_its_own_key() {
    let registration = pending();
    let info = registered();
    let runtime = registration.finish(info);
    let key = verifying_key(&registration.request.public_key);
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let first = verify_assertion(&runtime, &key);
    let second = verify_assertion(&runtime, &key);
    let after = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    assert_ne!(first["id"], second["id"]);
    for payload in [first, second] {
        assert!(Uuid::parse_str(payload["id"].as_str().unwrap()).is_ok());
        assert!((before..=after).contains(&payload["iat"].as_u64().unwrap()));
        assert_eq!(
            payload,
            json!({
                "version": 1, "runtime_agent_instance": "agent-instance-test",
                "iat": payload["iat"], "id": payload["id"]
            })
        );
    }
}

fn verifying_key(public_key: &str) -> VerifyingKey {
    let key = STANDARD
        .decode(public_key.split_once(' ').unwrap().1)
        .unwrap();
    VerifyingKey::from_bytes(key[19..].try_into().unwrap()).unwrap()
}

fn verify_assertion(runtime: &RuntimeAgentInstance, key: &VerifyingKey) -> Value {
    let assertion = runtime.assertion().unwrap();
    let parts: Vec<_> = assertion.split('.').collect();
    assert_eq!(parts.len(), 4);
    assert_eq!(parts[0], "1");
    assert!(!assertion.contains('='));
    let protected: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(
        protected,
        json!({"alg": "EdDSA", "typ": "openai-agent-assertion+jws"})
    );
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(parts[3]).unwrap()).unwrap();
    key.verify_strict(format!("{}.{}", parts[1], parts[2]).as_bytes(), &signature)
        .unwrap();
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).unwrap()
}
