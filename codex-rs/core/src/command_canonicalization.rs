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

/// Local patch (M1.7): the scope a "don't ask again for this session" answer covers.
///
/// A plain command is remembered as its program plus subcommand (`git status`, `cargo check`,
/// `sed`), so the next `sed -i ...` with different arguments does not ask again. Scripts that
/// cannot be tokenized and commands the dangerous-command classifier flags (forced `rm`, ...)
/// keep the exact canonical command, so one answer never widens to them.
pub(crate) fn session_approval_scope(command: &[String]) -> Vec<String> {
    let canonical = canonicalize_command_for_approval(command);
    let Some(program) = canonical.first() else {
        return canonical;
    };
    if program == CANONICAL_BASH_SCRIPT_PREFIX
        || program == CANONICAL_POWERSHELL_SCRIPT_PREFIX
        || codex_shell_command::is_dangerous_command::dangerous_command_match(command).is_some()
        || codex_shell_command::is_dangerous_command::dangerous_command_match(&canonical).is_some()
        || codex_shell_command::exact_scope::requires_exact_scope(&canonical)
    {
        return canonical;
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
    scope
}

#[cfg(test)]
#[path = "command_canonicalization_tests.rs"]
mod tests;
