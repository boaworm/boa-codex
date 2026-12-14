//! Managed unified-exec restrictions must retain approved, completion-only command execution.

use anyhow::Context;
use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::CommandExecutionRequestApprovalResponse;
use codex_app_server_protocol::CommandExecutionStatus;
use codex_app_server_protocol::ItemCompletedNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_wine_exec;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;

/// R3-003 DIAGNOSTIC (to be reverted): keep one JSON blob on one short line.
fn one_line(text: &str, limit: usize) -> String {
    let flat = text.replace('\n', " ");
    let flat = flat.trim();
    if flat.chars().count() > limit {
        format!("{}...", flat.chars().take(limit).collect::<String>())
    } else {
        flat.to_owned()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn managed_unified_exec_disabled_preserves_approved_command_execution() -> Result<()> {
    skip_if_no_network!(Ok(()));
    skip_if_wine_exec!(
        Ok(()),
        "non-TTY PowerShell execution and command approval routing are unsupported under Wine"
    );

    let read_timeout = Duration::from_secs(/*secs*/ 60);
    let server = responses::start_mock_server().await;
    let home = TempDir::new()?;
    std::fs::write(
        home.path().join("requirements.toml"),
        r#"
[features]
unified_exec = false
shell_tool = true

[[rules.prefix_rules]]
pattern = [{ token = "echo" }]
decision = "prompt"
"#,
    )?;
    MockResponsesConfig::new(&server.uri())
        .with_approval_policy("on-request")
        .with_sandbox_mode("workspace-write")
        .write(home.path())?;

    let call_id = "managed-exec";
    let command = "echo managed-exec-ok";
    let command_response = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("command"),
            responses::ev_function_call(
                call_id,
                "exec_command",
                &json!({"cmd": command, "timeout_ms": 10_000}).to_string(),
            ),
            responses::ev_completed("command"),
        ]),
    )
    .await;
    let continuation = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_assistant_message("done", "Command completed"),
            responses::ev_completed("completed"),
        ]),
    )
    .await;

    let mut app = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(read_timeout)
        .await?;
    // R3-003 DIAGNOSTIC (to be reverted): did the managed requirements layer load at all? If the
    // server reports no requirements, the `[[rules.prefix_rules]]` entry in the fixture's
    // requirements.toml never reached the process and no approval can be expected.
    let requirements_id = app.send_request("configRequirements/read", None).await?;
    match timeout(
        read_timeout,
        app.read_response::<serde_json::Value>(requirements_id),
    )
    .await
    {
        Ok(Ok(requirements)) => eprintln!(
            "R3-003-DIAG REQUIREMENTS ok={}",
            one_line(&requirements.to_string(), 1500)
        ),
        Ok(Err(err)) => eprintln!("R3-003-DIAG REQUIREMENTS failed={err:#}"),
        Err(_) => eprintln!("R3-003-DIAG REQUIREMENTS no answer"),
    }
    let environment_id = app.auto_env_params()?.environment_id;
    let thread = app.start_thread(ThreadStartParams::default()).await?.thread;
    let request_id = app
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "Run the command".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let _: TurnStartResponse = timeout(read_timeout, app.read_response(request_id)).await??;

    let request = timeout(read_timeout, app.read_stream_until_request_message()).await??;
    let ServerRequest::CommandExecutionRequestApproval { request_id, params } = request else {
        anyhow::bail!("expected command approval, got {request:?}");
    };
    assert_eq!(
        (params.thread_id, params.item_id, params.environment_id),
        (thread.id.clone(), call_id.to_string(), Some(environment_id)),
    );

    let body = command_response.single_request().body_json();
    let command_tools = body["tools"]
        .as_array()
        .context("model request must advertise tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .filter(|name| matches!(*name, "exec_command" | "write_stdin"))
        .collect::<Vec<_>>();
    assert_eq!(command_tools, vec!["exec_command"]);

    app.send_response(
        request_id,
        serde_json::to_value(CommandExecutionRequestApprovalResponse {
            decision: CommandExecutionApprovalDecision::Accept,
        })?,
    )
    .await?;
    timeout(read_timeout, async {
        loop {
            let completed: ItemCompletedNotification =
                app.read_notification("item/completed").await?;
            if let ThreadItemPayload::CommandExecution {
                id,
                status,
                exit_code,
                ..
            } = completed.item.payload
                && id == call_id
            {
                assert_eq!(
                    (status, exit_code),
                    (CommandExecutionStatus::Completed, Some(0))
                );
                break;
            }
        }
        anyhow::Ok(())
    })
    .await??;
    let completed: TurnCompletedNotification =
        timeout(read_timeout, app.read_notification("turn/completed")).await??;
    assert_eq!(completed.turn.status, TurnStatus::Completed);

    // Check the model continuation because early stdout can precede event subscription.
    let output = continuation
        .single_request()
        .function_call_output_text(call_id)
        .context("model must receive command output")?;
    assert!(output.contains("managed-exec-ok"), "{output}");
    assert!(
        !output.contains("Process running with session ID"),
        "{output}"
    );
    app.shutdown_gracefully().await?;
    Ok(())
}

