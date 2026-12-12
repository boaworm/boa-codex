use super::hide_web_link_destination;
use crate::markdown_render::MarkdownStyles;
use crate::markdown_render::render_markdown_lines_with_width_cwd_and_hidden_link_destinations;
use crate::markdown_render::render_streaming_markdown_lines_with_width_and_cwd;
use crate::style::accent_color;
use crate::terminal_hyperlinks::HyperlinkLine;
use crate::terminal_hyperlinks::TerminalHyperlink;
use crate::terminal_hyperlinks::visible_lines;
use crate::terminal_hyperlinks::web_destination;
use insta::assert_debug_snapshot;
use pretty_assertions::assert_eq;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::text::Text;
use std::collections::BTreeSet;

#[test]
fn bare_urls_are_styled_without_coloring_surrounding_prose() {
    let text = Text::from(visible_lines(render(
        "界 (https://example.com/a); https://example.com/b! **https://example.com/c**",
        /*width*/ 100,
    )));
    assert_eq!(
        text,
        Text::from(Line::from(vec![
            "界 (".into(),
            Span::styled("https://example.com/a", MarkdownStyles::default().link),
            "); ".into(),
            Span::styled("https://example.com/b", MarkdownStyles::default().link),
            "! ".into(),
            Span::styled("https://example.com/c", MarkdownStyles::default().link).bold(),
        ])),
    );
    assert_debug_snapshot!(text);
}

#[test]
fn bare_url_styling_preserves_tabs_and_unicode() {
    let line = super::style_bare_web_urls(
        "界\t(https://example.com).".bold(),
        Style::new().fg(accent_color()).underlined(),
    );
    assert_eq!(
        line.line,
        Line::from(vec![
            "界\t(".bold(),
            "https://example.com".bold().fg(accent_color()).underlined(),
            ").".bold(),
        ]),
    );
}

#[test]
fn bare_urls_keep_link_style_when_wrapped_in_tables() {
    let text = Text::from(visible_lines(render(
        "| Resource |\n| --- |\n| https://example.com/docs |",
        /*width*/ 20,
    )));
    assert_debug_snapshot!(text);
}

/// The presentation with the destination hidden is kept for reader local links, whose
/// target the reader sees another way; the tests below use it as a comparison.
fn render_hidden(markdown: &str, width: usize) -> Vec<HyperlinkLine> {
    render_markdown_lines_with_width_cwd_and_hidden_link_destinations(
        markdown,
        Some(width),
        /*cwd*/ None,
        &|destination| web_destination(destination).is_some(),
    )
}

fn render(markdown: &str, width: usize) -> Vec<HyperlinkLine> {
    render_markdown_lines_with_width_cwd_and_hidden_link_destinations(
        markdown,
        Some(width),
        /*cwd*/ None,
        &hide_web_link_destination,
    )
}

// boa-codex: what a link points at is part of what the user agrees to. OSC 8 shows the
// label alone on most terminals, so the address has to be in the text.
#[test]
fn a_web_link_is_never_shown_without_its_destination() {
    for destination in [
        "https://example.com",
        "http://example.com/a",
        "mailto:a@example.com",
        "./src/main.rs",
        "file:///tmp/x",
    ] {
        assert!(!hide_web_link_destination(destination), "{destination}");
    }
    for (markdown, shown) in [
        (
            "[label](https://example.com)",
            "label (https://example.com)",
        ),
        (
            "[`label`](https://example.com)",
            "label (https://example.com)",
        ),
        (
            "[**label**](https://example.com)",
            "label (https://example.com)",
        ),
    ] {
        let lines = render(markdown, /*width*/ 80);
        let text = lines
            .iter()
            .map(|line| line.line.to_string())
            .collect::<Vec<_>>()
            .join("");
        assert_eq!(text, shown, "{markdown}");
        // The label and the destination in the text both carry the same target.
        assert_eq!(
            lines
                .iter()
                .flat_map(|line| &line.hyperlinks)
                .map(|link| link.destination.as_str())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["https://example.com"]),
            "{markdown}",
        );
    }
}

