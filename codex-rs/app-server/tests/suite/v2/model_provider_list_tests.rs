//! Exercises provider discovery through the public app-server request.
#![cfg(test)]

use anyhow::Result;
use app_test_support::TestAppServer;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;

const CLEARED_AUTH_ENV: &[(&str, Option<&str>)] = &[
    ("OPENAI_API_KEY", None),
    ("CODEX_API_KEY", None),
    ("CODEX_ACCESS_TOKEN", None),
    ("OPENAI_FEDERATION_RULE_ID", None),
    ("OPENAI_IDENTITY_TOKEN_FILE", None),
    ("OPENAI_WORKLOAD_IDENTITY_CONTEXT", None),
];

#[tokio::test]
async fn list_without_provider_definitions_has_no_rows() -> Result<()> {
    // Local patch (M1.10 item 6): the list always carried a built-in "openai" row and used
    // `openai_base_url` as its endpoint. There is no built-in provider now, so an empty
    // `CODEX_HOME` lists nothing and `openai_base_url` no longer reaches the provider rows.
    for (config, default_id) in [
        ("", ""),
        ("model_provider = 'ollama'", "ollama"),
        ("openai_base_url = 'https://proxy.example.test/v1'", ""),
        (
            "openai_base_url = 'https://proxy.example.test/v1?token=test-only'",
            "",
        ),
    ] {
        let home = TempDir::new()?;
        std::fs::write(home.path().join("config.toml"), config)?;
        let mut server = TestAppServer::builder()
            .with_codex_home(home.path())
            .with_env_overrides(CLEARED_AUTH_ENV)
            .build_initialized()
            .await?;
        let id = server
            .send_request("modelProvider/list", Some(json!({})))
            .await?;
        let list: serde_json::Value = server.read_response(id).await?;
        assert_eq!(
            list,
            json!({
                "data": [],
                "defaultProviderId":default_id, "canChangeDefault":true,
            })
        );
    }
    Ok(())
}

#[tokio::test]
async fn list_local_endpoint_and_custom_providers_with_editable_settings() -> Result<()> {
    let home = TempDir::new()?;
    // Local patch (M1.10 item 6): a `boa-config.json` endpoint is the row that is always
    // present; the retired `openai` / `amazon-bedrock` / `gcp` blocks are rejected by config
    // loading, so they cannot appear here.
    std::fs::write(
        home.path().join("boa-config.json"),
        r#"{"endpoints":[{"id":"office","name":"Office gateway","base_url":"http://127.0.0.1:9/v1"}]}"#,
    )?;
    std::fs::write(
        home.path().join("config.toml"),
        r#"
[model_providers.basic]
name = "Basic auth gateway"
base_url = "https://user:password@basic.example.test/v1"
[model_providers.external]
name = "External gateway"
base_url = "https://external.example.test/v1?token=test-only"
env_key = "EXTERNAL_KEY"
http_headers = { Authorization = "Bearer test-only" }
[model_providers.query]
name = "Query gateway"
base_url = "https://query.example.test/v1"
query_params = { api_key = "test-only-query-key" }
[model_providers.team]
name = "Team Gateway"
base_url = "https://gateway.example.test/v1"
env_key = "TEAM_KEY"
"#,
    )?;
    std::fs::write(
        home.path().join("requirements.toml"),
        r#"
model_provider = "corp.gateway"
[model_providers."corp.gateway"]
name = "Managed gateway"
base_url = "https://managed.example.test"
"#,
    )?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .with_env_overrides(CLEARED_AUTH_ENV)
        .build_initialized()
        .await?;
    let list = server
        .send_request("modelProvider/list", Some(json!({})))
        .await?;
    let all: serde_json::Value = server.read_response(list).await?;
    assert_eq!(
        all,
        json!({
            "defaultProviderId":"corp.gateway", "canChangeDefault":false,
            "data": [
                {
                    "id":"basic", "name":"Basic auth gateway", "canEdit":true, "baseUrl":null,
                    "settings":{"type":"customGateway", "auth":{"mode":"externallyConfigured", "envKey":null}},
                },
                {
                    "id":"corp.gateway", "name":"Managed gateway", "canEdit":false,
                    "baseUrl":"https://managed.example.test", "settings":{"type":"customGateway", "auth":{"mode":"none"}},
                },
                {
                    "id":"external", "name":"External gateway", "canEdit":true,
                    "baseUrl":null, "settings":{"type":"customGateway", "auth":{"mode":"externallyConfigured", "envKey":"EXTERNAL_KEY"}},
                },
                {
                    "id":"office", "name":"Office gateway", "canEdit":false,
                    "baseUrl":null, "settings":{"type":"customGateway", "auth":{"mode":"none"}},
                },
                {
                    "id":"query", "name":"Query gateway", "canEdit":true,
                    "baseUrl":"https://query.example.test/v1", "settings":{"type":"customGateway", "auth":{"mode":"externallyConfigured", "envKey":null}},
                },
                {
                    "id":"team", "name":"Team Gateway", "canEdit":true,
                    "baseUrl":"https://gateway.example.test/v1", "settings":{"type":"customGateway", "auth":{"mode":"environmentVariable", "envKey":"TEAM_KEY"}},
                },
            ],
        })
    );
    Ok(())
}
