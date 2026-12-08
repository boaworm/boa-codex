use super::*;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_absolute_path::AbsolutePathBufGuard;
use pretty_assertions::assert_eq;
use std::num::NonZeroU64;
use tempfile::tempdir;

#[test]
fn runtime_internal_metadata_opt_in_is_not_serialized_or_configurable() {
    let trusted = ModelProviderInfo {
        include_internal_metadata: true,
        ..Default::default()
    };
    assert_eq!(
        toml::to_string(&trusted).unwrap(),
        toml::to_string(&ModelProviderInfo::default()).unwrap(),
    );
    assert_eq!(
        toml::from_str::<ModelProviderInfo>("include_internal_metadata = true").unwrap(),
        ModelProviderInfo::default(),
    );
}

#[test]
fn test_api_provider_applies_current_managed_residency() {
    let info = ModelProviderInfo {
        http_headers: Some(maplit::hashmap! {
            "X-OpenAI-Internal-Codex-Residency".to_string() => "eu".into(),
            "x-provider-header".to_string() => "preserved".into(),
        }),
        ..ModelProviderInfo::create_openai_provider(Some("https://example.com/v1".to_string()))
    };
    let original_info = info.clone();
    let previous_requirement = read_managed_residency_requirement();
    set_managed_residency_requirement(Some(ResidencyRequirement::Us));
    let managed = info.to_api_provider(/*auth_mode*/ None);
    set_managed_residency_requirement(/*enforce_residency*/ None);
    let unmanaged = info.to_api_provider(/*auth_mode*/ None);
    set_managed_residency_requirement(previous_requirement);

    assert_eq!(
        managed.expect("managed provider should resolve").headers,
        HeaderMap::from_iter([
            (
                HeaderName::from_static(RESIDENCY_HEADER_NAME),
                HeaderValue::from_static("us")
            ),
            (
                HeaderName::from_static("x-provider-header"),
                HeaderValue::from_static("preserved")
            ),
        ])
    );
    assert_eq!(
        unmanaged
            .expect("unmanaged provider should resolve")
            .headers,
        HeaderMap::from_iter([
            (
                HeaderName::from_static(RESIDENCY_HEADER_NAME),
                HeaderValue::from_static("eu")
            ),
            (
                HeaderName::from_static("x-provider-header"),
                HeaderValue::from_static("preserved")
            ),
        ])
    );
    assert_eq!(info, original_info);
}

#[test]
fn test_deserialize_ollama_model_provider_toml() {
    let azure_provider_toml = r#"
name = "Ollama"
base_url = "http://localhost:11434/v1"
        "#;
    let expected_provider = ModelProviderInfo {
        name: "Ollama".into(),
        base_url: Some("http://localhost:11434/v1".into()),
        model_catalog_url: None,
        env_key: None,
        env_key_instructions: None,
        experimental_bearer_token: None,
        auth: None,
        gateway_oauth: None,
        wire_api: WireApi::Responses,
        query_params: None,
        http_headers: None,
        env_http_headers: None,
        request_max_retries: None,
        stream_max_retries: None,
        stream_idle_timeout_ms: None,
        websocket_connect_timeout_ms: None,
        requires_openai_auth: false,
        supports_websockets: false,
        supports_standalone_web_search: false,
        capabilities: None,
        project_id: None,
        location: None,
        credential_file: None,
        include_internal_metadata: false,
    };

    let provider: ModelProviderInfo = toml::from_str(azure_provider_toml).unwrap();
    assert_eq!(expected_provider, provider);
}

#[test]
fn test_deserialize_azure_model_provider_toml() {
    let azure_provider_toml = r#"
name = "Azure"
base_url = "https://xxxxx.openai.azure.com/openai"
env_key = "AZURE_OPENAI_API_KEY"
query_params = { api-version = "2025-04-01-preview" }
        "#;
    let expected_provider = ModelProviderInfo {
        name: "Azure".into(),
        base_url: Some("https://xxxxx.openai.azure.com/openai".into()),
        model_catalog_url: None,
        env_key: Some("AZURE_OPENAI_API_KEY".into()),
        env_key_instructions: None,
        experimental_bearer_token: None,
        auth: None,
        gateway_oauth: None,
        wire_api: WireApi::Responses,
        query_params: Some(maplit::hashmap! {
            "api-version".to_string() => "2025-04-01-preview".into(),
        }),
        http_headers: None,
        env_http_headers: None,
        request_max_retries: None,
        stream_max_retries: None,
        stream_idle_timeout_ms: None,
        websocket_connect_timeout_ms: None,
        requires_openai_auth: false,
        supports_websockets: false,
        supports_standalone_web_search: false,
        capabilities: None,
        project_id: None,
        location: None,
        credential_file: None,
        include_internal_metadata: false,
    };

    let provider: ModelProviderInfo = toml::from_str(azure_provider_toml).unwrap();
    assert_eq!(expected_provider, provider);
}

