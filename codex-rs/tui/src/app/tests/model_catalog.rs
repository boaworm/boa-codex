use super::*;
use crate::status::StatusAccountDisplay;
use codex_protocol::config_types::ServiceTier;
use pretty_assertions::assert_eq;

fn all_model_presets() -> Vec<ModelPreset> {
    crate::test_support::TEST_MODEL_PRESETS.clone()
}

#[tokio::test]
async fn model_picker_refresh_updates_app_catalog_from_app_server() -> Result<()> {
    let (mut app, mut rx, _op_rx) = make_test_app_with_channels().await;
    let mut app_server = start_config_write_test_app_server(&app).await?;
    let mut tui = crate::tui::test_support::make_test_tui()?;
    let fast = Some(ServiceTier::Fast.request_value());
    let thread_id = ThreadId::new();
    let mut session = test_thread_session(thread_id, test_path_buf("/tmp/project"));
    session.model = "gpt-5.5".to_string();
    app.primary_thread_id = Some(thread_id);
    app.active_thread_id = Some(thread_id);
    app.primary_session_configured = Some(session.clone());
    app.thread_event_channels.insert(
        thread_id,
        ThreadEventChannel::new_with_session(/*capacity*/ 4, session.clone(), Vec::new()),
    );
    app.chat_widget.handle_thread_session(session.clone());
    app.chat_widget
        .set_feature_enabled(Feature::FastMode, /*enabled*/ true);
    app.chat_widget.open_model_popup();
    let request_id = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|event| match event {
            AppEvent::FetchModels { request_id } => Some(request_id),
            _ => None,
        })
        .expect("initial model request");
    let mut hidden = all_model_presets();
    for preset in &mut hidden {
        preset.show_in_picker = false;
    }
    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::ModelsLoaded {
            request_id,
            result: Ok(hidden),
        },
    ))
    .await?;
    app.chat_widget.open_model_popup();
    assert!(app.chat_widget.no_modal_or_popup_active());
    let request = std::iter::from_fn(|| rx.try_recv().ok())
        .find(|event| matches!(event, AppEvent::FetchModels { .. }))
        .expect("catalog request");

    Box::pin(app.handle_event(&mut tui, &mut app_server, request)).await?;
    let mut loaded = tokio::time::timeout(Duration::from_secs(/*secs*/ 10), async {
        loop {
            if let Some(event @ AppEvent::ModelsLoaded { .. }) = rx.recv().await {
                break event;
            }
        }
    })
    .await?;
    let AppEvent::ModelsLoaded {
        result: Ok(models), ..
    } = &mut loaded
    else {
        panic!("model/list should return models");
    };
    assert!(!models.is_empty());
    for model in models.iter_mut() {
        model.is_default = model.model == "gpt-5.5";
        model.default_service_tier = model
            .is_default
            .then(|| ServiceTier::Fast.request_value().to_string());
    }
    let expected = models.clone();
    Box::pin(app.handle_event(&mut tui, &mut app_server, loaded)).await?;
    assert!(app.chat_widget.no_modal_or_popup_active());
    app.chat_widget.open_model_popup();
    assert!(!app.chat_widget.no_modal_or_popup_active());

    session.service_tier = fast.map(str::to_string);
    let channel = &app.thread_event_channels[&thread_id];
    let cached = channel.store.lock().await.session.clone();
    assert_eq!(
        (&app.primary_session_configured, &cached),
        (&Some(session.clone()), &Some(session.clone()))
    );
    app.chat_widget.handle_thread_session(test_thread_session(
        ThreadId::new(),
        test_path_buf("/tmp/other"),
    ));
    app.chat_widget.handle_thread_session(cached.unwrap());
    assert_eq!(app.chat_widget.current_service_tier(), fast);
    let stale = AppEvent::ModelsLoaded {
        request_id: uuid::Uuid::new_v4(),
        result: Ok(all_model_presets()),
    };
    Box::pin(app.handle_event(&mut tui, &mut app_server, stale)).await?;
    assert_eq!(
        (
            app.model_catalog.try_list_models().unwrap(),
            app.chat_widget.model_catalog().try_list_models().unwrap(),
        ),
        (expected.clone(), expected)
    );
    app.chat_widget.update_account_state(
        Some(StatusAccountDisplay::ApiKey),
        /*plan_type*/ None,
        /*has_chatgpt_account*/ false,
        /*has_codex_backend_auth*/ false,
    );
    let request_id = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::FetchModels { request_id } => Some(request_id),
            _ => None,
        })
        .last()
        .expect("account-scoped model refresh");
    let refreshed = app.chat_widget.model_catalog().try_list_models()?;
    Box::pin(app.handle_event(
        &mut tui,
        &mut app_server,
        AppEvent::ModelsLoaded {
            request_id,
            result: Ok(refreshed.clone()),
        },
    ))
    .await?;
    assert_eq!(app.model_catalog.try_list_models()?, refreshed);
    let mut config = app.config.clone();
    config.service_tier = None;
    config.features.enable(Feature::FastMode)?;
    for (model, expected_tier) in [(None, fast), (Some("gpt-5.6-terra"), Some("default"))] {
        config.model = model.map(str::to_string);
        let started = app_server.start_thread(&config).await?;
        assert_eq!(started.session.service_tier.as_deref(), expected_tier);
    }
    app_server.shutdown().await?;
    Ok(())
}

