use anyhow::Result;
use codex_core::CodexThread;
use codex_core::TurnInputRequest;
use codex_core::compact::SUMMARIZATION_PROMPT;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::mount_sse_sequence;
use core_test_support::responses::sse;
use core_test_support::responses::start_mock_server;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn window_identity_stays_off_the_wire_across_compact_resume_and_fork() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = start_mock_server().await;
    let request_log = mount_sse_sequence(
        &server,
        vec![
            sse(vec![
                ev_assistant_message("msg-1", "first reply"),
                ev_completed("resp-1"),
            ]),
            sse(vec![
                ev_assistant_message("msg-2", "summary"),
                ev_completed("resp-2"),
            ]),
            sse(vec![ev_completed("resp-3")]),
            sse(vec![ev_completed("resp-4")]),
            sse(vec![ev_completed("resp-5")]),
        ],
    )
    .await;

    let mut builder = test_codex().with_config(|config| {
        config.model_provider.name = "Non-OpenAI Model provider".to_string();
        config.compact_prompt = Some(SUMMARIZATION_PROMPT.to_string());
    });
    let initial = builder.build(&server).await?;
    let initial_thread = Arc::clone(&initial.codex);
    let rollout_path = initial
        .session_configured
        .rollout_path
        .clone()
        .expect("rollout path");

    submit_user_turn(&initial_thread, "before compact").await?;
    submit_compact_turn(&initial_thread).await?;
    submit_user_turn(&initial_thread, "after compact").await?;
    shutdown_thread(&initial_thread).await?;

    let resumed = builder
        .resume(&server, initial.home.clone(), rollout_path.clone())
        .await?;
    submit_user_turn(&resumed.codex, "after resume").await?;
    shutdown_thread(&resumed.codex).await?;

    let forked = resumed
        .thread_manager
        .fork_legacy_thread(
            /*snapshot*/ 0usize,
            codex_core::StartThreadOptions::new(resumed.config.clone()),
            rollout_path,
        )
        .await?;
    submit_user_turn(&forked.thread, "after fork").await?;
    shutdown_thread(&forked.thread).await?;

    let requests = request_log.requests();
    assert_eq!(requests.len(), 5, "expected five model requests");

    // The window a request belongs to used to be on the wire twice: in the `x-codex-window-id`
    // header and in the `x-codex-turn-metadata` blob, which also held the window number, the context
    // window id and the workspace list. The window still advances after a compaction, survives a
    // resume and resets on a fork - `session::tests` and `turn_metadata_tests` cover that - but the
    // endpoint is told none of it, so no request here may carry a window identity of any kind.
    for request in &requests {
        for identity_header in [
            "x-codex-window-id",
            "x-codex-turn-metadata",
            "x-codex-parent-thread-id",
            "x-codex-installation-id",
        ] {
            assert_eq!(
                request.header(identity_header),
                None,
                "a request must not send the {identity_header} header"
            );
        }
        let body = request.body_json();
        core_test_support::responses::assert_no_codex_identity(&body)
            .expect("a request body must not carry Codex identity");
        // The test provider is the built-in (first-party) one, which is the only endpoint still
        // given the `thread-id` affinity header; that header names the thread, never a window.
    }
    Ok(())
}

async fn submit_user_turn(codex: &Arc<CodexThread>, text: &str) -> Result<()> {
    codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: text.to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;
    wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    Ok(())
}

async fn submit_compact_turn(codex: &Arc<CodexThread>) -> Result<()> {
    codex.submit(Op::Compact).await?;
    wait_for_event(codex, |event| matches!(event, EventMsg::TurnComplete(_))).await;
    Ok(())
}

async fn shutdown_thread(codex: &Arc<CodexThread>) -> Result<()> {
    codex.submit(Op::Shutdown).await?;
    wait_for_event(codex, |event| matches!(event, EventMsg::ShutdownComplete)).await;
    Ok(())
}
