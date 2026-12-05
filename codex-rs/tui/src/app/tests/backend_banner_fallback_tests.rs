use super::*;
use crate::chatwidget::tests::helpers::set_fast_mode_test_catalog_for_models;
use codex_app_server_protocol::GetAccountRateLimitsResponse;
use pretty_assertions::assert_eq;
use serde_json::json;

pub(super) fn fallback_response() -> GetAccountRateLimitsResponse {
    serde_json::from_value(json!({
        "accountId": "workspace-a", "rateLimits": {},
        "rateLimitUpsell": {
            "banner_type": "model_recovery", "model_slug": "gpt-5.5",
            "blocked_model_slug": "gpt-5.5",
            "fallback_model_slugs": ["unavailable-model", "gpt-5.5", "gpt-5.6-terra"],
            "title": "Selected model usage exhausted",
            "description": "Add credits to use this model again.",
            "presentation": "dismissible",
            "ctas": [{"action": "view_usage", "label": "View usage"}]
        }
    }))
    .unwrap()
}

fn configure_fallback_model(app: &mut App) {
    set_chatgpt_auth(&mut app.chat_widget);
    set_fast_mode_test_catalog_for_models(&mut app.chat_widget, "gpt-5.5", "gpt-5.6-terra");
    app.model_catalog = app.chat_widget.model_catalog();
    app.chat_widget.set_model("gpt-5.5");
}

#[tokio::test]
async fn backend_banner_fallback_preserves_permissions_for_first_eligible_cyber_model() -> Result<()>
{
    let mut app = make_test_app().await;
    assert!(
        app.apply_permission_profile_selection(PermissionProfileSelection {
            profile_id: codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_READ_ONLY.into(),
            approval_policy: Some(AskForApproval::UnlessTrusted),
            approvals_reviewer: Some(ApprovalsReviewer::User),
            display_label: "Read Only".into(),
        })
        .await
    );
    let mut server = crate::start_embedded_app_server_for_picker(&app.config).await?;
    let started = server.start_thread(&app.config).await?;
    let thread_id = started.session.thread_id;
    app.enqueue_primary_thread_session(started.session, started.turns)
        .await?;
    configure_fallback_model(&mut app);
    let mut models = app.model_catalog.try_list_models()?;
    let mut cyber_model = models
        .iter()
        .find(|model| model.model == "gpt-5.6-terra")
        .unwrap()
        .clone();
    // Like the manual-selection tests, classify a fixture model through catalog metadata.
    cyber_model.model = "cyber-test-model".into();
    cyber_model.model_specialty = Some(MODEL_SPECIALTY_CYBER.into());
    models.push(cyber_model.clone());
    app.model_catalog = Arc::new(ModelCatalog::new(models));
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let mut init = app.chatwidget_init_for_forked_or_resumed_thread(
        &mut tui,
        app.config.clone(),
        /*initial_user_message*/ None,
    );
    init.model_catalog = app.model_catalog.clone();
    app.replace_chat_widget(ChatWidget::new_with_app_event(init));
    app.chat_widget
        .handle_thread_session(app.primary_session_configured.clone().unwrap());
    app.chat_widget.set_model("gpt-5.5");
    app.chat_widget
        .set_reasoning_effort(Some(ReasoningEffortConfig::Medium));
    let mut response = fallback_response();
    response.rate_limit_upsell.as_mut().unwrap()["fallback_model_slugs"] = json!([
        "unavailable-model",
        "gpt-5.5",
        cyber_model.model,
        "gpt-5.6-terra"
    ]);
    app.chat_widget.update_backend_banner(&response);
    app.apply_backend_banner_fallback(&mut server).await;
    assert_eq!(app.chat_widget.current_model(), cyber_model.model);
    let settings = next_thread_settings_updated(&mut server, thread_id)
        .await
        .thread_settings;
    assert_eq!(
        (
            settings.model,
            settings.effort,
            settings.approval_policy,
            settings.approvals_reviewer.to_core(),
            settings.active_permission_profile.unwrap().id
        ),
        (
            cyber_model.model,
            Some(ReasoningEffortConfig::Medium),
            AskForApproval::UnlessTrusted,
            ApprovalsReviewer::User,
            codex_protocol::models::BUILT_IN_PERMISSION_PROFILE_READ_ONLY.to_string()
        ),
    );
    server.shutdown().await?;
    Ok(())
}