fn model_presets_with_test_upgrades() -> Vec<ModelPreset> {
    let mut presets = all_model_presets();
    let mut preset = presets
        .iter()
        .find(|preset| preset.model == "gpt-5.5")
        .expect("current model template")
        .clone();
    // Catalog-provided migration metadata is independent of the retired model's prompts.
    preset.id = "gpt-5.2".to_string();
    preset.model = "gpt-5.2".to_string();
    preset.upgrade = Some(ModelUpgrade {
        id: "gpt-5.5".to_string(),
        migration_config_key: "hide_test_migration_prompt".to_string(),
        model_link: None,
        upgrade_copy: None,
        migration_markdown: None,
        retirement_at: None,
    });
    presets.push(preset);
    presets
}

fn model_migration_copy_to_plain_text(copy: &crate::model_migration::ModelMigrationCopy) -> String {
    if let Some(markdown) = copy.markdown.as_ref() {
        return markdown.clone();
    }
    let mut s = String::new();
    for span in &copy.heading {
        s.push_str(&span.content);
    }
    s.push('\n');
    s.push('\n');
    for line in &copy.content {
        for span in &line.spans {
            s.push_str(&span.content);
        }
        s.push('\n');
    }
    s
}

#[tokio::test]
async fn model_migration_prompt_only_shows_for_deprecated_models() {
    let seen = BTreeMap::new();
    let presets = model_presets_with_test_upgrades();
    assert!(should_show_model_migration_prompt(
        "openai", "gpt-5.2", "gpt-5.5", &seen, &presets
    ));
    assert!(should_show_model_migration_prompt(
        "openai",
        "gpt-5.4",
        "gpt-6-sol",
        &seen,
        &presets
    ));
    assert!(!should_show_model_migration_prompt(
        "openai", "gpt-5.4", "gpt-5.4", &seen, &presets
    ));
}

#[test]
fn retired_model_migration_respects_catalog_metadata() {
    for model in ["gpt-5.4-mini", "gpt-5.4", "openai.gpt-5.4"] {
        let mut presets = model_presets_with_test_upgrades();
        let current = presets
            .iter_mut()
            .find(|preset| preset.model == "gpt-5.2")
            .expect("test preset");
        current.id = model.to_string();
        current.model = model.to_string();
        let expected = current.upgrade.clone();
        assert_eq!(
            model_upgrade_for_migration("openai", model, &presets),
            expected
        );

        presets
            .iter_mut()
            .find(|preset| preset.model == model)
            .expect("catalog preset")
            .upgrade = None;
        assert_eq!(model_upgrade_for_migration("openai", model, &presets), None);
    }
}

