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
        allow_plain_http: false,
        proxy: None,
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
        allow_plain_http: false,
        proxy: None,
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
        allow_plain_http: false,
        proxy: None,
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

/// The address rules for a credential carried over plain `http`, including the spellings that
/// used to be decided by text (a decimal IP, a `user@host` authority, a URL with no host).
#[test]
fn credentials_are_not_sent_in_clear_beyond_the_local_network() {
    for local in [
        "https://example.com/v1",
        "https://example.com:8443/v1",
        "http://localhost:8000/v1",
        "http://LOCALHOST:8000/v1",
        "http://my-box.localhost:8000/v1",
        "http://127.0.0.1:8000/v1",
        "http://[::1]:8000/v1",
        "http://192.168.1.143:8000/v1",
        "http://10.0.0.5/v1",
        "http://172.16.3.4/v1",
        "http://169.254.9.9/v1",
        "http://0.0.0.0:8000/v1",
        "http://[fd00::2]:8000/v1",
        "http://[fe80::1]:8000/v1",
    ] {
        assert!(!sends_credentials_in_clear(local), "{local}");
    }
    for public in [
        "http://example.com/v1",
        "HTTP://Example.com:8000/v1",
        "http://8.8.8.8/v1",
        "http://[2001:db8::1]/v1",
        // A name with no dots is whoever the network you are on answers for.
        "http://spark:8000/v1",
        "http://gpu.local/v1",
        "http://box.home.arpa:8000/v1",
        // The client dials 8.8.8.8, whatever the text looks like.
        "http://134744072/v1",
        // userinfo is a secret in the URL, not a hint that the host is local.
        "http://user@example.com/v1",
        "http://evil.com@localhost/v1",
        "http://localhost@evil.com/v1",
        // Nothing here shows the endpoint is local: a single-label name, or an address the
        // parser refused outright.
        "http:/host/v1",
        "http://exa mple.com/v1",
    ] {
        assert!(sends_credentials_in_clear(public), "{public}");
    }
    // An address the parser refused is only counted as clear text when the scheme says so.
    assert!(!sends_credentials_in_clear("https://exa mple.com/v1"));
    assert!(!sends_credentials_in_clear("file:///home/henrik/model/v1"));
    assert!(!sends_credentials_in_clear(""));
}

fn provider_at(base_url: &str, env_key: Option<&str>) -> ModelProviderInfo {
    ModelProviderInfo {
        env_key: env_key.map(str::to_string),
        ..create_oss_provider_with_base_url(base_url, WireApi::Responses)
    }
}

/// `validate` is what refuses a configuration, so it decides on the credential the block
/// actually carries and on the address the client will dial.
#[test]
fn a_provider_is_refused_when_it_would_send_a_credential_in_clear() {
    assert!(provider_at("http://example.com/v1", None).validate().is_ok());
    assert!(provider_at("http://example.com/v1", Some("T")).validate().is_err());
    assert!(provider_at("http://192.168.1.2/v1", Some("T")).validate().is_ok());
    assert!(provider_at("https://example.com/v1", Some("T")).validate().is_ok());
    // A local network name is not proof of a local network.
    assert!(provider_at("http://spark:8000/v1", Some("T")).validate().is_err());
    // ... unless the block says so, and even then only for a name, never an address.
    let named = ModelProviderInfo {
        allow_plain_http: true,
        ..provider_at("http://gpu.local:8000/v1", Some("T"))
    };
    assert!(named.validate().is_ok());
    let public_ip = ModelProviderInfo {
        allow_plain_http: true,
        ..provider_at("http://198.51.100.7/v1", Some("T"))
    };
    assert!(public_ip.validate().is_err());
    let public_name = ModelProviderInfo {
        allow_plain_http: true,
        ..provider_at("http://api.example.com/v1", Some("T"))
    };
    assert!(public_name.validate().is_err());
}

