//! boa-codex: what the user told Codex to remember for the rest of a session.
//!
//! Approvals ("yes, always") are enforced by the core; rejections ("no, always") are
//! enforced here, by answering a matching request before the user is asked again. Both are
//! recorded so `/approvals` can list them. Entries belong to one thread, so `/clear`, `/new`
//! and a resumed session start with an empty list, as the approvals themselves do.

use std::sync::Mutex;
use std::sync::PoisonError;

use codex_protocol::ThreadId;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::request_permissions::RequestPermissionProfile;

use crate::exec_command::strip_bash_lc_and_escape;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Verdict {
    Approved,
    Rejected,
}

impl Verdict {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Verdict::Approved => "always allowed",
            Verdict::Rejected => "always refused",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Subject {
    /// A command, in the directory it runs in.
    Command {
        /// `cargo build`, or the whole command line when it is a script.
        scope: String,
        cwd: String,
    },
    /// A path the user opened up (read or write); held by the core.
    Path(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Entry {
    pub(crate) thread_id: ThreadId,
    pub(crate) subject: Subject,
    pub(crate) verdict: Verdict,
}

impl Entry {
    /// The row text; also what the list is sorted by.
    pub(crate) fn title(&self) -> String {
        match &self.subject {
            Subject::Command { scope, cwd } => format!("[{scope}] in {cwd}"),
            Subject::Path(path) => path.clone(),
        }
    }

    /// Only a refusal can be taken back: an approval is held by the core until `/clear`.
    pub(crate) fn removable(&self) -> bool {
        self.verdict == Verdict::Rejected
    }
}

static LEDGER: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn ledger() -> std::sync::MutexGuard<'static, Vec<Entry>> {
    LEDGER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records `entry`, replacing an earlier one for the same subject.
pub(crate) fn remember(entry: Entry) {
    let mut ledger = ledger();
    ledger.retain(|existing| {
        !(existing.thread_id == entry.thread_id && existing.subject == entry.subject)
    });
    ledger.push(entry);
}

pub(crate) fn command_entry(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
    verdict: Verdict,
) -> Entry {
    Entry {
        thread_id,
        subject: Subject::Command {
            scope: scope_of(command),
            cwd: cwd.to_string(),
        },
        verdict,
    }
}

/// What the user decided for this command in this directory, if anything.
pub(crate) fn lookup_command(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
) -> Option<Verdict> {
    let subject = Subject::Command {
        scope: scope_of(command),
        cwd: cwd.to_string(),
    };
    ledger()
        .iter()
        .find(|entry| entry.thread_id == thread_id && entry.subject == subject)
        .map(|entry| entry.verdict)
}

/// The entries of one thread, alphabetically.
pub(crate) fn entries(thread_id: ThreadId) -> Vec<Entry> {
    let mut entries: Vec<Entry> = ledger()
        .iter()
        .filter(|entry| entry.thread_id == thread_id)
        .cloned()
        .collect();
    entries.sort_by_cached_key(|entry| (entry.title().to_lowercase(), entry.title()));
    entries
}

/// Takes back a refusal. Returns false for anything else.
pub(crate) fn remove(entry: &Entry) -> bool {
    if !entry.removable() {
        return false;
    }
    let mut ledger = ledger();
    let before = ledger.len();
    ledger.retain(|existing| existing != entry);
    ledger.len() != before
}

/// Rows like `read /usr/share` for the paths a permission request opens up.
pub(crate) fn path_grants(permissions: &RequestPermissionProfile) -> Vec<String> {
    let Some(file_system) = &permissions.file_system else {
        return Vec::new();
    };
    file_system
        .entries
        .iter()
        .filter_map(|entry| {
            let FileSystemPath::Path { path } = &entry.path else {
                return None;
            };
            let word = match entry.access {
                FileSystemAccessMode::Read => "read",
                FileSystemAccessMode::Write => "write",
                _ => return None,
            };
            Some(format!(
                "{word} {}",
                path.to_abs_path().ok()?.as_path().display()
            ))
        })
        .collect()
}

/// How a prompt names what "don't ask again" covers: `[cargo build]`, `[rm -fR tmp]`, or
/// `this exact command` when the command line is too long to show.
pub(crate) fn scope_label(command: &[String]) -> String {
    let scope = scope_of(command);
    if scope.chars().count() > 60 || scope.contains('\n') {
        "this exact command".to_string()
    } else {
        format!("[{scope}]")
    }
}

/// What "don't ask again in this session" covers for `command`: `cargo build` for a plain
/// command, or the whole command line for a script (pipes, redirects, substitutions, ...).
/// The first form mirrors `session_approval_scope` in codex-core, which decides what the
/// core actually remembers.
pub(crate) fn scope_of(command: &[String]) -> String {
    session_scope_label(command).unwrap_or_else(|| strip_bash_lc_and_escape(command))
}

/// `Some("cargo build")` when only the program and subcommand are remembered, `None` when
/// the exact command line is (a script, or a command such as `rm -r tmp` that must not
/// cover `rm -r src`).
pub(crate) fn session_scope_label(command: &[String]) -> Option<String> {
    use codex_shell_command::bash::extract_bash_command;
    use codex_shell_command::bash::parse_shell_lc_plain_commands;
    use codex_shell_command::is_dangerous_command::dangerous_command_match;
    use codex_shell_command::powershell::extract_powershell_command;

    let canonical = match parse_shell_lc_plain_commands(command) {
        Some(mut commands) if commands.len() == 1 => commands.remove(0),
        _ if extract_bash_command(command).is_some()
            || extract_powershell_command(command).is_some() =>
        {
            return None;
        }
        _ => command.to_vec(),
    };
    if dangerous_command_match(command).is_some()
        || dangerous_command_match(&canonical).is_some()
        || codex_shell_command::exact_scope::requires_exact_scope(&canonical)
    {
        return None;
    }
    let program = std::path::Path::new(canonical.first()?)
        .file_name()?
        .to_str()?
        .to_string();
    let subcommand = canonical.get(1).filter(|word| {
        !word.is_empty()
            && !word.starts_with('-')
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    Some(match subcommand {
        Some(subcommand) => format!("{program} {subcommand}"),
        None => program,
    })
}

#[cfg(test)]
#[path = "approval_ledger_tests.rs"]
mod tests;
