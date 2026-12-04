//! Local patch: startup picker for local model endpoints (vLLM).
//!
//! Every configured endpoint is probed with `GET <base_url>/models` before the session
//! starts (see `codex_utils_oss`). The picker lists one row per served model, shows
//! endpoints that are down (they cannot be selected), and returns the chosen provider
//! and model. `r` probes again; Esc / Ctrl+C exits.

use std::io;

use crate::bottom_pane::picker_option_list;
use crate::bottom_pane::render_menu_surface;
use crate::key_hint;
use crate::render::Insets;
use crate::render::renderable::FlexRenderable;
use crate::render::renderable::Renderable;
use crate::render::renderable::RenderableExt as _;
use crate::render::renderable::RenderableItem;
use codex_utils_oss::EndpointProbe;
use codex_utils_oss::EndpointStatus;
use codex_utils_oss::LocalModelSelection;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use crossterm::event::{self};
use crossterm::terminal::disable_raw_mode;
use crossterm::terminal::enable_raw_mode;
use ratatui::Terminal;
use ratatui::TerminalOptions;
use ratatui::Viewport;
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::*;
use ratatui::style::Color;
use ratatui::text::Line;
use ratatui::widgets::Clear;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Widget;
use ratatui::widgets::WidgetRef;
use ratatui::widgets::Wrap;

/// What the user decided in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickerOutcome {
    Selected(LocalModelSelection),
    Reprobe,
    Cancelled,
}

struct Row {
    label: Line<'static>,
    description: String,
    selection: Option<LocalModelSelection>,
}

pub(crate) struct LocalEndpointPicker {
    rows: Vec<Row>,
    /// Index into `rows`; always a selectable row when one exists.
    selected: usize,
    outcome: Option<PickerOutcome>,
}

fn format_context(tokens: i64) -> String {
    if tokens >= 1_000_000 && tokens % 1_000_000 == 0 {
        format!("{}M ctx", tokens / 1_000_000)
    } else if tokens >= 1024 {
        format!("{}k ctx", tokens / 1024)
    } else {
        format!("{tokens} ctx")
    }
}

impl LocalEndpointPicker {
    pub(crate) fn new(probes: &[EndpointProbe]) -> Self {
        let mut rows = Vec::new();
        for probe in probes {
            let target = &probe.target;
            match &probe.status {
                EndpointStatus::Up(models) if !models.is_empty() => {
                    for model in models {
                        let mut label = Line::from(vec![
                            target.name.clone().bold(),
                            " · ".dim(),
                            model.id.clone().into(),
                        ]);
                        if let Some(tokens) = model.context_window {
                            label.spans.push(" · ".dim());
                            label.spans.push(format_context(tokens).dim());
                        }
                        label.spans.push(" · ".dim());
                        label.spans.push("● up".fg(Color::Green));
                        rows.push(Row {
                            label,
                            description: target.base_url.clone(),
                            selection: Some(LocalModelSelection {
                                provider_id: target.provider_id.clone(),
                                model: model.id.clone(),
                                context_window: model.context_window,
                            }),
                        });
                    }
                }
                EndpointStatus::Up(_) => rows.push(Row {
                    label: Line::from(vec![
                        target.name.clone().dim(),
                        " · ".dim(),
                        "up, but serves no models".fg(Color::Yellow),
                    ]),
                    description: target.base_url.clone(),
                    selection: None,
                }),
                EndpointStatus::Down(reason) => rows.push(Row {
                    label: Line::from(vec![
                        target.name.clone().dim(),
                        " · ".dim(),
                        format!("○ down ({reason})").fg(Color::Red),
                    ]),
                    description: target.base_url.clone(),
                    selection: None,
                }),
            }
        }
        let selected = rows
            .iter()
            .position(|row| row.selection.is_some())
            .unwrap_or(0);
        Self {
            rows,
            selected,
            outcome: None,
        }
    }

    fn has_selectable(&self) -> bool {
        self.rows.iter().any(|row| row.selection.is_some())
    }

