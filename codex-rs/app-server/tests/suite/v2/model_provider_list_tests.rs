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
async fn list_without_provider_definitions_has_only_the_endpoint_row() -> Result<()> {
    // boa-codex: the server does not start without a provider (`core/src/config/mod.rs`,
    // "no model provider is configured"), so `TestAppServer` declares one. It is the only
    // row and the default, and the retired `openai_base_url` key does not reach the
    // provider rows. There are no built-in rows outside test binaries
    // (`built_in_model_providers`), so the row is an ordinary configured provider: its
    // address is listed and it is editable (`supported_fields`).
    for config in [
        "",
        "openai_base_url = 'https://proxy.example.test/v1'",
        "openai_base_url = 'https://proxy.example.test/v1?token=test-only'",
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
                "data": [{
                    "id": "local-test",
                    "name": "Local test endpoint",
                    "baseUrl": "http://127.0.0.1:9/v1",
                    "canEdit": true,
                    "settings": {"type": "customGateway", "auth": {"mode": "none"}},
                }],
                "defaultProviderId": "local-test",
                "canChangeDefault": true,
            })
        );
    }
    Ok(())
}

#[tokio::test]
async fn list_local_endpoint_and_custom_providers_with_editable_settings() -> Result<()> {
    let home = TempDir::new()?;
    // Local patch (M1.10 item 6): the retired `openai` / `amazon-bedrock` / `gcp` blocks are rejected by config
    // loading, so they cannot appear here.
    std::fs::write(
        home.path().join("config.toml"),
        r#"
# boa-codex: every provider a session may fall back to has to be named in `local_endpoints`
# (`model-provider-info/src/lib.rs`, `register_providers`); a `[model_providers.<id>]` block on
# its own leaves the spawned server with no provider and it exits before answering.
local_endpoints = ["office", "basic", "external", "query", "team"]
[model_providers.office]
name = "Office gateway"
base_url = "http://127.0.0.1:9/v1"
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
                    "id":"office", "name":"Office gateway", "canEdit":true,
                    "baseUrl":"http://127.0.0.1:9/v1", "settings":{"type":"customGateway", "auth":{"mode":"none"}},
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
