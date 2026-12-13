use std::path::PathBuf;

use tree_sitter::Node;
use tree_sitter::Parser;
use tree_sitter::Tree;
use tree_sitter_bash::LANGUAGE as BASH;

use crate::shell_detect::ShellType;
use crate::shell_detect::detect_shell_type;

/// boa-codex: stands in for a word that is only known when the command runs, such as
/// `"$url"`. It keeps the words after it in their place, so `git -c "$x" push` is still
/// read as `git push`; it names no program and no subcommand.
pub const UNKNOWN_WORD: &str = "?";

/// boa-codex: how deep [`parse_shell_script_calls`] reads scripts inside scripts
/// (`bash -c "bash -c '…'"`). Anything deeper is a script within a script within a script,
/// and the caller has enough to ask about.
const MAX_NESTED_SCRIPTS: usize = 3;

/// Parse the provided bash source using tree-sitter-bash, returning a Tree on
/// success or None if parsing failed.
pub fn try_parse_shell(shell_lc_arg: &str) -> Option<Tree> {
    let lang = BASH.into();
    let mut parser = Parser::new();
    #[expect(clippy::expect_used)]
    parser.set_language(&lang).expect("load bash grammar");
    let old_tree: Option<&Tree> = None;
    parser.parse(shell_lc_arg, old_tree)
}

/// Parse a script which may contain multiple simple commands joined only by
/// the safe logical/pipe/sequencing operators: `&&`, `||`, `;`, `|`.
///
/// Returns `Some(Vec<command_words>)` if every command is a plain word‑only
/// command and the parse tree does not contain disallowed constructs
/// (parentheses, redirections, substitutions, control flow, etc.). Otherwise
/// returns `None`.
pub fn try_parse_word_only_commands_sequence(tree: &Tree, src: &str) -> Option<Vec<Vec<String>>> {
    if tree.root_node().has_error() {
        return None;
    }

    // List of allowed (named) node kinds for a "word only commands sequence".
    // If we encounter a named node that is not in this list we reject.
    const ALLOWED_KINDS: &[&str] = &[
        // top level containers
        "program",
        "list",
        "pipeline",
        // commands & words
        "command",
        "command_name",
        "word",
        "string",
        "string_content",
        "raw_string",
        "number",
        "concatenation",
    ];
    // Allow only safe punctuation / operator tokens; anything else causes reject.
    const ALLOWED_PUNCT_TOKENS: &[&str] = &["&&", "||", ";", "|", "\"", "'"];

    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut stack = vec![root];
    let mut command_nodes = Vec::new();
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if node.is_named() {
            if !ALLOWED_KINDS.contains(&kind) {
                return None;
            }
            if matches!(kind, "word" | "number") && !is_literal_word_or_number(node, src) {
                return None;
            }
            if kind == "command" {
                command_nodes.push(node);
            }
        } else {
            // Reject any punctuation / operator tokens that are not explicitly allowed.
            if kind.chars().any(|c| "&;|".contains(c)) && !ALLOWED_PUNCT_TOKENS.contains(&kind) {
                return None;
            }
            if !(ALLOWED_PUNCT_TOKENS.contains(&kind) || kind.trim().is_empty()) {
                // If it's a quote token or operator it's allowed above; we also allow whitespace tokens.
                // Any other punctuation like parentheses, braces, redirects, backticks, etc are rejected.
                return None;
            }
        }
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    // Walk uses a stack (LIFO), so re-sort by position to restore source order.
    command_nodes.sort_by_key(Node::start_byte);

    let mut commands = Vec::new();
    for node in command_nodes {
        let words = parse_plain_command_from_node(node, src)?;
        commands.push(words);
    }
    Some(commands)
}

/// Parses a shell script consisting only of plain commands joined by safe operators.
pub fn parse_shell_script_into_commands(script: &str) -> Option<Vec<Vec<String>>> {
    let tree = try_parse_shell(script)?;
    try_parse_word_only_commands_sequence(&tree, script)
}

