//! boa-codex: asking the user about paths outside the launch directory.

use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use codex_protocol::cwd_confinement;
use codex_protocol::error::CodexErr;
use codex_protocol::error::SandboxErr;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::PermissionProfile;
use codex_protocol::request_permissions::RequestPermissionProfile;
use codex_sandboxing::policy_transforms::effective_permission_profile;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use tokio_util::sync::CancellationToken;

use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::handlers::request_permissions::PreparedPermissionRequest;
use crate::tools::sandboxing::ToolCtx;
use crate::tools::sandboxing::ToolError;
use crate::unified_exec::UnifiedExecError;
use crate::unified_exec::UnifiedExecProcess;

/// How many times one command may be re-run after the user approves a path.
pub(crate) const MAX_ROUNDS: usize = 5;

const DENIAL_PHRASES: &[&str] = &[
    "Operation not permitted",
    "Permission denied",
    "Read-only file system",
];

/// While confined, gives a command up to its yield time to finish so that a
/// failure caused by the sandbox is seen while it can still be re-run. Returns
/// the process, or its denial, and how long was spent waiting.
pub(crate) async fn wait_for_denial(
    process: UnifiedExecProcess,
    yield_time_ms: u64,
    cancellation_token: &CancellationToken,
) -> (Result<UnifiedExecProcess, ToolError>, Duration) {
    if cwd_confinement::active().is_none() {
        return (Ok(process), Duration::ZERO);
    }
    let start = Instant::now();
    let exited = process.cancellation_token();
    tokio::select! {
        _ = exited.cancelled() => {}
        _ = cancellation_token.cancelled() => {}
        _ = tokio::time::sleep(Duration::from_millis(yield_time_ms)) => {}
    }
    let waited = start.elapsed();
    match process.check_for_sandbox_denial().await {
        Ok(()) => (Ok(process), waited),
        Err(UnifiedExecError::SandboxDenied { output, .. }) => {
            let denied = SandboxErr::Denied {
                output: Box::new(output),
                network_policy_decision: None,
            };
            (Err(ToolError::Codex(CodexErr::Sandbox(denied))), waited)
        }
        Err(err) => (Err(ToolError::Rejected(err.to_string())), waited),
    }
}

/// Keeps paths the user approved for the rest of the session.
pub(crate) fn remember(
    session: &Session,
    environment_id: &str,
    permissions: &AdditionalPermissionProfile,
) {
    // The network is approved command by command, never for the session, and neither are
    // the files that go with it: the ssh login and cargo's download caches.
    let run_only = crate::tools::network_gate::run_only_grants();
    let file_system = permissions.file_system.clone().and_then(|mut file_system| {
        file_system
            .entries
            .retain(|entry| !run_only.iter().any(|grants| grants.entries.contains(entry)));
        (!file_system.entries.is_empty()).then_some(file_system)
    });
    let permissions = AdditionalPermissionProfile {
        network: None,
        file_system,
        ..permissions.clone()
    };
    if cwd_confinement::active().is_some() && permissions.file_system.is_some() {
        session
            .services
            .record_granted_permissions(environment_id, permissions);
    }
}

/// Asks the user about the first path in `output` that `profile` does not allow.
/// Returns the grant if one was approved.
pub(crate) async fn ask_for_blocked_paths(
    tool_ctx: &ToolCtx,
    environment: &TurnEnvironment,
    cwd: &PathUri,
    profile: &PermissionProfile,
    output: &str,
    round: usize,
) -> Option<AdditionalPermissionProfile> {
    cwd_confinement::active()?;
    let cwd = cwd.to_abs_path().ok()?;
    let granted = tool_ctx
        .step_context
        .turn
        .granted_permissions(&environment.selection.environment_id);
    let policy =
        effective_permission_profile(profile, granted.as_ref()).file_system_sandbox_policy();
    let limits = OfferLimits::for_command(cwd.as_path());
    let (path, write) = blocked_paths(output, cwd.as_path(), &limits)
        .into_iter()
        .filter(|path| !is_shell_startup_file(path.as_path()))
        .find_map(|path| {
            let readable = policy.can_read_local_path_with_cwd(path.as_path(), cwd.as_path());
            let writable = policy.can_write_local_path_with_cwd(path.as_path(), cwd.as_path());
            // A path that cannot be read is offered for reading first; only after that
            // answer can a later round ask for writing the same file.
            let missing = path.as_path().symlink_metadata().is_err();
            (!readable || !writable).then_some((path, offer_write(readable, missing)))
        })?;
    ask(
        &tool_ctx.session,
        &tool_ctx.step_context,
        environment,
        format!("{}-outside-{round}", tool_ctx.call_id),
        path,
        write,
        tool_ctx.cancellation_token.clone(),
    )
    .await
}

