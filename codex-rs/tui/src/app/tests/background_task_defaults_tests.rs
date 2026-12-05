//! Request-level coverage for command-center session defaults and worktree creation.

use super::*;
use crate::tui::test_support::make_test_tui;
use pretty_assertions::assert_eq;

fn trust_launch_folder(app: &mut App) {
    for cwd in [
        app.config.cwd.to_path_buf(),
        app.chat_widget.config_ref().cwd.to_path_buf(),
    ] {
        crate::legacy_core::config::set_project_trust_level(
            &app.config.codex_home,
            cwd.as_path(),
            codex_protocol::config_types::TrustLevel::Trusted,
        )
        .expect("persist trusted fixture folder");
    }
    let projects = serde_json::json!({
        app.config.cwd.display().to_string(): {"trust_level": "trusted"},
        app.chat_widget.config_ref().cwd.display().to_string(): {"trust_level": "trusted"},
    });
    app.cli_kv_overrides.push((
        "projects".into(),
        TomlValue::try_from(projects).expect("trust fixture"),
    ));
    app.config.active_project.trust_level = Some(codex_protocol::config_types::TrustLevel::Trusted);
}

#[tokio::test]
async fn command_center_new_keeps_startup_draft_visible_through_handoff() -> Result<()> {
    use crate::custom_terminal::test_support::last_rendered_buffer;

    let mut snapshots = Vec::new();
    for owned in [false, true] {
        let (mut app, mut events, _) = make_test_app_with_channels().await;
        trust_launch_folder(&mut app);
        app.cli_kv_overrides
            .push(("tui.animations".into(), TomlValue::Boolean(false)));
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = make_test_tui()?;
        tui.pause_events();
        tui.set_owned_screen(owned)?;
        app.agents_overview.rendered_full_screen = true;
        app.agents_overview.new_session_draft = Some(Box::new(
            crate::startup_draft::tests::startup_test_pump_with_input("draft during startup"),
        ));

        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        let frame = last_rendered_buffer(&tui.terminal).clone();
        let screen_text: String = frame
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(screen_text.contains("draft during startup"));
        assert!(!screen_text.contains("Loading task"));
        assert_eq!(
            app.chat_widget.composer_text_with_pending(),
            "draft during startup"
        );

        while let Ok(event) = events.try_recv() {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            assert_eq!(last_rendered_buffer(&tui.terminal), &frame);
        }

        let size = tui.terminal.last_known_screen_size;
        app.render_chat_widget_frame(&mut tui, size)?;
        let final_frame = last_rendered_buffer(&tui.terminal);
        let footer = |buffer: &ratatui::buffer::Buffer| {
            buffer
                .content
                .chunks(usize::from(buffer.area.width))
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|row| {
                    row.iter()
                        .map(ratatui::buffer::Cell::symbol)
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        snapshots.push(format!(
            "owned={owned}\nstartup:\n{}\nattached:\n{}",
            footer(&frame),
            footer(final_frame)
        ));
        tui.set_owned_screen(/*owned*/ false)?;
        server.shutdown().await?;
    }
    insta::assert_snapshot!(
        "command_center_new_draft_handoff",
        crate::chatwidget::tests::helpers::normalize_snapshot_paths(snapshots.join("\n\n"))
    );
    Ok(())
}

#[tokio::test]
async fn review_regression_agents_overview_creation_is_fresh_but_returning_is_not() -> Result<()> {
    let render = |chat: &ChatWidget| {
        crate::terminal_palette::with_test_default_colors(
            crate::terminal_probe::DefaultColors {
                fg: (230, 216, 255),
                bg: (36, 27, 53),
            },
            || render_bottom_popup(chat, /*width*/ 80),
        )
    };
    let has_stars = |text: &str| text.chars().any(|ch| "⠁⠂⠄⠈⠐⠠⡀⢀".contains(ch));
    for model in ["gpt-6-astra", "gpt-5.5"] {
        let (mut app, _events, _ops) = make_test_app_with_channels().await;
        trust_launch_folder(&mut app);
        app.cli_kv_overrides.extend([
            ("tui.animations".into(), TomlValue::Boolean(true)),
            ("tui.effects.starfield".into(), TomlValue::Boolean(true)),
        ]);
        app.harness_overrides.model = Some(model.into());
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = make_test_tui()?;
        tui.pause_events();
        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        let original = app.chat_widget.thread_id().expect("new dashboard task");
        assert_eq!(app.chat_widget.current_model(), model);
        let created = render(&app.chat_widget);
        assert_eq!(has_stars(&created), model == "gpt-6-astra", "{model}");
        if model != "gpt-6-astra" {
            app.chat_widget.set_model("gpt-6-astra");
            app.chat_widget
                .on_sparkle_model_selected_from_picker("gpt-6-astra");
            assert!(has_stars(&render(&app.chat_widget)));
        }
        app.harness_overrides.model = Some("gpt-6-astra".into());
        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        assert_ne!(app.chat_widget.thread_id(), Some(original));
        app.select_agents_overview_thread(&mut tui, &mut server, original)
            .await?;
        assert_eq!(app.chat_widget.thread_id(), Some(original));
        let returned = render(&app.chat_widget);
        assert!(!has_stars(&returned));
        app.chat_widget
            .on_sparkle_model_selected_from_picker("gpt-6-astra");
        assert!(!has_stars(&render(&app.chat_widget)));
        if model == "gpt-6-astra" {
            let before_footer = |output: &str| {
                output
                    .lines()
                    .take_while(|line| !line.contains("GPT-6-Astra"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            insta::assert_snapshot!(format!(
                "created from the dashboard:\n{}\nreturned to the existing task:\n{}",
                before_footer(&created),
                before_footer(&returned)
            ));
        }
        server.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn command_center_new_preserves_only_selected_server_profiles() -> Result<()> {
    let mut app = make_test_app_with_channels().await.0;
    trust_launch_folder(&mut app);
    let home = tempdir()?;
    std::fs::write(
        home.path().join("config.toml"),
        "approval_policy = \"never\"\napprovals_reviewer = \"auto_review\"\ndefault_permissions = \":workspace\"\n[permissions.server-only]\nextends = \":read-only\"\n",
    )?;
    let server_config = ConfigBuilder::default()
        .codex_home(home.path().into())
        .build()
        .await?;
    let state_db =
        crate::init_state_db_for_app_server(&server_config)
            .await?;
    let client = crate::start_embedded_app_server(
        codex_arg0::Arg0DispatchPaths::default(),
        server_config,
        Vec::new(),
        LoaderOverrides::default(),
        /*strict_config*/ false,
        CloudConfigBundleLoader::default(),
        codex_feedback::CodexFeedback::new(),
        /*log_db*/ None,
        state_db,
        Arc::new(codex_exec_server::EnvironmentManager::default_for_tests()),
        Default::default(),
    )
    .await?;
    let mut server = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        codex_app_server_client::AppServerClient::InProcess(client),
        crate::app_server_session::ThreadParamsMode::Remote,
    );
    let selection = PermissionProfileSelection {
        profile_id: "server-only".into(),
        approval_policy: Some(AskForApproval::OnRequest),
        approvals_reviewer: Some(ApprovalsReviewer::User),
        display_label: "server-only".into(),
    };
    let started = server
        .start_thread_with_session_start_source(
            &app.local_settings,
            &app.config,
            /*session_start_source*/ None,
            /*remote_cwd_override*/ None,
            Some(&selection),
        )
        .await?;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    app.runtime_permission_profile_override = Some(
        RuntimePermissionProfileOverride::from_restored_config(app.chat_widget.config_ref()),
    );
    let mut tui = make_test_tui()?;
    tui.pause_events();
    app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
        .await?;
    assert_eq!(
        app.chat_widget
            .config_ref()
            .permissions
            .active_permission_profile(),
        None
    );
    let thread_id = app.chat_widget.thread_id().expect("new session");
    let other = server.start_thread(&app.config).await?.session.thread_id;
    // Exercise the persisted-history attachment path rather than blank-task reuse.
    app.agents_overview.blank_sessions.remove(&thread_id);
    for id in [thread_id, other] {
        server.thread_inject_items(id, vec![serde_json::from_value(serde_json::json!({
            "type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "saved history"}]
        }))?]).await?;
    }
    // Omitted custom-profile fields must preserve the preceding accepted choice,
    // even before either settings notification reaches the TUI.
    app.select_permission_profile(
        &mut server,
        PermissionProfileSelection {
            profile_id: ":read-only".into(),
            ..selection.clone()
        },
    )
    .await;
    // Drain without applying it: confirmation is still pending in the TUI, but
    // the server cannot coalesce both updates into one latest snapshot.
    let _ = next_thread_settings_updated(&mut server, thread_id).await;
    app.select_permission_profile(
        &mut server,
        PermissionProfileSelection {
            approval_policy: None,
            approvals_reviewer: None,
            ..selection.clone()
        },
    )
    .await;
    let view = app.agents_overview_view(Vec::new(), /*selected_thread_id*/ None);
    app.chat_widget.show_bottom_pane_view(Box::new(view));
    app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
        .await?;
    assert_ne!(app.chat_widget.thread_id(), Some(thread_id));
    assert_eq!(
        app.chat_widget
            .config_ref()
            .permissions
            .active_permission_profile(),
        Some(ActivePermissionProfile {
            id: "server-only".into(),
            extends: Some(":read-only".into())
        }),
    );
    assert_eq!(
        (
            app.chat_widget
                .config_ref()
                .permissions
                .approval_policy
                .value(),
            app.chat_widget.config_ref().approvals_reviewer,
        ),
        (AskForApproval::OnRequest.to_core(), ApprovalsReviewer::User)
    );
    let settings = next_thread_settings_updated(&mut server, thread_id).await;
    app.enqueue_thread_notification(
        thread_id,
        ServerNotification::ThreadSettingsUpdated(settings),
    )
    .await?;
    app.backend_preference_context.local_cwd = Some(home.path().to_owned());
    for target in [other, thread_id] {
        app.select_agents_overview_thread(&mut tui, &mut server, target)
            .await?;
        assert_eq!(
            app.backend_preference_context.local_cwd.as_deref(),
            Some(home.path()),
        );
        assert_eq!(
            app.chat_widget.thread_id(),
            Some(target),
            "{}",
            crate::chatwidget::tests::helpers::render_bottom_popup(
                &app.chat_widget,
                /*width*/ 120
            )
        );
    }
    for attempt in 0..3 {
        let previous_thread_id = app.chat_widget.thread_id();
        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        assert_ne!(app.chat_widget.thread_id(), previous_thread_id);
        let config = app.chat_widget.config_ref();
        assert_eq!(
            (
                config.permissions.active_permission_profile(),
                config.permissions.permission_profile(),
                config.permissions.approval_policy.value(),
            ),
            (
                Some(ActivePermissionProfile {
                    id: "server-only".into(),
                    extends: Some(":read-only".into()),
                }),
                &PermissionProfile::read_only(),
                codex_protocol::protocol::AskForApproval::OnRequest,
            )
        );
        if attempt == 1 {
            app.agents_overview
                .selected_permission_profiles
                .remove(&app.chat_widget.thread_id().unwrap());
            app.select_permission_profile(&mut server, selection.clone())
                .await;
            assert!(!app.reject_pending_permission_change());
        }
    }
    server.shutdown().await?;
    Ok(())
}

