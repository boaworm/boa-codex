//! boa-codex: tells an approval prompt where each permission it shows comes from.
//!
//! The permissions a command is approved with are the model's request merged with what
//! was granted earlier and what the network gate adds, so the list grows with the session
//! and a new entry is easy to miss. This sorts them: new, this command only, granted
//! earlier, allowed anyway. It is for display only; nothing here changes what is
//! granted, remembered or run.

use std::path::Path;

use codex_protocol::approvals::FileSystemPermissionOrigin;
use codex_protocol::approvals::PermissionOrigin;
use codex_protocol::approvals::PermissionOrigins;
use codex_protocol::cwd_confinement;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_sandboxing::policy_transforms::effective_permission_profile;
use codex_utils_absolute_path::symlinked_target;
use codex_utils_path_uri::LegacyAppPathString;

use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::network_gate;

fn wants_network(permissions: Option<&AdditionalPermissionProfile>) -> bool {
    permissions
        .and_then(|permissions| permissions.network.as_ref())
        .is_some_and(|network| network.enabled == Some(true))
}

/// The origin of every permission in `shown`.
///
/// `baseline` is the confined profile commands run with when nothing is asked, `granted`
/// the session's and turn's grants, `this_command` what the network gate adds for this
/// run. Whether a path is already allowed is decided by the policy itself, on the
/// baseline and on the baseline with the grants: a requested write counts only where
/// writing is allowed, a read where reading is. Entries that are not plain paths, and
/// denials, get no origin and are shown as they are.
pub(crate) fn classify(
    baseline: &PermissionProfile,
    cwd: &Path,
    granted: Option<&AdditionalPermissionProfile>,
    this_command: Option<&AdditionalPermissionProfile>,
    shown: &AdditionalPermissionProfile,
) -> PermissionOrigins {
    let network = wants_network(Some(shown)).then(|| {
        if baseline.network_sandbox_policy().is_enabled() {
            PermissionOrigin::Default
        } else if wants_network(granted) {
            PermissionOrigin::Session
        } else if wants_network(this_command) {
            PermissionOrigin::ThisCommandOnly
        } else {
            PermissionOrigin::New
        }
    });

    let baseline_policy = baseline.file_system_sandbox_policy();
    let granted_policy =
        effective_permission_profile(baseline, granted).file_system_sandbox_policy();
    let this_command_entries = this_command
        .and_then(|permissions| permissions.file_system.as_ref())
        .map(|file_system| file_system.entries.as_slice())
        .unwrap_or_default();
    let file_system = shown
        .file_system
        .iter()
        .flat_map(|file_system| &file_system.entries)
        .filter_map(|entry| {
            let write = match entry.access {
                FileSystemAccessMode::Read => false,
                FileSystemAccessMode::Write => true,
                FileSystemAccessMode::Deny => return None,
            };
            let FileSystemPath::Path { path } = &entry.path else {
                return None;
            };
            let path = path.to_abs_path().ok()?;
            let allowed = |policy: &codex_protocol::permissions::FileSystemSandboxPolicy| {
                if write {
                    policy.can_write_local_path_with_cwd(path.as_path(), cwd)
                } else {
                    // A read reaches wherever the path opens, so a link out of the launch
                    // directory is new even though its name is already allowed: decide on
                    // the location as well as the name.
                    policy.can_read_local_path_with_cwd(path.as_path(), cwd)
                        && symlinked_target(path.as_path())
                            .is_none_or(|target| policy.can_read_local_path_with_cwd(&target, cwd))
                }
            };
            let origin = if allowed(&baseline_policy) {
                PermissionOrigin::Default
            } else if allowed(&granted_policy) {
                PermissionOrigin::Session
            } else if this_command_entries.contains(entry) {
                PermissionOrigin::ThisCommandOnly
            } else {
                PermissionOrigin::New
            };
            Some(FileSystemPermissionOrigin {
                path: LegacyAppPathString::from_abs_path(&path),
                write,
                origin,
            })
        })
        .collect();

    PermissionOrigins {
        network,
        file_system,
    }
}

/// The origins of the permissions `command` is asked about in `environment`, or `None`
/// when it asks for none or the environment's folder is not a path on this machine.
pub(crate) fn for_request(
    turn: &TurnContext,
    environment: &TurnEnvironment,
    command: Option<&[String]>,
    shown: Option<&AdditionalPermissionProfile>,
) -> Option<PermissionOrigins> {
    let shown = shown?;
    let cwd = environment.cwd().to_abs_path().ok()?;
    let granted = turn.granted_permissions(&environment.selection.environment_id);
    // What the network gate adds is not kept anywhere; it follows from the command.
    let this_command = cwd_confinement::active()
        .and(command)
        .and_then(network_gate::classify)
        .map(|gate| network_gate::network_permission(&gate));
    Some(classify(
        environment.permission_profile(),
        cwd.as_path(),
        granted.as_ref(),
        this_command.as_ref(),
        shown,
    ))
}

#[cfg(test)]
#[path = "permission_origins_tests.rs"]
mod tests;
