//! boa-codex: asks before loading `AGENTS.md` or `.codex` from parent folders.

use codex_protocol::cwd_confinement;
use codex_utils_absolute_path::AbsolutePathBuf;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use crossterm::event::KeyModifiers;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::widgets::WidgetRef;
use ratatui::widgets::Wrap;
use tokio_stream::StreamExt;

use crate::legacy_core::config::Config;
use crate::tui::Tui;
use crate::tui::TuiEvent;

/// Asks about each item found above the cwd and records the approved ones,
/// replacing earlier answers. Returns true if there was anything to ask about,
/// in which case the caller must reload its config.
pub(crate) async fn ask(tui: &mut Tui, config: &Config) -> std::io::Result<bool> {
    let items = config.parent_items_needing_approval();
    // Nothing is approved while the questions are open.
    if !items.is_empty() || cwd_confinement::approved_parent_items().is_some() {
        cwd_confinement::set_approved_parent_items(Vec::new());
    }
    let mut approved = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match ask_one(tui, item, index + 1, items.len()).await? {
            Answer::Yes => approved.push(item.clone()),
            Answer::No => {}
            Answer::NoToAll => break,
        }
    }
    if items.is_empty() {
        return Ok(false);
    }
    cwd_confinement::set_approved_parent_items(approved);
    Ok(true)
}

enum Answer {
    Yes,
    No,
    NoToAll,
}

async fn ask_one(
    tui: &mut Tui,
    item: &AbsolutePathBuf,
    number: usize,
    total: usize,
) -> std::io::Result<Answer> {
    let path = item.as_path();
    let warning = if path.is_dir() {
        "A .codex folder can configure hooks and MCP servers, which run outside the sandbox."
    } else {
        "Its contents are added to the model's instructions."
    };
    let lines = vec![
        Line::from(format!("Found in a parent folder ({number} of {total}):")).bold(),
        Line::from(""),
        Line::from(format!("  {}", path.display())),
        Line::from(""),
        Line::from(warning),
        Line::from(""),
        Line::from("Load it for this session?  y = yes   n / Esc = no   Ctrl+C = no to all"),
    ];
    let prompt = Paragraph::new(lines).wrap(Wrap { trim: false });
    let draw = |tui: &mut Tui| {
        tui.draw(u16::MAX, |frame| {
            (&prompt).render_ref(frame.area(), frame.buffer_mut());
        })
    };
    draw(tui)?;
    // Keys typed before the question appeared must not answer it.
    tui.discard_pending_input_before_interactive_screen()
        .map_err(std::io::Error::other)?;
    let events = tui.event_stream();
    tokio::pin!(events);
    while let Some(event) = events.next().await {
        tui.screen_size_for_event(&event)?;
        match event {
            TuiEvent::Key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
                ..
            }) => match code {
                KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(Answer::NoToAll);
                }
                KeyCode::Char('y' | 'Y') => return Ok(Answer::Yes),
                KeyCode::Char('n' | 'N') | KeyCode::Esc => return Ok(Answer::No),
                _ => {}
            },
            TuiEvent::Key(_) | TuiEvent::Paste(_) | TuiEvent::Mouse(_) => {}
            TuiEvent::Draw
            | TuiEvent::Resume
            | TuiEvent::Resize(_)
            | TuiEvent::FocusGained
            | TuiEvent::FocusLost => draw(tui)?,
        }
    }
    Ok(Answer::NoToAll)
}
