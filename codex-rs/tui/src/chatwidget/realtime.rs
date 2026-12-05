//! Read-side shims for sessions recorded while OpenAI realtime voice still existed.
//!
//! The voice feature is gone; old rollouts still contain `<realtime_delegation>` user items and
//! the private agent items of a voice turn. These helpers keep those sessions readable instead of
//! surfacing raw delegation markup or hidden reasoning.

use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::UserInput;
use codex_protocol::models::MessagePhase;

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
