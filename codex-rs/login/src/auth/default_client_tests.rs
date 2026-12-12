use super::*;
use core_test_support::skip_if_no_network;
use pretty_assertions::assert_eq;

#[test]
fn test_get_codex_user_agent() {
    // The request identity is one fixed token: the product and its build. Nothing about the
    // machine, the terminal program, or the caller may appear in it.
    let user_agent = get_codex_user_agent();
    assert_eq!(user_agent, DEFAULT_ORIGINATOR.to_string());
    assert_eq!(
        user_agent,
        format!("{BOA_CODEX_CLIENT_NAME}/{}", env!("CARGO_PKG_VERSION"))
    );
    assert!(
        user_agent
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '/')),
        "user agent {user_agent:?} carries more than the product and build"
    );
}

#[test]
fn default_headers_send_only_the_fixed_identity() {
    let headers = default_headers();
    assert_eq!(
        headers
            .get("originator")
            .and_then(|value| value.to_str().ok()),
        Some(DEFAULT_ORIGINATOR)
    );
    assert_eq!(
        headers
            .get(http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok()),
        Some(DEFAULT_ORIGINATOR)
    );
    for name in headers.keys() {
        assert!(
            matches!(
                name.as_str(),
                "originator" | "user-agent" | RESIDENCY_HEADER_NAME
            ),
            "unexpected default outbound header {name}"
        );
    }
}

#[test]
fn is_first_party_originator_matches_known_values() {
    assert_eq!(is_first_party_originator(DEFAULT_ORIGINATOR), true);
    assert_eq!(is_first_party_originator("codex-tui"), true);
    assert_eq!(is_first_party_originator("codex_vscode"), true);
    assert_eq!(is_first_party_originator("Codex Something Else"), true);
    assert_eq!(is_first_party_originator("codex_cli"), false);
    assert_eq!(is_first_party_originator("Other"), false);
}

#[test]
fn is_first_party_chat_originator_matches_known_values() {
    assert_eq!(is_first_party_chat_originator("codex_atlas"), true);
    assert_eq!(
        is_first_party_chat_originator("codex_chatgpt_desktop"),
        true
    );
    assert_eq!(is_first_party_chat_originator(DEFAULT_ORIGINATOR), false);
    assert_eq!(is_first_party_chat_originator("codex_vscode"), false);
}

#[test]
fn add_originator_header_inserts_non_default_originator() {
    let default_originator = originator();
    let thread_originator = if default_originator.value == "chatgpt_cca" {
        "codex_work_cca"
    } else {
        "chatgpt_cca"
    };
    let mut headers = HeaderMap::new();

    add_originator_header(&mut headers, thread_originator);

    assert_eq!(
        headers
            .get("originator")
            .and_then(|value| value.to_str().ok()),
        Some(thread_originator)
    );
}

#[test]
fn add_originator_header_preserves_provider_default() {
    let default_originator = originator();
    let mut headers = HeaderMap::new();
    headers.insert(
        "originator",
        HeaderValue::from_static("provider-originator"),
    );

    add_originator_header(&mut headers, &default_originator.value);

    assert_eq!(
        headers
            .get("originator")
            .and_then(|value| value.to_str().ok()),
        Some("provider-originator")
    );
}

#[test]
fn add_originator_header_omits_invalid_originator() {
    let mut headers = HeaderMap::new();

    add_originator_header(&mut headers, "invalid\noriginator");

    assert!(headers.is_empty());
}

#[tokio::test]
async fn test_create_client_sets_default_headers() {
    skip_if_no_network!();

    set_default_client_residency_requirement(Some(ResidencyRequirement::Us));

    use wiremock::Mock;
    use wiremock::MockServer;
    use wiremock::ResponseTemplate;
    use wiremock::matchers::method;
    use wiremock::matchers::path;

    let client = create_client();

    // Spin up a local mock server and capture a request.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    let resp = client
        .get(server.uri())
        .send()
        .await
        .expect("failed to send request");
    assert!(resp.status().is_success());

    let requests = server
        .received_requests()
        .await
        .expect("failed to fetch received requests");
    assert!(!requests.is_empty());
    let headers = &requests[0].headers;

    // originator header is set to the provided value
    let originator_header = headers
        .get("originator")
        .expect("originator header missing");
    assert_eq!(originator_header.to_str().unwrap(), originator().value);

    // User-Agent matches the computed Codex UA for that originator
    let expected_ua = get_codex_user_agent();
    let ua_header = headers
        .get("user-agent")
        .expect("user-agent header missing");
    assert_eq!(ua_header.to_str().unwrap(), expected_ua);

    let residency_header = headers
        .get(RESIDENCY_HEADER_NAME)
        .expect("residency header missing");
    assert_eq!(residency_header.to_str().unwrap(), "us");

    set_default_client_residency_requirement(/*enforce_residency*/ None);
}

#[tokio::test]
async fn signed_reject_routes_preserve_invalid_ca_errors() {
    const CHILD: &str = "CODEX_TEST_SIGNED_ROUTE_INVALID_CA";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("invalid.pem");
        std::fs::write(&ca, "invalid certificate").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("signed_reject_routes_preserve_invalid_ca_errors")
            .arg("--nocapture")
            .env(CHILD, "1")
            .env("CODEX_CA_CERTIFICATE", ca)
            .env_remove("SSL_CERT_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let url = "https://127.0.0.1:9/";
    let factory = HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault)
        .with_sensitive_header_protection();
    let sync_client = create_client_for_route(
        &factory,
        url,
        ClientRouteClass::Api,
        ClientRedirectPolicy::Reject,
    )
    .unwrap();
    let async_client = create_client_for_route_async(
        factory,
        url.into(),
        ClientRouteClass::Api,
        ClientRedirectPolicy::Reject,
    )
    .await
    .unwrap();
    for client in [sync_client, async_client] {
        let error = client.get(url).send().await.unwrap_err();
        assert!(
            matches!(
                error,
                codex_http_client::HttpError::Route(
                    codex_http_client::RouteAwareClientPoolError::Build(
                        codex_http_client::BuildRouteAwareHttpClientError::CustomCa(_)
                    )
                )
            ),
            "{error}"
        );
    }
}
