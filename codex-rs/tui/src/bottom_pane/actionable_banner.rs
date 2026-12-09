//! Shared title, description, and CTA content for banners in the TUI bottom pane.
//!
//! Workspace notices use the existing selection list for CTA dispatch.

use super::BottomPane;
use super::SelectionItem;
use super::SelectionViewParams;
use crate::render::renderable::Renderable;
use crate::terminal_palette::best_color;
use crate::terminal_palette::default_fg;
use crate::wrapping::word_wrap_line_with_source;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Widget;

#[derive(Default)]
pub(crate) struct ActionableBanner {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) actions: Vec<SelectionItem>,
    pub(crate) initial_selected_idx: Option<usize>,
    pub(crate) view_id: Option<&'static str>,
}

/// Multiline banner copy uses the same word wrapping for measurement and rendering.
struct BannerContent(Vec<Line<'static>>);

impl BannerContent {
    fn wrapped_lines(&self, width: u16) -> Vec<crate::terminal_hyperlinks::HyperlinkLine> {
        let mut lines = crate::terminal_hyperlinks::annotate_web_urls(self.0.clone())
            .into_iter()
            .flat_map(|source| {
                let wrapped = word_wrap_line_with_source(&source.line, usize::from(width));
                crate::terminal_hyperlinks::remap_source_wrapped_line(&source, wrapped)
            })
            .collect::<Vec<_>>();
        if lines.len() > 8 {
            lines.truncate(7);
            lines.push(crate::terminal_hyperlinks::HyperlinkLine::new(
                "…".dim().into(),
            ));
        }
        lines
    }
}

impl Renderable for BannerContent {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let lines = self.wrapped_lines(area.width);
        // Explicit foreground avoids a terminal's separate bold color washing out the title.
        let foreground = default_fg().map(best_color).unwrap_or(Color::Reset);
        Widget::render(
            crate::terminal_hyperlinks::HyperlinkParagraph::new(
                &lines,
                Style::default().fg(foreground),
            ),
            area,
            buf,
        );
    }

    fn desired_height(&self, width: u16) -> u16 {
        self.wrapped_lines(width).len() as u16
    }
}

impl From<ActionableBanner> for SelectionViewParams {
    fn from(banner: ActionableBanner) -> Self {
        let lines = banner
            .title
            .lines()
            .map(|line| Line::from(line.to_owned().bold()))
            .chain(
                banner
                    .description
                    .lines()
                    .map(|line| Line::from(line.to_owned())),
            )
            .collect();
        Self {
            view_id: banner.view_id,
            header: Box::new(BannerContent(lines)),
            items: banner.actions,
            initial_selected_idx: banner.initial_selected_idx,
            ..Self::picker()
        }
    }
}

impl BottomPane {
    pub(crate) fn show_actionable_banner(&mut self, banner: ActionableBanner) {
        self.show_selection_view(banner.into());
    }
}
