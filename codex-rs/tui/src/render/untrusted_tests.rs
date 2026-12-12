use super::escape_untrusted;
use insta::assert_snapshot;
use pretty_assertions::assert_eq;

#[test]
fn ordinary_text_is_left_alone() {
    for text in [
        "",
        "cargo test -p codex-tui",
        "git commit -m \"ship it\"\n./run --all 2>/dev/null | tee log",
        "ls café/日本語/Καλημέρα",
    ] {
        assert_eq!(escape_untrusted(text).as_ref(), text);
    }
}

#[test]
fn characters_that_cannot_be_seen_are_written_as_escapes() {
    assert_snapshot!(escape_untrusted(
        "echo\u{202E}gpj/ \u{200B}&&\tcat\rnotes\x1b[31m\x07\u{feff}\u{061c}\u{1160}\u{2800}\u{1f389}"
    ));
}

#[test]
fn line_breaks_stay_line_breaks() {
    assert_eq!(
        escape_untrusted("one\r\ntwo\n\u{202e}three"),
        "one\\r\ntwo\n\\u{202e}three"
    );
}

#[test]
fn escapes_survive_a_second_pass() {
    // The escape text itself is printable ASCII, so rendering it again changes nothing.
    let once = escape_untrusted("rm -rf \u{202e}src");
    assert_eq!(escape_untrusted(&once).as_ref(), once.as_ref());
}
