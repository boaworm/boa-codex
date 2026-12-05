//! Selection must retain backend provenance even when native thread IDs collide.

use super::*;
use crate::backend_id::BackendId;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn auxiliary_picker_connection_preserves_backend_selection() -> Result<()> {
    let mut app = make_test_app().await;
    let backend_id = BackendId::new();
    let mut sessions = Vec::new();
    for _ in 0..2 {
        sessions.push(
            crate::start_app_server_for_picker(
                backend_id,
                &app.config,
                Vec::new(),
                LoaderOverrides::without_managed_config_for_tests(),
                /*state_db*/ None,
                Arc::clone(&app.environment_manager),
            )
            .await?,
        );
    }
    let mut consumer = sessions.pop().unwrap();
    let mut picker = sessions.pop().unwrap();
    let id = app_test_support::create_fake_rollout(
        app.config.codex_home.as_path(),
        "2026-01-01T00-00-00",
        "2026-01-01T00:00:00Z",
        "backend-owned session",
        Some(&app.config.model_provider_id),
        /*git_info*/ None,
    )
    .expect("saved rollout");
    let target = crate::lookup_session_target_with_app_server(
        crate::resume_picker::SessionPickerAction::Resume,
        &mut picker,
        &app.config,
        &id,
    )
    .await?
    .expect("picker target");
    assert_eq!(target.backend_id, consumer.backend_id());
    crate::legacy_core::config::set_project_trust_level(
        app.config.codex_home.as_path(),
        app.config.cwd.as_path(),
        codex_protocol::config_types::TrustLevel::Trusted,
    )
    .map_err(std::io::Error::other)?;
    app.harness_overrides.cwd = Some(app.config.cwd.to_path_buf());
    let thread_id = target.thread_id;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.resume_target_session(&mut tui, &mut consumer, target)
        .await?;
    assert_eq!(app.chat_widget.thread_id(), Some(thread_id));
    picker.shutdown().await?;
    consumer.shutdown().await?;
    Ok(())
}