/// Asks before an in-process tool reads `path`, and returns every grant in force.
pub(crate) async fn ensure_readable(
    session: &Arc<Session>,
    step_context: &Arc<StepContext>,
    environment: &TurnEnvironment,
    path: &PathUri,
    call_id: &str,
    cancellation_token: CancellationToken,
) -> Option<AdditionalPermissionProfile> {
    let environment_id = &environment.selection.environment_id;
    let granted = step_context.turn.granted_permissions(environment_id);
    if cwd_confinement::active().is_none() {
        return granted;
    }
    let (Ok(path), Ok(cwd)) = (path.to_abs_path(), environment.cwd().to_abs_path()) else {
        return granted;
    };
    let readable = effective_permission_profile(environment.permission_profile(), granted.as_ref())
        .file_system_sandbox_policy()
        .can_read_local_path_with_cwd(path.as_path(), cwd.as_path());
    if readable {
        return granted;
    }
    ask(
        session,
        step_context,
        environment,
        format!("{call_id}-outside"),
        path,
        /*write*/ false,
        cancellation_token,
    )
    .await;
    step_context.turn.granted_permissions(environment_id)
}

async fn ask(
    session: &Arc<Session>,
    step_context: &Arc<StepContext>,
    environment: &TurnEnvironment,
    call_id: String,
    path: AbsolutePathBuf,
    write: bool,
    cancellation_token: CancellationToken,
) -> Option<AdditionalPermissionProfile> {
    let verb = if write { "write to" } else { "read" };
    let reason = format!(
        "Outside the working directory: {verb} {}",
        path.as_path().display()
    );
    let paths = Some(vec![path]);
    let file_system = if write {
        FileSystemPermissions::from_read_write_roots(/*read*/ None, paths)
    } else {
        FileSystemPermissions::from_read_write_roots(paths, /*write*/ None)
    };
    let request = PreparedPermissionRequest {
        environment_id: environment.selection.environment_id.clone(),
        reason: Some(reason),
        permissions: RequestPermissionProfile::from(AdditionalPermissionProfile {
            file_system: Some(file_system),
            ..Default::default()
        }),
    };
    let response = session
        .request_permissions_for_environment(step_context, call_id, request, cancellation_token)
        .await?;
    (!response.permissions.is_empty()).then(|| response.permissions.into())
}

/// Login shells try these on every command and carry on without them, so their
/// denials would otherwise be asked about whenever a command fails.
fn is_shell_startup_file(path: &Path) -> bool {
    const NAMES: &[&str] = &[
        ".bash_login",
        ".bash_profile",
        ".bashrc",
        ".profile",
        ".zlogin",
        ".zprofile",
        ".zshenv",
        ".zshrc",
    ];
    std::env::var_os("HOME").is_some_and(|home| path.parent() == Some(Path::new(&home)))
        && path
            .file_name()
            .is_some_and(|name| NAMES.iter().any(|startup| name == *startup))
}

/// Whether the offer for a blocked path asks to write it. A path whose read was refused is
/// never offered for writing: the read comes first, and the write only after the user has
/// answered it. A file that does not exist yet can only have been refused a write.
fn offer_write(readable: bool, missing: bool) -> bool {
    readable || missing
}

/// What a path offer must not reach, beside the path itself: the launch directories and
/// the user's home. Taken from the process for a real command, and given by the test for
/// `resolve`, which reads no environment of its own.
#[derive(Debug, Clone, Default)]
struct OfferLimits {
    home: Option<PathBuf>,
    roots: Vec<PathBuf>,
}

