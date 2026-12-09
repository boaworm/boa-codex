//! Exercises live catalog routing through the public model/list RPC.

use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ConfigWriteResponse;
use codex_app_server_protocol::ModelListParams;
use codex_app_server_protocol::ModelListResponse;
use codex_app_server_protocol::ModelProviderConfigWriteResponse;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::WriteStatus;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelsResponse;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use wiremock::Mock;
use wiremock::MockServer;
use wiremock::ResponseTemplate;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path_regex;

fn catalog(slug: &str) -> Result<ModelsResponse> {
    Ok(ModelsResponse {
        models: vec![serde_json::from_value::<ModelInfo>(json!({
            "slug": slug,
            "display_name": slug,
            "supported_reasoning_levels": [],
            "shell_type": "shell_command",
            "visibility": "list",
            "supported_in_api": true,
            "priority": 0,
            "support_verbosity": false,
            "truncation_policy": {"mode": "bytes", "limit": 10000},
            "experimental_supported_tools": []
        }))?],
    })
}

async fn list_models(server: &mut TestAppServer) -> Result<ModelListResponse> {
    server
        .request(|request_id| ClientRequest::ModelList {
            request_id,
            params: ModelListParams::default(),
        })
        .await
}

// boa-codex: this test used to switch the required provider and then sign in again, which made
// the running server adopt the new requirement. Account login is removed ("account login is
// not available in this build"), so nothing triggers that switch any more and the two
// `selection_changes` / `definition_changes` cases are gone. What remains is the part that
// needs no login: a required provider binds the catalog, and invalid requirements block it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
/// A managed provider requirement binds the catalog in a running server, and invalid
/// requirements block catalog access.
async fn model_list_enforces_required_provider_without_restart() -> Result<()> {
    let gateway = MockServer::start().await;
    let other = MockServer::start().await;
    for (server, slug) in [(&gateway, "gateway-model"), (&other, "other-model")] {
        Mock::given(method("GET"))
            .and(path_regex(".*/models$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog(slug)?))
            .mount(server)
            .await;
    }
    let home = TempDir::new()?;
    let providers = format!(
        r#"
[model_providers.gateway]
name = "Gateway"
base_url = "{}/v1"
model_catalog_url = "{}/v1/models"
env_key = "CATALOG_KEY"
[model_providers.other]
name = "Other"
base_url = "{}/v1"
model_catalog_url = "{}/v1/models"
env_key = "CATALOG_KEY"
"#,
        gateway.uri(),
        gateway.uri(),
        other.uri(),
        other.uri(),
    );
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "model_provider = 'gateway'\n[features]\napi_key_model_discovery = true\n{providers}"
        ),
    )?;
    let requirements_path = home.path().join("requirements.toml");
    std::fs::write(
        &requirements_path,
        format!("model_provider = 'gateway'\n{providers}"),
    )?;
    // boa-codex: the providers authenticate with an environment key. `requires_openai_auth`
    // needs OpenAI account credentials, which are never loaded (`login/src/auth/manager.rs`).
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .with_env_overrides(&[("OPENAI_API_KEY", None), ("CATALOG_KEY", Some("catalog-key"))])
        .build_initialized_with_timeout(Duration::from_secs(/*secs*/ 60))
        .await?;

    let initial = list_models(&mut server).await?;
    assert_eq!(
        initial
            .data
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>(),
        vec!["gateway-model"]
    );
    // A provider selector cannot override a required selection, even before its catalog is cached.
    let id = server
        .send_raw_request("model/list", Some(json!({"modelProvider": "other"})))
        .await?;
    let error = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(error.error.code, -32600);
    assert!(
        other
            .received_requests()
            .await
            .expect("request recording enabled")
            .is_empty()
    );

    let requests_before = [
        gateway
            .received_requests()
            .await
            .expect("recorded provider requests")
            .len(),
        other
            .received_requests()
            .await
            .expect("recorded provider requests")
            .len(),
    ];
    // A warm catalog must not hide a policy load failure or send to either provider.
    std::fs::write(&requirements_path, "model_provider = []")?;
    let id = server
        .send_raw_request("model/list", Some(json!({})))
        .await?;
    let error = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(error.error.code, -32600);
    assert!(error.error.message.contains("failed to load configuration"));
    assert_eq!(
        [
            gateway
                .received_requests()
                .await
                .expect("recorded provider requests")
                .len(),
            other
                .received_requests()
                .await
                .expect("recorded provider requests")
                .len(),
        ],
        requests_before,
    );
    // Removing the requirement restores the user-configured provider in this process.
    std::fs::remove_file(requirements_path)?;
    assert_eq!(list_models(&mut server).await?, initial);
    Ok(())
}

