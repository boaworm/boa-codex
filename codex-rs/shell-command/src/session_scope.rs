//! boa-codex: what a "don't ask again" answer covers for a command.
//!
//! The answer is remembered per tool, not per command line: `aws ssm` for
//! `aws ssm send-command --instance-ids ...`, and `aws ssm` plus `python3` for a script
//! that runs both. A later command is covered when every tool it runs has been approved,
//! so the same handful of tools in a new pipeline, loop or `cd x && ...` does not ask
//! again.
//!
//! A script is read with the bash grammar and every command in it counts, also inside
//! loops, substitutions and subshells. Whatever cannot be read for certain falls back to
//! the exact command line: a program named by a variable, a redirect to a computed
//! target, a changed `PATH`, a shell function, and the programs
//! [`crate::exact_scope`] keeps exact (`rm`, `mv`, `sudo`, `curl`, ...).
//!
//! The core (what is remembered) and the TUI (what the prompt says is remembered) both
//! call [`session_tool_scopes`], so they cannot drift apart.

use tree_sitter::Node;

use crate::bash::extract_bash_command;
use crate::bash::parse_literal_shell_word;
use crate::bash::try_parse_shell;
use crate::exact_scope::has_subcommands;
use crate::exact_scope::requires_exact_scope;
use crate::exact_scope::runs_given_code;
use crate::is_dangerous_command::dangerous_command_match;
use crate::powershell::extract_powershell_command;

/// Shell builtins and read-only filters that neither run another program nor change
/// anything. A script is not asked about for these alone when it also runs a real tool.
const HARMLESS: &[&str] = &[
    "cd", "echo", "printf", "true", "false", ":", "test", "[", "pwd", "export", "set", "unset",
    "read", "sleep", "local", "declare", "break", "continue", "exit", "return", "wait", "shift",
    "cat", "head", "tail", "wc", "cut", "tr", "uniq", "grep", "seq", "date", "basename", "dirname",
    "ls",
];

/// Variables that change which program a name runs, or what it loads on the way.
const EXEC_VARIABLES: &[&str] = &[
    "PATH",
    "IFS",
    "ENV",
    "BASH_ENV",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PERL5LIB",
    "PERL5OPT",
    "RUBYLIB",
    "RUBYOPT",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXEC_PATH",
];

/// The tools a "don't ask again" answer for `command` covers, each as `[program]` or
/// `[program, subcommand]`, in the order they appear. `None` when the answer has to cover
/// the exact command line instead.
pub fn session_tool_scopes(command: &[String]) -> Option<Vec<Vec<String>>> {
    if dangerous_command_match(command).is_some() {
        return None;
    }
    let invocations = match extract_bash_command(command) {
        Some((_, script)) => script_invocations(script)?,
        None if extract_powershell_command(command).is_some() => return None,
        None => {
            let (name, args) = command.split_first()?;
            vec![Invocation {
                name: name.clone(),
                args: args.iter().cloned().map(Some).collect(),
            }]
        }
    };
    let mut tools: Vec<Vec<String>> = Vec::new();
    let mut harmless: Vec<Vec<String>> = Vec::new();
    for invocation in &invocations {
        let scope = invocation.scope()?;
        let list = if HARMLESS.contains(&scope[0].as_str()) {
            &mut harmless
        } else {
            &mut tools
        };
        if !list.contains(&scope) {
            list.push(scope);
        }
    }
    // A command made of harmless words only is still asked about by name.
    let scopes = if tools.is_empty() { harmless } else { tools };
    (!scopes.is_empty()).then_some(scopes)
}