impl OfferLimits {
    fn for_command(cwd: &Path) -> Self {
        let mut roots: Vec<PathBuf> = cwd_confinement::active()
            .map(|confinement| {
                confinement
                    .roots()
                    .iter()
                    .map(|root| root.as_path().to_path_buf())
                    .collect()
            })
            .unwrap_or_default();
        if !roots.iter().any(|root| root == cwd) {
            roots.push(cwd.to_path_buf());
        }
        Self {
            home: std::env::var_os("HOME").map(PathBuf::from),
            roots,
        }
    }
}

/// Paths named by "permission denied" lines in a command's output that an offer may be
/// made for; see [`resolve`].
fn blocked_paths(output: &str, cwd: &Path, limits: &OfferLimits) -> Vec<AbsolutePathBuf> {
    let mut paths = Vec::new();
    for line in output.lines() {
        let Some((position, phrase)) = DENIAL_PHRASES
            .iter()
            .find_map(|phrase| line.find(phrase).map(|position| (position, phrase)))
        else {
            continue;
        };
        // Quoted paths (git, python), else the field before the message
        // (`cat: path: Operation not permitted`) or after it.
        let mut candidates: Vec<&str> = line.split(['\'', '"']).skip(1).step_by(2).collect();
        if candidates.is_empty() {
            let before = line[..position].trim_end_matches([' ', ':']);
            candidates.extend(before.rsplit(": ").next());
            candidates.push(line[position + phrase.len()..].trim_start_matches([' ', ':']));
        }
        for candidate in candidates {
            let Some(path) = resolve(candidate.trim(), cwd, limits) else {
                continue;
            };
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

/// Resolves `candidate` to the one file an offer may be made for. `None` rejects it, when
/// the text names:
///
/// - a folder (`cat: ~/.ssh: Operation not permitted` names the folder, and an offer for
///   a folder covers every file inside it, so the model's error output would buy a
///   directory with one answer); the same limit that binds the "whole folder" answer, and
///   a folder directly below the root (`/etc`, `/tmp`) is refused for the same reason;
/// - the user's home or a folder above a launch directory, compared on the resolved path
///   and without case, so that `/users/<name>` is `$HOME` on a case-insensitive file
///   system even when `$HOME` was spelled `/Users/<name>`;
/// - text that is not a path, or a path whose folder does not exist.
fn resolve(candidate: &str, cwd: &Path, limits: &OfferLimits) -> Option<AbsolutePathBuf> {
    // Apple's `xcrun` shims (git, cc) report a failed write to a throwaway,
    // randomly named cache file before the error that matters; never ask for it.
    if candidate.is_empty() || candidate.starts_with('(') || candidate.contains("/xcrun_db") {
        return None;
    }
    let home = || limits.home.clone();
    let path = match candidate {
        "~" | "~/" => home()?,
        _ => match candidate.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => cwd.join(candidate),
        },
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            other => normalized.push(other),
        }
    }
    // Where the text really points: a folder named through a symbolic link is the folder
    // it points at, so no link can carry the offer out of the checks below.
    let resolved = cwd_confinement::resolve_as_far_as_it_exists(&normalized)?;
    // One file, never a folder, however the message spelled it.
    if resolved.is_dir() {
        return None;
    }
    // The limit the answer to a permission request is held to as well: never the root or a
    // folder directly below it, never the home directory or anything above it, never a
    // folder above a launch directory. One answer would open everything below.
    if cwd_confinement::too_broad_write_target_with(&resolved, limits.home.clone(), &limits.roots) {
        return None;
    }
    // The folder it names has to be a folder, so that text which is not a path at all is
    // not offered. This runs in Codex itself, outside the command sandbox.
    normalized
        .parent()?
        .symlink_metadata()
        .ok()?
        .is_dir()
        .then_some(())?;
    AbsolutePathBuf::from_absolute_path(resolved).ok()
}

#[cfg(test)]
#[path = "outside_access_tests.rs"]
mod tests;