/// A key in a header or a query parameter is a credential too: the old check only knew
/// `env_key`, `experimental_bearer_token`, `auth` and `requires_openai_auth`.
#[test]
fn headers_and_query_parameters_count_as_credentials() {
    let base_url = "http://198.51.100.7/v1";
    let secret_header = || Some(maplit::hashmap! { "x-api-key".to_string() => "s3cret".into() });
    // `env_http_headers` holds the name of the variable that holds the key.
    let named_env_header = || Some(maplit::hashmap! { "x-api-key".to_string() => "X_API_KEY".to_string() });
    let secret_param = || Some(maplit::hashmap! { "api_key".to_string() => "s3cret".into() });
    let cases = [
        ModelProviderInfo {
            http_headers: secret_header(),
            ..provider_at(base_url, None)
        },
        ModelProviderInfo {
            env_http_headers: named_env_header(),
            ..provider_at(base_url, None)
        },
        ModelProviderInfo {
            query_params: secret_param(),
            ..provider_at(base_url, None)
        },
        ModelProviderInfo {
            requires_openai_auth: true,
            ..provider_at(base_url, None)
        },
    ];
    for case in cases {
        let name = format!("{:?}", case.base_url);
        assert!(case.has_configured_credential(), "{name}");
        assert!(case.exposes_credentials_in_clear(), "{name}");
        assert!(case.validate().is_err(), "{name}");
    }

    // An empty map carries nothing, so it must not refuse an otherwise plain endpoint.
    let empty = ModelProviderInfo {
        http_headers: Some(maplit::hashmap! {}),
        query_params: Some(maplit::hashmap! {}),
        ..provider_at(base_url, None)
    };
    assert!(!empty.has_configured_credential());
    assert!(empty.validate().is_ok());
}

/// What decides whether the app server starts its model-catalog refresh timer for a provider
/// (task 16): a plain endpoint has nothing to fetch, so the timer would only wake the process.
#[test]
fn only_a_provider_with_something_to_fetch_has_a_remote_catalog() {
    let plain = provider_at("http://127.0.0.1:8000/v1", None);
    assert!(!plain.has_remote_catalog());

    let catalog_url = ModelProviderInfo {
        model_catalog_url: Some("http://127.0.0.1:8000/v1/models".into()),
        ..plain.clone()
    };
    assert!(catalog_url.has_remote_catalog());

    let base_dir = tempdir().expect("tempdir");
    let command_auth = ModelProviderInfo {
        auth: Some(ModelProviderAuthInfo {
            command: "print-token".to_string(),
            args: Vec::new(),
            timeout_ms: NonZeroU64::new(5_000).expect("non-zero"),
            refresh_interval_ms: 300_000,
            cwd: AbsolutePathBuf::resolve_path_against_base(".", base_dir.path()),
        }),
        ..plain.clone()
    };
    assert!(command_auth.has_remote_catalog());

    let gateway: ModelProviderInfo = toml::from_str(
        r#"
base_url = "http://127.0.0.1:8000/v1"

[gateway_oauth]
authorization_url = "https://login.example.test/authorize"
token_url = "https://login.example.test/token"
client_id = "codex"
"#,
    )
    .expect("gateway provider should parse");
    assert!(gateway.has_remote_catalog());

    // The first-party backend routes serve a catalog the picker reads.
    assert!(
        ModelProviderInfo::create_openai_provider(Some(CHATGPT_CODEX_BASE_URL.to_string()))
            .has_remote_catalog()
    );
    assert!(
        !ModelProviderInfo::create_openai_provider(Some(
            "https://gateway.example.test/v1".to_string()
        ))
        .has_remote_catalog()
    );
}

/// A gateway session is a credential too, so a plain-`http` endpoint that carries one is
/// reported by the same check even though the block names no `env_key`.
#[test]
fn a_gateway_credential_counts_as_a_credential() {
    let gateway: ModelProviderInfo = toml::from_str(
        r#"
name = "Gateway"
base_url = "http://198.51.100.7/v1"

[gateway_oauth]
authorization_url = "https://login.example.test/authorize"
token_url = "https://login.example.test/token"
client_id = "codex"
"#,
    )
    .expect("gateway provider should parse");
    assert!(gateway.has_configured_credential());
    assert!(gateway.exposes_credentials_in_clear());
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
fn endpoints_follow_local_endpoints_else_the_sorted_ids() {
    let mut providers = HashMap::new();
    for id in ["spark", "remote"] {
        providers.insert(
            id.to_string(),
            create_oss_provider_with_base_url("http://127.0.0.1:8000/v1", WireApi::Responses),
        );
    }
    providers.insert("no-address".to_string(), ModelProviderInfo::default());
    assert_eq!(endpoint_ids(&providers, None), vec!["remote", "spark"]);
    let listed = vec!["spark".to_string()];
    assert_eq!(endpoint_ids(&providers, Some(&listed)), listed);
}

#[test]
fn an_old_boa_config_is_turned_into_toml() {
    let toml = boa_config_as_toml(
        r#"{"endpoints": [{"id": "spark", "name": "spark (vLLM)",
            "base_url": "http://192.168.1.143:8000/v1", "env_key": "SPARK_KEY"}]}"#,
    );
    assert_eq!(
        toml.as_deref(),
        Some(
            "[model_providers.spark]\nname = \"spark (vLLM)\"\nbase_url = \"http://192.168.1.143:8000/v1\"\nenv_key = \"SPARK_KEY\"\n\n"
        )
    );
    assert_eq!(boa_config_as_toml("not json"), None);
}

