//! Background terminals stay visible after their turn ends, and the count follows the
//! processes rather than only the event stream.

use super::*;
use codex_app_server_protocol::ThreadBackgroundTerminal;
use pretty_assertions::assert_eq;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Size;

/// The reported build command: it keeps running after its tool call returns.
const BACKGROUND_COMMAND: &str = "make -C build -j20 2>&1 | tee build.log";

fn start_background_terminals(chat: &mut ChatWidget, count: usize) {
    for index in 0..count {
        begin_unified_exec_startup(
            chat,
            &format!("call-{index}"),
            &format!("proc-{index}"),
            BACKGROUND_COMMAND,
        );
    }
}

/// Configures the status line down to the one item under test, so neither the
/// assertions nor the snapshots move when model or thread names change.
fn only_background_terminal_item(chat: &mut ChatWidget) {
    chat.local_settings.tui.status_line = Some(vec!["background-terminals".to_string()]);
    chat.refresh_status_line();
}

fn rendered_footer(chat: &mut ChatWidget, width: u16) -> String {
    let height = chat.desired_height(width);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("create terminal");
    terminal
        .draw(|frame| chat.render(frame.area(), frame.buffer_mut()))
        .expect("draw the footer with running background terminals");
    normalized_backend_snapshot(terminal.backend())
}

fn live_terminal(chat: &ChatWidget, process_id: &str) -> ThreadBackgroundTerminal {
    ThreadBackgroundTerminal {
        item_id: format!("call-{process_id}"),
        process_id: process_id.to_string(),
        command: BACKGROUND_COMMAND.to_string(),
        cwd: chat.config.cwd.clone().into(),
        os_pid: None,
        cpu_percent: None,
        rss_kb: None,
    }
}

fn take_reconcile_request_id(
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
) -> Option<uuid::Uuid> {
    let mut request_id = None;
    while let Ok(event) = rx.try_recv() {
        if let AppEvent::ReconcileBackgroundTerminals {
            thread_id: _,
            request_id: id,
        } = event
        {
            request_id = Some(id);
        }
    }
    request_id
}