#[test]
fn a_label_only_link_keeps_its_target_as_the_link() {
    for (markdown, label) in [
        (
            "[label](https://example.com)",
            Span::styled("label", MarkdownStyles::default().link),
        ),
        (
            "[`label`](https://example.com)",
            Span::styled("label", MarkdownStyles::default().link),
        ),
        (
            "[**label**](https://example.com)",
            Span::styled("label", MarkdownStyles::default().link).bold(),
        ),
        (
            "[*label*](https://example.com)",
            Span::styled("label", MarkdownStyles::default().link).italic(),
        ),
        (
            "[<b>](https://example.com)",
            Span::styled("<b>", MarkdownStyles::default().link),
        ),
        (
            "[https://example.com](https://example.com)",
            Span::styled("https://example.com", MarkdownStyles::default().link),
        ),
    ] {
        let label_width = label.width();
        assert_eq!(
            render_hidden(markdown, /*width*/ 80),
            vec![HyperlinkLine {
                source: None,
                line: Line::from(label),
                hyperlinks: vec![TerminalHyperlink::web(
                    0..label_width,
                    "https://example.com".into(),
                )],
            }],
            "{markdown}"
        );
    }
}

#[test]
fn label_only_policy_keeps_non_web_links_and_literal_urls_unchanged() {
    let markdown = "[file](./src/main.rs) [mail](mailto:a@example.com)\n\nhttps://example.com\n\n`https://example.com/code`";
    assert_eq!(
        render_hidden(markdown, /*width*/ 80),
        render(markdown, /*width*/ 80),
    );
}

#[test]
fn empty_web_link_labels_keep_a_visible_destination() {
    for markdown in [
        "[](https://example.com)",
        "[ ](https://example.com)",
        "[\u{200d}](https://example.com)",
    ] {
        assert_eq!(
            render_hidden(markdown, /*width*/ 80),
            render(markdown, /*width*/ 80),
        );
    }
}

#[test]
fn empty_reader_local_links_keep_a_visible_destination() {
    for markdown in [
        "[](empty.md)",
        "[](./empty.md)",
        "[](src/empty.md#L42)",
        "[ ](./empty.md)",
        "[\u{200d}](./empty.md)",
    ] {
        let lines = render_markdown_lines_with_width_cwd_and_hidden_link_destinations(
            markdown,
            Some(80),
            /*cwd*/ None,
            &crate::markdown_render::hide_reader_link_destination,
        );
        assert!(
            lines
                .iter()
                .any(|line| line.line.to_string().contains("empty.md"))
        );
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.hyperlinks)
                .any(|link| link.destination.contains("empty.md"))
        );
    }
}

#[test]
fn label_only_web_links_keep_targets_after_prose_and_table_wrapping() {
    let links = "[plain label](https://example.com/plain) [`code label`](https://example.com/code) [<b>](https://example.com/html)";
    for markdown in [
        links.to_string(),
        format!("| Links |\n| --- |\n| {links} |"),
    ] {
        for width in [12, 40] {
            let lines = render_hidden(&markdown, width);
            let targets = lines
                .iter()
                .flat_map(|line| &line.hyperlinks)
                .map(|link| link.destination.as_str())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                targets,
                BTreeSet::from([
                    "https://example.com/plain",
                    "https://example.com/code",
                    "https://example.com/html",
                ]),
            );
            assert!(
                lines
                    .iter()
                    .all(|line| !line.line.to_string().contains("https://"))
            );
        }
    }
}

#[test]
fn streaming_and_full_render_agree_with_label_only_links() {
    let markdown = "See [**label**](https://example.com).\n\n| Resource |\n| --- |\n| [`code`](https://example.com/code) |\n\nTrailing text.";
    for width in [12, 40] {
        for end in 1..=markdown.len() {
            let prefix = &markdown[..end];
            let streamed = render_streaming_markdown_lines_with_width_and_cwd(
                prefix,
                Some(width),
                /*cwd*/ None,
                &|destination| web_destination(destination).is_some(),
                crate::markdown_render::ListSpacing::AfterMultiline,
            );
            assert_eq!(streamed.lines, render_hidden(prefix, width));
        }
    }
}

#[test]
fn label_only_and_fallback_presentations_snapshot() {
    let markdown = "plain [plain](https://example.com) `code` [`code`](https://example.com)\n\n| Resource |\n| --- |\n| [docs](https://example.com/docs) |";
    let presentations = [
        Text::from(visible_lines(render_hidden(markdown, /*width*/ 40))),
        Text::from(visible_lines(render(markdown, /*width*/ 40))),
    ];
    assert_debug_snapshot!(presentations);
}
