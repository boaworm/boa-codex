//! boa-codex: the confined default. A session is confined to the directory it was launched in
//! unless the user's own configuration lifts it with `features.allow_outside_writes`
//! (`protocol/src/cwd_confinement.rs`), and while it is confined no model answers an approval
//! prompt for the user: `approvals_reviewer = "auto_review"` is ignored, the server says so in a
//! `configWarning`, and the prompt reaches the client.
//!
//! This is the default every session starts in, so it is the one case that must be asserted while
//! the confinement is *left alone*; every Guardian / auto-review fixture lifts it, because those
//! tests are about the machinery the confinement turns off.

use std::time::Duration;

use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_escalated_command_execution_sse_response;
use app_test_support::create_final_assistant_message_sse_response;
use app_test_support::create_mock_responses_server_sequence;
use codex_app_server_protocol::ApprovalsReviewer;
use codex_app_server_protocol::CommandExecutionApprovalDecision;
use codex_app_server_protocol::CommandExecutionRequestApprovalResponse;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use core_test_support::skip_if_no_network;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(30);
const MODEL: &str = "mock-model";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confined_session_ignores_auto_review_and_asks_the_client() -> Result<()> {
    skip_if_no_network!(Ok(()));

    // A command that asks for escalation, so an approval prompt has to be answered.
    let responses = vec![
        create_escalated_command_execution_sse_response(
            vec!["true".to_string()],
            /*workdir*/ None,
            /*timeout_ms*/ Some(5000),
            "call1",
        )?,
        create_final_assistant_message_sse_response("done")?,
    ];
    let server = create_mock_responses_server_sequence(responses).await;
    let codex_home = TempDir::new()?;
    // The confined default: `auto_review` is asked for and a model reviewer is available, but
    // nothing lifts the confinement.
    MockResponsesConfig::new(&server.uri())
        .with_model(MODEL)
        .with_approval_policy("on-request")
        .with_root_config("approvals_reviewer = \"auto_review\"")
        .enable_feature(Feature::GuardianApproval)
        .write(codex_home.path())?;
    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized()
        .await?;

    // First the server says what it did with the setting.
    let warning = timeout(
        TIMEOUT,
        app_server.read_stream_until_notification_message("configWarning"),
    )
    .await??;
    let summary = warning
        .params
        .as_ref()
        .and_then(|params| params["summary"].as_str())
        .unwrap_or_default();
    assert!(
        summary.contains("approvals_reviewer = \"auto_review\" is ignored"),
        "the confined session must say which setting it ignored, got: {summary}"
    );
    assert!(
        summary.contains("allow_outside_writes"),
        "the warning must name the way to lift the confinement, got: {summary}"
    );

    // Then the thread gets the user as its reviewer, whatever it asked for.
    let started = app_server
        .start_thread(ThreadStartParams {
            model: Some(MODEL.to_string()),
            approvals_reviewer: Some(ApprovalsReviewer::AutoReview),
            ..Default::default()
        })
        .await?;
    assert_eq!(started.approvals_reviewer, ApprovalsReviewer::User);

    // And the approval prompt arrives as a request to this client, not as a model review.
    let request_id = app_server
        .send_turn_start_request(TurnStartParams {
            thread_id: started.thread.id.clone(),
            input: vec![UserInput::Text {
                text: "print 42".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let _: TurnStartResponse = timeout(TIMEOUT, app_server.read_response(request_id)).await??;

    let server_request = timeout(TIMEOUT, app_server.read_stream_until_request_message()).await??;
    let ServerRequest::CommandExecutionRequestApproval {
        request_id: approval_id,
        params,
    } = server_request
    else {
        panic!(
            "a confined session must ask the client to answer the approval, got {server_request:?}"
        );
    };
    assert_eq!(params.item_id, "call1");

    app_server
        .send_response(
            approval_id,
            serde_json::to_value(CommandExecutionRequestApprovalResponse {
                decision: CommandExecutionApprovalDecision::Accept,
            })?,
        )
        .await?;

    let completed: TurnCompletedNotification =
        timeout(TIMEOUT, app_server.read_notification("turn/completed")).await??;
    assert_eq!(completed.thread_id, started.thread.id);

    app_server.shutdown_gracefully().await?;
    Ok(())
}
