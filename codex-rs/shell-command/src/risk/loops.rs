//! boa-codex (classifier): `for x in a b c; do ...; done` read as the commands it runs.
//!
//! A loop over a list of plain words runs its body once per word, with the variable standing for
//! that word. Read as written, every `$x` in the body is a value only known when it runs, so a
//! `curl "https://host/$x" -o "tmp/$x.xz"` reads as a fetch from somewhere into somewhere. Read
//! as the commands it runs, it is three fetches from `host` into three named files.
//!
//! [`unroll_literal_for_loops`] rewrites such a loop into its body once per word, with the
//! variable replaced, and leaves the script alone whenever that would not be the same commands:
//! a list holding anything but plain words (`*.txt`, `$(ls)`, `"$@"`), too many words, a body
//! that assigns the variable, reads it with an operator (`${x%.xz}`), or otherwise cannot be
//! rewritten for certain. Anything left alone is read as before, which is only more cautious.

use tree_sitter::Node;

use crate::bash::parse_literal_shell_word;
use crate::bash::try_parse_shell;

/// More words than this and the loop is read as written: the line would only list them.
const MAX_WORDS: usize = 16;

/// The script with every loop over plain words unrolled, or `None` when there is none to
/// unroll (or one that cannot be unrolled for certain).
pub(crate) fn unroll_literal_for_loops(script: &str) -> Option<String> {
    let mut current = script.to_string();
    let mut changed = false;
    // One loop per pass, innermost-first is not needed: each pass reparses, and an outer loop
    // whose body holds another is unrolled first, leaving copies of the inner one to the next.
    for _ in 0..8 {
        match unroll_one(&current) {
            Some(next) => {
                current = next;
                changed = true;
            }
            None => break,
        }
    }
    changed.then_some(current)
}

/// Unroll the first loop that can be unrolled.
fn unroll_one(script: &str) -> Option<String> {
    let tree = try_parse_shell(script)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "for_statement"
            && let Some(rewritten) = unroll(node, script)
        {
            let mut out = String::with_capacity(script.len() * 2);
            out.push_str(&script[..node.start_byte()]);
            out.push_str(&rewritten);
            out.push_str(&script[node.end_byte()..]);
            return Some(out);
        }
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        // Depth first, in script order.
        stack.extend(children.into_iter().rev());
    }
    None
}

/// The loop's body once per word, or `None` when it is not a loop this can read for certain.
fn unroll(node: Node<'_>, script: &str) -> Option<String> {
    let variable = node.child_by_field_name("variable")?;
    let name = variable.utf8_text(script.as_bytes()).ok()?;
    let body = node.child_by_field_name("body")?;
    if body.kind() != "do_group" {
        return None;
    }
    // `for x; do` (no `in`) walks "$@", which is not known here.
    let mut cursor = node.walk();
    let values: Vec<Node<'_>> = node.children_by_field_name("value", &mut cursor).collect();
    if values.is_empty() || values.len() > MAX_WORDS {
        return None;
    }
    let mut words = Vec::with_capacity(values.len());
    for value in values {
        let word = parse_literal_shell_word(value, script)?;
        // A word that expands to more than one word, or would need quoting when put back.
        if word.is_empty() || !word.chars().all(is_plain) {
            return None;
        }
        words.push(word);
    }
    // The body's text without `do` and `done`, and where each use of the variable sits in it.
    let inner_start = first_child_end(body, "do")?;
    let inner_end = last_child_start(body, "done")?;
    if inner_start > inner_end {
        return None;
    }
    let mut uses = Vec::new();
    collect_uses(body, script, name, &mut uses)?;
    uses.sort();
    // One group holding a copy per word, one copy per line: the group stands where the loop
    // stood, so whatever followed `done` (`; next`, `| sort`, `&`) still follows it.
    let mut out = String::from("{\n");
    for word in &words {
        let mut at = inner_start;
        for (start, end) in &uses {
            out.push_str(&script[at..*start]);
            out.push_str(word);
            at = *end;
        }
        out.push_str(&script[at..inner_end]);
        out.push('\n');
    }
    out.push('}');
    Some(out)
}

/// Characters a word may hold and still read the same when put back into the script anywhere,
/// quoted or not.
fn is_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | ':' | '/' | ',' | '@' | '%')
}

