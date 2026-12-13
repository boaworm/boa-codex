//! boa-codex (classifier): what `core` tells the command classifier about the session.
//!
//! [`risk_context`] builds the [`RiskContext`] for one approval request. Nothing here may
//! block an approval or fail one: the git lookup runs on a blocking thread with a short
//! timeout, and every error leaves the set it was building empty. An empty set makes the
//! verdict more cautious, never weaker.

use std::collections::HashSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::time::Duration;

use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_shell_command::risk::RiskContext;
use codex_utils_path_uri::PathUri;

use crate::session::session::Session;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::turn_diff_tracker::TurnDiffTracker;

/// How long the git lookup may take before the classifier gives up on the tracked set. An
/// approval must not wait on a repository.
const GIT_TIMEOUT: Duration = Duration::from_millis(400);

/// The classifier's view of the session for a command that runs in `cwd`.
#[allow(dead_code)]
pub(crate) async fn risk_context(
    session: &Session,
    turn_context: &TurnContext,
    cwd: &Path,
) -> RiskContext {
    // `cwd` is the directory THIS command runs in, which the model chooses with its `workdir`
    // argument; the launch directory is the session's own, and the two differ whenever the model
    // asks for a workdir. A new file is only a safe write inside the launch directory, so this
    // must never fall back to the command's cwd.
    let launch_dir = launch_dir(turn_context);
    let writable_roots = writable_roots(turn_context, launch_dir.as_deref());
    RiskContext {
        cwd: cwd.to_path_buf(),
        writable_roots,
        launch_dir,
        home: home_dir(),
        created_this_session: created_this_session(session, turn_context).await,
        tracked: tracked_files(cwd).await,
    }
}

/// The directory the session was launched in: the working directory of the turn environment that
/// runs on this machine, or `Config::cwd` when no local environment is ready — which is built from
/// that same selection, and from the directory the session was configured in when the environment
/// names none. Both come from the session's own configuration and are fixed when the turn is built,
/// so a tool call cannot move them. It *can* move the command it asks for: an absolute `workdir`
/// replaces this path outright, which is exactly why the two are kept apart here.
///
/// The legacy `TurnContext::cwd` is deliberately not used: it names the *primary* environment's
/// directory, and a primary can be a remote machine whose paths mean nothing on this one.
fn launch_dir(turn_context: &TurnContext) -> Option<PathBuf> {
    Some(
        local_environment(turn_context)
            .and_then(|environment| environment.cwd().to_abs_path().ok())
            .map(|dir| dir.to_path_buf())
            .unwrap_or_else(|| turn_context.config.cwd.to_path_buf()),
    )
}

/// The first of this turn's ready environments that runs on this machine: the one a local command
/// writes in. A session with only remote environments, or one whose environment is still starting,
/// has none.
fn local_environment(turn_context: &TurnContext) -> Option<&TurnEnvironment> {
    turn_context
        .initial_environments
        .turn_environments()
        .find(|environment| !environment.environment().is_remote())
}

/// The roots a write may land in without opening anything new: the launch directory first, then
/// the folders the file-system policy and the workspace have already opened up. Those later
/// entries are what `WriteKind::OutsideOpenedUp` is made of.
///
/// Full access, an external sandbox, or a policy that cannot be projected names no extra root at
/// all, which leaves a write outside the launch directory an ordinary outside write.
fn writable_roots(turn_context: &TurnContext, launch_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(launch_dir) = launch_dir else {
        return Vec::new();
    };
    let workspace_roots: Vec<PathUri> = match local_environment(turn_context) {
        Some(environment) => environment.workspace_roots().to_vec(),
        // The session's own folders, the same layer `Config::cwd` came from.
        None => turn_context
            .config
            .workspace_roots
            .iter()
            .map(PathUri::from_abs_path)
            .collect(),
    };
    opened_roots(
        &file_system_policy(turn_context),
        launch_dir,
        &workspace_roots,
    )
}

/// The same question asked of parts that can be read without a turn: the policy's own writable
/// roots and the workspace folders, with the launch directory first because the classifier reads
/// it from there when nothing better is known.
fn opened_roots(
    policy: &FileSystemSandboxPolicy,
    launch_dir: &Path,
    workspace_roots: &[PathUri],
) -> Vec<PathBuf> {
    let mut roots = vec![launch_dir.to_path_buf()];
    if !policy.has_full_disk_write_access() {
        roots.extend(
            policy
                .get_writable_roots_with_cwd(launch_dir)
                .into_iter()
                .map(|root| root.root.to_path_buf()),
        );
        roots.extend(
            workspace_roots
                .iter()
                .filter_map(|root| root.to_abs_path().ok())
                .map(|root| root.to_path_buf()),
        );
    }
    without_repeats(roots)
}

/// This turn's file-system rules, from the environment that runs locally when there is one.
fn file_system_policy(turn_context: &TurnContext) -> FileSystemSandboxPolicy {
    match local_environment(turn_context) {
        Some(environment) => environment
            .permission_profile()
            .file_system_sandbox_policy(),
        None => turn_context
            .permission_profile()
            .file_system_sandbox_policy(),
    }
}

/// The same roots, in order, with the repeats the policy and the workspace share removed. The
/// launch directory stays first, because the classifier reads it from there when it has no
/// better answer.
fn without_repeats(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .filter(|root| seen.insert(root.clone()))
        .collect()
}