    fn move_by(&mut self, forward: bool) {
        if !self.has_selectable() {
            return;
        }
        let len = self.rows.len();
        let mut index = self.selected;
        loop {
            index = if forward {
                (index + 1) % len
            } else {
                (index + len - 1) % len
            };
            if self.rows[index].selection.is_some() {
                self.selected = index;
                return;
            }
        }
    }

    /// Consume a key press; returns the outcome once the user has decided.
    pub(crate) fn handle_key_event(&mut self, key: KeyEvent) -> Option<PickerOutcome> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.outcome = Some(PickerOutcome::Cancelled);
            }
            KeyCode::Esc | KeyCode::Char('q') => self.outcome = Some(PickerOutcome::Cancelled),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(/*forward*/ false),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.move_by(/*forward*/ true),
            KeyCode::Char('r') | KeyCode::Char('R') => self.outcome = Some(PickerOutcome::Reprobe),
            KeyCode::Enter => {
                if let Some(selection) = self
                    .rows
                    .get(self.selected)
                    .and_then(|row| row.selection.clone())
                {
                    self.outcome = Some(PickerOutcome::Selected(selection));
                }
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let wanted = usize::from(digit as u8 - b'1');
                if let Some(selection) = self
                    .rows
                    .iter()
                    .filter_map(|row| row.selection.clone())
                    .nth(wanted)
                {
                    self.outcome = Some(PickerOutcome::Selected(selection));
                }
            }
            _ => {}
        }
        self.outcome.clone()
    }
}

impl WidgetRef for &LocalEndpointPicker {
    fn render_ref(&self, area: Rect, buf: &mut Buffer) {
        Clear.render(area, buf);
        let mut column = FlexRenderable::new();
        column.push(/*flex*/ 1, RenderableItem::Borrowed(&""));
        column.push(
            /*flex*/ 0,
            Paragraph::new("Select a model endpoint".bold())
                .wrap(Wrap { trim: false })
                .inset(Insets::vh(/*v*/ 0, /*h*/ 2)),
        );
        let subtitle = if self.has_selectable() {
            "Local inference servers probed at startup. The model is discovered automatically."
        } else {
            "No endpoint is serving a model right now. Press r to probe again."
        };
        column.push(
            /*flex*/ 1,
            Paragraph::new(subtitle.dim())
                .wrap(Wrap { trim: false })
                .inset(Insets::vh(/*v*/ 0, /*h*/ 2)),
        );
        let labels: Vec<Line<'static>> = self.rows.iter().map(|row| row.label.clone()).collect();
        column.push(/*flex*/ 0, picker_option_list(labels, self.selected));
        if let Some(row) = self.rows.get(self.selected) {
            column.push(
                /*flex*/ 1,
                Paragraph::new(row.description.clone().dim())
                    .wrap(Wrap { trim: false })
                    .inset(Insets::vh(/*v*/ 0, /*h*/ 2)),
            );
        }
        column.push(/*flex*/ 1, RenderableItem::Borrowed(&""));
        column.push(
            /*flex*/ 0,
            Paragraph::new(Line::from(vec![
                "↑/↓".bold(),
                " choose · ".dim(),
                key_hint::plain(KeyCode::Enter).into(),
                " select · ".dim(),
                "r".bold(),
                " probe again · ".dim(),
                key_hint::plain(KeyCode::Esc).into(),
                " exit".dim(),
            ]))
            .wrap(Wrap { trim: false })
            .inset(Insets::vh(/*v*/ 0, /*h*/ 2)),
        );
        column.push(/*flex*/ 1, RenderableItem::Borrowed(&""));
        let panel = Rect {
            height: column.desired_height(area.width).min(area.height),
            ..area
        };
        render_menu_surface(panel, buf);
        column.render(panel, buf);
    }
}

