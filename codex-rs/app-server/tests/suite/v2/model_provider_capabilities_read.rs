use std::time::Duration;

use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ModelProviderCapabilitiesReadParams;
use codex_app_server_protocol::ModelProviderCapabilitiesReadResponse;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::time::timeout;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn read_local_endpoint_provider_capabilities() -> Result<()> {
    // Local patch (M1.10 item 6): with no
    // `[model_providers]` block there is no provider to read capabilities for, and the
    // first-party capabilities came from the removed built-in `openai` provider. The
    // `amazon-bedrock` / `amazon-bedrock-runtime` cases that lived here are retired ids, so a
    // configured local endpoint stands in: an OpenAI-compatible server gets neither capability.
    let codex_home = TempDir::new()?;
    // boa-codex: a `[model_providers.<id>]` block alone does not make the endpoint usable —
    // `register_providers` only lets a session fall back to an id that `local_endpoints`
    // names (`model-provider-info/src/lib.rs`), so without the line the spawned server exits
    // with "no model provider is configured" before the first request.
    std::fs::write(
        codex_home.path().join("config.toml"),
        "local_endpoints = [\"office\"]\n\
         [model_providers.office]\nname = \"Office gateway\"\n\
         base_url = \"http://127.0.0.1:9/v1\"\n",
    )?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_TIMEOUT)
        .await?;

    let request_id = mcp
        .send_model_provider_capabilities_read_request(ModelProviderCapabilitiesReadParams {})
        .await?;
    let received: ModelProviderCapabilitiesReadResponse =
        timeout(DEFAULT_TIMEOUT, mcp.read_response(request_id)).await??;

    let expected = ModelProviderCapabilitiesReadResponse {
        image_generation: false,
        web_search: false,
    };
    assert_eq!(received, expected);
    Ok(())
}
