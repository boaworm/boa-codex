//! Replacement starts use server defaults and preserve the current task on failure.

use super::*;
use crate::app::backend_sessions::BackendSessions;
use codex_app_server_protocol::SkillMetadata;
use codex_app_server_protocol::SkillScope;
use codex_app_server_protocol::SkillsListEntry;
use codex_config::types::HistoryPersistence;
use core_test_support::context_snapshot;
use core_test_support::context_snapshot::ContextSnapshotOptions;
use core_test_support::responses;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn switching_to_a_cached_side_chat_clears_the_previous_providers_quota() -> Result<()> {
    let mut app = make_test_app().await;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let started = server.start_thread(&app.config).await?;
    let parent = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.drain_active_thread_events(&mut tui).await?;
    set_chatgpt_auth(&mut app.chat_widget);
    assert!(app.chat_widget.rate_limit_refresh_interval().is_some());
    let quota = super::rate_limits::rate_limit_snapshot(
        /*used_percent*/ 73, /*rate_limit_reached_type*/ None,
        /*spend_control_reached*/ None,
    );
    app.chat_widget.on_rate_limit_snapshot(Some(quota.clone()));
    let state = serde_json::to_value(app.chat_widget.statusline_state())?;
    assert_eq!(
        state["account"]["rate_limits"][0]["primary_limit"]["used_percent"],
        73.0
    );
    let (request_id, hard_stop_generation) = app
        .rate_limit_refresh_state
        .start(
            RateLimitRefreshOrigin::Periodic,
            &mut app.rate_limit_hard_stop_generation,
        )
        .expect("start quota refresh");

    let child = ThreadId::new();
    let mut session = test_thread_session(child, app.config.cwd.to_path_buf());
    session.model_provider_id = "task-gateway".into();
    app.side_threads.insert(child, SideThreadState::new(parent));
    app.ensure_thread_channel(child)
        .store
        .lock()
        .await
        .set_session(session, Vec::new());
    app.select_agent_thread(&mut tui, &mut server, child)
        .await?;

    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::RateLimitsLoaded {
            request_id,
            hard_stop_generation,
            origin: RateLimitRefreshOrigin::Periodic,
            result: Ok(super::rate_limits::account_rate_limits_response(quota)),
        },
    ))
    .await?;
    let state = serde_json::to_value(app.chat_widget.statusline_state())?;
    assert_eq!(state["thread"]["model"]["provider"], "task-gateway");
    assert_eq!(state["account"]["rate_limits"], serde_json::json!([]));
    assert!(app.chat_widget.rate_limit_refresh_interval().is_none());
    server.shutdown().await?;
    Ok(())
}