#[tokio::test]
async fn background_terminals_are_on_the_default_status_line() {
    let (chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;

    assert!(
        chat.configured_status_line_items()
            .contains(&"background-terminals".to_string()),
        "the item is on with no configuration at all"
    );
    let (items, invalid) = chat.status_line_items_with_invalids();
    assert!(invalid.is_empty(), "the default ids all parse");
    assert!(
        items.contains(&crate::bottom_pane::StatusLineItem::BackgroundTerminals),
        "the default id resolves to the item"
    );
}

#[tokio::test]
async fn nothing_shows_while_no_background_terminal_runs() {
    let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    only_background_terminal_item(&mut chat);

    assert_eq!(chat.background_terminal_count(), 0);
    assert_eq!(status_line_text(&chat), None);

    chat.on_task_started();
    assert_eq!(status_line_text(&chat), None);
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    assert_eq!(
        status_line_text(&chat),
        None,
        "an idle session shows nothing"
    );
}

#[tokio::test]
async fn the_count_shows_during_and_between_turns() {
    for (count, expected) in [
        (1usize, "1 background terminal · /ps"),
        (3usize, "3 background terminals · /ps"),
    ] {
        let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        only_background_terminal_item(&mut chat);
        chat.on_task_started();
        start_background_terminals(&mut chat, count);

        assert_eq!(chat.background_terminal_count(), count);
        assert_eq!(
            status_line_text(&chat).as_deref(),
            Some(expected),
            "counted while the turn runs"
        );

        chat.on_task_complete(
            /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
        );
        assert_eq!(
            status_line_text(&chat).as_deref(),
            Some(expected),
            "still counted after the turn has ended"
        );
    }
}

#[tokio::test]
async fn footer_between_turns_snapshots() {
    for count in [0usize, 1, 3] {
        let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        only_background_terminal_item(&mut chat);
        chat.on_task_started();
        start_background_terminals(&mut chat, count);
        chat.on_task_complete(
            /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
        );

        assert_chatwidget_snapshot!(
            format!("background_terminals_between_turns_{count}"),
            rendered_footer(&mut chat, /*width*/ 52)
        );
    }
}

#[tokio::test]
async fn footer_during_turn_snapshots() {
    for count in [0usize, 1, 3] {
        let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        only_background_terminal_item(&mut chat);
        chat.on_task_started();
        start_background_terminals(&mut chat, count);

        assert_chatwidget_snapshot!(
            format!("background_terminals_during_turn_{count}"),
            rendered_footer(&mut chat, /*width*/ 52)
        );
    }
}

#[tokio::test]
async fn narrow_terminal_shortens_the_item_without_wrapping() {
    for count in [1usize, 3] {
        let width = 20;
        let (mut chat, _rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
        only_background_terminal_item(&mut chat);
        chat.on_task_started();
        start_background_terminals(&mut chat, count);
        chat.on_task_complete(
            /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
        );

        let status_line = chat
            .bottom_pane
            .status_line_content()
            .expect("status line while a terminal runs");
        assert_eq!(
            usize::from(status_line.height(Size::new(width, /*height*/ 1))),
            1,
            "the item is dropped or shortened, never wrapped onto another row"
        );
        assert_chatwidget_snapshot!(
            format!("background_terminals_narrow_{count}"),
            rendered_footer(&mut chat, width)
        );
    }
}

#[tokio::test]
async fn the_count_follows_exits_and_stop() {
    let (mut chat, mut rx, mut op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    only_background_terminal_item(&mut chat);
    chat.on_task_started();
    let first = begin_unified_exec_startup(&mut chat, "call-0", "proc-0", BACKGROUND_COMMAND);
    begin_unified_exec_startup(&mut chat, "call-1", "proc-1", "sleep 120");
    assert_eq!(chat.background_terminal_count(), 2);

    // One process exited, so its item completed.
    end_exec(&mut chat, first, "", "", /*exit_code*/ 0);
    assert_eq!(chat.background_terminal_count(), 1);
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("1 background terminal · /ps")
    );

    // `/stop` closes the rest without waiting for their events.
    chat.dispatch_command(SlashCommand::Stop);
    assert_matches!(op_rx.try_recv(), Ok(Op::CleanBackgroundTerminals));
    assert_eq!(chat.background_terminal_count(), 0);
    assert_eq!(status_line_text(&chat), None);
    drain_insert_history(&mut rx);
}

#[tokio::test]
async fn a_terminal_that_ended_without_an_event_stops_being_counted() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    only_background_terminal_item(&mut chat);
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-0", "proc-0", BACKGROUND_COMMAND);
    begin_unified_exec_startup(&mut chat, "call-1", "proc-1", "sleep 120");

    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    assert_eq!(
        chat.background_terminal_count(),
        2,
        "both outlived the turn"
    );
    let request_id = take_reconcile_request_id(&mut rx)
        .expect("ending a turn re-checks the terminals it left running");

    // The thread reports neither one: both exited or were killed with no event in between.
    chat.reconcile_background_terminals(request_id, Ok(Vec::new()));
    assert_eq!(chat.background_terminal_count(), 0);
    assert_eq!(status_line_text(&chat), None);
}

#[tokio::test]
async fn a_running_terminal_is_counted_even_without_a_start_event() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    only_background_terminal_item(&mut chat);
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-0", "proc-0", BACKGROUND_COMMAND);
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    let request_id = take_reconcile_request_id(&mut rx)
        .expect("ending a turn re-checks the terminals it left running");

    // A second session whose start event never arrived is still counted.
    chat.reconcile_background_terminals(
        request_id,
        Ok(vec![
            live_terminal(&chat, "proc-0"),
            live_terminal(&chat, "proc-9"),
        ]),
    );
    assert_eq!(chat.background_terminal_count(), 2);
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("2 background terminals · /ps")
    );
}

#[tokio::test]
async fn a_terminal_started_after_the_list_was_read_stays_counted() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    only_background_terminal_item(&mut chat);
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-0", "proc-0", BACKGROUND_COMMAND);
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    let request_id = take_reconcile_request_id(&mut rx)
        .expect("ending a turn re-checks the terminals it left running");

    // Started after the list was taken, so that reply cannot know about it yet.
    begin_unified_exec_startup(&mut chat, "call-1", "proc-1", "sleep 120");
    chat.reconcile_background_terminals(request_id, Ok(vec![live_terminal(&chat, "proc-0")]));
    assert_eq!(
        chat.background_terminal_count(),
        2,
        "a stale reply must not drop a session that is running"
    );
}

