//! boa-codex: telling the agent about its background sessions instead of making it look.
//!
//! The agent starts a long command and goes on waiting for it. Without help the only
//! thing it can do is guess a time, sleep, and look at a log. Here the sessions say for
//! themselves when something happens: one exited, or one looks stuck (see `activity`).
//!
//! A notice reaches the agent the first way that applies:
//! - while the agent waits on a session, the wait ends and the notice is in its answer;
//! - while a turn runs and the agent does something else, the notice is added to the
//!   conversation for its next step;
//! - otherwise it is kept for the next time the agent starts or polls a session.
//!
//! Stuck sessions are reported only. Nothing here stops a process.

use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::WarningEvent;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::TryRecvError;
use tokio_util::sync::CancellationToken;

use super::activity::SAMPLE_INTERVAL;
use super::activity::StallDetector;
use super::activity::fingerprint;
use super::activity::sample_tree;
use super::process::UnifiedExecProcess;
use crate::session::session::Session;
use crate::session::turn_context::TurnContext;

/// Notices kept for an agent that is not waiting; the oldest go first.
const MAX_QUEUED: usize = 32;

/// How much of the end of the output is looked at to tell repeated output from new output.
const TAIL_BYTES: usize = 512;

struct Notice {
    /// The session the notice is about.
    process_id: i32,
    /// Whether it says that session exited, which that session's own answer says anyway.
    is_exit: bool,
    text: String,
}

impl Notice {
    fn matters_to(&self, own: Option<i32>) -> bool {
        !(self.is_exit && Some(self.process_id) == own)
    }
}

/// What happened to the sessions of one conversation and has not been told yet.
#[derive(Default)]
pub(super) struct Notices {
    queue: Mutex<VecDeque<Notice>>,
    wake: Notify,
    /// How many `write_stdin` waits are going on right now.
    waiting: AtomicUsize,
    /// Sessions whose exit the agent has already been told about in a tool answer.
    observed: Mutex<HashSet<i32>>,
}

/// Held while a wait is going on.
pub(super) struct Waiting<'a>(&'a Notices);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Notices {
    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<Notice>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn waiting(&self) -> Waiting<'_> {
        self.waiting.fetch_add(1, Ordering::SeqCst);
        Waiting(self)
    }

    fn observed(&self) -> std::sync::MutexGuard<'_, HashSet<i32>> {
        self.observed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The agent has been told, in a tool answer, that session `process_id` exited.
    pub(super) fn mark_observed(&self, process_id: i32) {
        self.observed().insert(process_id);
    }

    fn forget(&self, process_id: i32) {
        self.observed().remove(&process_id);
    }

    fn is_waiting(&self) -> bool {
        self.waiting.load(Ordering::SeqCst) > 0
    }

    fn push(&self, process_id: i32, is_exit: bool, text: String) {
        {
            let mut queue = self.queue();
            if queue.len() >= MAX_QUEUED {
                queue.pop_front();
            }
            queue.push_back(Notice {
                process_id,
                is_exit,
                text,
            });
        }
        self.wake.notify_waiters();
    }

    /// Takes everything queued. That `own` exited is dropped: the answer for `own` already
    /// says how it ended.
    pub(super) fn take_for(&self, own: Option<i32>) -> Vec<String> {
        let mut queue = self.queue();
        let mut taken = Vec::new();
        while let Some(notice) = queue.pop_front() {
            if notice.matters_to(own) {
                taken.push(notice.text);
            }
        }
        taken
    }

    fn has_news_for(&self, own: Option<i32>) -> bool {
        self.queue().iter().any(|notice| notice.matters_to(own))
    }

    /// A token that fires when a notice about another session is queued, for as long as
    /// the returned guard is alive.
    pub(super) fn wake_on_notice(
        self: &Arc<Self>,
        own: i32,
    ) -> (CancellationToken, tokio_util::sync::DropGuard) {
        let woken = CancellationToken::new();
        let done = CancellationToken::new();
        let guard = done.clone().drop_guard();
        let notices = Arc::clone(self);
        let signal = woken.clone();
        tokio::spawn(async move {
            loop {
                // Ask for the wake-up before looking, so none is missed in between.
                let notified = notices.wake.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if notices.has_news_for(Some(own)) {
                    signal.cancel();
                    return;
                }
                tokio::select! {
                    _ = &mut notified => {}
                    _ = done.cancelled() => return,
                }
            }
        });
        (woken, guard)
    }

    /// Passes a notice on the best way available (see the module comment).
    async fn deliver(
        &self,
        session: &Arc<Session>,
        turn: &Arc<TurnContext>,
        process_id: i32,
        is_exit: bool,
        text: String,
        tell_user: bool,
    ) {
        if tell_user {
            session
                .send_event(
                    turn,
                    EventMsg::Warning(WarningEvent {
                        message: text.clone(),
                    }),
                )
                .await;
        }
        if !self.is_waiting() {
            let message = ResponseItem::Message {
                id: None,
                role: "developer".to_string(),
                content: vec![ContentItem::InputText { text: text.clone() }],
                phase: None,
                status: None,
                encrypted_content: None,
                internal_chat_message_metadata_passthrough: None,
            };
            if session.inject_if_running(vec![message]).await.is_ok() {
                return;
            }
        }
        self.push(process_id, is_exit, text);
    }
}

