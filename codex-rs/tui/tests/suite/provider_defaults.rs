//! Selected-gateway provider defaults through the real CLI and app server.

use super::focus_palette::PtyCodex;
use anyhow::Context;
use anyhow::Result;
use anyhow::ensure;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selected_gateway_authenticates_before_its_first_chat() -> Result<()> {
    use core_test_support::responses;

    let server = responses::start_mock_server().await;
    let reply = responses::mount_sse_once_match(
        &server,
        wiremock::matchers::body_string_contains(r#"\"thread_source\":\"user\""#),
        responses::sse(vec![
            responses::ev_assistant_message("msg", "gateway handoff verified"),
            responses::ev_completed("resp"),
        ]),
    )
    .await;
    let workspace = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    let cwd = workspace.path().canonicalize()?;
    let profile = home.path().join("work.config.toml");
    let auth = home.path().join("auth.json");
    let url = server.uri();
    let trusted = toml::Value::String(cwd.display().to_string());
    std::fs::write(
        &profile,
        format!(
            r#"
model_provider = "openai"
model = "gpt-5.1"
forced_login_method = "api"
cli_auth_credentials_store = "file"
suppress_unstable_features_warning = true
[features]
gateway_setup_wizard = true
api_key_model_discovery = false
[projects.{trusted}]
trust_level = "trusted"
[model_providers.office]
name = "Office gateway"
base_url = "{url}/v1"
wire_api = "responses"
supports_websockets = false
requires_openai_auth = true
"#
        ),
    )?;
    let mut terminal = PtyCodex::start(
        &cwd,
        home,
        &["--profile", "work", "--no-daemon", "verify the gateway"],
    )?;
    terminal
        .wait_for_screen("Sign in another way")
        .with_context(|| terminal.screen_contents())?;
    // Startup drains input after its first draw. Retry the menu shortcut until it is accepted.
    let deadline = std::time::Instant::now() + Duration::from_secs(/*secs*/ 30);
    while !terminal.screen_contains("Use a custom provider or gateway") {
        ensure!(
            std::time::Instant::now() < deadline,
            "gateway option missing: {}",
            terminal.screen_contents()
        );
        terminal.write_input(b"2")?;
        terminal.read_output(Duration::from_millis(/*millis*/ 50))?;
    }
    // Arrow navigation avoids carrying the menu shortcut across two screens.
    terminal.write_input(b"\x1b[B\r")?;
    terminal.wait_for_screen("Office gateway")?;
    terminal.write_input(b"\x1b[H\r")?;
    terminal.wait_for_screen("Paste or type your API key")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(/*secs*/ 30);
    while !auth.is_file() && terminal.screen_contains("Paste or type your API key") {
        ensure!(
            std::time::Instant::now() < deadline,
            "API key was not saved: {}",
            terminal.screen_contents()
        );
        terminal.write_input(b"\r")?;
        terminal.read_output(Duration::from_millis(/*millis*/ 50))?;
    }
    terminal.wait_for_screen("gateway handoff verified")?;
    let first_chat = reply
        .requests()
        .into_iter()
        .find(|request| {
            request
                .message_input_texts("user")
                .iter()
                .any(|text| text == "verify the gateway")
        })
        .context("the selected gateway received the first chat")?;
    assert_eq!(
        first_chat.header("authorization").as_deref(),
        Some("Bearer focus-palette-test")
    );
    Ok(())
}
