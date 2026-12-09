//! Request effort for models that do not take cache-preserving effort updates.

use super::RequestEffortUsage;
use crate::session::tests::make_session_and_context_with_auth_and_config_and_rx;
use codex_features::Feature;
use codex_login::CodexAuth;
use codex_protocol::openai_models::ReasoningEffort;
use pretty_assertions::assert_eq;
use std::sync::Arc;

#[tokio::test]
async fn unsupported_model_compaction_uses_selected_effort_without_mutating_pin() {
    let (session, turn_context, _events) = make_session_and_context_with_auth_and_config_and_rx(
        CodexAuth::from_api_key("Test API Key"),
        Vec::new(),
        |config| {
            config
                .features
                .enable(Feature::ReasoningEffortOverride)
                .unwrap();
            config.model_reasoning_effort = Some(ReasoningEffort::High);
        },
    )
    .await;
    let mut settings = (*turn_context.initial_settings).clone();
    Arc::make_mut(&mut settings.model_info).supports_reasoning_effort_updates = false;
    session
        .state
        .lock()
        .await
        .reasoning_effort_pin
        .pin(&settings.model_info.slug, ReasoningEffort::Low);

    assert_eq!(
        session
            .reasoning_effort_for_request(&settings, RequestEffortUsage::Compaction)
            .await,
        Some(ReasoningEffort::High),
    );
    assert_eq!(
        session
            .state
            .lock()
            .await
            .reasoning_effort_pin
            .get(&settings.model_info.slug),
        Some(ReasoningEffort::Low),
    );
    // Sampling retires the old baseline, so a later supported request starts afresh.
    assert_eq!(
        session
            .reasoning_effort_for_request(&settings, RequestEffortUsage::Sampling)
            .await,
        Some(ReasoningEffort::High),
    );
    Arc::make_mut(&mut settings.model_info).supports_reasoning_effort_updates = true;
    assert_eq!(
        session
            .reasoning_effort_for_request(&settings, RequestEffortUsage::Sampling)
            .await,
        Some(ReasoningEffort::High),
    );
}