#[tokio::test]
async fn model_list_follows_active_provider_auth_edit() -> Result<()> {
    let gateway = MockServer::start().await;
    for (token, model) in [("initial-key", "first-model"), ("saved-key", "saved-model")] {
        Mock::given(header("authorization", format!("Bearer {token}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog(model)?))
            .mount(&gateway)
            .await;
    }
    let home = TempDir::new()?;
    let path = home.path().join("config.toml");
    let config = format!(
        r#"model_provider = 'gateway'
[features]
api_key_model_discovery = true
[model_providers.gateway]
name = 'Gateway'
base_url = '{0}'
model_catalog_url = '{0}/models'
env_key = 'GATEWAY_KEY'
[model_providers.other]
name = 'Other'
"#,
        gateway.uri(),
    );
    std::fs::write(&path, &config)?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_managed_config()
        .with_env_overrides(&[
            ("GATEWAY_KEY", Some("initial-key")),
            ("NEW_GATEWAY_KEY", Some("saved-key")),
            ("OPENAI_API_KEY", None),
            ("CODEX_API_KEY", None),
            ("CODEX_ACCESS_TOKEN", None),
            ("OPENAI_FEDERATION_RULE_ID", None),
            ("OPENAI_IDENTITY_TOKEN_FILE", None),
            ("OPENAI_WORKLOAD_IDENTITY_CONTEXT", None),
        ])
        .build_initialized()
        .await?;
    let initial = list_models(&mut server).await?;
    assert_eq!(initial.data[0].id, "first-model");

    // Neither an unrelated save nor a rejected edit should pick up this manual change.
    std::fs::write(&path, config.replace("env_key = 'GATEWAY_KEY'", ""))?;
    let id = server
        .send_request(
            "modelProvider/config/write",
            Some(json!({
                "settings": {"type":"customGateway", "providerId": "other", "name": "Renamed"}
            })),
        )
        .await?;
    let _: ModelProviderConfigWriteResponse = server.read_response(id).await?;
    let id = server
        .send_request(
            "modelProvider/config/write",
            Some(json!({
                "settings": {"type":"customGateway", "providerId": "gateway", "baseUrl": "invalid"}
            })),
        )
        .await?;
    server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(list_models(&mut server).await?, initial);

    let id = server
        .send_request(
            "modelProvider/config/write",
            Some(json!({"settings": {"type":"customGateway", "providerId": "gateway", "envKey": "NEW_GATEWAY_KEY"}})),
        )
        .await?;
    let _: ModelProviderConfigWriteResponse = server.read_response(id).await?;
    let saved = list_models(&mut server).await?;
    assert_eq!(saved.data[0].id, "saved-model");
    let id = server
        .send_request(
            "modelProvider/default/set",
            Some(json!({"providerId": "other"})),
        )
        .await?;
    let _: ConfigWriteResponse = server.read_response(id).await?;
    let id = server
        .send_request("model/list", Some(json!({"modelProvider": "gateway"})))
        .await?;
    let retained: ModelListResponse = server.read_response(id).await?;
    assert_eq!(retained, saved);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_list_selects_a_provider_without_replacing_the_startup_catalog() -> Result<()> {
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    // Startup refresh and model/list can fetch concurrently from the default provider.
    for (server, slug) in [(&first, "first-model"), (&second, "second-model")] {
        Mock::given(method("GET"))
            .and(path_regex(".*/models$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(catalog(slug)?))
            .mount(server)
            .await;
    }
    let home = TempDir::new()?;
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            r#"
model_provider = "first"
[features]
api_key_model_discovery = true
[model_providers.first]
name = "First"
base_url = "{0}/v1"
model_catalog_url = "{0}/v1/models"
env_key = "CATALOG_KEY"
[model_providers.second]
name = "Second"
base_url = "{1}/v1"
model_catalog_url = "{1}/v1/models"
env_key = "CATALOG_KEY"
"#,
            first.uri(),
            second.uri(),
        ),
    )?;
    // boa-codex: the providers authenticate with an environment key. `requires_openai_auth`
    // needs OpenAI account credentials, which are never loaded (`login/src/auth/manager.rs`).
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .with_env_overrides(&[("OPENAI_API_KEY", None), ("CATALOG_KEY", Some("catalog-key"))])
        .build_initialized()
        .await?;
    let initial = list_models(&mut server).await?;
    assert_eq!(initial.data.len(), 1);
    assert_eq!(initial.data[0].id, "first-model");
    let cache_path = home.path().join("models_cache.json");
    let initial_cache: ModelsResponse = serde_json::from_slice(&std::fs::read(&cache_path)?)?;

    let select_second = |request_id| ClientRequest::ModelList {
        request_id,
        params: ModelListParams {
            model_provider: Some("second".into()),
            ..Default::default()
        },
    };
    let selected: ModelListResponse = server.request(select_second).await?;
    assert_eq!(selected.data.len(), 1);
    assert_eq!(selected.data[0].id, "second-model");
    let disk_catalog: ModelsResponse = serde_json::from_slice(&std::fs::read(&cache_path)?)?;
    assert_eq!(disk_catalog, initial_cache);
    assert_eq!(list_models(&mut server).await?, initial);

    let id = server
        .send_request(
            "modelProvider/default/set",
            Some(json!({"providerId": "second"})),
        )
        .await?;
    let saved: ConfigWriteResponse = server.read_response(id).await?;
    assert_eq!(saved.status, WriteStatus::Ok);
    assert_eq!(list_models(&mut server).await?, selected);

    let id = server
        .send_request(
            "modelProvider/default/set",
            Some(json!({"providerId": "missing"})),
        )
        .await?;
    let rejected = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(
        rejected.error.data,
        Some(json!({"config_write_error_code": "configValidationError"}))
    );
    assert_eq!(list_models(&mut server).await?, selected);
    let id = server
        .send_request(
            "modelProvider/default/set",
            Some(json!({"providerId": "first"})),
        )
        .await?;
    let _: ConfigWriteResponse = server.read_response(id).await?;
    assert_eq!(list_models(&mut server).await?, initial);
    Ok(())
}

#[tokio::test]
async fn model_list_reports_an_unconfigured_provider() -> Result<()> {
    let mut server = TestAppServer::builder().build_initialized().await?;
    let id = server
        .send_raw_request("model/list", Some(json!({"modelProvider": "missing"})))
        .await?;
    let error = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(error.error.code, -32600);
    assert_eq!(
        error.error.data,
        Some(json!({"type": "modelProviderNotConfigured", "modelProvider": "missing"}))
    );
    Ok(())
}