/// Every `$name` and `${name}` in `node`. `None` when the body assigns the variable, reads it
/// with an operator, or names it in any other way that a plain replacement would not keep.
fn collect_uses(
    node: Node<'_>,
    script: &str,
    name: &str,
    uses: &mut Vec<(usize, usize)>,
) -> Option<()> {
    match node.kind() {
        "simple_expansion" | "expansion" => {
            let text = node.utf8_text(script.as_bytes()).ok()?;
            if text == format!("${name}") || text == format!("${{{name}}}") {
                uses.push((node.start_byte(), node.end_byte()));
                return Some(());
            }
            // `${name%.xz}`, `${#name}`, `${name:-x}`: not a plain replacement.
            if mentions(text, name) {
                return None;
            }
        }
        "variable_assignment" => {
            let assigned = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(script.as_bytes()).ok());
            if assigned == Some(name) {
                return None;
            }
        }
        // `read name`, `unset name`, `declare name=...` and friends change it too.
        "command" => {
            let mut cursor = node.walk();
            let words: Vec<&str> = node
                .named_children(&mut cursor)
                .filter_map(|child| child.utf8_text(script.as_bytes()).ok())
                .collect();
            if let Some(program) = words.first()
                && matches!(
                    *program,
                    "read" | "unset" | "declare" | "typeset" | "local" | "export" | "readonly"
                )
                && words[1..]
                    .iter()
                    .any(|word| *word == name || word.starts_with(&format!("{name}=")))
            {
                return None;
            }
        }
        // A nested loop over the same name rebinds it.
        "for_statement" => {
            let inner = node
                .child_by_field_name("variable")
                .and_then(|n| n.utf8_text(script.as_bytes()).ok());
            if inner == Some(name) {
                return None;
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_uses(child, script, name, uses)?;
    }
    Some(())
}

/// Whether an expansion's text names `name` as a variable (and not merely as part of another).
fn mentions(text: &str, name: &str) -> bool {
    let body = text.trim_start_matches('$').trim_start_matches('{');
    let body = body.trim_start_matches(['#', '!']);
    body.starts_with(name)
        && !body[name.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn first_child_end(node: Node<'_>, kind: &str) -> Option<usize> {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|child| child.kind() == kind)
        .map(|child| child.end_byte());
    found
}

fn last_child_start(node: Node<'_>, kind: &str) -> Option<usize> {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .filter(|child| child.kind() == kind)
        .last()
        .map(|child| child.start_byte());
    found
}

#[cfg(test)]
mod tests {
    use super::unroll_literal_for_loops;
    use pretty_assertions::assert_eq;

    #[test]
    fn a_loop_over_plain_words_becomes_its_commands() {
        assert_eq!(
            unroll_literal_for_loops(
                r#"for p in a b; do curl -s "http://h/$p/x" -o "tmp/S-${p}.xz"; done"#
            )
            .as_deref(),
            Some(
                "{\n curl -s \"http://h/a/x\" -o \"tmp/S-a.xz\"; \n curl -s \"http://h/b/x\" -o \"tmp/S-b.xz\"; \n}"
            )
        );
    }

    #[test]
    fn what_cannot_be_read_for_certain_is_left_alone() {
        for script in [
            "for f in *.txt; do cat $f; done",
            "for f in $(ls); do cat $f; done",
            "for f in \"$@\"; do cat $f; done",
            "for f; do cat $f; done",
            "for f in a b; do f=x; cat $f; done",
            "for f in a b; do cat ${f%.txt}; done",
            "for f in a b; do read f; cat $f; done",
            "for f in 'a b' c; do cat $f; done",
            "for ((i=0;i<3;i++)); do echo $i; done",
            "echo no loop here",
        ] {
            assert_eq!(unroll_literal_for_loops(script), None, "{script}");
        }
    }

    #[test]
    fn another_variable_that_starts_the_same_is_not_touched() {
        let out = unroll_literal_for_loops("for p in a; do echo $p $pp ${pq}; done").unwrap();
        assert_eq!(out, "{\n echo a $pp ${pq}; \n}");
    }

    #[test]
    fn nested_loops_and_text_around_them() {
        let out = unroll_literal_for_loops(
            "echo start; for a in x y; do for b in 1 2; do echo $a$b; done; done; echo end",
        )
        .unwrap();
        assert!(out.starts_with("echo start; "), "{out}");
        assert!(out.ends_with("; echo end"), "{out}");
        for pair in ["x1", "x2", "y1", "y2"] {
            assert!(out.contains(&format!("echo {pair}")), "{pair} in {out}");
        }
        assert!(!out.contains("for "), "{out}");
    }
}
