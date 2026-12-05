#[path = "archived_thread_tests.rs"]
mod archived_thread_tests;

use super::*;
use crate::statusline_metrics::tests::Collector;
use app_test_support::create_fake_paginated_rollout;
use app_test_support::create_fake_rollout;
use codex_app_server_client::AppServerEvent;
use codex_app_server_protocol::ThreadHistoryMode;
use codex_state::SqliteConfig;
use futures::StreamExt;
use pretty_assertions::assert_eq;









fn create_history_rollout(
    config: &Config,
    history_mode: ThreadHistoryMode,
    preview: &str,
) -> Result<ThreadId> {
    let create_rollout = match history_mode {
        ThreadHistoryMode::Legacy => create_fake_rollout,
        ThreadHistoryMode::Paginated => create_fake_paginated_rollout,
    };
    let thread_id = create_rollout(
        config.codex_home.as_path(),
        "2026-01-02T00-00-00",
        "2026-01-02T00:00:00Z",
        preview,
        Some(config.model_provider_id.as_str()),
        /*git_info*/ None,
    )
    .map_err(|err| color_eyre::eyre::eyre!("failed to create history rollout: {err}"))?;
    Ok(ThreadId::from_string(&thread_id)?)
}

async fn make_history_test_app() -> Result<(Box<App>, tempfile::TempDir)> {
    let mut app = make_test_app().await;
    let codex_home = tempdir()?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.config.sqlite = SqliteConfig::new_for_testing(codex_home.path().abs());
    Ok((app, codex_home))
}

#[tokio::test]
async fn first_prompt_counts_once_before_and_after_resume() -> Result<()> {
    use crate::app::session_lifecycle::ThreadAttachPresentation::Fresh;
    use crate::app::session_lifecycle::ThreadAttachPresentation::SessionLineage;
    use core_test_support::responses;

    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let model = responses::start_mock_server().await;
    app_test_support::MockResponsesConfig::new(&model.uri()).write(&app.config.codex_home)?;
    app.config = app
        .rebuild_config_for_cwd(app.config.cwd.to_path_buf())
        .await?;
    let metrics = Collector::new();
    app.statusline_metrics = metrics.metrics(&mut app.config);
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let saved = create_history_rollout(&app.config, ThreadHistoryMode::Legacy, "saved prompt")?;
    let fresh = server.start_thread(&app.config).await?;
    let resumed = server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            saved,
            app.resume_model_settings(),
        )
        .await?;

    for (thread, presentation, mode) in [
        (fresh, Fresh, "feature_off"),
        (resumed, SessionLineage, "builtin"),
    ] {
        let thread_id = thread.session.thread_id;
        app.replace_chat_widget_with_app_server_thread(
            &mut tui,
            thread,
            presentation,
            /*initial_user_message*/ None,
        )
        .await?;
        drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
        app.chat_widget.statusline_feature_enabled = mode == "builtin";
        for text in ["first prompt", "follow-up"] {
            let sent = responses::mount_sse_once(&model, responses::sse_completed("ok")).await;
            app.chat_widget.apply_external_edit(text.into());
            app.chat_widget.handle_key_event(KeyCode::Enter.into());
            drain_app_events(&mut app, &mut tui, &mut server, &mut events).await?;
            super::safety_buffering::wait_for_turn_completed(&mut app, &mut server, thread_id)
                .await;
            let input = sent.single_request().message_input_texts("user");
            assert_eq!(input.last().map(String::as_str), Some(text));
        }
        assert_eq!(metrics.snapshot(), [format!("first_prompt mode={mode} 1")]);
    }
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn read_only_history_hides_the_statusline_until_interactive_resume() -> Result<()> {
    let (mut app, _codex_home) = make_history_test_app().await?;
    let thread_id = create_history_rollout(&app.config, ThreadHistoryMode::Legacy, "saved prompt")?;
    app.config
        .permissions
        .set_permission_profile(PermissionProfile::read_only())?;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    app.chat_widget.setup_status_line(
        vec![crate::bottom_pane::StatusLineItem::SessionId],
        /*use_theme_colors*/ false,
    );

    app.enqueue_primary_thread_session(
        test_thread_session(thread_id, app.config.cwd.to_path_buf()),
        Vec::new(),
    )
    .await?;
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 100).contains(&thread_id.to_string()));

    let (view, _) = server
        .read_thread_for_viewing(&app.config, &app.local_settings, thread_id)
        .await?;
    app.enqueue_primary_thread_session(view.session, view.turns)
        .await?;
    assert!(app.chat_widget.statusline_state().is_none());
    let footer = render_bottom_popup(&app.chat_widget, /*width*/ 100);
    insta::assert_snapshot!(footer, @r"
    › Ask Codex to do anything

      ? for shortcuts
    ");

    for window in [Some(100_000), None] {
        app.chat_widget.handle_server_notification(
            token_usage_notification(thread_id, "turn-1", window),
            /*replay_kind*/ None,
        );
        assert_eq!(render_bottom_popup(&app.chat_widget, /*width*/ 100), footer);
    }

    let live = server
        .resume_thread(
            &app.local_settings,
            app.config.clone(),
            thread_id,
            app.resume_model_settings(),
        )
        .await?;
    assert_eq!(
        live.session.permission_profile,
        PermissionProfile::read_only()
    );
    app.enqueue_primary_thread_session(live.session, live.turns)
        .await?;
    assert!(app.chat_widget.statusline_state().is_some());
    let footer = render_bottom_popup(&app.chat_widget, /*width*/ 100);
    assert!(footer.contains(&thread_id.to_string()), "{footer}");
    app.chat_widget
        .setup_status_line(Vec::new(), /*use_theme_colors*/ false);
    app.chat_widget.handle_server_notification(
        token_usage_notification(thread_id, "turn-2", /*model_context_window*/ None),
        /*replay_kind*/ None,
    );
    assert!(render_bottom_popup(&app.chat_widget, /*width*/ 100).contains("10 used"));
    server.shutdown().await?;
    Ok(())
}