fn label(command: &str) -> String {
    let command = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if command.chars().count() > 80 {
        let shortened: String = command.chars().take(77).collect();
        format!("{shortened}...")
    } else {
        command
    }
}

/// Starts looking after a session: tells when it exits, and watches for it getting stuck.
pub(super) fn spawn_watchers(
    notices: Arc<Notices>,
    process: Arc<UnifiedExecProcess>,
    process_id: i32,
    command: &str,
    session: Arc<Session>,
    turn: Arc<TurnContext>,
) {
    let command = label(command);
    // Session ids are reused.
    notices.forget(process_id);

    {
        let notices = Arc::clone(&notices);
        let process = Arc::clone(&process);
        let session = Arc::clone(&session);
        let turn = Arc::clone(&turn);
        let command = command.clone();
        let exited = process.cancellation_token();
        tokio::spawn(async move {
            exited.cancelled().await;
            // A session that exits while the agent is waiting on it, or during the call
            // that started it, is reported by that call. Give that a moment to happen.
            tokio::time::sleep(Duration::from_secs(1)).await;
            if notices.observed().contains(&process_id) {
                return;
            }
            let how = match process.exit_code() {
                Some(code) => format!("exited with code {code}"),
                None => "exited".to_string(),
            };
            let text = format!(
                "Session {process_id} ({command}) {how}. Poll session {process_id} (write_stdin with empty chars) to read the rest of its output."
            );
            notices
                .deliver(
                    &session, &turn, process_id, /*is_exit*/ true, text,
                    /*tell_user*/ false,
                )
                .await;
        });
    }

    let Some(pid) = process.pid() else {
        return;
    };
    tokio::spawn(async move {
        let exited = process.cancellation_token();
        let mut output = process.output_receiver();
        let started = Instant::now();
        let mut detector = StallDetector::default();
        let mut output_bytes = 0_u64;
        let mut tail: VecDeque<u8> = VecDeque::new();
        loop {
            tokio::select! {
                _ = exited.cancelled() => return,
                _ = tokio::time::sleep(SAMPLE_INTERVAL) => {}
            }
            loop {
                match output.try_recv() {
                    Ok(chunk) => {
                        output_bytes = output_bytes.saturating_add(chunk.len() as u64);
                        tail.extend(chunk);
                        while tail.len() > TAIL_BYTES {
                            tail.pop_front();
                        }
                    }
                    Err(TryRecvError::Lagged(missed)) => {
                        output_bytes = output_bytes.saturating_add(missed.max(1));
                        tail.clear();
                    }
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
            let Ok(Some(usage)) = tokio::task::spawn_blocking(move || sample_tree(pid)).await
            else {
                continue;
            };
            let recent: Vec<u8> = tail.iter().copied().collect();
            if let Some(stall) =
                detector.observe(started.elapsed(), output_bytes, fingerprint(&recent), usage)
            {
                let text = format!(
                    "Session {process_id} ({command}) looks stuck: {}. It is still running and nothing was stopped. Look at its output, send it input, or end it if you decide it is dead.",
                    stall.describe()
                );
                notices
                    .deliver(
                        &session, &turn, process_id, /*is_exit*/ false, text,
                        /*tell_user*/ true,
                    )
                    .await;
            }
        }
    });
}
