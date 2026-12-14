//! Exercises automatic title generation alongside a foreground skill installation prompt.

use super::focus_palette::PtyCodex;
use super::focus_palette::serve_probe_model;
use super::focus_palette::write_test_config;
use anyhow::Result;
use core_test_support::responses;
use std::io::Write;
use std::time::Duration;
use std::time::Instant;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_title_after_continue_anyway() -> Result<()> {
    core_test_support::skip_if_no_network!(Ok(()));
    let workspace = tempfile::tempdir()?;
    let cwd = workspace.path().canonicalize()?;
    let home = tempfile::tempdir()?;
    write_test_config(home.path(), &cwd)?;
    // boa-codex: the prompt this test answers offers to install an MCP server into the global
    // config, where it starts outside the sandbox in every later session, so this fork ships
    // `skill_mcp_dependency_install` off and `features/src/tests.rs` pins it off. Asked of a machine
    // that never turned it on, there is no prompt to answer: the foreground turn runs straight
    // through and the title lands on a screen that never asked. Every other test that walks this
    // prompt switches it on itself.
    //
    // It has to be a dotted key above the first table header, and not a `[features]` block of its
    // own: the configuration this starts from already says `features.daemon_auto_start = false`, and
    // a header for a table the dotted key made is a duplicate key - which stops the child with
    // `Error loading config.toml` before it draws anything at all.
    let config_path = home.path().join("config.toml");
    let written = std::fs::read_to_string(&config_path)?;
    std::fs::write(
        &config_path,
        format!("features.skill_mcp_dependency_install = true\n{written}"),
    )?;
    let skill = home.path().join("skills/ping");
    std::fs::create_dir_all(skill.join("agents"))?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: ping\ndescription: Ping a service.\n---\nCheck the service.\n",
    )?;
    std::fs::write(
        skill.join("agents/openai.yaml"),
        "dependencies:
  tools:
    - type: mcp
      value: ping
      transport: streamable_http
      url: http://127.0.0.1:1/mcp
",
    )?;

    let server = responses::start_mock_server().await;
    // The harness selects `local-test` for the startup probe, so this server has to answer it.
    serve_probe_model(&server).await;
    responses::mount_response_handler(&server, |request| {
        let (id, message) = if request.body_json()["text"]["format"]["type"] == "json_schema" {
            ("title", r#"{"title":"Check service health"}"#)
        } else {
            ("foreground", "Foreground turn completed")
        };
        responses::sse_response(responses::sse(vec![
            responses::ev_assistant_message(id, message),
            responses::ev_completed(id),
        ]))
    })
    .await;
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(&config_path)?;
    writeln!(
        config,
        "[model_providers.local-test]
name = 'Mock'
base_url = '{}/v1'
wire_api = 'responses'

[tui]
status_line = ['thread-title']",
        server.uri(),
    )?;
    let mut terminal = PtyCodex::start(
        &cwd,
        home,
        &["-c", "approval_policy='on-request'", "$ping the service"],
    )?;
    terminal.wait_for_screen("Continue anyway")?;
    // Startup can drain pending input after it first draws the installation prompt.
    let deadline = Instant::now() + Duration::from_secs(/*secs*/ 30);
    while terminal.screen_contains("1 unanswered") {
        anyhow::ensure!(Instant::now() < deadline, "installation prompt stayed open");
        terminal.write_input(b"2")?;
        terminal.read_output(Duration::from_millis(/*millis*/ 50))?;
    }
    terminal.wait_for_screen("answer: Continue anyway")?;
    terminal.wait_for_screen("Foreground turn completed")?;
    terminal.wait_for_screen("Check service health")?;
    assert!(
        !terminal.screen_contains("temporary structured threads cannot request"),
        "{}",
        terminal.screen_contents()
    );
    Ok(())
}