#[tokio::test]
async fn an_unreadable_terminal_list_leaves_the_count_alone() {
    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    only_background_terminal_item(&mut chat);
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-0", "proc-0", BACKGROUND_COMMAND);
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    let request_id = take_reconcile_request_id(&mut rx)
        .expect("ending a turn re-checks the terminals it left running");

    chat.reconcile_background_terminals(request_id, Err("thread not found".to_string()));
    assert_eq!(chat.background_terminal_count(), 1);
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("1 background terminal · /ps")
    );
}

/// True if the operating system still has this process.
#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    // SAFETY: signal 0 carries no handler; it only asks whether the pid exists.
    unsafe {
        libc::kill(pid as libc::pid_t, /*sig*/ 0) == 0
    }
}

/// The list a thread would report for `tracked`, given which of its processes are
/// still alive. This is core's filter (`!UnifiedExecProcess::has_exited()`, which
/// for a local child is the reaper's waitpid result) applied to real pids, so the
/// test asks the same question the TUI asks in production.
#[cfg(unix)]
fn report_of_live_terminals(
    chat: &ChatWidget,
    tracked: &[(String, u32)],
) -> Vec<ThreadBackgroundTerminal> {
    tracked
        .iter()
        .filter(|(_, pid)| process_is_alive(*pid))
        .map(|(process_id, pid)| {
            let mut terminal = live_terminal(chat, process_id);
            terminal.os_pid = Some(*pid);
            terminal
        })
        .collect()
}

/// One round of the re-check the TUI runs between turns: ask, then apply the answer.
#[cfg(unix)]
fn recheck(
    chat: &mut ChatWidget,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    tracked: &[(String, u32)],
) {
    chat.check_background_terminals_now();
    let request_id =
        take_reconcile_request_id(rx).expect("the re-check asks the thread which terminals live");
    let terminals = report_of_live_terminals(chat, tracked);
    chat.reconcile_background_terminals(request_id, Ok(terminals));
}

/// The reported case against real processes: a command that keeps running after its
/// tool call returns is still counted when the turn ends, and an exited or killed one
/// leaves the count without any event. Nothing shows once every process is gone.
#[cfg(unix)]
#[tokio::test]
async fn the_indicator_follows_real_long_running_processes() {
    let mut build = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .expect("spawn a long running process");
    let build_pid = build.id();

    let (mut chat, mut rx, _op_rx) = make_chatwidget_manual(/*model_override*/ None).await;
    chat.thread_id = Some(ThreadId::new());
    only_background_terminal_item(&mut chat);
    let mut tracked = Vec::new();

    // The build outlives the turn that started it: still counted after the turn ends.
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-build", "build", BACKGROUND_COMMAND);
    tracked.push(("build".to_string(), build_pid));
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("1 background terminal · /ps"),
        "the footer says so between turns"
    );
    recheck(&mut chat, &mut rx, &tracked);
    assert_eq!(
        chat.background_terminal_count(),
        1,
        "the live build stays counted"
    );

    // A second command starts in a later turn and stays running too.
    let mut monitor = std::process::Command::new("sleep")
        .arg("120")
        .spawn()
        .expect("spawn a second long running process");
    let monitor_pid = monitor.id();
    chat.on_task_started();
    begin_unified_exec_startup(&mut chat, "call-monitor", "monitor", "tail -f build.log");
    tracked.push(("monitor".to_string(), monitor_pid));
    chat.on_task_complete(
        /*last_agent_message*/ None, /*completion*/ None, /*from_replay*/ false,
    );
    recheck(&mut chat, &mut rx, &tracked);
    assert!(
        process_is_alive(build_pid) && process_is_alive(monitor_pid),
        "both tracked processes are alive while they are counted"
    );
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("2 background terminals · /ps")
    );

    // The second one is killed. No event arrives; the count still follows the pid.
    monitor.kill().expect("stop the second process");
    monitor.wait().expect("reap the second process");
    assert!(!process_is_alive(monitor_pid), "the killed process is gone");
    recheck(&mut chat, &mut rx, &tracked);
    assert_eq!(
        chat.background_terminal_count(),
        1,
        "only the build is left"
    );
    assert_eq!(
        status_line_text(&chat).as_deref(),
        Some("1 background terminal · /ps")
    );

    // The build exits as well, and the footer goes quiet.
    build.kill().expect("stop the build process");
    build.wait().expect("reap the build process");
    assert!(!process_is_alive(build_pid), "the exited process is gone");
    recheck(&mut chat, &mut rx, &tracked);
    assert_eq!(chat.background_terminal_count(), 0);
    assert_eq!(
        status_line_text(&chat),
        None,
        "nothing shows once all are gone"
    );
}
