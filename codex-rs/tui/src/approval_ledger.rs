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
    network: bool,
) -> Entry {
    Entry {
        thread_id,
        subject: Subject::Command {
            scope: scope_of(command, network),
            cwd: cwd.to_string(),
        },
        verdict,
    }
}

/// What an approval for the session remembers, one entry per tool, the way codex-core
/// stores it (`ApprovalAction::session_store_keys`): the default scope of each tool for a
/// plain "don't ask again"; with `prefixes`, the shortest chosen prefix a tool starts
/// with; and the exact command line when there are no prefixes or the command cannot be
/// split into tools.
pub(crate) fn approved_entries(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
    prefixes: Option<&[Vec<String>]>,
    network: bool,
) -> Vec<Entry> {
    use codex_shell_command::session_scope::scope_label;
    use codex_shell_command::session_scope::session_tool_uses;

    let entry = |scope: String| Entry {
        thread_id,
        subject: Subject::Command {
            scope,
            cwd: cwd.to_string(),
        },
        verdict: Verdict::Approved,
    };
    // A pipeline approval is one entry, as core stores it: the `curl` prefix and the
    // verdict it runs up to.
    if let Some(pipe) = prefixes.into_iter().flatten().find(|prefix| {
        prefix.first().is_some_and(|word| {
            codex_shell_command::session_scope::PIPE_MARKERS.contains(&word.as_str())
        })
    }) {
        return vec![entry(pipe_label(pipe))];
    }
    let only_chosen = prefixes.into_iter().flatten().any(|prefix| {
        prefix.as_slice() == [codex_shell_command::session_scope::ONLY_CHOSEN]
    });
    match (session_tool_uses(command, network), prefixes) {
        (Some(uses), None) => uses
            .iter()
            .map(|tool_use| entry(scope_label(&tool_use.default_scope())))
            .collect(),
        (Some(uses), Some(prefixes)) if !prefixes.is_empty() => uses
            .iter()
            .filter_map(|tool_use| {
                let chosen = prefixes
                    .iter()
                    .filter(|prefix| tool_use.starts_with(prefix))
                    .min_by_key(|prefix| prefix.len())
                    .cloned();
                let scope = match (chosen, only_chosen) {
                    (Some(prefix), _) => prefix,
                    (None, false) => tool_use.default_scope(),
                    (None, true) => return None,
                };
                Some(entry(scope_label(&scope)))
            })
            .collect(),
        _ => vec![entry(strip_bash_lc_and_escape(command))],
    }
}

/// How `/approvals` names a pipeline approval: `curl http://localhost:8188/object_info ... |
/// anything, while the classifier says [YES] or [CHECK]`.
fn pipe_label(pipe: &[String]) -> String {
    use codex_shell_command::session_scope::PIPE_IF_CHECK;
    use codex_shell_command::session_scope::PIPE_IF_YES;
    let verdicts = match pipe.first().map(String::as_str) {
        Some(PIPE_IF_YES) => "while the classifier says [YES]",
        Some(PIPE_IF_CHECK) => "while the classifier says [YES] or [CHECK]",
        _ => "whatever the classifier says",
    };
    format!(
        "{} ... | anything, {verdicts}",
        codex_shell_command::session_scope::scope_label(pipe.get(1..).unwrap_or_default())
    )
}

/// The tools of `command` that no approval remembered here covers yet: the ones a prompt
/// is about. All of them when every one looks covered, since the core asked anyway.
/// `None` when the command can only be approved word for word.
pub(crate) fn tools_to_approve(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
    network: bool,
) -> Option<Vec<codex_shell_command::session_scope::ToolUse>> {
    let uses = codex_shell_command::session_scope::session_tool_uses(command, network)?;
    let ledger = ledger();
    let covered = |tool_use: &codex_shell_command::session_scope::ToolUse| {
        (tool_use.min_len..=tool_use.words.len()).any(|length| {
            let subject = Subject::Command {
                scope: codex_shell_command::session_scope::scope_label(
                    &tool_use.words[..length],
                ),
                cwd: cwd.to_string(),
            };
            ledger.iter().any(|entry| {
                entry.thread_id == thread_id
                    && entry.subject == subject
                    && entry.verdict == Verdict::Approved
            })
        })
    };
    let pending: Vec<_> = uses
        .iter()
        .filter(|tool_use| !covered(tool_use))
        .cloned()
        .collect();
    Some(if pending.is_empty() { uses } else { pending })
}

