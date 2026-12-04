//! Feedback report contracts for titles, grouping-independent submissions, and reason previews.

use crate::CodexFeedback;
use pretty_assertions::assert_eq;
use std::collections::BTreeMap;

#[test]
fn custom_titles_preserve_comments_and_keep_submissions_separate() {
    let snapshot = CodexFeedback::new().snapshot(/*session_id*/ None);
    let tags = BTreeMap::from([
        (
            "feedback_title".to_string(),
            " \t\u{2003}Workflow  feedback\nwith 🌍 context\r\n ".to_string(),
        ),
        ("entrypoint".to_string(), "task-picker".to_string()),
    ]);
    let title = "Workflow  feedback\nwith 🌍 context";
    for (reason, reason_tag) in [
        (
            Some("  The\n\nworkflow\twas\u{2003}useful 🌍.  "),
            Some("  The  workflow\twas\u{2003}useful 🌍.  "),
        ),
        (Some(""), Some("")),
        (None, None),
    ] {
        let event =
            snapshot.feedback_event("other", reason, Some(&tags), /*session_source*/ None);
        let mut expected_tags = tags.clone();
        expected_tags.extend([
            ("thread_id".to_string(), snapshot.thread_id.clone()),
            ("classification".to_string(), "other".to_string()),
            (
                "cli_version".to_string(),
                env!("CARGO_PKG_VERSION").to_string(),
            ),
        ]);
        if let Some(reason_tag) = reason_tag {
            expected_tags.insert("reason".to_string(), reason_tag.to_string());
        }
        assert_eq!(
            event,
            serde_json::json!({
                "level": "info",
                "message": title.to_string(),
                "reason": reason.map(str::to_string),
                "tags": expected_tags,
            })
        );
    }
}

#[test]
fn missing_or_blank_titles_preserve_session_titles_and_default_grouping() {
    let snapshot = CodexFeedback::new().snapshot(/*session_id*/ None);
    let reason = "  Feedback\nwith 🌍 context.  ";
    for custom_title in [None, Some(""), Some(" \t\n\u{2003} ")] {
        let tags = custom_title
            .map(|title| BTreeMap::from([("feedback_title".to_string(), title.to_string())]));
        let event = snapshot.feedback_event(
            "bug",
            Some(reason),
            tags.as_ref(),
            /*session_source*/ None,
        );
        let title = format!("[Bug]: Codex session {}", snapshot.thread_id);
        let mut expected_tags = tags.unwrap_or_default();
        expected_tags.extend([
            ("thread_id".to_string(), snapshot.thread_id.clone()),
            ("classification".to_string(), "bug".to_string()),
            (
                "cli_version".to_string(),
                env!("CARGO_PKG_VERSION").to_string(),
            ),
            (
                "reason".to_string(),
                "  Feedback with 🌍 context.  ".to_string(),
            ),
        ]);
        assert_eq!(
            event,
            serde_json::json!({
                "level": "error",
                "message": title,
                "reason": reason,
                "tags": expected_tags,
            })
        );
    }
}

#[test]
fn reason_tag_previews_preserve_full_comments_in_the_report_body() {
    let snapshot = CodexFeedback::new().snapshot(/*session_id*/ None);
    let title = format!("[Bug]: Codex session {}", snapshot.thread_id);
    for (reason, preview) in [
        ("A short comment".to_string(), "A short comment".to_string()),
        (
            "First\r\n\r\nSecond\rThird\n".to_string(),
            "First    Second Third ".to_string(),
        ),
        ("a".repeat(200), "a".repeat(200)),
        ("a".repeat(201), "a".repeat(200)),
        (format!("{}extra", "界🌍".repeat(100)), "界🌍".repeat(100)),
    ] {
        let event = snapshot.feedback_event(
            "bug",
            Some(&reason),
            /*tags*/ None,
            /*session_source*/ None,
        );
        assert_eq!(
            event,
            serde_json::json!({
                "level": "error",
                "message": title.clone(),
                "reason": reason.clone(),
                "tags": BTreeMap::from([
                    ("thread_id".to_string(), snapshot.thread_id.clone()),
                    ("classification".to_string(), "bug".to_string()),
                    (
                        "cli_version".to_string(),
                        env!("CARGO_PKG_VERSION").to_string()
                    ),
                    ("reason".to_string(), preview),
                ]),
            })
        );
    }
}
