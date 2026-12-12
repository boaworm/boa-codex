//! boa-codex (classifier): the one line shown before an approval request,
//! `classifier: [YES] clean, no outbound data, no large requests`.
//!
//! Stub until classifier task 04, which renders the verdict in its level's colour, cuts the
//! reasons (never the verdict) to the width, and wires it into the approval overlay.

use codex_protocol::approvals::RiskAssessment;
use ratatui::text::Line;

/// The classifier line for `risk` in a terminal `width` columns wide, or `None` when there is
/// no assessment (older servers), in which case nothing is shown.
#[allow(dead_code)]
pub(crate) fn classifier_line(risk: Option<&RiskAssessment>, _width: u16) -> Option<Line<'static>> {
    risk.map(|risk| Line::from(risk.classifier_line()))
}