/// Which of `words` are already part of something approved in this directory: one flag
/// per word. The approval that shares the most words with `words` is the one compared
/// with, and it has to be for the same program (the same first word). Words are matched
/// wherever they stand, so an option that moved is still known: with
/// `aws --profile dev ssm` approved, `aws ssm other --profile dev` has only `other` new.
/// All false when nothing approved here is for that program.
pub(crate) fn known_words(thread_id: ThreadId, cwd: &str, words: &[String]) -> Vec<bool> {
    let unknown = vec![false; words.len()];
    let Some(program) = words.first() else {
        return unknown;
    };
    ledger()
        .iter()
        .filter(|entry| entry.thread_id == thread_id && entry.verdict == Verdict::Approved)
        .filter_map(|entry| match &entry.subject {
            Subject::Command { scope, cwd: dir } if dir == cwd => Some(scope),
            _ => None,
        })
        .filter_map(|scope| {
            // A `curl` URL is stored written together; the words compared here are its
            // pieces.
            let is_curl = scope.split(' ').next().is_some_and(|first| {
                codex_shell_command::exact_scope::program_family(first) == "curl"
            });
            let mut approved: Vec<String> = scope
                .split(' ')
                .flat_map(|word| match is_curl {
                    true => codex_shell_command::url_scope::url_into_pieces(word),
                    false => vec![word.to_string()],
                })
                .collect();
            if approved.first() != Some(program) {
                return None;
            }
            // Each approved word accounts for one word of the command.
            let flags: Vec<bool> = words
                .iter()
                .map(|word| {
                    let found = approved.iter().position(|approved| approved == word);
                    found.map(|index| approved.swap_remove(index)).is_some()
                })
                .collect();
            Some(flags)
        })
        .max_by_key(|flags| flags.iter().filter(|known| **known).count())
        .unwrap_or(unknown)
}

/// What the user decided for this command in this directory, if anything.
pub(crate) fn lookup_command(
    thread_id: ThreadId,
    command: &[String],
    cwd: &str,
    network: bool,
) -> Option<Verdict> {
    let subject = Subject::Command {
        scope: scope_of(command, network),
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

/// How a prompt names what "don't ask again" covers: `[cargo build]`, `[aws ssm, python3]`
/// for a script that runs both, `[rm -fR tmp]`, or a description when that is too long to
/// show.
pub(crate) fn scope_label(command: &[String], network: bool) -> String {
    let scope = scope_of(command, network);
    if scope.chars().count() <= 60 && !scope.contains('\n') {
        format!("[{scope}]")
    } else if session_scope_label(command, network).is_some() {
        "the tools in this command".to_string()
    } else {
        "this exact command".to_string()
    }
}

/// What "don't ask again in this session" covers for `command`: the tools it runs
/// (`cargo build`, or `aws ssm, python3` for a script), or the whole command line when it
/// has to be remembered exactly.
///
/// `network` says that the command runs with the network, which is what makes a
/// `NAME=value` in front of it part of what is remembered: the ledger then names the whole
/// command line, as the core does.
pub(crate) fn scope_of(command: &[String], network: bool) -> String {
    session_scope_label(command, network).unwrap_or_else(|| strip_bash_lc_and_escape(command))
}

/// `Some("cargo build")` when the tools are remembered, `None` when the exact command line
/// is (a command such as `rm -r tmp` that must not cover `rm -r src`, or a script that
/// cannot be read for certain). Shares `session_tool_scopes` with codex-core, which decides
/// what is actually remembered.
pub(crate) fn session_scope_label(command: &[String], network: bool) -> Option<String> {
    use codex_shell_command::session_scope::session_tool_scopes;
    use codex_shell_command::session_scope::tool_scopes_label;

    session_tool_scopes(command, network).map(|scopes| tool_scopes_label(&scopes))
}

#[cfg(test)]
#[path = "approval_ledger_tests.rs"]
mod tests;
