//! Request-level coverage for command-center session defaults and worktree creation.

use super::*;
use crate::tui::test_support::make_test_tui;
use pretty_assertions::assert_eq;

fn trust_launch_folder(app: &mut App) {
    for cwd in [
        app.config.cwd.to_path_buf(),
        app.chat_widget.config_ref().cwd.to_path_buf(),
    ] {
        crate::legacy_core::config::set_project_trust_level(
            &app.config.codex_home,
            cwd.as_path(),
            codex_protocol::config_types::TrustLevel::Trusted,
        )
        .expect("persist trusted fixture folder");
    }
    let projects = serde_json::json!({
        app.config.cwd.display().to_string(): {"trust_level": "trusted"},
        app.chat_widget.config_ref().cwd.display().to_string(): {"trust_level": "trusted"},
    });
    app.cli_kv_overrides.push((
        "projects".into(),
        TomlValue::try_from(projects).expect("trust fixture"),
    ));
    app.config.active_project.trust_level = Some(codex_protocol::config_types::TrustLevel::Trusted);
}

#[tokio::test]
async fn command_center_new_keeps_startup_draft_visible_through_handoff() -> Result<()> {
    use crate::custom_terminal::test_support::last_rendered_buffer;

    let mut snapshots = Vec::new();
    for owned in [false, true] {
        let (mut app, mut events, _) = make_test_app_with_channels().await;
        trust_launch_folder(&mut app);
        app.cli_kv_overrides
            .push(("tui.animations".into(), TomlValue::Boolean(false)));
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = make_test_tui()?;
        tui.pause_events();
        tui.set_owned_screen(owned)?;
        app.agents_overview.rendered_full_screen = true;
        app.agents_overview.new_session_draft = Some(Box::new(
            crate::startup_draft::tests::startup_test_pump_with_input("draft during startup"),
        ));

        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        let frame = last_rendered_buffer(&tui.terminal).clone();
        let screen_text: String = frame
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(screen_text.contains("draft during startup"));
        assert!(!screen_text.contains("Loading task"));
        assert_eq!(
            app.chat_widget.composer_text_with_pending(),
            "draft during startup"
        );

        while let Ok(event) = events.try_recv() {
            Box::pin(app.handle_event(&mut tui, &mut server, event)).await?;
            assert_eq!(last_rendered_buffer(&tui.terminal), &frame);
        }

        let size = tui.terminal.last_known_screen_size;
        app.render_chat_widget_frame(&mut tui, size)?;
        let final_frame = last_rendered_buffer(&tui.terminal);
        let footer = |buffer: &ratatui::buffer::Buffer| {
            buffer
                .content
                .chunks(usize::from(buffer.area.width))
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|row| {
                    row.iter()
                        .map(ratatui::buffer::Cell::symbol)
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        snapshots.push(format!(
            "owned={owned}\nstartup:\n{}\nattached:\n{}",
            footer(&frame),
            footer(final_frame)
        ));
        tui.set_owned_screen(/*owned*/ false)?;
        server.shutdown().await?;
    }
    insta::assert_snapshot!(
        "command_center_new_draft_handoff",
        crate::chatwidget::tests::helpers::normalize_snapshot_paths(snapshots.join("\n\n"))
    );
    Ok(())
}

#[tokio::test]
async fn review_regression_agents_overview_creation_is_fresh_but_returning_is_not() -> Result<()> {
    let render = |chat: &ChatWidget| {
        crate::terminal_palette::with_test_default_colors(
            crate::terminal_probe::DefaultColors {
                fg: (230, 216, 255),
                bg: (36, 27, 53),
            },
            || render_bottom_popup(chat, /*width*/ 80),
        )
    };
    let has_stars = |text: &str| text.chars().any(|ch| "⠁⠂⠄⠈⠐⠠⡀⢀".contains(ch));
    for model in ["gpt-6-astra", "gpt-5.5"] {
        let (mut app, _events, _ops) = make_test_app_with_channels().await;
        trust_launch_folder(&mut app);
        app.cli_kv_overrides.extend([
            ("tui.animations".into(), TomlValue::Boolean(true)),
            ("tui.effects.starfield".into(), TomlValue::Boolean(true)),
        ]);
        app.harness_overrides.model = Some(model.into());
        let mut server = start_config_write_test_app_server(&app).await?;
        let mut tui = make_test_tui()?;
        tui.pause_events();
        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        let original = app.chat_widget.thread_id().expect("new dashboard task");
        assert_eq!(app.chat_widget.current_model(), model);
        let created = render(&app.chat_widget);
        assert_eq!(has_stars(&created), model == "gpt-6-astra", "{model}");
        if model != "gpt-6-astra" {
            app.chat_widget.set_model("gpt-6-astra");
            app.chat_widget
                .on_sparkle_model_selected_from_picker("gpt-6-astra");
            assert!(has_stars(&render(&app.chat_widget)));
        }
        app.harness_overrides.model = Some("gpt-6-astra".into());
        app.new_agents_overview_session(&mut tui, &mut server, /*cwd*/ None)
            .await?;
        assert_ne!(app.chat_widget.thread_id(), Some(original));
        app.select_agents_overview_thread(&mut tui, &mut server, original)
            .await?;
        assert_eq!(app.chat_widget.thread_id(), Some(original));
        let returned = render(&app.chat_widget);
        assert!(!has_stars(&returned));
        app.chat_widget
            .on_sparkle_model_selected_from_picker("gpt-6-astra");
        assert!(!has_stars(&render(&app.chat_widget)));
        if model == "gpt-6-astra" {
            let before_footer = |output: &str| {
                output
                    .lines()
                    .take_while(|line| !line.contains("GPT-6-Astra"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            insta::assert_snapshot!(format!(
                "created from the dashboard:\n{}\nreturned to the existing task:\n{}",
                before_footer(&created),
                before_footer(&returned)
            ));
        }
        server.shutdown().await?;
    }
    Ok(())
}

