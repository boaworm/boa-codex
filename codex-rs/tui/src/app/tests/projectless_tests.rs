//! Exercise implicit defaults and permission inheritance through TUI session requests.

use super::*;
use crate::app::session_lifecycle::FreshSessionStart;
use codex_context_fragments::side_conversation_boundary;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn projectless_permissions_survive_session_transitions_without_trust() -> Result<()> {
    let (mut app, mut events, _) = make_test_app_with_channels().await;
    let home = tempfile::tempdir()?;
    app.config.codex_home = home.path().to_path_buf().abs();
    app.config.sqlite = codex_state::SqliteConfig::new_for_testing(home.path().abs());
    let source = tempfile::tempdir()?;
    let destination = tempfile::tempdir()?;
    let model = core_test_support::responses::start_mock_server().await;
    let response = core_test_support::responses::mount_sse_once(
        &model,
        core_test_support::responses::sse(vec![
            core_test_support::responses::ev_response_created("saved-permissions"),
            core_test_support::responses::ev_completed("saved-permissions"),
        ]),
    )
    .await;
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            r#"model = "gpt-5.2"
model_provider = "test"
# boa-codex: starting a session asks before it loads a `.codex` or an `AGENTS.md` found above
# the cwd (`tui/src/parent_items.rs`), and a headless test cannot answer that: opening the
# question installs a terminal input reader, which there is none of here, so the question fails
# and the session is never started. Whether the host has such a folder above the folder the
# test runs in is not what this test is about, so the test declines to be asked - here for the
# configuration it reloads, and in `decline_the_parent_item_question` for the widget's own.
# Only outside *reads* are lifted; writes stay confined, which is what the profiles below are
# made of.
features.allow_outside_reads = true
[model_providers.test]
name = "test"
base_url = "{}/v1"
wire_api = "responses"
[windows]
sandbox = "unelevated"
"#,
            model.uri()
        ),
    )?;
    app.config = app
        .rebuild_config_for_cwd(source.path().to_path_buf())
        .await?;
    // The question is asked of the widget's configuration, which is the one the fixture built
    // before this file existed, so lifting it in `config.toml` above cannot reach it.
    crate::chatwidget::tests::helpers::decline_the_parent_item_question(&mut app.chat_widget);
    app.chat_widget
        .handle_thread_session_quiet(test_thread_session(
            ThreadId::new(),
            source.path().to_path_buf(),
        ));
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    tui.pause_events();
    app.start_fresh_session(
        &mut tui,
        &mut server,
        FreshSessionStart::PreserveCurrentView(None),
        /*initial_user_message*/ None,
        /*new_thread_name*/ None,
    )
    .await;
    assert!(
        app.config
            .permissions
            .permission_profile()
            .file_system_sandbox_policy()
            .can_write_local_path_with_cwd(source.path(), source.path())
    );
    assert!(matches!(
        app.config.permissions.approval_policy.value(),
        codex_protocol::protocol::AskForApproval::Granular(_)
    ));
    // Saving history must not turn implicit writable defaults into read-only on /cd.
    server
        .thread_inject_items(
            app.chat_widget.thread_id().expect("fresh task"),
            vec![side_conversation_boundary()],
        )
        .await?;
    let fresh_destination = tempfile::tempdir()?;
    for cwd in [fresh_destination.path(), source.path()] {
        assert!(
            app.chat_widget
                .rollout_path()
                .as_deref()
                .is_some_and(rollout_path_is_resumable)
        );
        app.change_working_directory(&mut tui, &mut server, cwd.abs())
            .await;
        assert_eq!(app.config.cwd.as_path(), cwd);
        assert_eq!(
            app.config.permissions.active_permission_profile(),
            Some(ActivePermissionProfile::new(":workspace"))
        );
        assert!(matches!(
            app.config.permissions.approval_policy.value(),
            codex_protocol::protocol::AskForApproval::Granular(_)
        ));
    }
    let mut readonly = app.config.clone();
    readonly
        .permissions
        .set_permission_profile_from_session_snapshot(PermissionProfileSnapshot::active(
            PermissionProfile::read_only(),
            ActivePermissionProfile::new(":read-only"),
        ))?;
    let saved = server.start_thread(&readonly).await?;
    server
        .thread_inject_items(saved.session.thread_id, vec![side_conversation_boundary()])
        .await?;
    tui.pause_events();
    app.launch_cwd = source.path().to_path_buf();
    let backend_id = server.backend_id();
    app.resume_target_session(
        &mut tui,
        &mut server,
        SessionTarget {
            backend_id,
            path: None,
            thread_id: saved.session.thread_id,
            cwd: Some(source.path().to_path_buf()),
            history_mode: None,
        },
    )
    .await?;
    assert_eq!(app.chat_widget.thread_id(), Some(saved.session.thread_id));
    assert_eq!(
        app.config.permissions.active_permission_profile(),
        Some(ActivePermissionProfile::new(":read-only"))
    );
    // A normal turn must leave the saved profile on the server, even though the
    // widget knows its ID. Complete the turn so /cd exercises saved history.
    while events.try_recv().is_ok() {}
    app.chat_widget.apply_external_edit("hello".into());
    app.chat_widget
        .handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let op = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            AppEvent::CodexOp(op @ AppCommand::UserTurn { .. }) => Some(op),
            _ => None,
        })
        .expect("user turn");
    assert!(
        app.try_submit_active_thread_op_via_app_server(&mut server, saved.session.thread_id, &op)
            .await?
    );
    tokio::time::timeout(Duration::from_secs(/*secs*/ 30), async {
        loop {
            let page = server
                .thread_turns_page(
                    saved.session.thread_id,
                    /*cursor*/ None,
                    /*limit*/ 1,
                )
                .await?;
            if page
                .data
                .first()
                .is_some_and(|turn| turn.status == codex_app_server_protocol::TurnStatus::Completed)
            {
                return Ok::<_, color_eyre::Report>(());
            }
            tokio::time::sleep(Duration::from_millis(/*millis*/ 10)).await;
        }
    })
    .await??;
    response.single_request();
    let (next, _) = app.load_new_session_config(&server).await?;
    assert_eq!(
        next.permissions.permission_profile(),
        &PermissionProfile::workspace_write()
    );
    let before = app.chat_widget.thread_id();
    app.change_working_directory(
        &mut tui,
        &mut server,
        destination.path().to_path_buf().abs(),
    )
    .await;
    assert_eq!(app.config.cwd.as_path(), destination.path());
    assert_ne!(app.chat_widget.thread_id(), before);
    assert!(
        !app.config
            .permissions
            .effective_permission_profile()
            .file_system_sandbox_policy()
            .can_write_local_path_with_cwd(destination.path(), destination.path())
    );
    assert!(!std::fs::read_to_string(home.path().join("config.toml"))?.contains("trust_level"));
    let untrusted = tempfile::tempdir()?;
    let config_path = home.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "{}\n[projects.{}]\ntrust_level = \"untrusted\"\n",
            std::fs::read_to_string(&config_path)?,
            serde_json::to_string(untrusted.path())?
        ),
    )?;
    app.change_working_directory(&mut tui, &mut server, untrusted.path().abs())
        .await;
    assert_eq!(
        (
            app.config.cwd.as_path(),
            app.config.permissions.approval_policy.value()
        ),
        (
            untrusted.path(),
            codex_protocol::protocol::AskForApproval::UnlessTrusted
        )
    );
    // A new task in a marked project still gets implicit defaults when leaving it.
    std::fs::create_dir(untrusted.path().join(".codex"))?;
    std::fs::write(untrusted.path().join(".codex/config.toml"), "")?;
    crate::config_update::write_trusted_project(server.request_handle(), untrusted.path()).await?;
    app.new_agents_overview_session(&mut tui, &mut server, Some(untrusted.path().to_path_buf()))
        .await?;
    server
        .thread_inject_items(
            app.chat_widget.thread_id().expect("new project task"),
            vec![side_conversation_boundary()],
        )
        .await?;
    app.change_working_directory(&mut tui, &mut server, source.path().abs())
        .await;
    assert_eq!(
        (
            app.config.cwd.as_path(),
            app.config.permissions.active_permission_profile()
        ),
        (
            source.path(),
            Some(ActivePermissionProfile::new(":workspace"))
        )
    );
    server.shutdown().await?;
    Ok(())
}

