//! boa-codex: the layout of the permissions block in an approval prompt.
//!
//! What is new is listed first and tagged, what is already allowed is dimmed and,
//! past a few entries, folded into one line. This module only decides text, order
//! and emphasis; the client turns the rows into styled lines.

use crate::approvals::PermissionOrigin;

/// More already-allowed entries than this in one section are folded into one line.
pub const MAX_ALREADY_ALLOWED_ROWS: usize = 6;

/// How a row is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionRowEmphasis {
    /// Headings.
    Plain,
    /// Asked for now and not allowed yet: green and bold.
    New,
    /// The accent colour: what goes with this command only, denials, and anything
    /// without an origin.
    Accent,
    /// Already allowed.
    Dim,
}

/// One line of the permissions block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDisplayRow {
    /// The indented text.
    pub label: String,
    /// What follows the label, after `padding` spaces.
    pub tag: Option<&'static str>,
    /// Spaces between the label and the tag, so that tags line up.
    pub padding: usize,
    pub emphasis: PermissionRowEmphasis,
}

/// The permissions an approval prompt shows, each with its origin if known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionDisplayInput {
    /// `Some` when network access is part of the request.
    pub network: Option<Option<PermissionOrigin>>,
    pub reads: Vec<(String, Option<PermissionOrigin>)>,
    pub writes: Vec<(String, Option<PermissionOrigin>)>,
    /// Paths the request denies reading. Never tagged.
    pub denied_reads: Vec<String>,
}

impl PermissionDisplayInput {
    pub fn is_empty(&self) -> bool {
        self.network.is_none()
            && self.reads.is_empty()
            && self.writes.is_empty()
            && self.denied_reads.is_empty()
    }
}

/// The tag shown after an entry of this origin.
pub fn permission_origin_tag(origin: PermissionOrigin) -> &'static str {
    match origin {
        PermissionOrigin::New => "NEW",
        PermissionOrigin::ThisCommandOnly => "this command only",
        PermissionOrigin::Session => "allowed earlier this session",
        PermissionOrigin::Default => "allowed by default",
    }
}

fn emphasis(origin: Option<PermissionOrigin>) -> PermissionRowEmphasis {
    match origin {
        Some(PermissionOrigin::New) => PermissionRowEmphasis::New,
        Some(PermissionOrigin::ThisCommandOnly) | None => PermissionRowEmphasis::Accent,
        Some(PermissionOrigin::Session | PermissionOrigin::Default) => PermissionRowEmphasis::Dim,
    }
}

/// New first, then this command only, then the session's, then the defaults. Entries
/// without an origin are treated like new ones: nothing says they are allowed.
fn rank(origin: Option<PermissionOrigin>) -> u8 {
    match origin {
        Some(PermissionOrigin::New) | None => 0,
        Some(PermissionOrigin::ThisCommandOnly) => 1,
        Some(PermissionOrigin::Session) => 2,
        Some(PermissionOrigin::Default) => 3,
    }
}

fn already_allowed(origin: Option<PermissionOrigin>) -> bool {
    matches!(
        origin,
        Some(PermissionOrigin::Session | PermissionOrigin::Default)
    )
}

fn entry_row(label: String, origin: Option<PermissionOrigin>) -> PermissionDisplayRow {
    PermissionDisplayRow {
        label,
        tag: origin.map(permission_origin_tag),
        padding: 0,
        emphasis: emphasis(origin),
    }
}

fn plain_row(label: &str, emphasis: PermissionRowEmphasis) -> PermissionDisplayRow {
    PermissionDisplayRow {
        label: label.to_string(),
        tag: None,
        padding: 0,
        emphasis,
    }
}

fn section(
    rows: &mut Vec<PermissionDisplayRow>,
    heading: &str,
    entries: &[(String, Option<PermissionOrigin>)],
) {
    if entries.is_empty() {
        return;
    }
    rows.push(plain_row(heading, PermissionRowEmphasis::Plain));
    let mut entries: Vec<&(String, Option<PermissionOrigin>)> = entries.iter().collect();
    // Stable: entries of one origin keep the order they were requested in.
    entries.sort_by_key(|(_, origin)| rank(*origin));
    let allowed = entries
        .iter()
        .filter(|(_, origin)| already_allowed(*origin))
        .count();
    let fold = allowed > MAX_ALREADY_ALLOWED_ROWS;
    for (path, origin) in entries {
        if fold && already_allowed(*origin) {
            continue;
        }
        rows.push(entry_row(format!("    {path}"), *origin));
    }
    if fold {
        rows.push(plain_row(
            &format!("    … and {allowed} already allowed"),
            PermissionRowEmphasis::Dim,
        ));
    }
}

/// The rows of the permissions block, or none when nothing is requested.
pub fn permission_display_rows(input: &PermissionDisplayInput) -> Vec<PermissionDisplayRow> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![plain_row("Permissions:", PermissionRowEmphasis::Plain)];
    if let Some(origin) = input.network {
        rows.push(entry_row("  network".to_string(), origin));
    }
    section(&mut rows, "  read:", &input.reads);
    section(&mut rows, "  write:", &input.writes);
    if !input.denied_reads.is_empty() {
        rows.push(plain_row("  deny read:", PermissionRowEmphasis::Plain));
        rows.extend(
            input
                .denied_reads
                .iter()
                .map(|path| plain_row(&format!("    {path}"), PermissionRowEmphasis::Accent)),
        );
    }
    // Tags start in one column, two spaces after the longest tagged label.
    let column = rows
        .iter()
        .filter(|row| row.tag.is_some())
        .map(|row| row.label.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    for row in rows.iter_mut().filter(|row| row.tag.is_some()) {
        row.padding = column - row.label.chars().count();
    }
    rows
}

/// The block as plain text, one line per row.
pub fn permission_display_text(input: &PermissionDisplayInput) -> Vec<String> {
    permission_display_rows(input)
        .into_iter()
        .map(|row| match row.tag {
            Some(tag) => format!("{}{}{tag}", row.label, " ".repeat(row.padding)),
            None => row.label,
        })
        .collect()
}

#[cfg(test)]
#[path = "permission_display_tests.rs"]
mod tests;
