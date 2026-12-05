use super::*;
use crate::app::session_lifecycle::ThreadAttachPresentation;
use codex_model_provider_info::ModelProviderInfo;
use core_test_support::responses;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_response_created;
use core_test_support::streaming_sse::StreamingSseChunk;
use core_test_support::streaming_sse::start_streaming_sse_server;
use pretty_assertions::assert_eq;
use serde_json::Value;

const MODEL: &str = "gpt-5.2";
const MODEL_PROVIDER_ID: &str = "recap-generation-test";

async fn prepare_eligible_recap(app: &mut App, thread_id: ThreadId) {
    app.active_thread_id = Some(thread_id);
    app.transcript_cells
        .push(Arc::new(crate::history_cell::UserHistoryCell {
            message: "Finish the recap implementation".to_string(),
            presentation: Default::default(),
            text_elements: Vec::new(),
            local_image_paths: Vec::new(),
            remote_image_urls: Vec::new(),
        }));
    let ready_at = Instant::now();
    app.recap.note_focus_lost(ready_at);
    for _ in 0..3 {
        app.recap
            .note_turn_finished(&TurnStatus::Completed, ready_at);
    }
    // Advance the scheduler's clock instead of subtracting from the host's uptime.
    tokio::time::pause();
    tokio::time::advance(recap::RECAP_DELAY).await;
    tokio::time::resume();
}

#[tokio::test]
async fn recap_generation_uses_bounded_structured_request_and_inserts_result() -> Result<()> {
    let chunks = [
        ev_response_created("recap-response"),
        ev_assistant_message(
            "recap-message",
            r#"{"summary":"Finished parsing.","next_action":"Run focused tests."}"#,
        ),
        ev_completed("recap-response"),
    ]
    .into_iter()
    .map(|event| StreamingSseChunk {
        gate: None,
        body: responses::sse(vec![event]),
    })
    .collect();
    let (model_server, _completions) = start_streaming_sse_server(vec![chunks]).await;
    let (mut app, mut app_event_rx, _op_rx) = make_test_app_with_channels().await;
    let codex_home = tempdir()?;
    std::fs::write(
        codex_home.path().join("config.toml"),
        format!(
            r#"
model = "{MODEL}"
model_provider = "{MODEL_PROVIDER_ID}"

[model_providers.{MODEL_PROVIDER_ID}]
name = "Recap generation test"
base_url = "{}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0
"#,
            model_server.uri()
        ),
    )?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.config.sqlite = codex_state::SqliteConfig::new_for_testing(codex_home.path().abs());
    app.config.model = Some(MODEL.to_string());
    app.config.model_provider_id = MODEL_PROVIDER_ID.to_string();
    app.config.model_provider = ModelProviderInfo {
        name: "Recap generation test".to_string(),
        base_url: Some(format!("{}/v1", model_server.uri())),
        request_max_retries: Some(0),
        stream_max_retries: Some(0),
        ..ModelProviderInfo::default()
    };

    let mut app_server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = app_server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.replace_chat_widget_with_app_server_thread(
        &mut tui,
        started,
        ThreadAttachPresentation::SessionLineage,
        /*initial_user_message*/ None,
    )
    .await?;
    while app_event_rx.try_recv().is_ok() {}

    prepare_eligible_recap(&mut app, thread_id).await;
    app.transcript_cells
        .push(Arc::new(crate::history_cell::AgentMarkdownCell::new(
            format!(
                "Parser fix implemented. {} What should empty input do?",
                "progress ".repeat(/*n*/ 5_000)
            ),
            std::path::Path::new("."),
        )));
    app.transcript_cells
        .push(Arc::new(crate::history_cell::UserHistoryCell {
            message: "Keep follow-up work queued.".to_string(),
            presentation: Default::default(),
            text_elements: Vec::new(),
            local_image_paths: Vec::new(),
            remote_image_urls: Vec::new(),
        }));

    app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::CheckRecap { thread_id },
    )
    .await?;
    let started_event = tokio::time::timeout(Duration::from_secs(/*secs*/ 5), app_event_rx.recv())
        .await?
        .expect("recap start event");
    assert!(matches!(started_event, AppEvent::RecapStarted { .. }));
    app.handle_event(&mut tui, &mut app_server, started_event)
        .await?;

    let generated_event = tokio::time::timeout(Duration::from_secs(/*secs*/ 5), async {
        loop {
            tokio::select! {
                event = app_event_rx.recv() => {
                    let event = event.expect("app event stream");
                    if matches!(event, AppEvent::RecapGenerated { .. }) {
                        break Ok::<_, color_eyre::Report>(event);
                    }
                    app.handle_event(&mut tui, &mut app_server, event).await?;
                }
                event = app_server.next_event() => {
                    let event = event.expect("app-server event stream");
                    app.handle_backend_event(&app_server, event).await;
                }
            }
        }
    })
    .await??;
    app.handle_event(&mut tui, &mut app_server, generated_event)
        .await?;

    let recap = app
        .transcript_cells
        .last()
        .and_then(|cell| {
            cell.as_any()
                .downcast_ref::<crate::history_cell::ThreadRecapHistoryCell>()
        })
        .expect("recap history cell");
    assert_eq!(
        recap
            .raw_lines()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec![
            "Conversation recap",
            "Finished parsing.",
            "Next: Run focused tests.",
        ]
    );

    let model_requests = model_server.requests().await;
    assert_eq!(model_requests.len(), 1);
    let request: Value = serde_json::from_slice(&model_requests[0])?;
    let prompt = request["input"]
        .as_array()
        .and_then(|items| items.iter().rfind(|item| item["role"] == "user"))
        .and_then(|item| item["content"].as_array())
        .and_then(|content| content.iter().find(|item| item["type"] == "input_text"))
        .and_then(|item| item["text"].as_str())
        .expect("recap prompt");
    assert!(
        prompt.contains("Finish the recap implementation"),
        "prompt: {prompt}\nrequest: {request}"
    );
    assert!(prompt.len() <= recap::RECAP_PROMPT_MAX_BYTES);
    assert!(prompt.contains("Assistant: Parser fix implemented."));
    assert!(prompt.contains("What should empty input do?"));
    assert!(prompt.contains("[... excerpted ...]"));
    assert_eq!(
        prompt
            .matches("Pending user request: Keep follow-up work queued.")
            .count(),
        1
    );
    assert_eq!(request["text"]["format"]["type"], "json_schema");
    assert_eq!(
        request["text"]["format"]["schema"]["required"],
        serde_json::json!(["summary", "next_action"])
    );
    assert_eq!(request["tools"], serde_json::json!([]));

    app_server.shutdown().await?;
    model_server.shutdown().await;
    Ok(())
}


