//! Shared fixture for tests that need an active voice session without audio hardware.

use crate::chatwidget::ChatWidget;
use codex_protocol::ThreadId;

pub(crate) fn activate_voice_for_thread(chat: &mut ChatWidget, thread_id: ThreadId) {
    chat.thread_id = Some(thread_id);
}