/// How a prompt names the tools: `aws ssm, python3`. Programs are shown without their
/// directory.
pub fn tool_scopes_label(scopes: &[Vec<String>]) -> String {
    scopes
        .iter()
        .map(|scope| {
            let program = scope.first().map(String::as_str).unwrap_or_default();
            let program = std::path::Path::new(program)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(program);
            match scope.get(1) {
                Some(subcommand) => format!("{program} {subcommand}"),
                None => program.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One program being run. A `None` argument is one whose value is only known at run time.
struct Invocation {
    name: String,
    args: Vec<Option<String>>,
}

impl Invocation {
    fn scope(&self) -> Option<Vec<String>> {
        let literal: Vec<String> = std::iter::once(self.name.clone())
            .chain(self.args.iter().flatten().cloned())
            .collect();
        if dangerous_command_match(&literal).is_some() || requires_exact_scope(&literal) {
            return None;
        }
        let dynamic = self.args.iter().any(Option::is_none);
        let family = std::path::Path::new(&self.name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.name);
        // What these two do depends on options anywhere among the arguments
        // (`find -delete`, `git --upload-pack=...`), so all of them must be readable.
        if dynamic && matches!(family, "find" | "git") {
            return None;
        }
        // An interpreter is remembered whole, and a harmless word has no subcommands: the
        // word after `echo` or `printf` is text, which has no place in a prompt label.
        if runs_given_code(&literal) || HARMLESS.contains(&self.name.as_str()) {
            return Some(vec![self.name.clone()]);
        }
        match self.args.first() {
            None => Some(vec![self.name.clone()]),
            Some(None) if has_subcommands(&self.name) => None,
            Some(Some(word)) if looks_like_subcommand(word) => {
                Some(vec![self.name.clone(), word.clone()])
            }
            Some(_) => Some(vec![self.name.clone()]),
        }
    }
}

fn looks_like_subcommand(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Every program `script` runs, or `None` when that cannot be told for certain.
fn script_invocations(script: &str) -> Option<Vec<Invocation>> {
    let tree = try_parse_shell(script)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut invocations = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "command" => invocations.push((node.start_byte(), invocation(node, script)?)),
            // A function gives a name a new meaning for the rest of the script.
            "function_definition" => return None,
            "file_redirect" => {
                if !redirect_target_is_plain(node, script) {
                    return None;
                }
            }
            "variable_assignment" => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|name| name.utf8_text(script.as_bytes()).ok())?;
                if EXEC_VARIABLES.contains(&name) || name.starts_with("DYLD_") {
                    return None;
                }
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    invocations.sort_by_key(|(start, _)| *start);
    Some(
        invocations
            .into_iter()
            .map(|(_, invocation)| invocation)
            .collect(),
    )
}

fn invocation(command: Node<'_>, script: &str) -> Option<Invocation> {
    let mut name = None;
    let mut args = Vec::new();
    let mut cursor = command.walk();
    for child in command.named_children(&mut cursor) {
        match child.kind() {
            "command_name" => name = Some(program_word(child.named_child(0)?, script)?),
            // Checked where the walk meets them.
            "variable_assignment" | "file_redirect" | "heredoc_redirect"
            | "herestring_redirect" => {}
            _ if name.is_some() => args.push(parse_literal_shell_word(child, script)),
            _ => return None,
        }
    }
    Some(Invocation { name: name?, args })
}

/// The program as written, when the shell runs exactly that: a plain or quoted word,
/// or a path under the home directory (`~/bin/tool`).
fn program_word(node: Node<'_>, script: &str) -> Option<String> {
    if node.kind() == "word" {
        let word = node.utf8_text(script.as_bytes()).ok()?;
        let mut cursor = node.walk();
        let plain = node.named_children(&mut cursor).next().is_none()
            && !word.starts_with('=')
            && !word.contains(['{', '}', '*', '?', '[', ']', '\\', '^', '#', '$', '`'])
            && match word.strip_prefix("~/") {
                Some(rest) => !rest.contains('~'),
                None => !word.contains('~'),
            };
        return (plain && !word.is_empty()).then(|| word.to_string());
    }
    parse_literal_shell_word(node, script).filter(|word| !word.is_empty())
}

/// A redirect to a file or descriptor that is written out in the script. Bash opens a
/// connection for `/dev/tcp/host/port`, and a computed target could name one.
fn redirect_target_is_plain(redirect: Node<'_>, script: &str) -> bool {
    let mut cursor = redirect.walk();
    redirect
        .named_children(&mut cursor)
        .filter(|child| child.kind() != "file_descriptor")
        .all(|child| {
            parse_literal_shell_word(child, script)
                .is_some_and(|target| !target.contains("/dev/tcp") && !target.contains("/dev/udp"))
        })
}

#[cfg(test)]
#[path = "session_scope_tests.rs"]
mod tests;
