//! Authorization gate for the loopback task-tools listener.

use super::TaskToolBearerToken;
use super::authorize_task_tools_request;
use super::bearer_token;
use super::host_without_port;
use super::is_loopback_authority;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::AUTHORIZATION;
use axum::http::header::HOST;
use axum::http::header::ORIGIN;
use pretty_assertions::assert_eq;

fn headers(authorization: Option<&str>, host: Option<&str>, origin: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        (AUTHORIZATION, authorization),
        (HOST, host),
        (ORIGIN, origin),
    ] {
        if let Some(value) = value {
            headers.insert(name, value.parse().expect("valid header value"));
        }
    }
    headers
}

#[test]
fn generated_tokens_are_unique_and_carry_full_entropy() {
    let first = TaskToolBearerToken::generate();
    let second = TaskToolBearerToken::generate();
    assert_ne!(first.authorization, second.authorization);
    let secret = first
        .authorization
        .strip_prefix("Bearer ")
        .expect("bearer scheme");
    // 32 random bytes rendered as lowercase hex.
    assert_eq!(secret.len(), 64);
    assert!(
        secret
            .chars()
            .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase())
    );
}

#[test]
fn debug_output_omits_the_token() {
    let token = TaskToolBearerToken::generate();
    let rendered = format!("{token:?}");
    assert!(
        !rendered.contains(
            token
                .authorization()
                .strip_prefix("Bearer ")
                .expect("bearer scheme")
        ),
        "debug output leaked the token: {rendered}"
    );
}

#[test]
fn bearer_comparison_accepts_only_the_exact_token() {
    let token = TaskToolBearerToken::generate();
    let secret = token
        .authorization()
        .strip_prefix("Bearer ")
        .expect("bearer scheme");
    assert!(token.is_expected_authorized(token.authorization()));
    assert!(token.is_expected_authorized(&format!("bearer {secret}")));
    assert!(!token.is_expected_authorized(&format!("Bearer {secret} ")));
    assert!(!token.is_expected_authorized(&format!("Bearer {}0", secret)));
    assert!(!token.is_expected_authorized("Bearer "));
    assert!(!token.is_expected_authorized(secret));
    assert!(!token.is_expected_authorized("Basic dXNlcjpwYXNz"));
    assert!(!token.is_expected_authorized(""));
}

#[test]
fn bearer_parser_requires_the_scheme() {
    assert_eq!(bearer_token("Bearer abc"), Some("abc"));
    assert_eq!(bearer_token("BEARER abc"), Some("abc"));
    assert_eq!(bearer_token("Token abc"), None);
    assert_eq!(bearer_token("Bearer"), None);
    assert_eq!(bearer_token("Bearer  "), None);
}

#[test]
fn request_gate_requires_token_host_and_no_origin() {
    let token = TaskToolBearerToken::generate();
    let secret = token
        .authorization()
        .strip_prefix("Bearer ")
        .expect("bearer scheme");
    let valid = headers(
        Some(&format!("Bearer {secret}")),
        Some("127.0.0.1:4321"),
        None,
    );
    assert_eq!(authorize_task_tools_request(&valid, &token), Ok(()));

    let missing_token = headers(None, Some("127.0.0.1:4321"), None);
    assert_eq!(
        authorize_task_tools_request(&missing_token, &token),
        Err(StatusCode::UNAUTHORIZED)
    );

    let wrong_token = headers(Some("Bearer deadbeef"), Some("127.0.0.1:4321"), None);
    assert_eq!(
        authorize_task_tools_request(&wrong_token, &token),
        Err(StatusCode::UNAUTHORIZED)
    );

    // A rebinding attempt reaches the listener with an attacker-controlled Host.
    let foreign_host = headers(
        Some(&format!("Bearer {secret}")),
        Some("evil.example:4321"),
        None,
    );
    assert_eq!(
        authorize_task_tools_request(&foreign_host, &token),
        Err(StatusCode::BAD_REQUEST)
    );

    let missing_host = headers(Some(&format!("Bearer {secret}")), None, None);
    assert_eq!(
        authorize_task_tools_request(&missing_host, &token),
        Err(StatusCode::BAD_REQUEST)
    );

    // A browser cannot add this header on its own; its presence is never expected.
    let with_origin = headers(
        Some(&format!("Bearer {secret}")),
        Some("127.0.0.1:4321"),
        Some("http://127.0.0.1:4321"),
    );
    assert_eq!(
        authorize_task_tools_request(&with_origin, &token),
        Err(StatusCode::FORBIDDEN)
    );
}

#[test]
fn only_loopback_authorities_are_accepted() {
    for authority in [
        "127.0.0.1:4321",
        "127.0.0.1",
        "127.2.3.4:1",
        "localhost:4321",
        "LOCALHOST",
        "[::1]:4321",
        "::1",
    ] {
        assert!(
            is_loopback_authority(Some(authority)),
            "{authority} should be loopback"
        );
    }
    for authority in [
        "evil.example:4321",
        "10.0.0.8:4321",
        "0.0.0.0:4321",
        "[::ffff:8.8.8.8]:4321",
        "",
    ] {
        assert!(
            !is_loopback_authority(Some(authority)),
            "{authority} should not be loopback"
        );
    }
    assert!(!is_loopback_authority(None));
}

#[test]
fn host_without_port_keeps_ipv6_hosts() {
    assert_eq!(host_without_port("127.0.0.1:4321"), "127.0.0.1");
    assert_eq!(host_without_port("localhost:4321"), "localhost");
    assert_eq!(host_without_port("localhost"), "localhost");
    assert_eq!(host_without_port("::1"), "::1");
    assert_eq!(host_without_port("[::1]:4321"), "::1");
    assert_eq!(host_without_port("127.0.0.1:"), "127.0.0.1");
}