#[tokio::test]
async fn model_migration_prompt_respects_hide_flag_and_self_target() {
    for (model, previous_target, target, presets) in [
        (
            "gpt-5.4-mini",
            "gpt-5.6-luna",
            "gpt-6-luna",
            all_model_presets(),
        ),
        ("gpt-5.4", "gpt-5.6-terra", "gpt-6-sol", all_model_presets()),
    ] {
        let provider_id = "openai";
        // A previously acknowledged intermediate upgrade must not hide the new target.
        let mut seen = BTreeMap::from([(model.to_string(), previous_target.to_string())]);
        assert!(should_show_model_migration_prompt(
            provider_id,
            model,
            target,
            &seen,
            &presets
        ));
        seen.insert(model.to_string(), target.to_string());
        assert!(!should_show_model_migration_prompt(
            provider_id,
            model,
            target,
            &seen,
            &presets
        ));
        assert!(!should_show_model_migration_prompt(
            provider_id,
            target,
            target,
            &seen,
            &presets
        ));
    }
}

#[tokio::test]
async fn model_migration_prompt_skips_when_target_missing_or_hidden() {
    for (model, target_model, mut available) in [
        ("gpt-5.4-mini", "gpt-6-luna", all_model_presets()),
        ("gpt-5.4", "gpt-6-sol", all_model_presets()),
    ] {
        let provider_id = "openai";
        let target = available
            .iter_mut()
            .find(|preset| preset.model == target_model)
            .expect("target preset present");
        target.show_in_picker = false;
        assert!(!should_show_model_migration_prompt(
            provider_id,
            model,
            target_model,
            &BTreeMap::new(),
            &available,
        ));
        assert!(target_preset_for_upgrade(&available, target_model).is_none());

        available.retain(|preset| preset.model != target_model);
        assert!(!should_show_model_migration_prompt(
            provider_id,
            model,
            target_model,
            &BTreeMap::new(),
            &available,
        ));
        assert!(target_preset_for_upgrade(&available, target_model).is_none());
    }
}

#[tokio::test]
async fn model_migration_prompt_shows_for_hidden_model() {
    let codex_home = tempdir().expect("temp codex home");
    let config = ConfigBuilder::default()
        .codex_home(codex_home.path().to_path_buf())
        .build()
        .await
        .expect("config");

    let mut available_models = model_presets_with_test_upgrades();
    let current = available_models
        .iter_mut()
        .find(|preset| preset.model == "gpt-5.2")
        .expect("gpt-5.2 preset present");
    current.show_in_picker = false;
    let current = current.clone();
    assert!(
        !current.show_in_picker,
        "expected gpt-5.2 to be hidden from picker for this test"
    );

    let upgrade = current.upgrade.as_ref().expect("upgrade configured");
    available_models
        .iter_mut()
        .find(|preset| preset.model == upgrade.id)
        .expect("upgrade target present")
        .show_in_picker = true;
    assert!(
        should_show_model_migration_prompt(
            "openai",
            &current.model,
            &upgrade.id,
            &config.notices.model_migrations,
            &available_models,
        ),
        "expected migration prompt to be eligible for hidden model"
    );

    let target =
        target_preset_for_upgrade(&available_models, &upgrade.id).expect("upgrade target present");
    let target_description = (!target.description.is_empty()).then(|| target.description.clone());
    let can_opt_out = true;
    let copy = migration_copy_for_models(
        &current.model,
        &upgrade.id,
        upgrade.model_link.clone(),
        upgrade.upgrade_copy.clone(),
        upgrade.migration_markdown.clone(),
        target.display_name.clone(),
        target_description,
        can_opt_out,
    );

    assert_snapshot!(
        "model_migration_prompt_shows_for_hidden_model",
        model_migration_copy_to_plain_text(&copy)
    );
}
