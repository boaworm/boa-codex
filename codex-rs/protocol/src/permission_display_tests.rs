use super::*;
use pretty_assertions::assert_eq;

fn entry(path: &str, origin: PermissionOrigin) -> (String, Option<PermissionOrigin>) {
    (path.to_string(), Some(origin))
}

#[test]
fn nothing_requested_shows_nothing() {
    assert_eq!(
        permission_display_rows(&PermissionDisplayInput::default()),
        Vec::new()
    );
}

#[test]
fn new_entries_come_first_and_every_entry_is_tagged() {
    let input = PermissionDisplayInput {
        network: Some(Some(PermissionOrigin::ThisCommandOnly)),
        reads: vec![
            entry("/Users/x/src/OSDU", PermissionOrigin::Session),
            entry("/Users/x/.ssh/config", PermissionOrigin::ThisCommandOnly),
            entry("/opt/homebrew", PermissionOrigin::Default),
            entry("/Users/x/.azure", PermissionOrigin::New),
        ],
        writes: vec![
            entry("/Users/x/src/OSDU/docs_rag", PermissionOrigin::Default),
            entry("/Users/x/out", PermissionOrigin::New),
        ],
        denied_reads: Vec::new(),
    };

    assert_eq!(
        permission_display_text(&input),
        vec![
            "Permissions:",
            "  network                       this command only",
            "  read:",
            "    /Users/x/.azure             NEW",
            "    /Users/x/.ssh/config        this command only",
            "    /Users/x/src/OSDU           allowed earlier this session",
            "    /opt/homebrew               allowed by default",
            "  write:",
            "    /Users/x/out                NEW",
            "    /Users/x/src/OSDU/docs_rag  allowed by default",
        ]
    );
}

#[test]
fn emphasis_follows_the_origin() {
    let input = PermissionDisplayInput {
        network: Some(Some(PermissionOrigin::ThisCommandOnly)),
        reads: vec![
            entry("/new", PermissionOrigin::New),
            entry("/session", PermissionOrigin::Session),
            entry("/default", PermissionOrigin::Default),
        ],
        writes: Vec::new(),
        denied_reads: vec!["/secret".to_string()],
    };

    let rows = permission_display_rows(&input);
    let emphasis: Vec<(&str, PermissionRowEmphasis)> = rows
        .iter()
        .map(|row| (row.label.trim(), row.emphasis))
        .collect();
    assert_eq!(
        emphasis,
        vec![
            ("Permissions:", PermissionRowEmphasis::Plain),
            ("network", PermissionRowEmphasis::Accent),
            ("read:", PermissionRowEmphasis::Plain),
            ("/new", PermissionRowEmphasis::New),
            ("/session", PermissionRowEmphasis::Dim),
            ("/default", PermissionRowEmphasis::Dim),
            ("deny read:", PermissionRowEmphasis::Plain),
            ("/secret", PermissionRowEmphasis::Accent),
        ]
    );
    // Denials are shown, never tagged.
    assert_eq!(rows.last().and_then(|row| row.tag), None);
}

#[test]
fn many_already_allowed_entries_fold_into_one_line() {
    let mut reads: Vec<_> = (0..4)
        .map(|n| entry(&format!("/session/{n}"), PermissionOrigin::Session))
        .collect();
    reads.extend((0..3).map(|n| entry(&format!("/default/{n}"), PermissionOrigin::Default)));
    reads.push(entry("/Users/x/.azure", PermissionOrigin::New));
    reads.push(entry("/Users/x/.ssh/config", PermissionOrigin::ThisCommandOnly));
    let input = PermissionDisplayInput {
        network: None,
        reads,
        writes: Vec::new(),
        denied_reads: Vec::new(),
    };

    assert_eq!(
        permission_display_text(&input),
        vec![
            "Permissions:",
            "  read:",
            "    /Users/x/.azure       NEW",
            "    /Users/x/.ssh/config  this command only",
            "    … and 7 already allowed",
        ]
    );
    let rows = permission_display_rows(&input);
    assert_eq!(
        rows.last().map(|row| row.emphasis),
        Some(PermissionRowEmphasis::Dim)
    );
}

#[test]
fn six_already_allowed_entries_are_still_listed() {
    let reads: Vec<_> = (0..MAX_ALREADY_ALLOWED_ROWS)
        .map(|n| entry(&format!("/session/{n}"), PermissionOrigin::Session))
        .collect();
    let input = PermissionDisplayInput {
        reads,
        ..Default::default()
    };

    let text = permission_display_text(&input);
    assert_eq!(text.len(), 2 + MAX_ALREADY_ALLOWED_ROWS);
    assert!(!text.iter().any(|line| line.contains("already allowed")));
}

#[test]
fn new_and_this_command_entries_are_never_folded() {
    let mut writes: Vec<_> = (0..9)
        .map(|n| entry(&format!("/new/{n}"), PermissionOrigin::New))
        .collect();
    writes.extend((0..9).map(|n| entry(&format!("/run/{n}"), PermissionOrigin::ThisCommandOnly)));
    let input = PermissionDisplayInput {
        writes,
        ..Default::default()
    };

    let text = permission_display_text(&input);
    assert_eq!(text.len(), 2 + 18);
    assert!(!text.iter().any(|line| line.contains("already allowed")));
}

#[test]
fn without_origins_the_block_has_no_tags() {
    let input = PermissionDisplayInput {
        network: Some(None),
        reads: vec![("/tmp/readme.txt".to_string(), None)],
        writes: vec![("/tmp/out.txt".to_string(), None)],
        denied_reads: Vec::new(),
    };

    assert_eq!(
        permission_display_text(&input),
        vec![
            "Permissions:",
            "  network",
            "  read:",
            "    /tmp/readme.txt",
            "  write:",
            "    /tmp/out.txt",
        ]
    );
    assert!(
        permission_display_rows(&input)
            .iter()
            .skip(1)
            .filter(|row| !row.label.ends_with(':'))
            .all(|row| row.emphasis == PermissionRowEmphasis::Accent)
    );
}
