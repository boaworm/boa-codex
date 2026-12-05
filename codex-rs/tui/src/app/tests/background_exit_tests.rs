use super::*;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn external_writer_view_quits_with_ctrl_c_or_q() -> Result<()> {
    let (mut app, mut events, _operations) = make_test_app_with_channels().await;
    app.chat_widget.show_external_writer_thread();
    let mut app_server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    while events.try_recv().is_ok() {}

    app.keymap.app.open_external_editor = vec![crate::key_hint::ctrl(KeyCode::Char('g'))];
    app.handle_key_event(
        &mut tui,
        &mut app_server,
        KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
    )
    .await;
    assert_eq!(
        app.chat_widget.external_editor_state(),
        ExternalEditorState::Closed
    );
    assert!(
        !events
            .try_recv()
            .is_ok_and(|event| matches!(event, AppEvent::LaunchExternalEditor))
    );

    for key in [
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
    ] {
        app.handle_key_event(&mut tui, &mut app_server, key).await;
        assert!(matches!(
            events.try_recv(),
            Ok(AppEvent::Exit(ExitMode::Immediate))
        ));
    }
    Ok(())
}