#[tokio::test]
async fn widget_replacement_preserves_mention_usage_with_history_disabled() -> Result<()> {
    let (mut app, _events, _ops) = make_test_app_with_channels().await;
    app.local_settings.history.persistence = HistoryPersistence::None;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let skills = SkillsListResponse {
        data: vec![SkillsListEntry {
            cwd: app.config.cwd.to_path_buf(),
            skills: ["statsig", "status"]
                .into_iter()
                .map(|name| SkillMetadata {
                    name: name.to_owned(),
                    description: String::new(),
                    short_description: None,
                    interface: None,
                    dependencies: None,
                    path: app
                        .config
                        .cwd
                        .to_path_buf()
                        .join(name)
                        .join("SKILL.md")
                        .abs()
                        .into(),
                    scope: SkillScope::User,
                    enabled: true,
                    plugin_id: None,
                })
                .collect(),
            errors: Vec::new(),
        }],
    };
    let init = app.chatwidget_init_for_forked_or_resumed_thread(
        &mut tui,
        app.config.clone(),
        /*initial_user_message*/ None,
    );
    app.replace_chat_widget(ChatWidget::new_with_app_event(init));
    app.chat_widget.set_skills_from_response(skills.clone());
    app.chat_widget.insert_str("$status");
    app.chat_widget.handle_key_event(KeyCode::Enter.into());

    let init = app.chatwidget_init_for_forked_or_resumed_thread(
        &mut tui,
        app.config.clone(),
        /*initial_user_message*/ None,
    );
    app.replace_chat_widget(ChatWidget::new_with_app_event(init));
    app.chat_widget.set_skills_from_response(skills);
    app.chat_widget.insert_str("$stat");
    insta::assert_snapshot!(normalize_snapshot_paths(render_bottom_popup(
        &app.chat_widget,
        /*width*/ 80
    )));
    assert!(
        !app.local_settings
            .codex_home
            .join("mention_usage.json")
            .exists()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_implementation_reads_approved_plan_file_in_fresh_session() -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    // Match the canonical CODEX_HOME used at launch.
    app.config.codex_home = app.config.codex_home.canonicalize()?;
    let model = responses::start_mock_server().await;
    app_test_support::MockResponsesConfig::new(&model.uri())
        // Exercise the local executor's file read without requiring a platform sandbox helper.
        .with_sandbox_mode("danger-full-access")
        .with_root_config("instructions = 'Help the user.'")
        .write(app.config.codex_home.as_path())?;
    let workspace = tempdir()?;
    app.config = app
        .rebuild_config_for_cwd(workspace.path().canonicalize()?)
        .await?;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let plan = format!(
        "# Plan\n{}\n- Verify the final step.\n",
        "- Update the parser.\n".repeat(3_000)
    );
    let source = server.start_thread(&app.config).await?;
    let source_id = source.session.thread_id;
    app.enqueue_primary_thread_session(source.session, source.turns)
        .await?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ImplementPlanInFreshSession { plan: plan.clone() },
    ))
    .await?;
    let thread_id = app.chat_widget.thread_id().expect("fresh thread");
    assert_ne!(thread_id, source_id);
    let attachments = app.config.codex_home.join("attachments");
    let mut dirs = std::fs::read_dir(&attachments)?;
    let path = dirs
        .next()
        .expect("attachment directory")?
        .path()
        .join("approved-plan.md");
    assert!(dirs.next().is_none());
    assert_eq!(std::fs::read(&path)?, plan.as_bytes());
    let path = path.to_str().expect("UTF-8 attachment path");
    let command = if false {
        format!(
            "Get-Content -LiteralPath '{}' -Tail 1",
            path.replace("'", "''")
        )
    } else {
        format!("tail -n 1 {}", shlex::try_quote(path)?)
    };
    let read_args = serde_json::json!({ "cmd": command });
    let response = responses::mount_sse_sequence(
        &model,
        vec![
            responses::sse(vec![
                responses::ev_response_created("read"),
                responses::ev_function_call("read_plan", "exec_command", &read_args.to_string()),
                responses::ev_completed("read"),
            ]),
            responses::sse_completed("implemented"),
        ],
    )
    .await;

    let mut user_rows = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            AppEvent::InsertHistoryCell(cell) if cell.as_any().is::<UserHistoryCell>() => {
                user_rows
                    .push(lines_to_single_string(&cell.raw_lines()).replace(path, "<PLAN_FILE>"));
            }
            event @ (AppEvent::SubmitThreadOp { .. } | AppEvent::CodexOp(_)) => {
                Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            }
            _ => {}
        }
    }
    insta::assert_snapshot!(user_rows.join("\n"), @"Read the approved plan at <PLAN_FILE> and implement it.");
    super::safety_buffering::wait_for_turn_completed(&mut app, &mut server, thread_id).await;
    let requests = response.requests();
    let [initial, after_read] = requests.as_slice() else {
        panic!("expected a plan read and a follow-up request")
    };
    let output = after_read
        .function_call_output_text("read_plan")
        .expect("plan read result");
    assert!(output.contains("- Verify the final step."), "{output}");
    let mut body = initial.body_json();
    let prompt = body["input"].as_array_mut().unwrap().last_mut().unwrap();
    assert_eq!(prompt["role"], "user");
    let text = &mut prompt["content"][0]["text"];
    *text = text.as_str().unwrap().replace(path, "<PLAN_FILE>").into();
    insta::assert_snapshot!(
        "clear_context_plan_request",
        context_snapshot::format_context_snapshot(
            "Clear context and implement the approved plan in a fresh thread.",
            &[context_snapshot::SnapshotEntry::body(&body)],
            &ContextSnapshotOptions::default().rewrite_known_segments(),
        )
    );
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn plan_implementation_handles_unavailable_attachment() -> Result<()> {
    for (write_fails, oversized) in [(true, false), (false, false), (false, true)] {
        crate::boxed_future!(assert_plan_implementation_with_unavailable_attachment(
            write_fails,
            oversized,
        ))
        .await?;
    }
    Ok(())
}