#[test]
fn test_deserialize_example_model_provider_toml() {
    let azure_provider_toml = r#"
name = "Example"
base_url = "https://example.com"
env_key = "API_KEY"
http_headers = { "X-Example-Header" = "example-value" }
env_http_headers = { "X-Example-Env-Header" = "EXAMPLE_ENV_VAR" }
supports_standalone_web_search = true
        "#;
    let expected_provider = ModelProviderInfo {
        name: "Example".into(),
        base_url: Some("https://example.com".into()),
        model_catalog_url: None,
        env_key: Some("API_KEY".into()),
        env_key_instructions: None,
        experimental_bearer_token: None,
        auth: None,
        gateway_oauth: None,
        wire_api: WireApi::Responses,
        query_params: None,
        http_headers: Some(maplit::hashmap! {
            "X-Example-Header".to_string() => "example-value".into(),
        }),
        env_http_headers: Some(maplit::hashmap! {
            "X-Example-Env-Header".to_string() => "EXAMPLE_ENV_VAR".to_string(),
        }),
        request_max_retries: None,
        stream_max_retries: None,
        stream_idle_timeout_ms: None,
        websocket_connect_timeout_ms: None,
        requires_openai_auth: false,
        supports_websockets: false,
        supports_standalone_web_search: true,
        capabilities: None,
        project_id: None,
        location: None,
        credential_file: None,
        include_internal_metadata: false,
    };

    let provider: ModelProviderInfo = toml::from_str(azure_provider_toml).unwrap();
    assert_eq!(expected_provider, provider);
}

#[test]
fn test_deserialize_chat_wire_api_shows_helpful_error() {
    let provider_toml = r#"
name = "OpenAI using Chat Completions"
base_url = "https://api.openai.com/v1"
env_key = "OPENAI_API_KEY"
wire_api = "chat"
        "#;

    let err = toml::from_str::<ModelProviderInfo>(provider_toml).unwrap_err();
    assert!(err.to_string().contains(CHAT_WIRE_API_REMOVED_ERROR));
}

#[test]
fn test_deserialize_websocket_connect_timeout() {
    let provider_toml = r#"
name = "OpenAI"
base_url = "https://api.openai.com/v1"
websocket_connect_timeout_ms = 15000
supports_websockets = true
        "#;

    let provider: ModelProviderInfo = toml::from_str(provider_toml).unwrap();
    assert_eq!(provider.websocket_connect_timeout_ms, Some(15_000));
}

#[test]
fn a_provider_without_base_url_has_no_default_server() {
    for auth_mode in [None, Some(AuthMode::Headers), Some(AuthMode::ApiKey)] {
        let result =
            ModelProviderInfo::create_openai_provider(/*base_url*/ None).to_api_provider(auth_mode);
        assert!(result.is_err(), "{auth_mode:?}");
    }
}

