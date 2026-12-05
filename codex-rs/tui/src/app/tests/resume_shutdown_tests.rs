//! A delayed close must not shut down a thread that has already been reloaded.

use super::*;
use codex_app_server_client::AppServerEvent;

#[tokio::test]
async fn thread_close_exits_only_when_displayed_thread_is_unloaded() -> Result<()> {
    let (mut app, mut events, _commands) = make_test_app_with_channels().await;
    std::fs::write(
        app.config.codex_home.join("config.toml"),
        "thread_unload_delay_secs = 0\n",
    )?;
    let mut server = Box::pin(crate::start_embedded_app_server_for_picker(&app.config)).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    app.drain_active_thread_events(&mut tui).await?;

    // The old runtime's notification can arrive after this thread ID is loaded again.
    app.handle_app_server_event(
        &server,
        AppServerEvent::ServerNotification(Box::new(thread_closed_notification(thread_id))),
    )
    .await;
    app.drain_active_thread_events(&mut tui).await?;
    assert!(
        !std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::Exit(_)))
    );

    // A genuine close must still exit.
    server.thread_unsubscribe(thread_id).await?;
    let closed = tokio::time::timeout(Duration::from_secs(/*secs*/ 5), async {
        while let Some(event) = server.next_event().await {
            if matches!(&event.event,
                AppServerEvent::ServerNotification(notification)
                    if matches!(notification.as_ref(), ServerNotification::ThreadClosed(closed)
                        if closed.thread_id == thread_id.to_string()))
            {
                return event;
            }
        }
        panic!("server event stream ended before the thread closed");
    })
    .await?;
    app.handle_backend_event(&server, closed).await;
    app.drain_active_thread_events(&mut tui).await?;
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| matches!(event, AppEvent::Exit(ExitMode::Immediate)))
    );
    server.shutdown().await?;
    Ok(())
}