// No provider is built in, apart from the one a test binary registers.
#[test]
fn built_in_model_providers_contains_only_the_test_endpoint() {
    set_test_local_endpoints();

    assert_eq!(
        built_in_model_providers().into_keys().collect::<Vec<_>>(),
        vec![TEST_LOCAL_ENDPOINT_ID.to_string()],
    );
    assert_eq!(
        default_local_provider_id(),
        Some(TEST_LOCAL_ENDPOINT_ID.to_string())
    );
}

/// boa-codex (task 15): session affinity goes only to OpenAI's own service. A block that is
/// merely named "OpenAI" but points at another server is a configured endpoint.
#[test]
fn only_an_openai_named_provider_on_an_openai_host_is_first_party() {
    let openai = |base_url: Option<&str>| {
        ModelProviderInfo::create_openai_provider(base_url.map(str::to_string))
    };
    assert!(openai(None).is_first_party_endpoint());
    assert!(openai(Some("https://api.openai.com/v1")).is_first_party_endpoint());
    assert!(openai(Some("https://chatgpt.com/backend-api/codex")).is_first_party_endpoint());
    // A config block that borrows the name but points elsewhere is a configured endpoint.
    let named_openai = |base_url: &str| {
        toml::from_str::<ModelProviderInfo>(&format!(
            "name = \"OpenAI\"\nbase_url = \"{base_url}\""
        ))
        .expect("provider block")
    };
    assert!(!named_openai("http://127.0.0.1:8000/v1").is_first_party_endpoint());
    assert!(!named_openai("https://gh200.example/vllm/v1").is_first_party_endpoint());
    assert!(named_openai("https://api.openai.com/v1").is_first_party_endpoint());
    let local = create_oss_provider_with_base_url("https://api.openai.com/v1", WireApi::Responses);
    assert!(
        !local.is_first_party_endpoint(),
        "a provider not named OpenAI is never first party"
    );
}

/// The name of an endpoint's token comes from the user's configuration, so nothing about it
/// has to look like a credential (`GH200_AUTH`). Registering the providers therefore hands
/// the names to the shared environment builder, which filters them on every path that starts a
/// process rather than only the one that builds the command environment.
#[test]
fn registering_providers_hides_their_token_variables_from_children() {
    // Names no other test uses: the registry of token variables only grows.
    const ENV_KEY: &str = "T14_REGISTERING_PROVIDERS_ENV_KEY";
    const HEADER_VAR: &str = "T14_REGISTERING_PROVIDERS_GATEWAY_VAR";
    assert!(!codex_protocol::shell_environment::is_non_inheritable_env_var(ENV_KEY));
    assert!(!codex_protocol::shell_environment::is_non_inheritable_env_var(HEADER_VAR));

    let providers = HashMap::from([(
        "t14-provider".to_string(),
        ModelProviderInfo {
            name: "t14".to_string(),
            // No base_url, so registering this provider leaves the default endpoint alone.
            env_key: Some(ENV_KEY.to_string()),
            env_http_headers: Some(maplit::hashmap! {
                "X-Gateway-Auth".to_string() => HEADER_VAR.to_string(),
            }),
            ..Default::default()
        },
    )]);

    register_providers(&providers, /*listed*/ None);

    let token_vars = endpoint_token_vars();
    assert!(
        token_vars.contains(&ENV_KEY.to_string()),
        "env_key missing from {token_vars:?}"
    );
    assert!(
        token_vars.contains(&HEADER_VAR.to_string()),
        "the variable of env_http_headers missing from {token_vars:?}"
    );
    assert!(codex_protocol::shell_environment::is_non_inheritable_env_var(ENV_KEY));
    assert!(codex_protocol::shell_environment::is_non_inheritable_env_var(HEADER_VAR));
}