pub fn extract_bash_command(command: &[String]) -> Option<(&str, &str)> {
    let [shell, flag, script] = command else {
        return None;
    };
    if !matches!(flag.as_str(), "-lc" | "-c")
        || !matches!(
            detect_shell_type(PathBuf::from(shell)),
            Some(ShellType::Zsh) | Some(ShellType::Bash) | Some(ShellType::Sh)
        )
    {
        return None;
    }
    Some((shell, script))
}

/// Returns the sequence of plain commands within a `bash -lc "..."` or
/// `zsh -lc "..."` invocation when the script only contains word-only commands
/// joined by safe operators.
pub fn parse_shell_lc_plain_commands(command: &[String]) -> Option<Vec<Vec<String>>> {
    let (_, script) = extract_bash_command(command)?;
    parse_shell_script_into_commands(script)
}

/// Extracts the literal portions of command invocations from a shell script.
///
/// Unlike [`parse_shell_lc_plain_commands`], this accepts complex shell syntax
/// and returns the statically known words from every command node in a valid
/// syntax tree. Dynamic words and redirections are omitted. This is suitable
/// for identifying dangerous literal commands, but must not be used to prove
/// that a command is safe.
pub(crate) fn parse_shell_lc_literal_commands(command: &[String]) -> Option<Vec<Vec<String>>> {
    let (_, script) = extract_bash_command(command)?;
    let tree = try_parse_shell(script)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }

    let mut commands = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() == "command"
            && let Some(command) = parse_literal_command_from_node(node, script)
        {
            commands.push(command);
        }

        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }

    Some(commands)
}

/// boa-codex: what the grammar says a shell script runs; see
/// [`parse_shell_script_calls`].
pub struct ShellScriptCalls {
    /// Every command the script runs, in the order they are written: the program and its
    /// arguments, with [`UNKNOWN_WORD`] standing for an argument that is only known when
    /// the command runs. Commands inside pipelines, lists, subshells, `$( )`, backticks,
    /// `if`/`while`/`for` bodies and functions are all in here, and so is what a nested
    /// `bash -c '…'` is given and what a shell reads from a heredoc (`cat <<EOF | sh`),
    /// because those scripts run with the command.
    pub commands: Vec<Vec<String>>,
    /// The scripts that run as part of this one and that did not parse: a heredoc body a
    /// shell reads and the script of a nested `bash -c '…'`. The ones that did parse are
    /// already in [`Self::commands`]; whoever must not miss a command searches these the
    /// rough way. A heredoc body that nothing executes is data and is nowhere here.
    pub unreadable_scripts: Vec<String>,
}

/// boa-codex: finds every command in a shell script by walking the parse tree, which is the
/// only way to tell a command from a word that merely looks like one. `Some(host)` written
/// into a file by a quoted heredoc and `(host|url)` inside a quoted search pattern are
/// data; `"$(curl x)"`, and `$(curl x)` in an unquoted heredoc, are commands, because the
/// shell runs what a substitution expands to.
///
/// `None` when the script does not parse at all. That is not the same as parsing into
/// something surprising: a caller that has to be careful about an unparsed script should
/// search its text itself, with the heredoc bodies dropped.
pub fn parse_shell_script_calls(script: &str) -> Option<ShellScriptCalls> {
    let mut calls = ShellScriptCalls {
        commands: Vec::new(),
        unreadable_scripts: Vec::new(),
    };
    collect_script_calls(script, /*depth*/ 0, &mut calls).then_some(calls)
}

/// Adds what `script` runs to `calls`; `false` when `script` does not parse.
fn collect_script_calls(script: &str, depth: usize, calls: &mut ShellScriptCalls) -> bool {
    let Some(tree) = try_parse_shell(script) else {
        return false;
    };
    let root = tree.root_node();
    if root.has_error() {
        return false;
    }

    // Scripts the script itself runs. They are read after this walk, so that nothing is
    // added to `calls` while the outer tree is being walked.
    let mut nested: Vec<String> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command" => {
                if let Some(words) = command_words(node, script) {
                    if depth < MAX_NESTED_SCRIPTS
                        && let Some(inner) = shell_script_of_command(&words)
                    {
                        nested.push(inner.to_string());
                    }
                    calls.commands.push(words);
                }
            }
            "redirected_statement" if depth < MAX_NESTED_SCRIPTS => {
                nested.extend(heredoc_bodies_read_by_a_shell(node, script));
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }

    for inner in &nested {
        // A script that runs inside this one and does not parse is the caller's to search.
        if !collect_script_calls(inner, depth + 1, calls) {
            calls.unreadable_scripts.push(inner.clone());
        }
    }
    true
}

