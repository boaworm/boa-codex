//! boa-codex (classifier): the one line shown before an approval request,
//! `classifier: [YES] clean, no outbound data, no large requests`.
//!
//! The line comes from Codex, not from the model, so it is painted in a style the command
//! block never uses: a dim label, the verdict in its level's colour, and the reasons in the
//! normal text colour. It is always exactly one row tall and is cut at the end in a narrow
//! terminal, never inside the verdict — `[NO]` is the part that has to stay readable, and
//! the word in the brackets is what makes the line read without colour at all.

use codex_protocol::approvals::RiskAssessment;
use codex_protocol::approvals::RiskLevel;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation as _;

use crate::line_truncation::span_width;
use crate::render::renderable::Renderable;
use crate::render::untrusted::escape_untrusted;
use crate::width::display_width;

/// Marks the place where the reasons were cut off.
const CUT: &str = "...";
/// Says the line is the classifier's verdict and not part of the command.
const LABEL: &str = "classifier: ";
/// How many reasons the line says. The classifier is asked for at most three, worst first;
/// the line keeps that promise to the reader whatever a sender puts on the wire.
const MAX_REASONS: usize = 3;

/// The colour of the bracketed verdict, from the colours the overlay already uses for its
/// answers. `[YES]` is plain green while the "Yes" answer is bold green, so a safe command
/// cannot be mistaken for an approval that has already been given; `[NO]` is bold red and
/// stands out. ANSI 16 has no orange, so `[CAREFUL]` uses the bright red between them.
pub(crate) fn verdict_style(level: RiskLevel) -> Style {
    match level {
        RiskLevel::Green => Style::default().fg(Color::Green),
        RiskLevel::Yellow => Style::default().fg(Color::Yellow),
        RiskLevel::Orange => Style::default().fg(Color::LightRed),
        RiskLevel::Red => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
    }
}

/// The classifier line for `risk` in a terminal `width` columns wide, or `None` when there is
/// no assessment (older servers), in which case nothing is shown.
/// Never wider than `width` and never wrapped: what does not fit is cut from the end of the
/// reasons.
pub(crate) fn classifier_line(risk: Option<&RiskAssessment>, width: u16) -> Option<Line<'static>> {
    let risk = risk?;
    let width = usize::from(width);
    let label = Span::styled(LABEL, Style::default().add_modifier(Modifier::DIM));
    let verdict = Span::styled(
        format!("[{}]", risk.level.verdict()),
        verdict_style(risk.level),
    );
    // The reasons name what decided the level and may quote a URL or a path out of the
    // command, so they get the same escaping the prompt uses for the command itself. They are
    // also flattened: one line is the whole contract of this module.
    let reasons = risk
        .reasons
        .iter()
        .map(|reason| {
            escape_untrusted(&reason.split_whitespace().collect::<Vec<_>>().join(" ")).into_owned()
        })
        .filter(|reason| !reason.is_empty())
        .take(MAX_REASONS)
        .collect::<Vec<_>>()
        .join(", ");

    // When there is no room for both, the label is what goes missing, never the verdict.
    let label_width = span_width(&label);
    let verdict_width = span_width(&verdict);
    let mut spans = Vec::with_capacity(3);
    let head_width = if label_width + verdict_width <= width {
        spans.push(label);
        label_width + verdict_width
    } else {
        verdict_width
    };
    spans.push(verdict);

    if !reasons.is_empty() {
        if head_width + 1 + display_width(&reasons) <= width {
            spans.push(Span::from(format!(" {reasons}")));
        } else if head_width + 1 + CUT.len() < width {
            let room = width - head_width - 1 - CUT.len();
            spans.push(Span::from(format!(
                " {}{CUT}",
                cut_to_width(&reasons, room)
            )));
        }
    }
    Some(Line::from(spans))
}

/// `text` shortened to at most `max_width` columns, on grapheme boundaries so a composed
/// letter or an emoji is never cut in half.
fn cut_to_width(text: &str, max_width: usize) -> String {
    let mut cut = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        let width = display_width(grapheme);
        if used + width > max_width {
            break;
        }
        cut.push_str(grapheme);
        used += width;
    }
    cut.trim_end().to_string()
}

/// The classifier line as a child of the prompt header: one row tall, and cut to whatever
/// width it is given, so it can neither wrap nor push the answers off the screen.
pub(crate) struct ClassifierLine {
    risk: RiskAssessment,
}

impl ClassifierLine {
    pub(crate) fn new(risk: &RiskAssessment) -> Self {
        Self { risk: risk.clone() }
    }
}

impl Renderable for ClassifierLine {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        if let Some(line) = classifier_line(Some(&self.risk), area.width) {
            line.render(area, buf);
        }
    }

    fn desired_height(&self, _width: u16) -> u16 {
        1
    }
}

#[cfg(test)]
#[path = "classifier_line_tests.rs"]
mod tests;
