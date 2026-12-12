//! Making text that comes from the model or from a tool safe to paint.
//!
//! A prompt has to show what will run: text that reads one way and runs another is the
//! bug this module exists to stop. Characters with no visible form of their own, or that
//! move other characters around, are written out as escapes so they are seen instead of
//! felt: `U+202E`, `U+200B`, `\r` and ` ESC ` take up cells on their own. Ordinary text
//! is left as it is — printable ASCII and the letters and digits of any alphabet.

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::terminal_title::is_invisible_format_char;

/// `text` with every character that cannot be trusted to display as itself replaced by an
/// escape sequence. A newline stays a newline, so a multi-line script is still laid out
/// line by line; every other character outside printable ASCII and ordinary letters is
/// shown as `\t`, `\x1b` or `\u{202e}`.
pub(crate) fn escape_untrusted(text: &str) -> Cow<'_, str> {
    let Some((index, first)) = text.char_indices().find(|(_, ch)| !displays_as_itself(*ch)) else {
        return Cow::Borrowed(text);
    };
    let mut escaped = String::with_capacity(text.len() + first.len_utf8() * 2);
    escaped.push_str(&text[..index]);
    for ch in text[index..].chars() {
        if displays_as_itself(ch) {
            escaped.push(ch);
        } else {
            push_escape(&mut escaped, ch);
        }
    }
    Cow::Owned(escaped)
}

/// Whether `ch` is shown as itself: printable ASCII, a space, a line break, or a letter or
/// digit of any alphabet. Everything else — control characters, bidi and zero-width
/// formatting characters, blank placeholders, symbols — is written as an escape instead.
fn displays_as_itself(ch: char) -> bool {
    if matches!(ch, ' ' | '\n') || ch.is_ascii_graphic() {
        return true;
    }
    !ch.is_control()
        && !is_blank_placeholder(ch)
        && !is_invisible_format_char(ch)
        && ch.is_alphanumeric()
}

/// Code points that belong to a letter or number category yet render as nothing, so an
/// invisible gap in a path or a command would otherwise pass for ordinary text.
fn is_blank_placeholder(ch: char) -> bool {
    matches!(ch, '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{2800}')
        || matches!(ch, '\u{E0000}'..='\u{E0FFF}')
}

/// Write `ch` in a form that has a visible form of its own.
fn push_escape(escaped: &mut String, ch: char) {
    match ch {
        '\0' => escaped.push_str(r"\0"),
        '\t' => escaped.push_str(r"\t"),
        '\r' => escaped.push_str(r"\r"),
        // C0 and C1 controls: two hex digits for the ASCII ones, which is what a shell
        // shows them as, and a code point for the rest.
        control if control.is_control() && control.is_ascii() => {
            let _ = write!(escaped, r"\x{:02x}", control as u32);
        }
        other => {
            let _ = write!(escaped, r"\u{{{:x}}}", other as u32);
        }
    }
}

#[cfg(test)]
#[path = "untrusted_tests.rs"]
mod tests;
