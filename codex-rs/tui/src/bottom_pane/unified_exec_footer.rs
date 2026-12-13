//! Renders and formats unified-exec background session summary text.
//!
//! This module provides one canonical summary string so the bottom pane can
//! either render a dedicated footer row or reuse the same text inline in the
//! status row without duplicating copy/grammar logic. The status line uses the
//! short form, so every surface that reports running background terminals
//! counts and phrases the same way from one place.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::live_wrap::take_prefix_by_width;
use crate::render::renderable::Renderable;

/// Tracks active unified-exec processes and renders a compact summary.
pub(crate) struct UnifiedExecFooter {
    processes: Vec<String>,
}

impl UnifiedExecFooter {
    pub(crate) fn new() -> Self {
        Self {
            processes: Vec::new(),
        }
    }

    pub(crate) fn set_processes(&mut self, processes: Vec<String>) -> bool {
        if self.processes == processes {
            return false;
        }
        self.processes = processes;
        true
    }

    /// Number of running background terminals this footer reports.
    pub(crate) fn count(&self) -> usize {
        self.processes.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }

    /// Returns the unindented summary text used by both footer and status-row rendering.
    ///
    /// The returned string intentionally omits leading spaces and separators so
    /// callers can choose layout-specific framing (inline separator vs. row
    /// indentation). Returning `None` means there is nothing to surface.
    pub(crate) fn summary_text(&self) -> Option<String> {
        background_terminal_summary(self.count())
    }

    fn render_lines(&self, width: u16) -> Vec<Line<'static>> {
        if width < 4 {
            return Vec::new();
        }
        let Some(summary) = self.summary_text() else {
            return Vec::new();
        };
        let message = format!("  {summary}");
        let (truncated, _, _) = take_prefix_by_width(&message, width as usize);
        vec![Line::from(truncated.dim())]
    }
}

impl Renderable for UnifiedExecFooter {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }

        Paragraph::new(self.render_lines(area.width)).render(area, buf);
    }

    fn desired_height(&self, width: u16) -> u16 {
        self.render_lines(width).len() as u16
    }
}

/// `N background terminal(s)` for `count` running sessions, or `None` when none run.
///
/// This is the single source of truth for the count and its grammar: the footer row,
/// the status row's inline message and the status line all start here, so they can
/// never disagree about how many background terminals are running.
pub(crate) fn background_terminals_noun(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 background terminal".to_string()),
        count => Some(format!("{count} background terminals")),
    }
}

/// Full summary with the controls spelled out, used by the footer and status rows.
pub(crate) fn background_terminal_summary(count: usize) -> Option<String> {
    Some(format!(
        "{} running · /ps to view · /stop to close",
        background_terminals_noun(count)?
    ))
}

/// Compact form for one status-line segment, which shares its row with other items.
pub(crate) fn background_terminal_status_line(count: usize) -> Option<String> {
    Some(format!("{} · /ps", background_terminals_noun(count)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use insta::assert_snapshot;
    use pretty_assertions::assert_eq;

    #[test]
    fn count_and_grammar_come_from_one_place() {
        assert_eq!(background_terminals_noun(0), None);
        assert_eq!(
            background_terminals_noun(1).as_deref(),
            Some("1 background terminal")
        );
        assert_eq!(
            background_terminals_noun(3).as_deref(),
            Some("3 background terminals")
        );
        assert_eq!(
            background_terminal_status_line(1).as_deref(),
            Some("1 background terminal · /ps")
        );
        assert_eq!(background_terminal_status_line(0), None);
        assert_eq!(
            background_terminal_status_line(3).as_deref(),
            Some("3 background terminals · /ps")
        );
        assert_eq!(
            background_terminal_summary(3).as_deref(),
            Some("3 background terminals running · /ps to view · /stop to close")
        );
        assert_eq!(background_terminal_summary(0), None);
    }

    #[test]
    fn footer_text_is_the_shared_summary_for_its_count() {
        let mut footer = UnifiedExecFooter::new();
        assert_eq!(footer.count(), 0);
        assert_eq!(footer.summary_text(), None);

        footer.set_processes(vec!["make".to_string(), "sleep 5".to_string()]);
        assert_eq!(footer.count(), 2);
        assert_eq!(
            footer.summary_text(),
            background_terminal_summary(footer.count())
        );
    }

    #[test]
    fn desired_height_empty() {
        let footer = UnifiedExecFooter::new();
        assert_eq!(footer.desired_height(/*width*/ 40), 0);
    }

    #[test]
    fn render_more_sessions() {
        let mut footer = UnifiedExecFooter::new();
        footer.set_processes(vec!["rg \"foo\" src".to_string()]);
        let width = 50;
        let height = footer.desired_height(width);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        footer.render(Rect::new(0, 0, width, height), &mut buf);
        assert_snapshot!("render_more_sessions", format!("{buf:?}"));
    }

    #[test]
    fn render_many_sessions() {
        let mut footer = UnifiedExecFooter::new();
        footer.set_processes((0..123).map(|idx| format!("cmd {idx}")).collect());
        let width = 50;
        let height = footer.desired_height(width);
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        footer.render(Rect::new(0, 0, width, height), &mut buf);
        assert_snapshot!("render_many_sessions", format!("{buf:?}"));
    }
}
