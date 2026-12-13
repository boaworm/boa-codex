//! The classifier line: verdict first, reasons cut at the end, never the verdict.

use super::*;
use crate::line_truncation::line_width;
use pretty_assertions::assert_eq;
use ratatui::style::Modifier;

fn assessment(level: RiskLevel, reasons: &[&str]) -> RiskAssessment {
    RiskAssessment {
        level,
        reasons: reasons.iter().map(|reason| (*reason).to_string()).collect(),
        summary: None,
    }
}

fn text(line: &Line<'static>) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

/// What the line paints in `width` columns, one row, trailing blanks trimmed.
fn painted(risk: &RiskAssessment, width: u16) -> String {
    let line = classifier_line(Some(risk), width).expect("a line for an assessment");
    let mut buf = Buffer::empty(Rect::new(0, 0, width, 1));
    line.render(Rect::new(0, 0, width, 1), &mut buf);
    (0..width)
        .map(|x| buf[(x, 0)].symbol().to_string())
        .collect::<String>()
        .trim_end()
        .to_string()
}

const RED_REASONS: &[&str] = &[
    "sends 3.4 KB inline JSON to api.example.com",
    "writes ./out/payload.json",
    "carries a credential",
];

#[test]
fn no_assessment_shows_nothing() {
    assert_eq!(classifier_line(/*risk*/ None, /*width*/ 80), None);
}

#[test]
fn the_whole_line_fits_in_a_wide_terminal() {
    let risk = assessment(
        RiskLevel::Green,
        &["clean", "no outbound data", "no large requests"],
    );
    assert_eq!(
        painted(&risk, /*width*/ 80),
        "classifier: [YES] clean, no outbound data, no large requests"
    );
}

#[test]
fn an_assessment_without_reasons_is_only_the_verdict() {
    let risk = assessment(RiskLevel::Yellow, &[]);
    assert_eq!(painted(&risk, /*width*/ 80), "classifier: [CHECK]");
}

#[test]
fn a_narrow_terminal_cuts_the_reasons_and_keeps_the_verdict() {
    let risk = assessment(RiskLevel::Red, RED_REASONS);
    for (width, expected) in [
        (
            100,
            "classifier: [NO] sends 3.4 KB inline JSON to api.example.com, writes ./out/payload.json, carries...",
        ),
        (
            80,
            "classifier: [NO] sends 3.4 KB inline JSON to api.example.com, writes ./out/pa...",
        ),
        (
            60,
            "classifier: [NO] sends 3.4 KB inline JSON to api.example....",
        ),
        (40, "classifier: [NO] sends 3.4 KB inline..."),
        (24, "classifier: [NO] send..."),
        (17, "classifier: [NO]"),
    ] {
        assert_eq!(painted(&risk, width), expected, "at width {width}");
    }
}

// Below the width of `classifier: [NO]` the label goes and the verdict stays: the word in
// the brackets is the part the line exists to say, so it is never the part that is cut.
#[test]
fn too_little_room_for_the_label_leaves_the_verdict() {
    let risk = assessment(RiskLevel::Red, RED_REASONS);
    assert_eq!(painted(&risk, /*width*/ 15), "[NO] sends 3...");
    assert_eq!(painted(&risk, /*width*/ 4), "[NO]");

    let line = classifier_line(Some(&risk), /*width*/ 2).expect("a line");
    assert_eq!(text(&line), "[NO]", "the verdict is never cut here");
}

// Whatever the width, the line stays on one row, within the width, and says its verdict.
#[test]
fn the_line_never_wraps_and_always_keeps_its_verdict() {
    let risk = assessment(RiskLevel::Red, RED_REASONS);
    for width in 1..=90 {
        let line = classifier_line(Some(&risk), width).expect("a line");
        // The one case where the line is wider than the terminal is when the verdict alone
        // does not fit; the renderer clips it, and the verdict is not cut here.
        assert!(line_width(&line) <= usize::from(width).max(4), "{line:?}");
        assert!(text(&line).contains("NO"), "no verdict at width {width}");
    }
    for width in 4..=90 {
        let painted = painted(&risk, width);
        assert!(painted.contains("NO"), "no verdict at width {width}");
        if width >= 16 {
            assert!(painted.starts_with("classifier: [NO]"), "{painted:?}");
        }
    }
}

#[test]
fn the_verdict_is_coloured_and_the_reasons_are_plain_text() {
    let risk = assessment(RiskLevel::Red, &["pipes a download into sh"]);
    let line = classifier_line(Some(&risk), /*width*/ 80).expect("a line");
    assert_eq!(line.spans.len(), 3);
    assert!(
        line.spans[0].style.add_modifier.contains(Modifier::DIM),
        "the label is dim, a style the command block never uses"
    );
    assert_eq!(line.spans[1].content.as_ref(), "[NO]");
    assert_eq!(line.spans[2].content.as_ref(), " pipes a download into sh");
    assert_eq!(
        line.spans[2].style,
        Style::default(),
        "the reasons use the normal text colour"
    );

    for (level, color) in [
        (RiskLevel::Green, Color::Green),
        (RiskLevel::Yellow, Color::Yellow),
        (RiskLevel::Orange, Color::LightRed),
        (RiskLevel::Red, Color::Red),
    ] {
        let line = classifier_line(Some(&assessment(level, &[])), /*width*/ 40).expect("a line");
        assert_eq!(line.spans[1].style.fg, Some(color), "{level:?}");
        let bold = line.spans[1].style.add_modifier.contains(Modifier::BOLD);
        // Only `[NO]` is bold: `[YES]` must not look like the bold green Yes answer.
        assert_eq!(bold, level == RiskLevel::Red, "{level:?}");
    }
}

// A reason quotes a URL out of the command, so it goes through the same escaping the prompt
// uses for the command: a bidi override is shown, not felt.
#[test]
fn text_from_the_command_is_escaped() {
    let risk = assessment(
        RiskLevel::Yellow,
        &["reads https://ex\u{202e}ample.com/notes.txt"],
    );
    let line = classifier_line(Some(&risk), /*width*/ 120).expect("a line");
    let text = text(&line);
    assert!(
        !text.contains('\u{202e}'),
        "raw U+202E reached the screen: {text}"
    );
    assert!(text.contains(r"\u{202e}"), "not escaped: {text}");
}

// The cut counts columns, not bytes, and it stops on a character boundary, so a wide letter
// or a composed one is never halved: what is shown is always a prefix of what is said.
const WIDE_REASONS: &str = "überschreibt README.md, 書き込み ./out/データ.bin, café";

#[test]
fn the_cut_lands_on_a_grapheme_boundary() {
    let risk = assessment(
        RiskLevel::Orange,
        &[
            "überschreibt README.md",
            "書き込み ./out/データ.bin",
            "café",
        ],
    );
    let verdict_width = display_width("[CAREFUL]");
    for width in 1..=70 {
        let line = classifier_line(Some(&risk), width).expect("a line");
        let text = text(&line);
        assert!(
            display_width(&text) <= usize::from(width).max(verdict_width),
            "{text:?} is wider than {width} columns"
        );
        let shown = text
            .strip_prefix("classifier: [CAREFUL] ")
            .or_else(|| text.strip_prefix("[CAREFUL] "))
            .unwrap_or_default()
            .trim_end_matches(CUT);
        assert!(
            WIDE_REASONS.starts_with(shown),
            "{shown:?} is not a prefix of {WIDE_REASONS:?}"
        );
        if usize::from(width) >= display_width("classifier: ") + verdict_width {
            assert!(text.starts_with("classifier: [CAREFUL]"), "{text:?}");
        }
    }
}

// One row is the whole contract of this line, so a sender that puts a line break in a reason
// still gets one row.
#[test]
fn a_reason_with_a_line_break_stays_on_one_line() {
    let risk = assessment(
        RiskLevel::Orange,
        &["overwrites\ntracked README.md", "and\tnotes.txt", ""],
    );
    let line = classifier_line(Some(&risk), /*width*/ 80).expect("a line");
    assert_eq!(
        text(&line),
        "classifier: [CAREFUL] overwrites tracked README.md, and notes.txt"
    );
    assert_eq!(line_width(&line), 65);
}

// The line says at most three reasons, worst first, however many the assessment carries; a
// blank reason does not use up one of the three places.
#[test]
fn the_line_says_at_most_three_reasons() {
    let line = classifier_line(
        Some(&assessment(
            RiskLevel::Orange,
            &[
                "overwrites tracked README.md",
                "no outbound data",
                "reads ./in.txt",
                "and more",
                "and more",
            ],
        )),
        /*width*/ 120,
    )
    .expect("a line");
    assert_eq!(
        text(&line),
        "classifier: [CAREFUL] overwrites tracked README.md, no outbound data, reads ./in.txt"
    );

    let line = classifier_line(
        Some(&assessment(
            RiskLevel::Green,
            &[
                "",
                "clean",
                "",
                "no outbound data",
                "no large requests",
                "and more",
            ],
        )),
        /*width*/ 120,
    )
    .expect("a line");
    assert_eq!(
        text(&line),
        "classifier: [YES] clean, no outbound data, no large requests"
    );
}