/// R3-003 DIAGNOSTIC (to be reverted): does a rule written in `requirements.toml` reach the exec
/// policy at all, and does each of its decisions do what its name says? The scenario above waits for
/// a prompt that never arrives, which is what a missing rule looks like as well as a `prompt` rule
/// that no path consults. So ask the same command one rule per decision the layer accepts: a
/// `forbidden` rule that stops the command proves the rules arrive, and then only the decisions that
/// prompt are missing.
///
/// One run, three servers, one report. The report comes out as a panic because a passing test's
/// output is not printed at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diag_managed_requirement_rule_decisions_reach_exec_policy() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let mut report = Vec::new();
    for decision in ["forbidden", "prompt-user", "prompt"] {
        report.push(managed_rule_outcome(decision).await?);
    }
    panic!("R3-003-DIAG RULES {}", report.join(" ;; "));
}

/// Run `echo managed-exec-ok` once with a managed rule that carries `decision`, and say what the
/// app server did with it.
async fn managed_rule_outcome(decision: &str) -> Result<String> {
    use codex_app_server_protocol::JSONRPCMessage;

    let read_timeout = Duration::from_secs(/*secs*/ 30);
    let server = responses::start_mock_server().await;
    let home = TempDir::new()?;
    std::fs::write(
        home.path().join("requirements.toml"),
        format!(
            r#"
[features]
unified_exec = false
shell_tool = true

[[rules.prefix_rules]]
pattern = [{{ token = "echo" }}]
decision = "{decision}"
"#
        ),
    )?;
    MockResponsesConfig::new(&server.uri())
        .with_approval_policy("on-request")
        .with_sandbox_mode("workspace-write")
        .write(home.path())?;

    let call_id = "managed-exec";
    let command = "echo managed-exec-ok";
    let command_response = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("command"),
            responses::ev_function_call(
                call_id,
                "exec_command",
                &json!({"cmd": command, "timeout_ms": 10_000}).to_string(),
            ),
            responses::ev_completed("command"),
        ]),
    )
    .await;
    let continuation = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_assistant_message("done", "Command completed"),
            responses::ev_completed("completed"),
        ]),
    )
    .await;

    let mut app = TestAppServer::builder()
        .with_codex_home(home.path())
        .build_initialized_with_timeout(read_timeout)
        .await?;
    let thread = app.start_thread(ThreadStartParams::default()).await?.thread;
    let request_id = app
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![UserInput::Text {
                text: "Run the command".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let _: TurnStartResponse = timeout(read_timeout, app.read_response(request_id)).await??;

    let mut approval = "never asked";
    let mut command_item = "no command item".to_string();
    let mut ending = "no turn/completed".to_string();
    for _ in 0..80 {
        let message = match timeout(Duration::from_secs(/*secs*/ 10), app.read_next_message()).await
        {
            Ok(message) => message?,
            Err(_) => break,
        };
        match &message {
            JSONRPCMessage::Request(request)
                if request.method == "item/commandExecution/requestApproval" =>
            {
                approval = "asked";
                app.send_response(request.id.clone(), json!({ "decision": "accept" }))
                    .await?;
            }
            JSONRPCMessage::Notification(notification) => {
                let flat = serde_json::to_string(notification).unwrap_or_default();
                if notification.method == "item/completed"
                    && notification
                        .params
                        .as_ref()
                        .is_some_and(|params| params["item"]["id"].as_str() == Some(call_id))
                {
                    command_item = format!("item/completed {}", one_line(&flat, 300));
                }
                if notification.method == "turn/completed" {
                    ending = format!("turn/completed {}", one_line(&flat, 300));
                    break;
                }
            }
            _ => {}
        }
    }
    Ok(format!(
        "decision={decision} approval={approval} command=[{}] requests={}/{} ending=[{}]",
        command_item,
        command_response.requests().len(),
        continuation.requests().len(),
        ending
    ))
}