async fn assert_plan_implementation_with_unavailable_attachment(
    write_fails: bool,
    oversized: bool,
) -> Result<()> {
    let (mut app, mut events, _ops) = make_test_app_with_channels().await;
    let model = responses::start_mock_server().await;
    let response = responses::mount_sse_once(&model, responses::sse_completed("implemented")).await;
    let attachments = app.config.codex_home.join("attachments");
    let config = app_test_support::MockResponsesConfig::new(&model.uri());
    let config = if write_fails {
        std::fs::write(&attachments, "")?;
        config.with_sandbox_mode("danger-full-access")
    } else {
        let denied_path = serde_json::to_string(attachments.as_path())?;
        config
            // The embedded test executor has no sandbox helper for AGENTS.md discovery.
            .with_root_config("default_permissions = 'no-attachments'\nproject_doc_max_bytes = 0")
            .with_extra_config(&format!(
                "[permissions.no-attachments.filesystem]\n\":root\" = 'read'\n{denied_path} = 'deny'"
            ))
    };
    config.write(app.config.codex_home.as_path())?;
    let workspace = tempdir()?;
    app.config = app
        .rebuild_config_for_cwd(workspace.path().canonicalize()?)
        .await?;
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let source = server.start_thread(&app.config).await?;
    let source_id = source.session.thread_id;
    app.enqueue_primary_thread_session(source.session, source.turns)
        .await?;
    let steps = if oversized { 3_000 } else { 1_000 };
    let plan = format!(
        "# Plan\n{}- Verify the final step.",
        "- Update the parser.\n".repeat(steps)
    );
    crate::boxed_future!(app.handle_event(
        &mut tui,
        &mut server,
        AppEvent::ImplementPlanInFreshSession { plan: plan.clone() },
    ))
    .await?;

    if !write_fails {
        let path = std::fs::read_dir(&attachments)?
            .next()
            .expect("the app server saved the plan")?
            .path()
            .join("approved-plan.md");
        assert_eq!(std::fs::read_to_string(path)?, plan);
    }
    let thread_id = app.chat_widget.thread_id().expect("current thread");
    if oversized {
        assert_eq!(thread_id, source_id);
        assert!(response.requests().is_empty());
    } else {
        assert_ne!(thread_id, source_id);
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                AppEvent::SubmitThreadOp { .. } | AppEvent::CodexOp(_)
            ) {
                crate::boxed_future!(app.handle_event(&mut tui, &mut server, event)).await?;
            }
        }
        super::safety_buffering::wait_for_turn_completed(&mut app, &mut server, thread_id).await;
        let request = response.single_request();
        let messages = request.inputs_of_type("message");
        let user = messages.last().expect("implementation prompt");
        assert_eq!(user["role"], "user");
        assert_eq!(user["content"][0]["text"], "Implement the plan.");
        let recovered = request
            .inputs_of_type("function_call_output")
            .iter()
            .filter(|item| item["name"] == "proposed_plan")
            .map(|item| item["output"].as_str().expect("plan chunk"))
            .collect::<String>();
        assert_eq!(recovered, plan);
    }
    server.shutdown().await?;
    Ok(())
}