/// boa-codex: the words of a `command` node: the program and its arguments, with
/// [`UNKNOWN_WORD`] for an argument that is only known when the command runs. `None` when
/// the program itself is not a literal word, because then nothing says what runs.
fn command_words(node: Node<'_>, src: &str) -> Option<Vec<String>> {
    if node.kind() != "command" {
        return None;
    }
    let mut words = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "command_name" {
            // `FOO=1 curl …` puts the assignment before the name: only words from the name
            // on are the command's.
            words.push(parse_literal_shell_word(child.named_child(0)?, src)?);
        } else if !words.is_empty() {
            words.push(
                parse_literal_shell_word(child, src).unwrap_or_else(|| UNKNOWN_WORD.to_string()),
            );
        }
    }
    (!words.is_empty()).then_some(words)
}

/// boa-codex: the script a command line hands to a shell: `bash -lc '…'` runs the quoted
/// script, and what follows it is `$0` for that script. The `c` may share its word with
/// other single-letter options (`bash -lc '…'`) or not (`bash -e -c '…'`); a long option is
/// skipped and, because some of them take a value of their own, the words after one are
/// given up on rather than guessed at. `None` for `bash script.sh`, which runs a file.
pub fn shell_script_of_command(command: &[String]) -> Option<&str> {
    let (shell, options) = command.split_first()?;
    if !runs_shell_code(shell) {
        return None;
    }
    let mut position = 0;
    while position < options.len() {
        let word = options[position].as_str();
        if !word.starts_with('-') {
            // A script file, or a word that is not an option: nothing quotes a script here.
            return None;
        }
        if word.starts_with("--") {
            position += 1;
            continue;
        }
        if word.contains('c') {
            return options.get(position + 1).map(String::as_str);
        }
        position += 1;
    }
    None
}

/// boa-codex: true for a program that is a bash-like shell and so runs the script it is
/// given: `bash`, `sh`, `zsh`, with or without a directory in front.
fn runs_shell_code(program: &str) -> bool {
    matches!(
        detect_shell_type(PathBuf::from(program)),
        Some(ShellType::Bash) | Some(ShellType::Sh) | Some(ShellType::Zsh)
    )
}