/// The directory the shell's `~` stands for. Bash reads `$HOME` for that, so this does too;
/// unknown leaves a `~/notes` target unreadable, which is the cautious answer.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The files added by `apply_patch` during this session, as far as the classifier can tell.
///
/// core keeps no session-wide list of what `apply_patch` created: the turn diff tracker is
/// built for one turn and dropped when that turn ends. So the session record is what the
/// session's own turns have handed it — this turn's additions, plus every earlier turn in which
/// an exec approval was requested and this function ran. A turn that never asked for an
/// approval is not recorded, and a file it created then reads as a file that was already there:
/// more cautious, never weaker.
///
/// The patch text in the model history is deliberately not read for this. Its paths are
/// relative to the working directory of the turn that wrote them, which history does not
/// record, and guessing that directory could call a file that was already there one this
/// session created — the one error this classifier must not make.
async fn created_this_session(session: &Session, turn_context: &TurnContext) -> HashSet<PathBuf> {
    let store = session
        .services
        .thread_extension_data
        .get_or_init(CreatedFiles::default);
    for path in added_this_turn(turn_context).await {
        store.record(path);
    }
    store.paths()
}

/// What this turn's `apply_patch` calls added, as absolute local paths. A file added in a
/// different kind of environment is not one this local command could overwrite.
async fn added_this_turn(turn_context: &TurnContext) -> Vec<PathBuf> {
    let Some(tracker) = turn_context
        .extension_data
        .get::<tokio::sync::Mutex<TurnDiffTracker>>()
    else {
        return Vec::new();
    };
    let added = {
        let tracker = tracker.lock().await;
        tracker.added_paths()
    };
    added
        .into_iter()
        // A file another environment created says nothing about this machine.
        .filter(|(environment, _)| created_locally(environment))
        .filter_map(|(_, path)| path.to_abs_path().ok())
        .map(|path| path.to_path_buf())
        .collect()
}

/// True for the environment a local command runs in. `apply_patch` leaves the id empty when
/// the session names no environments at all, and names the local one otherwise.
fn created_locally(environment_id: &str) -> bool {
    environment_id.is_empty() || environment_id == codex_exec_server::LOCAL_ENVIRONMENT_ID
}

/// What the session has added, kept between turns in the thread's own data.
#[derive(Default)]
struct CreatedFiles {
    paths: Mutex<HashSet<PathBuf>>,
}

impl CreatedFiles {
    fn record(&self, path: PathBuf) {
        self.lock().insert(path);
    }

    fn paths(&self) -> HashSet<PathBuf> {
        self.lock().clone()
    }

    /// A poisoned lock still holds every path that was recorded, which is all this needs.
    fn lock(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        match self.paths.lock() {
            Ok(paths) => paths,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

/// The files git tracks under `cwd`, as absolute paths.
///
/// `git ls-files` prints its paths relative to the directory it runs in, so they resolve
/// against `cwd`. Anything the lookup cannot answer — no repository, no git, a repository that
/// will not answer in time — leaves the set empty, and an inside file then reads as one that
/// was already there rather than one git tracks.
async fn tracked_files(cwd: &Path) -> HashSet<PathBuf> {
    let cwd = cwd.to_path_buf();
    let listing = tokio::task::spawn_blocking(move || list_tracked(&cwd));
    match tokio::time::timeout(GIT_TIMEOUT, listing).await {
        Ok(Ok(paths)) => paths,
        // The lookup failed or outlived the patience of the approval: no tracked set.
        Ok(Err(_)) | Err(_) => HashSet::new(),
    }
}

/// One hardened `git ls-files` for `cwd`, on a blocking thread because git is a process.
/// Any answer other than a full listing is an empty set.
fn list_tracked(cwd: &Path) -> HashSet<PathBuf> {
    // `None` is no git, no repository, or a repository that refused to answer.
    read_tracked(cwd).unwrap_or_default()
}

/// The listing itself: `None` when git could not answer at all.
fn read_tracked(cwd: &Path) -> Option<HashSet<PathBuf>> {
    let git = PathBuf::from("git");
    let args = ["ls-files", "-z"];
    // Repository configuration names filter programs that a worktree command can run. Ask git
    // which ones it has and blank them; when git does not answer the query, the worktree
    // command must not run at all.
    let overrides =
        codex_git_utils::blocking_filter_blanking_for_command(&git, cwd, &args, /*env*/ None)?;
    let mut command = Command::new(&git);
    command.args(codex_git_utils::hardened_git_args(
        &args,
        codex_git_utils::FsmonitorOverride::Disabled,
        &overrides,
    ));
    // Worktree state, configuration injection and the helper programs a wrapper exports all
    // live in the `GIT_` namespace, and outrank the per-command overrides above.
    codex_git_utils::isolate_git_environment(&mut command);
    // The launch context Codex never hands a child process, the pager and the credential
    // prompt among them.
    codex_protocol::shell_environment::scrub_non_inheritable_env_vars(&mut command);
    command.current_dir(cwd).stdin(Stdio::null());
    let output = command.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let mut paths = HashSet::new();
    // NUL-separated, and bytes rather than `String`: a path need not be UTF-8.
    for entry in output.stdout.split(|byte| *byte == b'\0') {
        if entry.is_empty() {
            continue;
        }
        paths.insert(cwd.join(PathBuf::from(OsString::from_vec(entry.to_vec()))));
    }
    Some(paths)
}

#[cfg(test)]
#[path = "risk_context_tests.rs"]
mod tests;