#[tokio::test]
async fn create_statusline_keeps_the_draft_editable() -> Result<()> {
    let (mut app, mut events, mut ops) = make_test_app_with_channels().await;
    let cwd = app.config.codex_home.to_path_buf();
    let user_skill = cwd.join("skills/create-statusline");
    std::fs::create_dir_all(&user_skill)?;
    std::fs::write(
        user_skill.join("SKILL.md"),
        "---\nname: create-statusline\ndescription: A user skill with the same name.\n---\nUser skill.\n",
    )?;
    let source = ThreadId::new();
    app.enqueue_primary_thread_session(test_thread_session(source, cwd), Vec::new())
        .await?;
    app.chat_widget.statusline_feature_enabled = true;
    app.chat_widget.handle_server_notification(
        turn_started_notification(source, "running"),
        /*replay_kind*/ None,
    );
    app.chat_widget
        .apply_external_edit("queued follow-up".into());
    app.chat_widget.handle_key_event(KeyCode::Tab.into());
    app.chat_widget
        .apply_external_edit("Keep this draft".into());
    app.chat_widget
        .dispatch_command(crate::slash_command::SlashCommand::Statusline);
    app.chat_widget.handle_key_event(KeyCode::Down.into());
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    let create = std::iter::from_fn(|| events.try_recv().ok())
        .find(|event| matches!(event, AppEvent::CreateCustomStatusline { .. }))
        .expect("Create selected");
    app.enqueue_thread_notification(
        source,
        turn_completed_notification(source, "running", TurnStatus::Completed),
    )
    .await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.pause_events();
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    app.handle_event(&mut tui, &mut server, create).await?;
    assert_ne!(app.chat_widget.thread_id(), Some(source));
    let draft = app.chat_widget.composer_draft_snapshot();
    assert!(draft.text.contains("$create-statusline"));
    let home = app.config.codex_home.canonicalize()?.abs();
    let bundled_skill =
        codex_skills::system_cache_root_dir(&home).join("create-statusline/SKILL.md");
    let [binding] = draft.mention_bindings.as_slice() else {
        panic!("expected one skill binding");
    };
    assert_eq!(binding.path, bundled_skill.to_string_lossy());
    // Press-only terminals report a held Enter as another press.
    app.chat_widget.handle_key_event(KeyCode::Enter.into());
    assert_eq!(app.chat_widget.composer_draft_snapshot(), draft);
    assert!(
        !std::iter::from_fn(|| ops.try_recv().ok()).any(|op| matches!(op, Op::UserTurn { .. }))
    );
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::CodexOp(Op::UserTurn { .. })))
    );

    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let edited = app.chat_widget.composer_draft_snapshot();
    assert!(!edited.text.contains("$create-statusline"));
    assert!(edited.mention_bindings.is_empty());

    let input = app.agents_overview.input_states.remove(&source).unwrap();
    app.chat_widget.restore_thread_input_state(
        Some(input),
        crate::chatwidget::ThreadInputStateRestoreMode {
            preserve_in_flight_turn: false,
        },
    );
    assert_eq!(
        app.chat_widget.composer_text_with_pending(),
        "Keep this draft"
    );
    assert_eq!(
        app.chat_widget.queued_user_message_texts(),
        ["queued follow-up"]
    );

    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn backend_cycling_waits_for_foreground_and_parked_voice_calls() -> Result<()> {
    for parked in [false, true] {
        let (mut app, _events, _ops) = make_test_app_with_channels().await;
        let source = crate::start_embedded_app_server_for_picker(&app.config).await?;
        let destination = crate::start_embedded_app_server_for_picker(&app.config).await?;
        let source_id = source.backend_id();
        let destination_id = destination.backend_id();
        let thread_id = ThreadId::new();
        app.enqueue_primary_thread_session(
            test_thread_session(thread_id, app.config.cwd.to_path_buf()),
            Vec::new(),
        )
        .await?;
        assert!(app.backend_draft().is_some());
        crate::chatwidget::activate_voice_for_thread(&mut app.chat_widget, thread_id);
        if parked {
            let (visible, _, _, _) =
                crate::chatwidget::tests::make_chatwidget_manual_with_sender().await;
            app.background_voice = Some(Box::new(std::mem::replace(&mut app.chat_widget, visible)));
        }
        app.chat_widget
            .restore_user_message_to_composer("keep draft".into());
        assert!(app.backend_draft().is_none());
        let mut backends = BackendSessions::from_initial(source, vec![destination]);
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let error = app
            .start_new_session_on_other_backend(
                &mut tui,
                &mut backends,
                destination_id,
                crate::app::backend_selection::NewBackendSession::CarryDraft,
            )
            .await
            .unwrap_err();
        insta::allow_duplicates! {
            insta::assert_snapshot!(error, @"End the voice call before switching.");
        }
        assert_eq!(backends.displayed_owner(), source_id);
        assert_eq!(app.voice_owner_thread_id(), Some(thread_id));
        assert_eq!(app.chat_widget.composer_text_with_pending(), "keep draft");
        backends.shutdown().await?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cloud_switch_wait_keeps_draft_editable_without_submitting_to_local() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;

    let (mut app, mut app_events, mut operations) = make_test_app_with_channels().await;
    let session = test_thread_session(ThreadId::new(), app.config.cwd.to_path_buf());
    app.chat_widget.handle_thread_session(session);
    app.chat_widget
        .set_new_backend_control(Some("Cloud".into()), /*cloud_environment_name*/ None);
    app.chat_widget
        .apply_external_edit("/review first draft".into());
    app.keymap
        .composer
        .queue
        .push(crate::key_hint::plain(KeyCode::Char('q')));
    app.chat_widget
        .apply_keymap_update(codex_config::types::TuiKeymap::default(), &app.keymap);
    while operations.try_recv().is_ok() {}
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
    let late_input_at = std::cell::Cell::new(None);
    let input = [
        TuiEvent::Key(KeyCode::Enter.into()),
        TuiEvent::Key(KeyCode::Char('q').into()),
        TuiEvent::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT)),
        TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        TuiEvent::Key(KeyCode::Char('b').into()),
        TuiEvent::Paste(" more".into()),
        TuiEvent::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        TuiEvent::Key(KeyCode::Char('a').into()),
        TuiEvent::Key(KeyCode::Char('a').into()),
    ];
    let paste_keys = [
        KeyCode::Char('b'),
        KeyCode::Char('b'),
        KeyCode::Tab,
        KeyCode::Char('c'),
        KeyCode::Char('c'),
        KeyCode::Char('?'),
    ];
    let events = tokio_stream::iter(input)
        .chain(futures::stream::once(async move {
            finish_tx.send(()).expect("finish Cloud switch");
            TuiEvent::Draw
        }))
        .chain(futures::stream::once(async {
            tokio::time::sleep(std::time::Duration::from_millis(70)).await;
            TuiEvent::Draw
        }))
        .chain(futures::stream::once(async {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            late_input_at.set(Some(std::time::Instant::now()));
            TuiEvent::Key(KeyCode::Enter.into())
        }))
        .chain(tokio_stream::iter(
            paste_keys.map(|key| TuiEvent::Key(key.into())),
        ));
    let result = wait_for_cloud_switch(
        &mut app,
        &mut tui,
        async {
            finish_rx.await.expect("release Cloud switch");
            Err::<(), _>("Cloud unavailable")
        },
        Box::pin(events),
        ClipboardHandoff::SettleBeforeNextView,
    )
    .await;

    assert_eq!(result, Err("Cloud unavailable"));
    let rendered = buffer_text(tui.terminal.previous_buffer());
    insta::assert_snapshot!(
        rendered
            .lines()
            .find(|line| line.contains("Cloud conversation did not open"))
            .unwrap_or_default()
            .trim(),
        @"Cloud conversation did not open draft kept"
    );
    let draft = app.chat_widget.composer_draft_snapshot();
    assert_eq!(draft.text, "/review first draft more\naa\nbb\tcc?");
    assert!(
        draft.last_composer_activity_at
            >= Some(late_input_at.get().expect("late input was delivered"))
    );
    assert!(operations.try_recv().is_err());
    assert!(
        !std::iter::from_fn(|| app_events.try_recv().ok()).any(|event| matches!(
            event,
            AppEvent::CodexOp(AppCommand::UserTurn { .. }) | AppEvent::UpdateReasoningEffort(_)
        ))
    );
    Ok(())
}

