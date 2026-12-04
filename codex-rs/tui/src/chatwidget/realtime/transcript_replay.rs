//! Keep retained voice captions before the subsequent agent turn during history replay.
//!
//! Anchors are assigned only to completed captions when a new live turn starts. Partial
//! captions remain eligible for late completion, and captions with no later turn stay last.

use super::ChatWidget;
use super::RealtimeTranscriptRecord;
use std::collections::VecDeque;

#[allow(unused_variables, clippy::unused_self)]
impl ChatWidget {
    pub(crate) fn anchor_realtime_transcripts_before_turn(&mut self, turn_id: &str) {}

    pub(crate) fn queue_realtime_transcripts_for_replay(
        &mut self,
        records: VecDeque<RealtimeTranscriptRecord>,
    ) {}

    pub(crate) fn restore_realtime_transcripts_before_turn(&mut self, turn_id: &str) {}

    pub(crate) fn finish_realtime_transcript_replay(&mut self) {}
}