#[tokio::test]
async fn embedded_archive_completes_after_opening_command_center() -> Result<()> {
    let (mut app, _codex_home) = make_history_test_app().await?;
    let thread_id = create_history_rollout(&app.config, ThreadHistoryMode::Legacy, "archive me")?;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.active_thread_id = Some(thread_id);
    Box::pin(app.archive_current_thread(&mut tui, &mut server)).await?;
    assert!(app.chat_widget.active_view_is(AGENTS_OVERVIEW_VIEW_ID));
    assert_matches!(
        app.saved_openings.next_event(&mut events).await,
        Some(AppEvent::ArchiveFinished { thread_id: id, result: Ok(()), .. }) if id == thread_id
    );
    server.shutdown().await?;
    Ok(())
}





#[tokio::test]
async fn embedded_server_dispatches_only_its_own_dynamic_tools() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let codex_home = tempdir()?;
    app.config.codex_home = codex_home.path().to_path_buf().abs();
    app.config.sqlite = SqliteConfig::new_for_testing(codex_home.path().abs());
    let app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    for (id, namespace, expected_success) in [(100, "codex_app", false), (101, "codex_tui", true)] {
        app.handle_app_server_event(
            &app_server,
            codex_app_server_client::AppServerEvent::ServerRequest(Box::new(
                ServerRequest::DynamicToolCall {
                    request_id: AppServerRequestId::Integer(id),
                    params: codex_app_server_protocol::DynamicToolCallParams {
                        thread_id: "thread-1".to_string(),
                        turn_id: "turn-1".to_string(),
                        call_id: "call-1".to_string(),
                        namespace: Some(namespace.to_string()),
                        tool: "list_threads".to_string(),
                        arguments: serde_json::json!({}),
                    },
                },
            )),
        )
        .await;
        let AppEvent::DynamicToolCallCompleted { response, .. } =
            tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await?
                .expect("embedded dynamic calls must receive a response")
        else {
            panic!("expected a dynamic tool response")
        };
        assert_eq!(response.success, expected_success);
    }
    app_server.shutdown().await?;
    Ok(())
}

#[path = "new_session_tests.rs"]
mod new_session_tests;
#[path = "startup_defaults_tests.rs"]
mod startup_defaults_tests;

#[path = "backend_ownership_tests.rs"]
mod backend_ownership_tests;

#[tokio::test]
async fn snapshot_thread_switch_discards_queued_previous_history() -> Result<()> {
    let (mut app, mut events, _op_rx) = make_test_app_with_channels().await;
    app.transcript_cells = vec![plain_line_cell("Previous thread transcript")];
    app.chat_widget
        .add_plain_history_lines(vec![Line::from("Previous queued history")]);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let next_thread_id = ThreadId::new();
    app.render_thread_snapshot(
        &mut tui,
        &mut app_server,
        next_thread_id,
        ThreadEventSnapshot {
            delegated_turns: Vec::new(),
            session: Some(test_thread_session(
                next_thread_id,
                test_path_buf("/tmp/next"),
            )),
            turns: vec![test_turn(
                "next-turn",
                TurnStatus::Completed,
                vec![ThreadItemPayload::UserMessage {
                    id: "next-user".to_string(),
                    client_id: None,
                    content: vec![AppServerUserInput::Text {
                        text: "Next thread prompt".to_string(),
                        text_elements: Vec::new(),
                    }],
                }],
            )],
            events: Vec::new(),
            active_reasoning_item: None,
            input_state: None,
        },
        /*resume_restored_queue*/ false,
    )
    .await?;
    assert_eq!(app.pending_thread_switch_resets, 1);
    while let Ok(event) = events.try_recv() {
        app.handle_event(&mut tui, &mut app_server, event).await?;
    }
    assert_eq!(app.pending_thread_switch_resets, 0);
    let rendered = app
        .render_transcript_lines_for_reflow(/*width*/ 80)
        .lines
        .iter()
        .map(rendered_line_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!rendered.contains("Previous thread transcript"));
    assert!(!rendered.contains("Previous queued history"));
    assert!(rendered.contains("Next thread prompt"));
    app_server.shutdown().await?;
    Ok(())
}
