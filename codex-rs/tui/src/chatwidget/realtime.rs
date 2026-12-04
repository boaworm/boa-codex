//! TUI orchestration for an app-server-signaled, locally owned WebRTC voice session.
//! Completed captions and both speakers' partials stay bounded across widget replacement.
//! Interleaved speakers retain separate displays so settled caption text never reanimates.
//! Speech recovery suppresses stale queued answers while preserving unspoken text fallbacks.

mod failure_metrics;
mod recording_controls;
mod transcript_replay;

pub(crate) use failure_metrics::RealtimeFailureCause;

use super::ChatWidget;
use super::HistoryCell;
use crate::app_event::AppEvent;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::UserInput;
use codex_protocol::ThreadId;
use codex_protocol::models::MessagePhase;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;

#[path = "realtime_navigation.rs"]
mod navigation;

#[cfg(test)]
#[path = "realtime_tests.rs"]
pub(crate) mod tests;

pub(crate) const MAX_TRANSCRIPT_BYTES: usize = 1024;
const MAX_PENDING_TRANSCRIPT_CELLS: usize = 32;
pub(crate) const MAX_REPLAY_TRANSCRIPT_CELLS: usize = MAX_PENDING_TRANSCRIPT_CELLS + 2;

#[derive(Clone)]
struct PendingRealtimeSpeech {
    captioned: bool,
    item: ThreadItemPayload,
}

#[derive(Clone)]
pub(crate) struct RealtimeTranscriptRecord {
    pub(crate) role: String,
    pub(crate) text: String,
    pub(crate) complete: bool,
    pub(crate) before_turn_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RealtimeConversationPhase {
    #[default]
    Inactive,
}

#[derive(Default)]
pub(super) struct RealtimeConversationUiState {
    pub(super) phase: RealtimeConversationPhase,
    failure_recorded: bool,
    transcript_role: Option<String>,
    // The other speaker's bounded partial while duplex deltas interleave.
    interleaved_transcript_cell: Option<Box<dyn HistoryCell>>,
    pub(super) live_transcript_cell: Option<Box<dyn HistoryCell>>,
    pub(super) pending_history_cells: VecDeque<Box<dyn HistoryCell>>,
    pending_speech: VecDeque<PendingRealtimeSpeech>,
}

impl RealtimeConversationUiState {
    pub(super) fn live_transcript_cells(&self) -> impl Iterator<Item = &Box<dyn HistoryCell>> {
        // Keep the user above the reply even when their last packets interleave.
        let cells = if self.transcript_role.as_deref() == Some("user") {
            [
                &self.live_transcript_cell,
                &self.interleaved_transcript_cell,
            ]
        } else {
            [
                &self.interleaved_transcript_cell,
                &self.live_transcript_cell,
            ]
        };
        cells.into_iter().filter_map(Option::as_ref)
    }
}

pub(crate) fn realtime_delegation_input(items: &[UserInput]) -> Option<&str> {
    let [
        UserInput::Text {
            text,
            text_elements,
        },
    ] = items
    else {
        return None;
    };
    if !text_elements.is_empty() {
        return None;
    }
    let body = text
        .trim()
        .strip_prefix("<realtime_delegation>")
        .and_then(|body| body.strip_suffix("</realtime_delegation>"))?;
    let (_, input) = body.split_once("<input>")?;
    input.split_once("</input>").map(|(input, _)| input)
}

pub(crate) fn is_private_realtime_agent_item(item: &ThreadItemPayload) -> bool {
    if matches!(item, ThreadItemPayload::Reasoning { .. }) {
        return true;
    }
    let ThreadItemPayload::AgentMessage { text, phase, .. } = item else {
        return false;
    };
    let text = text.trim_start();
    matches!(phase, Some(MessagePhase::Commentary))
        || (!matches!(phase, Some(MessagePhase::FinalAnswer))
            && (text.starts_with("[ANALYSIS]") || text.starts_with("[COMMENTARY]")))
}

pub(crate) fn realtime_delegation_display_text(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[allow(unused_variables, clippy::unused_self)]
impl ChatWidget {
    pub(crate) fn realtime_conversation_is_running(&self) -> bool {
        false
    }

    pub(crate) fn may_receive_realtime_transcripts(&self) -> bool {
        false
    }


    pub(crate) fn stop_realtime_conversation(&mut self) {}

    pub(crate) fn on_realtime_conversation_sdp(&mut self, answer_sdp: String) {}

    pub(super) fn on_realtime_conversation_started(&mut self) {}


    pub(super) fn note_realtime_typed_input(&mut self, text: &str) {}


    pub(super) fn note_realtime_user_item_started(&mut self, turn_id: &str, items: &[UserInput]) {}

    pub(crate) fn remember_typed_reasoning_item(&mut self, turn_id: String, item_id: &str) {}

    pub(crate) fn remember_realtime_delegated_reasoning_turn(&mut self, turn_id: &str) {}

    pub(super) fn is_realtime_delegated_reasoning_turn(&self, turn_id: &str) -> bool {
        false
    }

    pub(super) fn is_realtime_delegated_reasoning_item(
        &self,
        turn_id: &str,
        item_id: &str,
    ) -> bool {
        false
    }

    pub(super) fn should_hide_realtime_delegation(&self, turn_id: &str) -> bool {
        false
    }

    pub(super) fn is_realtime_delegated_agent_item(
        &mut self,
        turn_id: &str,
        item_id: &str,
    ) -> bool {
        false
    }

    pub(super) fn complete_realtime_delegated_agent_item(
        &mut self,
        turn_id: &str,
        item: &ThreadItemPayload,
        from_replay: bool,
    ) -> bool {
        false
    }

    pub(super) fn speak_completed_realtime_delegation(
        &mut self,
        turn_id: &str,
        item: &ThreadItemPayload,
    ) {}

    pub(crate) fn take_undelivered_realtime_speech_for_replay(
        &mut self,
    ) -> Vec<(ThreadId, String, ThreadItemPayload)> {
        Vec::new()
    }

    pub(crate) fn take_realtime_transcript_cells_for_replay(
        &mut self,
    ) -> VecDeque<RealtimeTranscriptRecord> {
        VecDeque::new()
    }

    pub(crate) fn realtime_transcript_cells_for_replay(
        &self,
    ) -> VecDeque<RealtimeTranscriptRecord> {
        VecDeque::new()
    }

    pub(crate) fn render_undelivered_realtime_speech(
        &mut self,
        thread_id: ThreadId,
        turn_id: String,
        item: ThreadItemPayload,
    ) {}

    pub(crate) fn restore_undelivered_realtime_speech(&mut self, delivery_id: u64) {}



    pub(super) fn finish_realtime_turn(&mut self, turn_id: &str) {}



    pub(super) fn on_realtime_transcript_delta(&mut self, role: String, delta: String) {}

    pub(super) fn on_realtime_transcript_done(&mut self, role: String, text: String) {}



    pub(super) fn flush_realtime_transcript_history(&mut self) {}

    pub(super) fn realtime_retry_cleanup_pending(&self) -> bool {
        false
    }

    pub(crate) fn on_realtime_error(&mut self, message: String, cause: RealtimeFailureCause) {}

    pub(super) fn on_realtime_conversation_closed(&mut self, reason: Option<String>) {}



    pub(crate) fn reset_realtime_conversation(&mut self) -> Option<ThreadId> {
        None
    }
}
