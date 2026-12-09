//! boa-codex: asks once, at startup, whether git may use a git directory that lies
//! outside the launch directory.
//!
//! Started in a subfolder of a repository, or in a linked worktree or submodule, git
//! cannot write the repository's `.git`, so every commit would ask. The answer lasts for
//! the session and is not saved anywhere. `config` and `hooks` in the git directory stay
//! read-only whatever the answer.

use codex_protocol::cwd_confinement;
use codex_protocol::cwd_confinement::OutsideGitDir;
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

/// Asks about each repository found and records the answers as startup grants,
/// replacing earlier ones. Call after the confinement is installed.
pub(crate) async fn ask(tui: &mut Tui, config: &Config) -> std::io::Result<()> {
    // Nothing is granted while the questions are open, and earlier answers do not
    // outlive the session they were given in.
    cwd_confinement::set_startup_grants(Vec::new());
    let found = config.outside_git_dirs_needing_approval();
    let mut grants = Vec::new();
    for outside in &found {
        match ask_one(tui, outside).await? {
            Answer::Yes => grants.extend(outside.grant(/*read_worktree*/ true)),
            Answer::GitDirOnly => grants.extend(outside.grant(/*read_worktree*/ false)),
            Answer::No => {}
            Answer::NoToAll => break,
        }
    }
    cwd_confinement::set_startup_grants(grants);
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    Yes,
    GitDirOnly,
    No,
    NoToAll,
}

/// The question, as plain lines; the first is the heading.
fn question_lines(outside: &OutsideGitDir) -> Vec<String> {
    let git_dirs = outside
        .git_dirs
        .iter()
        .map(|dir| dir.as_path().display().to_string())
        .collect::<Vec<_>>()
        .join(" and ");
    let mut lines = vec![
        "This folder belongs to a git repository whose git directory is outside it:".to_string(),
        String::new(),
    ];
    lines.extend(
        outside
            .git_dirs
            .iter()
            .map(|dir| format!("  {}", dir.as_path().display())),
    );
    lines.extend([
        String::new(),
        "Without it git can read nothing of the repository here, and every commit asks."
            .to_string(),
        "Its `config` and `hooks` stay read-only either way.".to_string(),
        String::new(),
    ]);
    match &outside.worktree_root {
        Some(top) => lines.extend([
            format!(
                "  y = Yes: let git use {git_dirs} and read the rest of the repository at {}",
                top.as_path().display()
            ),
            "  g = Git directory only".to_string(),
            "  n / Esc = No".to_string(),
        ]),
        None => lines.extend([
            format!("  y = Yes: let git use {git_dirs}"),
            "  n / Esc = No".to_string(),
        ]),
    }
    lines.extend([String::new(), "For this session only.".to_string()]);
    lines
}

/// What a key answers, if anything. `g` only counts when there is a repository above
/// the launch directory to leave out.
fn answer_for(code: KeyCode, modifiers: KeyModifiers, outside: &OutsideGitDir) -> Option<Answer> {
    match code {
        KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => Some(Answer::NoToAll),
        KeyCode::Char('y' | 'Y') => Some(Answer::Yes),
        KeyCode::Char('g' | 'G') if outside.worktree_root.is_some() => Some(Answer::GitDirOnly),
        KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(Answer::No),
        _ => None,
    }
}

async fn ask_one(tui: &mut Tui, outside: &OutsideGitDir) -> std::io::Result<Answer> {
    let mut lines: Vec<Line<'static>> = question_lines(outside)
        .into_iter()
        .map(Line::from)
        .collect();
    if let Some(heading) = lines.first_mut() {
        *heading = heading.clone().bold();
    }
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
            }) => {
                if let Some(answer) = answer_for(code, modifiers, outside) {
                    return Ok(answer);
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use pretty_assertions::assert_eq;

    fn abs(path: &str) -> AbsolutePathBuf {
        AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
    }

    fn subfolder_of_a_repository() -> OutsideGitDir {
        OutsideGitDir {
            git_dirs: vec![abs("/Users/x/src/OSDU/.git")],
            worktree_root: Some(abs("/Users/x/src/OSDU")),
        }
    }

    #[test]
    fn question_names_the_paths_and_offers_three_choices() {
        let lines = question_lines(&subfolder_of_a_repository());

        assert!(lines.contains(&"  /Users/x/src/OSDU/.git".to_string()));
        assert!(lines.contains(
            &"  y = Yes: let git use /Users/x/src/OSDU/.git and read the rest of the repository at /Users/x/src/OSDU"
                .to_string()
        ));
        assert!(lines.contains(&"  g = Git directory only".to_string()));
        assert!(lines.contains(&"  n / Esc = No".to_string()));
    }

    #[test]
    fn worktree_started_at_its_top_has_no_repository_to_read() {
        let outside = OutsideGitDir {
            git_dirs: vec![abs("/Users/x/src/main/.git")],
            worktree_root: None,
        };

        let lines = question_lines(&outside);

        assert!(lines.contains(&"  y = Yes: let git use /Users/x/src/main/.git".to_string()));
        assert!(!lines.iter().any(|line| line.contains("Git directory only")));
        assert_eq!(
            answer_for(KeyCode::Char('g'), KeyModifiers::NONE, &outside),
            None
        );
    }

    #[test]
    fn keys_map_to_answers() {
        let outside = subfolder_of_a_repository();
        let answer = |code| answer_for(code, KeyModifiers::NONE, &outside);

        assert_eq!(answer(KeyCode::Char('y')), Some(Answer::Yes));
        assert_eq!(answer(KeyCode::Char('g')), Some(Answer::GitDirOnly));
        assert_eq!(answer(KeyCode::Char('n')), Some(Answer::No));
        assert_eq!(answer(KeyCode::Esc), Some(Answer::No));
        assert_eq!(answer(KeyCode::Enter), None);
        assert_eq!(
            answer_for(KeyCode::Char('c'), KeyModifiers::CONTROL, &outside),
            Some(Answer::NoToAll)
        );
    }
}