/// Show the picker until the user selects a model, asks to probe again, or exits.
///
/// Renders in the normal terminal (never the alternate screen): it scrolls up enough
/// blank lines to make room at the bottom, draws there, and clears those lines
/// afterwards. It does not query the cursor position, so terminals that do not answer
/// cursor-position reports still work.
pub(crate) async fn select_local_endpoint(probes: &[EndpointProbe]) -> io::Result<PickerOutcome> {
    use std::io::Write as _;

    let mut widget = LocalEndpointPicker::new(probes);

    // Title, subtitle, rows, description, key hints and spacing.
    let wanted = u16::try_from(widget.rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(10);
    let (cols, rows) = crossterm::terminal::size()?;
    let height = wanted.min(rows.max(1));
    let area = Rect::new(0, rows.saturating_sub(height), cols, height);
    let mut stdout = io::stdout();
    stdout.write_all("\n".repeat(usize::from(height)).as_bytes())?;
    stdout.flush()?;

    enable_raw_mode()?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(area),
        },
    )?;

    let result = (|| {
        terminal.draw(|f| {
            (&widget).render_ref(f.area(), f.buffer_mut());
        })?;
        crate::tui::discard_pending_terminal_input()?;

        loop {
            if let Event::Key(key_event) = event::read()?
                && let Some(outcome) = widget.handle_key_event(key_event)
            {
                break Ok(outcome);
            }
            terminal.draw(|f| {
                (&widget).render_ref(f.area(), f.buffer_mut());
            })?;
        }
    })();

    // Remove the picker's lines so the session starts on a clean area.
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::cursor::MoveTo(0, area.y),
        crossterm::terminal::Clear(crossterm::terminal::ClearType::FromCursorDown),
        crossterm::cursor::Show
    )?;
    disable_raw_mode()?;

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_utils_oss::LocalEndpointTarget;
    use codex_utils_oss::ServedModel;
    use pretty_assertions::assert_eq;

    fn probe(id: &str, status: EndpointStatus) -> EndpointProbe {
        EndpointProbe {
            target: LocalEndpointTarget {
                provider_id: id.to_string(),
                name: id.to_string(),
                base_url: format!("http://{id}/v1"),
                bearer_token: None,
            },
            status,
        }
    }

    fn up(model: &str) -> EndpointStatus {
        EndpointStatus::Up(vec![ServedModel {
            id: model.to_string(),
            context_window: Some(262144),
        }])
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn initial_selection_skips_down_endpoints() {
        let mut picker = LocalEndpointPicker::new(&[
            probe("spark", EndpointStatus::Down("connection refused".to_string())),
            probe("gh200-1", up("qwen")),
        ]);
        assert_eq!(
            picker.handle_key_event(press(KeyCode::Enter)),
            Some(PickerOutcome::Selected(LocalModelSelection {
                provider_id: "gh200-1".to_string(),
                model: "qwen".to_string(),
                context_window: Some(262144),
            }))
        );
    }

    #[test]
    fn navigation_skips_unselectable_rows() {
        let mut picker = LocalEndpointPicker::new(&[
            probe("a", up("m1")),
            probe("down", EndpointStatus::Down("timed out".to_string())),
            probe("b", up("m2")),
        ]);
        picker.handle_key_event(press(KeyCode::Down));
        assert_eq!(
            picker.handle_key_event(press(KeyCode::Enter)),
            Some(PickerOutcome::Selected(LocalModelSelection {
                provider_id: "b".to_string(),
                model: "m2".to_string(),
                context_window: Some(262144),
            }))
        );
    }

    #[test]
    fn enter_does_nothing_when_everything_is_down() {
        let mut picker = LocalEndpointPicker::new(&[probe(
            "spark",
            EndpointStatus::Down("connection refused".to_string()),
        )]);
        assert_eq!(picker.handle_key_event(press(KeyCode::Enter)), None);
        assert_eq!(
            picker.handle_key_event(press(KeyCode::Char('r'))),
            Some(PickerOutcome::Reprobe)
        );
    }

    #[test]
    fn context_formatting() {
        assert_eq!(format_context(262144), "256k ctx");
        assert_eq!(format_context(1_000_000), "1M ctx");
        assert_eq!(format_context(512), "512 ctx");
    }
}