#[tokio::test]
async fn cloud_switch_wait_quits_on_ctrl_c_before_adopting_the_thread() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;
    use crate::app_event::ExitMode;

    for completed in [false, true] {
        let (mut app, mut app_events, _operations) = make_test_app_with_channels().await;
        let mut tui = crate::tui::test_support::make_test_tui()?;
        let operation = async {
            if !completed {
                std::future::pending::<()>().await;
            }
            Ok::<_, std::convert::Infallible>(())
        };
        let ctrl_c = TuiEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        let wait = wait_for_cloud_switch(
            &mut app,
            &mut tui,
            operation,
            tokio_stream::iter([ctrl_c]).chain(tokio_stream::pending()),
            ClipboardHandoff::SettleBeforeNextView,
        );
        tokio::pin!(wait);
        assert_eq!(futures::poll!(&mut wait), std::task::Poll::Ready(Ok(None)));
        let exits: Vec<_> = std::iter::from_fn(|| app_events.try_recv().ok())
            .filter_map(|event| match event {
                AppEvent::Exit(mode) => Some(mode),
                _ => None,
            })
            .collect();
        assert_eq!(exits, [ExitMode::ShutdownFirst]);
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cloud_switch_wait_ctrl_c_clears_buffered_draft_before_quitting() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;
    use crate::app_event::ExitMode;

    let (mut app, mut app_events, _operations) = make_test_app_with_channels().await;
    let thread_id = ThreadId::new();
    let session = test_thread_session(thread_id, app.config.cwd.to_path_buf());
    app.chat_widget.handle_thread_session(session);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let (send, events) = tokio::sync::mpsc::unbounded_channel();
    let ctrl_c = TuiEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    send.send(TuiEvent::Key(KeyCode::Char('a').into()))?;
    send.send(ctrl_c.clone())?;
    let wait = wait_for_cloud_switch(
        &mut app,
        &mut tui,
        std::future::pending::<Result<(), std::convert::Infallible>>(),
        tokio_stream::wrappers::UnboundedReceiverStream::new(events),
        ClipboardHandoff::SettleBeforeNextView,
    );
    tokio::pin!(wait);
    assert!(futures::poll!(&mut wait).is_pending());
    let history: Vec<_> = std::iter::from_fn(|| app_events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::AppendMessageHistoryEntry { thread_id, text } => Some((thread_id, text)),
            AppEvent::Exit(_) => panic!("the first Ctrl+C should clear the draft"),
            _ => None,
        })
        .collect();
    assert_eq!(history, [(thread_id, "a".into())]);

    send.send(ctrl_c)?;
    assert_eq!(futures::poll!(&mut wait), std::task::Poll::Ready(Ok(None)));
    assert!(
        std::iter::from_fn(|| app_events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::Exit(ExitMode::ShutdownFirst)))
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cloud_switch_wait_routes_ctrl_d_to_the_draft_or_queues_shutdown() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;
    use crate::app_event::ExitMode;

    let (mut app, mut app_events, _operations) = make_test_app_with_channels().await;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let ctrl_d = TuiEvent::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    let input = [
        TuiEvent::Key(KeyCode::Char('a').into()),
        ctrl_d.clone(), // Buffered typing counts as draft content.
        TuiEvent::Key(KeyCode::Home.into()),
        ctrl_d.clone(), // Forward-delete the draft's only character.
        ctrl_d,         // The draft is now empty.
    ];
    {
        let wait = wait_for_cloud_switch(
            &mut app,
            &mut tui,
            std::future::pending::<Result<(), std::convert::Infallible>>(),
            tokio_stream::iter(input).chain(tokio_stream::pending()),
            ClipboardHandoff::SettleBeforeNextView,
        );
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
    }
    assert_eq!(app.chat_widget.composer_draft_snapshot().text, "");
    let exits: Vec<_> = std::iter::from_fn(|| app_events.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::Exit(mode) => Some(mode),
            _ => None,
        })
        .collect();
    assert_eq!(exits, [ExitMode::ShutdownFirst]);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn cloud_switch_wait_preserves_legacy_vim_escape_and_search_acceptance() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;

    let (mut app, _app_events, _operations) = make_test_app_with_channels().await;
    app.enhanced_keys_supported = false;
    app.chat_widget.toggle_vim_mode_and_notify();
    app.chat_widget.insert_str("a");
    let mut tui = crate::tui::test_support::make_test_tui()?;
    wait_for_cloud_switch(
        &mut app,
        &mut tui,
        std::future::ready(Ok::<(), std::convert::Infallible>(())),
        tokio_stream::iter([
            TuiEvent::Key(KeyCode::Char('i').into()),
            TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT)),
            TuiEvent::Paste("alpha beta".into()),
            TuiEvent::Key(KeyCode::Char('?').into()),
            TuiEvent::Key(KeyCode::Char('l').into()),
            TuiEvent::Key(KeyCode::Enter.into()),
            TuiEvent::Key(KeyCode::Char('x').into()),
        ]),
        ClipboardHandoff::SettleBeforeNextView,
    )
    .await?;
    assert_eq!(app.chat_widget.composer_draft_snapshot().text, "apha beta");
    let draft_mode = crate::bottom_pane::RestrictedInputMode::DraftHandoff;
    for (key, expected) in [
        (KeyCode::Char('u').into(), "alpha beta"),
        (
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            "apha beta",
        ),
    ] {
        app.chat_widget.handle_restricted_key(key, draft_mode);
        assert_eq!(app.chat_widget.composer_draft_snapshot().text, expected);
    }
    let draft = app.chat_widget.composer_draft_snapshot();
    assert!(draft.vim_normal_mode);
    // Replace the composer as a successful Cloud switch does. Startup adoption alone
    // would return this draft to Insert, so the next x would insert instead of delete.
    let (mut destination, _app_events, _operations) = make_test_app_with_channels().await;
    destination.chat_widget.local_settings.tui.vim_mode_default = true;
    destination.chat_widget.toggle_vim_mode_and_notify();
    destination.chat_widget.restore_cloud_switch_draft(draft);
    destination
        .chat_widget
        .handle_restricted_key(KeyCode::Char('x').into(), draft_mode);
    insta::assert_snapshot!(destination.chat_widget.composer_draft_snapshot().text, @"aha beta");
    Ok(())
}

