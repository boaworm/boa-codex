use codex_shell_command::bash::extract_bash_command;
use codex_shell_command::bash::parse_shell_lc_plain_commands;
use codex_shell_command::powershell::extract_powershell_command;

const CANONICAL_BASH_SCRIPT_PREFIX: &str = "__codex_shell_script__";
const CANONICAL_POWERSHELL_SCRIPT_PREFIX: &str = "__codex_powershell_script__";

/// Canonicalize command argv for approval-cache matching.
///
/// This keeps approval decisions stable across wrapper-path differences (for
/// example `/bin/bash -lc` vs `bash -lc`) and across shell wrapper tools while
/// preserving exact script text for complex scripts where we cannot safely
/// recover a tokenized command sequence.
pub(crate) fn canonicalize_command_for_approval(command: &[String]) -> Vec<String> {
    if let Some(commands) = parse_shell_lc_plain_commands(command)
        && let [single_command] = commands.as_slice()
    {
        return single_command.clone();
    }

    if let Some((_shell, script)) = extract_bash_command(command) {
        let shell_mode = command.get(1).cloned().unwrap_or_default();
        return vec![
            CANONICAL_BASH_SCRIPT_PREFIX.to_string(),
            shell_mode,
            script.to_string(),
        ];
    }

    if let Some((_shell, script)) = extract_powershell_command(command) {
        return vec![
            CANONICAL_POWERSHELL_SCRIPT_PREFIX.to_string(),
            script.to_string(),
        ];
    }

    command.to_vec()
}

/// First word of a scope that stands for one exact command line. A tool scope is the
/// leading words of a command (`["aws", "ssm"]`); the marker keeps an exact scope such as
/// `rm -r tmp` from ever being read as the prefix of another command.
const EXACT_SCOPE_MARKER: &str = "__boa_exact_command__";

/// The scope that covers `command` and nothing else.
pub(crate) fn exact_approval_scope(command: &[String]) -> Vec<String> {
    std::iter::once(EXACT_SCOPE_MARKER.to_string())
        .chain(canonicalize_command_for_approval(command))
        .collect()
}

/// True for a scope that stands for one exact command line rather than for a tool.
pub(crate) fn is_exact_scope(scope: &[String]) -> bool {
    scope.first().is_some_and(|word| word == EXACT_SCOPE_MARKER)
}

/// Local patch (M1.7): the scopes a plain "don't ask again for this session" answer covers,
/// one per tool the command runs.
///
/// A tool is remembered as its program plus subcommand (`git status`, `aws ssm`, `sed`), so
/// the next `sed -i ...` with different arguments does not ask again, and a script is
/// remembered as the tools in it (`codex_shell_command::session_scope`). A command that
/// cannot be read that way, or that the dangerous-command classifier or the exact-scope
/// list flags (forced `rm`, `sudo`, ...), keeps the exact command as its only scope, so
/// one answer never widens to it.
///
/// `escalated` is a command that runs outside the sandbox. Nothing confines it, so there a
/// script and an interpreter (`python3`, `bash`) stay exact as well.
///
/// `network` says that the command runs with the network; see
/// `codex_shell_command::session_scope::session_tool_uses`.
pub(crate) fn session_approval_scopes(
    command: &[String],
    escalated: bool,
    network: bool,
) -> Vec<Vec<String>> {
    if !escalated {
        return codex_shell_command::session_scope::session_tool_scopes(command, network)
            .unwrap_or_else(|| vec![exact_approval_scope(command)]);
    }
    let canonical = canonicalize_command_for_approval(command);
    let Some(program) = canonical.first() else {
        return vec![exact_approval_scope(command)];
    };
    if program == CANONICAL_BASH_SCRIPT_PREFIX
        || program == CANONICAL_POWERSHELL_SCRIPT_PREFIX
        || codex_shell_command::is_dangerous_command::dangerous_command_match(command).is_some()
        || codex_shell_command::is_dangerous_command::dangerous_command_match(&canonical).is_some()
        || codex_shell_command::exact_scope::requires_exact_scope(&canonical)
        || codex_shell_command::exact_scope::runs_given_code(&canonical)
    {
        return vec![exact_approval_scope(command)];
    }
    let mut scope = vec![program.clone()];
    if let Some(subcommand) = canonical.get(1)
        && !subcommand.is_empty()
        && subcommand
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !subcommand.starts_with('-')
    {
        scope.push(subcommand.clone());
    }
    vec![scope]
}

#[cfg(test)]
#[path = "command_canonicalization_tests.rs"]
mod tests;