#[test]
fn credentials_are_not_sent_in_clear_beyond_the_local_network() {
    for local in [
        "https://example.com/v1",
        "http://localhost:8000/v1",
        "http://127.0.0.1:8000/v1",
        "http://[::1]:8000/v1",
        "http://192.168.1.143:8000/v1",
        "http://10.0.0.5/v1",
        "http://spark:8000/v1",
        "http://gpu.local/v1",
        "http://box.home.arpa:8000/v1",
    ] {
        assert!(!sends_credentials_in_clear(local), "{local}");
    }
    for public in [
        "http://example.com/v1",
        "HTTP://Example.com:8000/v1",
        "http://8.8.8.8/v1",
        "http://user@example.com/v1",
        "http://[2001:db8::1]/v1",
    ] {
        assert!(sends_credentials_in_clear(public), "{public}");
    }

    let endpoint = |base_url: &str, env_key: &str| {
        format!(
            r#"{{"endpoints":[{{"id":"a","name":"A","base_url":"{base_url}"{env_key}}}]}}"#
        )
    };
    assert!(parse_boa_config(&endpoint("http://example.com/v1", "")).is_ok());
    assert!(parse_boa_config(&endpoint("http://example.com/v1", r#","env_key":"T""#)).is_err());
    assert!(parse_boa_config(&endpoint("http://192.168.1.2/v1", r#","env_key":"T""#)).is_ok());
}

#[test]
fn codex_backend_routes_require_codex_base_url() {
    for (base_url, expected) in [
        (None, true),
        (Some(CHATGPT_CODEX_BASE_URL), true),
        (Some("https://chatgpt-staging.com/backend-api/codex/"), true),
        (Some("https://backend.example.com/api/codex"), false),
        (Some("https://backend.example.com/api/codex/"), false),
        (Some("https://proxy.example.com/v1"), false),
    ] {
        let provider = ModelProviderInfo::create_openai_provider(base_url.map(str::to_owned));
        assert_eq!(provider.supports_codex_backend_routes(), expected);
    }
}

#[test]
fn test_uses_openai_actor_authorization() {
    let mut provider = ModelProviderInfo {
        http_headers: Some(maplit::hashmap! {
            "X-OpenAI-Actor-Authorization".to_string() => "actor-token".into(),
        }),
        ..ModelProviderInfo::default()
    };
    assert!(provider.uses_openai_actor_authorization());

    provider.http_headers = None;
    assert!(!provider.uses_openai_actor_authorization());

    provider.http_headers = Some(maplit::hashmap! {
        OPENAI_ACTOR_AUTHORIZATION_HEADER.to_string() => "  ".into(),
    });
    assert!(!provider.uses_openai_actor_authorization());

    provider.http_headers = Some(maplit::hashmap! {
        OPENAI_ACTOR_AUTHORIZATION_HEADER.to_string() => "actor-token".into(),
    });
    provider.requires_openai_auth = true;
    assert!(!provider.uses_openai_actor_authorization());
}

#[test]
fn test_deserialize_provider_auth_config_defaults() {
    let base_dir = tempdir().unwrap();
    let provider_toml = r#"
name = "Corp"

[auth]
command = "./scripts/print-token"
args = ["--format=text"]
        "#;

    let provider: ModelProviderInfo = {
        let _guard = AbsolutePathBufGuard::new(base_dir.path());
        toml::from_str(provider_toml).unwrap()
    };

    assert_eq!(
        provider.auth,
        Some(ModelProviderAuthInfo {
            command: "./scripts/print-token".to_string(),
            args: vec!["--format=text".into()],
            timeout_ms: NonZeroU64::new(5_000).unwrap(),
            refresh_interval_ms: 300_000,
            cwd: AbsolutePathBuf::resolve_path_against_base(".", base_dir.path()),
        })
    );
}

#[test]
fn test_merge_configured_model_providers_adds_custom_provider() {
    let custom_provider = ModelProviderInfo {
        name: "Custom".to_string(),
        base_url: Some("https://example.com/v1".to_string()),
        ..ModelProviderInfo::default()
    };
    let configured_model_providers =
        std::collections::HashMap::from([("custom".to_string(), custom_provider.clone())]);

    let mut expected = built_in_model_providers();
    expected.insert("custom".to_string(), custom_provider);

    assert_eq!(
        merge_configured_model_providers(
            built_in_model_providers(),
            configured_model_providers,
        ),
        Ok(expected)
    );
}

#[test]
fn test_deserialize_provider_auth_config_allows_zero_refresh_interval() {
    let base_dir = tempdir().unwrap();
    let provider_toml = r#"
name = "Corp"

[auth]
command = "./scripts/print-token"
refresh_interval_ms = 0
        "#;

    let provider: ModelProviderInfo = {
        let _guard = AbsolutePathBufGuard::new(base_dir.path());
        toml::from_str(provider_toml).unwrap()
    };

    let auth = provider.auth.expect("auth config should deserialize");
    assert_eq!(auth.refresh_interval_ms, 0);
    assert_eq!(auth.refresh_interval(), None);
}

#[test]
fn model_catalog_url_deserializes_without_changing_inference_routing() {
    let provider: ModelProviderInfo = toml::from_str(
        r#"
name = "Gateway"
base_url = "https://gateway.example/v1"
model_catalog_url = "https://gateway.example/codex/catalog?token=catalog-secret"
"#,
    )
    .unwrap();
    assert!(!format!("{provider:?}").contains("catalog-secret"));
    assert_eq!(
        provider,
        ModelProviderInfo {
            name: "Gateway".to_string(),
            base_url: Some("https://gateway.example/v1".to_string()),
            model_catalog_url: Some(
                "https://gateway.example/codex/catalog?token=catalog-secret".into()
            ),
            ..ModelProviderInfo::default()
        }
    );
    assert_eq!(
        provider
            .to_api_provider(Some(AuthMode::ApiKey))
            .unwrap()
            .base_url,
        "https://gateway.example/v1"
    );
}

#[test]
fn cyber_access_program_capability_uses_provider_identity_and_explicit_overrides() {
    for provider_id in [
        OPENAI_PROVIDER_ID,
        "proxy",
        AMAZON_BEDROCK_PROVIDER_ID,
        GCP_PROVIDER_ID,
    ] {
        for configured in [None, Some(false), Some(true)] {
            // A custom provider cannot gain the default by copying OpenAI's display name.
            let config = match configured {
                Some(enabled) => format!(
                    "name = \"OpenAI\"\n[capabilities]\ncyber_access_programs = {enabled}\n"
                ),
                None => "name = \"OpenAI\"\n".to_owned(),
            };
            let provider: ModelProviderInfo = toml::from_str(&config).unwrap();
            assert_eq!(
                provider.supports_cyber_access_programs(provider_id),
                configured.unwrap_or(provider_id == OPENAI_PROVIDER_ID),
            );
            let round_trip: ModelProviderInfo =
                toml::from_str(&toml::to_string(&provider).unwrap()).unwrap();
            assert_eq!(round_trip, provider);
        }
    }
}

#[test]
fn boa_config_parses_endpoints() {
    let endpoints = parse_boa_config(
        r#"{"endpoints": [
            {"id": "remote", "name": "remote (vLLM)", "base_url": "https://remote.server.name/vllm/v1"},
            {"id": "spark", "name": "spark (vLLM)", "base_url": "http://192.168.1.143:8000/v1", "env_key": "SPARK_KEY"}
        ]}"#,
    )
    .expect("valid config");
    assert_eq!(
        endpoints,
        vec![
            LocalEndpoint {
                id: "remote".to_string(),
                name: "remote (vLLM)".to_string(),
                base_url: "https://remote.server.name/vllm/v1".to_string(),
                env_key: None,
            },
            LocalEndpoint {
                id: "spark".to_string(),
                name: "spark (vLLM)".to_string(),
                base_url: "http://192.168.1.143:8000/v1".to_string(),
                env_key: Some("SPARK_KEY".to_string()),
            },
        ]
    );
    let provider = create_local_endpoint_provider(&endpoints[1]);
    assert_eq!(provider.base_url.as_deref(), Some("http://192.168.1.143:8000/v1"));
    assert_eq!(provider.env_key.as_deref(), Some("SPARK_KEY"));
}

#[test]
fn boa_config_rejects_bad_input() {
    assert!(parse_boa_config("not json").is_err());
    assert!(parse_boa_config(r#"{"endpoints": [{"id": "a", "name": "a"}]}"#).is_err());
    assert!(parse_boa_config(r#"{"endpoints": [{"id": "", "name": "a", "base_url": "x"}]}"#).is_err());
    assert!(
        parse_boa_config(
            r#"{"endpoints": [{"id": "a", "name": "a", "base_url": "x"}, {"id": "a", "name": "b", "base_url": "y"}]}"#
        )
        .is_err()
    );
    assert!(parse_boa_config(r#"{"endpoint": []}"#).is_err());
    assert_eq!(parse_boa_config("{}"), Ok(Vec::new()));
}

// Local patch (M1.10 item 6): the default provider list is exactly the endpoints from
// boa-config.json (or the set a test binary registers). No first-party or cloud provider.
#[test]
fn built_in_model_providers_contains_only_local_endpoints() {
    set_test_local_endpoints();

    assert_eq!(
        built_in_model_providers().into_keys().collect::<Vec<_>>(),
        vec![TEST_LOCAL_ENDPOINT_ID.to_string()],
    );
    assert_eq!(default_local_provider_id(), Some(TEST_LOCAL_ENDPOINT_ID));
    assert!(local_endpoints_error().is_none());
}

#[test]
fn parse_boa_config_rejects_reserved_endpoint_names() {
    for name in [
        "OpenAI",
        "Amazon Bedrock",
        "Amazon Bedrock Runtime",
        "Google Cloud Vertex AI",
    ] {
        let text = format!(
            r#"{{"endpoints":[{{"id":"box","name":"{name}",
"base_url":"http://127.0.0.1:8000/v1"}}]}}"#
        );
        let err = parse_boa_config(&text)
            .expect_err("a local endpoint may not borrow a built-in provider name");

        assert!(err.contains("is reserved"), "unexpected error for `{name}`: {err}");
    }
}