#[tokio::test]
async fn cloud_switch_wait_displays_pending_submission_hint() -> Result<()> {
    use crate::app::cloud_switch_wait::ClipboardHandoff;
    use crate::app::cloud_switch_wait::wait_for_cloud_switch;

    let (mut app, _app_events, _operations) = make_test_app_with_channels().await;
    let session = test_thread_session(ThreadId::new(), app.config.cwd.to_path_buf());
    app.chat_widget.handle_thread_session(session);
    app.chat_widget
        .set_new_backend_control(Some("Cloud".into()), /*cloud_environment_name*/ None);
    let mut tui = crate::tui::test_support::make_test_tui()?;
    {
        let wait = wait_for_cloud_switch(
            &mut app,
            &mut tui,
            std::future::pending::<Result<(), std::convert::Infallible>>(),
            tokio_stream::iter([
                TuiEvent::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
                TuiEvent::Key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE)),
                TuiEvent::Draw,
            ])
            .chain(tokio_stream::pending()),
            ClipboardHandoff::SettleBeforeNextView,
        );
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
    }
    let rendered = render_bottom_popup(&app.chat_widget, /*width*/ 80);
    insta::assert_snapshot!(
        rendered
            .lines()
            .find(|line| line.contains("Connecting to Cloud"))
            .expect("Cloud connection hint")
            .trim(),
        @"Connecting to Cloud…"
    );
    Ok(())
}