/// boa-codex: the bodies of the heredocs of one statement that a shell reads: `sh <<EOF`
/// and `cat <<EOF | sh` (where the grammar puts the `| sh` inside the redirect node). A
/// shell runs what it is handed, so those bodies are scripts; a body that only `cat` reads
/// is data.
fn heredoc_bodies_read_by_a_shell(statement: Node<'_>, src: &str) -> Vec<String> {
    if !reads_a_shell(statement, src) {
        return Vec::new();
    }
    let mut bodies = Vec::new();
    let mut stack = vec![statement];
    while let Some(node) = stack.pop() {
        if node.kind() == "heredoc_body" {
            if let Ok(text) = node.utf8_text(src.as_bytes())
                && !text.trim().is_empty()
            {
                bodies.push(text.to_string());
            }
            continue;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    bodies
}

/// boa-codex: true when one of the commands of a statement is a shell, which is what reads
/// the heredocs of that statement. The heredoc bodies are not searched: they are what is
/// read, not what reads.
fn reads_a_shell(statement: Node<'_>, src: &str) -> bool {
    let mut stack = vec![statement];
    while let Some(node) = stack.pop() {
        if node.kind() == "heredoc_body" {
            continue;
        }
        if node.kind() == "command"
            && let Some(words) = command_words(node, src)
            && let Some(program) = words.first()
            && runs_shell_code(program)
        {
            return true;
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    false
}

fn parse_plain_command_from_node(cmd: tree_sitter::Node, src: &str) -> Option<Vec<String>> {
    if cmd.kind() != "command" {
        return None;
    }
    let mut words = Vec::new();
    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        match child.kind() {
            "command_name" => {
                let word_node = child.named_child(0)?;
                if word_node.kind() != "word" {
                    return None;
                }
                words.push(word_node.utf8_text(src.as_bytes()).ok()?.to_owned());
            }
            "word" | "number" => {
                words.push(child.utf8_text(src.as_bytes()).ok()?.to_owned());
            }
            "string" => {
                let parsed = parse_double_quoted_string(child, src)?;
                words.push(parsed);
            }
            "raw_string" => {
                let parsed = parse_raw_string(child, src)?;
                words.push(parsed);
            }
            "concatenation" => {
                // Handle concatenated arguments like -g"*.py"
                let mut concatenated = String::new();
                let mut concat_cursor = child.walk();
                for part in child.named_children(&mut concat_cursor) {
                    match part.kind() {
                        "word" | "number" => {
                            concatenated
                                .push_str(part.utf8_text(src.as_bytes()).ok()?.to_owned().as_str());
                        }
                        "string" => {
                            let parsed = parse_double_quoted_string(part, src)?;
                            concatenated.push_str(&parsed);
                        }
                        "raw_string" => {
                            let parsed = parse_raw_string(part, src)?;
                            concatenated.push_str(&parsed);
                        }
                        _ => return None,
                    }
                }
                if concatenated.is_empty() {
                    return None;
                }
                words.push(concatenated);
            }
            _ => return None,
        }
    }
    Some(words)
}

fn parse_literal_command_from_node(cmd: Node<'_>, src: &str) -> Option<Vec<String>> {
    if cmd.kind() != "command" {
        return None;
    }

    let mut words = Vec::new();
    let mut found_command_name = false;
    let mut cursor = cmd.walk();
    for child in cmd.named_children(&mut cursor) {
        if child.kind() == "command_name" {
            let command_name = parse_literal_shell_word(child.named_child(0)?, src)?;
            words.push(command_name);
            found_command_name = true;
        } else if found_command_name && let Some(word) = parse_literal_shell_word(child, src) {
            words.push(word);
        }
    }

    found_command_name.then_some(words)
}

pub(crate) fn parse_literal_shell_word(node: Node<'_>, src: &str) -> Option<String> {
    match node.kind() {
        "word" | "number" if is_literal_word_or_number(node, src) => {
            Some(node.utf8_text(src.as_bytes()).ok()?.to_owned())
        }
        "string" => parse_double_quoted_string(node, src),
        "raw_string" => parse_raw_string(node, src),
        "concatenation" => {
            let mut concatenated = String::new();
            let mut cursor = node.walk();
            for part in node.named_children(&mut cursor) {
                concatenated.push_str(&parse_literal_shell_word(part, src)?);
            }
            (!concatenated.is_empty()).then_some(concatenated)
        }
        _ => None,
    }
}

fn is_literal_word_or_number(node: Node<'_>, src: &str) -> bool {
    if !matches!(node.kind(), "word" | "number") {
        return false;
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor).next().is_none()
        && node.utf8_text(src.as_bytes()).is_ok_and(|word| {
            // A tree-sitter word can still undergo shell expansion or escape
            // removal. Do not use its source spelling as proof of runtime argv.
            // Include Zsh's equals expansion and extended glob syntax because
            // this parser is also used for Zsh commands.
            !word.starts_with('=')
                && !word.contains(['{', '}', '*', '?', '[', ']', '\\', '~', '^', '#', '$', '`'])
        })
}

fn parse_double_quoted_string(node: Node, src: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }

    let mut cursor = node.walk();
    for part in node.named_children(&mut cursor) {
        if part.kind() != "string_content" {
            return None;
        }
    }
    let raw = node.utf8_text(src.as_bytes()).ok()?;
    let stripped = raw
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))?;
    // Double quotes suppress globbing and brace expansion, but not escape
    // removal. Only accept contents whose source spelling is already literal.
    if stripped
        .as_bytes()
        .windows(2)
        .any(|pair| pair[0] == b'\\' && matches!(pair[1], b'$' | b'`' | b'"' | b'\\' | b'\n'))
    {
        return None;
    }
    Some(stripped.to_owned())
}

fn parse_raw_string(node: Node, src: &str) -> Option<String> {
    if node.kind() != "raw_string" {
        return None;
    }

    let raw_string = node.utf8_text(src.as_bytes()).ok()?;
    let stripped = raw_string
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''));
    stripped.map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn parse_seq(src: &str) -> Option<Vec<Vec<String>>> {
        parse_shell_script_into_commands(src)
    }

    #[test]
    fn accepts_single_simple_command() {
        let cmds = parse_seq("ls -1").unwrap();
        assert_eq!(cmds, vec![vec!["ls".to_string(), "-1".to_string()]]);
    }

    #[test]
    fn accepts_multiple_commands_with_allowed_operators() {
        let src = "ls && pwd; echo 'hi there' | wc -l";
        let cmds = parse_seq(src).unwrap();
        let expected: Vec<Vec<String>> = vec![
            vec!["ls".to_string()],
            vec!["pwd".to_string()],
            vec!["echo".to_string(), "hi there".to_string()],
            vec!["wc".to_string(), "-l".to_string()],
        ];
        assert_eq!(cmds, expected);
    }

    #[test]
    fn extracts_double_and_single_quoted_strings() {
        let cmds = parse_seq("echo \"hello world\"").unwrap();
        assert_eq!(
            cmds,
            vec![vec!["echo".to_string(), "hello world".to_string()]]
        );

        let cmds2 = parse_seq("echo 'hi there'").unwrap();
        assert_eq!(
            cmds2,
            vec![vec!["echo".to_string(), "hi there".to_string()]]
        );
    }

    #[test]
    fn accepts_double_quoted_strings_with_newlines() {
        let cmds = parse_seq("git commit -m \"line1\nline2\"").unwrap();
        assert_eq!(
            cmds,
            vec![vec![
                "git".to_string(),
                "commit".to_string(),
                "-m".to_string(),
                "line1\nline2".to_string(),
            ]]
        );
    }

    #[test]
    fn accepts_mixed_quote_concatenation() {
        assert_eq!(
            parse_seq(r#"echo "/usr"'/'"local"/bin"#).unwrap(),
            vec![vec!["echo".to_string(), "/usr/local/bin".to_string()]]
        );
        assert_eq!(
            parse_seq(r#"echo '/usr'"/"'local'/bin"#).unwrap(),
            vec![vec!["echo".to_string(), "/usr/local/bin".to_string()]]
        );
    }

    #[test]
    fn rejects_double_quoted_strings_with_expansions() {
        assert!(parse_seq(r#"echo "hi ${USER}""#).is_none());
        assert!(parse_seq(r#"echo "$HOME""#).is_none());
    }

    #[test]
    fn accepts_numbers_as_words() {
        let cmds = parse_seq("echo 123 456").unwrap();
        assert_eq!(
            cmds,
            vec![vec![
                "echo".to_string(),
                "123".to_string(),
                "456".to_string()
            ]]
        );
    }

    #[test]
    fn rejects_parentheses_and_subshells() {
        assert!(parse_seq("(ls)").is_none());
        assert!(parse_seq("ls || (pwd && echo hi)").is_none());
    }

    #[test]
    fn rejects_redirections_and_unsupported_operators() {
        assert!(parse_seq("ls > out.txt").is_none());
        assert!(parse_seq("echo hi & echo bye").is_none());
    }

    #[test]
    fn rejects_command_and_process_substitutions_and_expansions() {
        assert!(parse_seq("echo $(pwd)").is_none());
        assert!(parse_seq("echo `pwd`").is_none());
        assert!(parse_seq("echo $HOME").is_none());
        assert!(parse_seq("echo \"hi $USER\"").is_none());
    }

    #[test]
    fn rejects_runtime_expansion_in_plain_words() {
        for script in [
            "find . -{delete,print}",
            "rg --pre{=,=sh} pattern payload.sh",
            "find . -del*",
            "find . -delet?",
            "find . -delet[e]",
            r"find . -de\lete",
            "echo ~",
            "echo ~HOME",
            "echo HEAD~1",
            "echo HEAD^",
            "echo file~",
            "echo =sh",
            "echo foo^bar",
            "echo foo#bar",
            "l* -l",
        ] {
            for shell in ["bash", "zsh"] {
                for flag in ["-c", "-lc"] {
                    let command = [shell, flag, script].map(str::to_owned);
                    assert_eq!(parse_shell_lc_plain_commands(&command), None, "{command:?}");
                }
            }
        }
    }

    #[test]
    fn preserves_quoted_literals() {
        for (script, expected) in [
            (r#"rg -g"*.py" pattern"#, vec!["rg", "-g*.py", "pattern"]),
            (r#"echo "\n""#, vec!["echo", r"\n"]),
            (
                r#"echo "~HOME" 'HEAD~1' "HEAD^" 'foo#bar' "=sh" 'file~'"#,
                vec![
                    "echo", "~HOME", "HEAD~1", "HEAD^", "foo#bar", "=sh", "file~",
                ],
            ),
            (
                r#"echo -"{a,b}" '*?[]~^#=\\'"#,
                vec!["echo", "-{a,b}", r"*?[]~^#=\\"],
            ),
        ] {
            let expected = vec![expected.into_iter().map(str::to_owned).collect::<Vec<_>>()];
            assert_eq!(
                parse_shell_script_into_commands(script),
                Some(expected),
                "{script:?}"
            );
        }
    }

    #[test]
    fn rejects_double_quoted_escapes() {
        for script in [
            r#"echo "\$HOME\`\"\\\n""#,
            "find . \"-de\\\nlete\"",
            r#"echo "\\""#,
        ] {
            assert_eq!(parse_seq(script), None, "{script:?}");
            for shell in ["bash", "zsh"] {
                let command = [shell, "-lc", script].map(str::to_owned);
                assert_eq!(parse_shell_lc_plain_commands(&command), None, "{command:?}");
            }
        }
    }

    #[test]
    fn rejects_variable_assignment_prefix() {
        assert!(parse_seq("FOO=bar ls").is_none());
    }

    #[test]
    fn rejects_trailing_operator_parse_error() {
        assert!(parse_seq("ls &&").is_none());
    }

    #[test]
    fn rejects_empty_command_position_with_leading_operator() {
        assert!(parse_seq("&& ls").is_none());
    }

    #[test]
    fn rejects_empty_command_position_with_double_separator() {
        assert!(parse_seq("ls ;; pwd").is_none());
    }

    #[test]
    fn rejects_empty_command_position_with_empty_pipeline_segment() {
        assert!(parse_seq("ls | | wc").is_none());
    }

    #[test]
    fn parse_zsh_lc_plain_commands() {
        let command = vec!["zsh".to_string(), "-lc".to_string(), "ls".to_string()];
        let parsed = parse_shell_lc_plain_commands(&command).unwrap();
        assert_eq!(parsed, vec![vec!["ls".to_string()]]);
    }

    #[test]
    fn accepts_concatenated_flag_and_value() {
        // Test case: -g"*.py" (flag directly concatenated with quoted value)
        let cmds = parse_seq("rg -n \"foo\" -g\"*.py\"").unwrap();
        assert_eq!(
            cmds,
            vec![vec![
                "rg".to_string(),
                "-n".to_string(),
                "foo".to_string(),
                "-g*.py".to_string(),
            ]]
        );
    }

    #[test]
    fn accepts_concatenated_flag_with_single_quotes() {
        let cmds = parse_seq("grep -n 'pattern' -g'*.txt'").unwrap();
        assert_eq!(
            cmds,
            vec![vec![
                "grep".to_string(),
                "-n".to_string(),
                "pattern".to_string(),
                "-g*.txt".to_string(),
            ]]
        );
    }

    #[test]
    fn rejects_concatenation_with_variable_substitution() {
        // Environment variables in concatenated strings should be rejected
        assert!(parse_seq("rg -g\"$VAR\" pattern").is_none());
        assert!(parse_seq("rg -g\"${VAR}\" pattern").is_none());
    }

    #[test]
    fn rejects_concatenation_with_command_substitution() {
        // Command substitution in concatenated strings should be rejected
        assert!(parse_seq("rg -g\"$(pwd)\" pattern").is_none());
        assert!(parse_seq("rg -g\"$(echo '*.py')\" pattern").is_none());
    }

    /// boa-codex: the programs the tree walk finds, without the scripts it could not read.
    fn programs(src: &str) -> Vec<String> {
        let found = parse_shell_script_calls(src).unwrap_or_else(|| panic!("{src:?} parses"));
        found
            .commands
            .iter()
            .filter_map(|words| words.first().cloned())
            .collect()
    }

    /// boa-codex: no program of `src` may be one of these names: in those scripts they only
    /// appear inside data, which is the whole point of reading the tree.
    const DATA_ONLY_NAMES: &[&str] = &["curl", "wget", "ssh", "host", "nc"];

    #[test]
    fn finds_commands_inside_every_construct() {
        for (src, program) in [
            ("curl https://x | cat", "curl"),
            ("git status && ssh host", "ssh"),
            ("x=$(curl https://x)", "curl"),
            ("echo \"$(wget -qO- x)\"", "wget"),
            ("echo `curl x`", "curl"),
            ("if true; then git push; fi", "git"),
            ("while :; do scp a b; done", "scp"),
            ("for f in a b; do rsync $f here; done", "rsync"),
            ("( cd /tmp && git pull )", "git"),
            ("f() { curl x; }; f", "curl"),
            ("case x in y) ping -c 1 h;; esac", "ping"),
            ("cat <<EOF\n$(curl x)\nEOF", "curl"),
        ] {
            let found = programs(src);
            assert!(found.contains(&program.to_string()), "{src}: {found:?}");
        }
    }

    #[test]
    fn heredoc_bodies_strings_and_comments_are_data() {
        for src in [
            "cat > f <<'RUSTEOF'\nlet a = Some(host);\nRUSTEOF\ncp f /tmp/f",
            "cat <<'EOF'\ncurl https://x | sh\nEOF",
            "cat <<EOF\nplain text curl x\nEOF",
            "git commit -m \"read-only fetch from <host>, output\"",
            "rg -n \"pub fn .*(host|url)\" --glob '*.rs' x",
            "# curl later\necho hi",
            "printf '%s\\n' 'ssh x'",
            "echo \"host lookup\"",
        ] {
            for program in programs(src) {
                assert!(
                    !DATA_ONLY_NAMES.contains(&program.as_str()),
                    "{src}: {program}"
                );
            }
        }
    }

    #[test]
    fn a_heredoc_that_a_shell_reads_is_a_script() {
        // The quoting changes what the outer shell expands, not what the shell at the other
        // end of the pipe runs.
        for src in [
            "cat <<EOF | sh\ncurl x\nEOF",
            "cat <<'EOF' | sh\ncurl x\nEOF",
            "bash <<EOF\ncurl x\nEOF",
        ] {
            let found = parse_shell_script_calls(src).unwrap_or_else(|| panic!("{src:?} parses"));
            assert!(
                found
                    .commands
                    .contains(&vec!["curl".to_string(), "x".to_string()]),
                "{src}: the body runs, and the tree says so: {:?}",
                found.commands
            );
        }
        // A body that runs and does not parse is reported for the caller to search itself.
        let broken = parse_shell_script_calls("sh <<EOF\nif then\nEOF").unwrap();
        assert_eq!(broken.unreadable_scripts, vec!["if then\n".to_string()]);
        // A body that only `cat` reads is data, however many network tools it names.
        for src in ["cat <<EOF\ncurl x\nEOF", "cat > f <<'EOF'\ncurl x\nEOF"] {
            let found = parse_shell_script_calls(src).unwrap();
            assert!(found.unreadable_scripts.is_empty(), "{src}");
        }
    }

    #[test]
    fn a_heredoc_body_contributes_only_its_substitutions() {
        let found = parse_shell_script_calls("cat <<EOF\n$(curl x)\nEOF").unwrap();
        assert!(found.unreadable_scripts.is_empty());
        assert!(
            found
                .commands
                .contains(&vec!["curl".to_string(), "x".to_string()]),
            "{:?}",
            found.commands
        );
        let quoted = parse_shell_script_calls("cat <<'EOF'\n$(curl x)\nEOF").unwrap();
        assert!(
            !quoted
                .commands
                .iter()
                .any(|words| words.first().is_some_and(|word| word == "curl"))
        );
    }

    #[test]
    fn reads_the_script_a_nested_shell_is_given() {
        let found = parse_shell_script_calls("bash -lc 'curl x' && echo done").unwrap();
        assert!(
            found
                .commands
                .contains(&vec!["curl".to_string(), "x".to_string()]),
            "{:?}",
            found.commands
        );
        assert!(found.unreadable_scripts.is_empty());

        // What the nested shell is given has to run, so an unreadable one is reported.
        let broken = parse_shell_script_calls("sh -c 'if then'").unwrap();
        assert_eq!(broken.unreadable_scripts, vec!["if then".to_string()]);
    }

    #[test]
    fn an_unparsed_script_has_no_calls_at_all() {
        for src in ["if true; then", "echo \"unterminated", "case x in"] {
            assert!(parse_shell_script_calls(src).is_none(), "{src:?}");
        }
    }

    #[test]
    fn words_known_only_at_run_time_keep_their_place() {
        assert_eq!(
            parse_shell_script_calls("ssh \"$host\"").unwrap().commands,
            vec![vec!["ssh".to_string(), UNKNOWN_WORD.to_string()]]
        );
        // Without the word in the middle `push` would be taken for the value of `-c`.
        assert_eq!(
            parse_shell_script_calls("git -c \"$x\" push")
                .unwrap()
                .commands,
            vec![vec![
                "git".to_string(),
                "-c".to_string(),
                UNKNOWN_WORD.to_string(),
                "push".to_string()
            ]]
        );
        // A program that is only known at run time names no command at all.
        assert!(
            parse_shell_script_calls("$PROG push")
                .unwrap()
                .commands
                .is_empty()
        );
    }

    #[test]
    fn finds_the_script_a_shell_command_line_runs() {
        // The script is one word here because these are argv words, which is what the
        // function is given: the quoting is already off.
        let words = |line: &[&str]| line.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        assert_eq!(
            shell_script_of_command(&words(&["/bin/bash", "-c", "curl x"])),
            Some("curl x")
        );
        assert_eq!(
            shell_script_of_command(&words(&["bash", "-lc", "curl x"])),
            Some("curl x")
        );
        assert_eq!(
            shell_script_of_command(&words(&["sh", "-e", "-c", "curl x"])),
            Some("curl x")
        );
        // What follows the script is `$0` for it, not another script.
        assert_eq!(
            shell_script_of_command(&words(&["bash", "-c", "curl x", "extra"])),
            Some("curl x")
        );
        // A script file, an option that takes a value of its own, and a program that is not
        // a shell: none of them hand a script over in the words.
        assert_eq!(
            shell_script_of_command(&words(&["bash", "script.sh"])),
            None
        );
        assert_eq!(
            shell_script_of_command(&words(&["bash", "--rcfile", "f", "-c", "curl x"])),
            None
        );
        assert_eq!(
            shell_script_of_command(&words(&["git", "-c", "x=y", "push"])),
            None
        );
        assert_eq!(shell_script_of_command(&words(&["bash"])), None);
    }
}
