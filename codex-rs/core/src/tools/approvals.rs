//! Central approval policy-stage execution and reviewer routing.
//! Managed human checkpoints cannot be satisfied by hooks, automated review, or reusable approvals.

use codex_protocol::approvals::RiskLevel;
use codex_shell_command::session_scope::ONLY_CHOSEN;
use codex_shell_command::session_scope::PIPE_MARKERS;
use crate::command_canonicalization::exact_approval_scope;
use crate::command_canonicalization::is_exact_scope;
use crate::command_canonicalization::session_approval_scopes;
use crate::exec_policy::prompt_is_rejected_by_policy;
use crate::guardian::GuardianNetworkAccessTrigger;
use crate::guardian::GuardianReviewContext;
use crate::guardian::GuardianReviewOptions;
use crate::guardian::decide_approval;
use crate::guardian::new_guardian_review_id;
use crate::guardian::spawn_approval_decision;
use crate::hook_runtime::run_permission_request_hooks;
use crate::mcp_tool_call::request_mcp_tool_user_approval;
use crate::sandboxing::SandboxPermissions;
use crate::session::NetworkApprovalTurn;
use crate::session::session::Session;
use crate::tools::hook_names::HookToolName;
use crate::tools::network_gate;
use crate::tools::runtimes::apply_patch::ApplyPatchApprovalKey;
use crate::tools::runtimes::unified_exec::UnifiedExecApprovalKey;
use crate::tools::sandboxing::ApprovalRequestReasons;
use crate::tools::sandboxing::ExecApprovalRequirement;
use crate::tools::sandboxing::PermissionRequestPayload;
use crate::tools::sandboxing::ToolError;
use crate::tools::sandboxing::with_cached_approval_scoped;
use codex_analytics::GuardianApprovalRequestSource;
use codex_config::types::AppToolApproval;
use codex_hooks::PermissionRequestDecision;
use codex_otel::ToolDecisionSource;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::approvals::ExecPolicyAmendment;
use codex_protocol::approvals::NetworkApprovalContext;
use codex_protocol::approvals::NetworkApprovalProtocol;
use codex_protocol::approvals::PermissionOrigin;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::error::CodexErr;
use codex_protocol::mcp_approval_meta::McpApprovalCancellationReason;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::FileChange;
use codex_protocol::protocol::NetworkPolicyRuleAction;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::request_permissions::RequestPermissionProfile;
use codex_shell_command::exact_scope::program_family;
use codex_tools::ToolName;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::error;
use tracing::warn;

#[derive(Clone)]
pub(crate) struct ApprovalContext {
    /// Preserve the command's policy result through review and retries. Other actions
    /// use their existing reviewer routing without an execution policy requirement.
    pub(crate) exec_requirement: Option<ExecApprovalRequirement>,
    pub(crate) review_context: GuardianReviewContext,
    pub(crate) cancellation_token: Option<CancellationToken>,
    pub(crate) call_id: String,
    pub(crate) tool_name: ToolName,
    pub(crate) strict_auto_review: bool,
    pub(crate) approval_reason: Option<String>,
    pub(crate) retry_reason: Option<String>,
    pub(crate) network_approval_context: Option<NetworkApprovalContext>,
}

/// True when a command is to run with network access.
/// boa-codex: what a remembered command approval says about the sandbox. Only two things
/// tell approvals of one tool apart: whether it runs outside the sandbox, and whether it
/// has the network. The paths a command is given are not part of it; they are remembered
/// for the session on their own (`outside_access::remember`), and a command that asks for
/// a path not yet granted is always shown to the user, see `asks_for_new_paths`.
fn exec_key_sandbox_permissions(escalated: bool, network: bool) -> SandboxPermissions {
    if escalated {
        SandboxPermissions::RequireEscalated
    } else if network {
        SandboxPermissions::WithAdditionalPermissions
    } else {
        SandboxPermissions::UseDefault
    }
}

fn exec_key_network(network: bool) -> Option<AdditionalPermissionProfile> {
    network.then(|| AdditionalPermissionProfile {
        network: Some(codex_protocol::models::NetworkPermissions {
            enabled: Some(true),
        }),
        ..Default::default()
    })
}

/// True when `permissions` opens a path that neither the profile nor an earlier answer
/// allows. `origins` is what the prompt would show for the same request; a path without
/// an origin cannot be told to be allowed already, so it counts as new.
fn asks_for_new_paths(
    permissions: Option<&AdditionalPermissionProfile>,
    origins: Option<&codex_protocol::approvals::PermissionOrigins>,
) -> bool {
    let asked = permissions
        .and_then(|permissions| permissions.file_system.as_ref())
        .map_or(0, |file_system| {
            file_system
                .entries
                .iter()
                .filter(|entry| {
                    !matches!(
                        entry.access,
                        codex_protocol::permissions::FileSystemAccessMode::Deny
                    )
                })
                .count()
        });
    let allowed = origins.map_or(0, |origins| {
        origins
            .file_system
            .iter()
            .filter(|path| !matches!(path.origin, codex_protocol::approvals::PermissionOrigin::New))
            .count()
    });
    asked > allowed
}

/// One sentence for the prompt on why a command is asked about: the tools in it that no
/// "don't ask again" answer covers yet, or that it is remembered word for word. `None`
/// when there is nothing to add.
fn why_asked(
    unapproved: &[&ApprovalCacheKey],
    exact: bool,
    network: bool,
    new_paths: bool,
) -> Option<String> {
    let scopes: Vec<&Vec<String>> = unapproved
        .iter()
        .filter_map(|key| match key {
            ApprovalCacheKey::ExecCommand(key) => Some(&key.command),
            ApprovalCacheKey::ApplyPatch(_) => None,
        })
        .collect();
    if exact && !scopes.is_empty() {
        return Some(
            "Asked because this command is only remembered word for word, and this exact one \
             was not approved for the session."
                .to_string(),
        );
    }
    let path = new_paths.then(|| "it wants a path that is not opened up yet".to_string());
    // Nothing names this command: it runs harmless words only, which no answer remembers
    // the network for, so the network itself is what the user is being asked about.
    let bare_network = (network && scopes.is_empty() && !new_paths).then(|| {
        "it wants network access, and a command made of harmless words alone has no tool \
         to remember that for"
            .to_string()
    });
    let tools = (!scopes.is_empty()).then(|| {
        let tools = codex_shell_command::session_scope::tool_scopes_label(
            &scopes.into_iter().cloned().collect::<Vec<_>>(),
        );
        let access = if network { " with network access" } else { "" };
        format!("not approved{access} for the session yet: {tools}")
    });
    let reasons = [path, tools, bare_network]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    (!reasons.is_empty()).then(|| format!("Asked because {}.", reasons.join("; also ")))
}

fn wants_network(permissions: Option<&AdditionalPermissionProfile>) -> bool {
    permissions.is_some_and(|permissions| {
        permissions
            .network
            .as_ref()
            .is_some_and(|network| network.enabled == Some(true))
    })
}

/// boa-codex: an exec-policy `allow` rule says which commands may run; it says nothing about
/// the permissions the model asked for on this call, and `Skip` used to mean "no prompt", so
/// a rule for `["aws"]` let `aws --profile prod s3 cp …` out with network access and an
/// extra read path without ever asking. While commands are confined to the launch directory
/// a `Skip` that carries network access or a path nothing has granted yet is treated like
/// the prompt the command would get without the rule: it becomes `NeedsApproval`, and where
/// the approval policy cannot ask, the command is refused instead of running with permissions
/// no rule gave it. `origins` is what the prompt would show for the same request; with no
/// origins nothing can be told to be allowed already, so every requested path is new.
///
/// A permission the session already has (`Session`, or one the profile allows anyway) is not
/// asked about twice: the network of a tool the user approved with network access keeps it.
pub(crate) fn allow_rule_covers_requested_permissions(
    confinement_active: bool,
    approval_policy: AskForApproval,
    requirement: ExecApprovalRequirement,
    permissions: Option<&AdditionalPermissionProfile>,
    origins: Option<&codex_protocol::approvals::PermissionOrigins>,
) -> ExecApprovalRequirement {
    if !confinement_active || !matches!(requirement, ExecApprovalRequirement::Skip { .. }) {
        return requirement;
    }
    let network_is_new = origins.is_none_or(|origins| {
        origins
            .network
            .is_none_or(|origin| origin == PermissionOrigin::New)
    });
    let network = wants_network(permissions) && network_is_new;
    let new_paths = asks_for_new_paths(permissions, origins);
    if !network && !new_paths {
        return requirement;
    }
    let mut wants = Vec::new();
    if network {
        wants.push("network access");
    }
    if new_paths {
        wants.push("a path that is not opened up yet");
    }
    let wants = wants.join(" and ");
    match prompt_is_rejected_by_policy(approval_policy, /*prompt_is_rule*/ false) {
        Some(reason) => ExecApprovalRequirement::Forbidden {
            reason: format!("{reason}, and this command also asks for {wants}"),
        },
        None => ExecApprovalRequirement::NeedsApproval {
            reason: Some(format!(
                "Asked because an allow rule covers the command but not {wants}."
            )),
            proposed_execpolicy_amendment: None,
        },
    }
}
/// True for an approval of `scope` that keeps the network this command runs with.
///
/// A gate that recognised one program in the command line hands the network to that program
/// alone: an approval for `git fetch origin && python3 scripts/gen.py` covers `git fetch`
/// with the network and `python3` without it, so a later `python3` that wants the network is
/// asked about again. A scope that stands for the whole command line keeps the answer as it
/// was given, and so does every tool when no gate named a program - there the network was
/// asked for the command line, and the prompt said so.
fn scope_keeps_network(scope: &[String], gated: Option<&str>, network: bool) -> bool {
    if !network {
        return false;
    }
    match gated {
        None => true,
        Some(program) => {
            is_exact_scope(scope)
                || scope
                    .first()
                    .is_some_and(|word| program_family(word) == program)
        }
    }
}

/// The program the network for `command` was recognised in, when a gate named one.
fn gated_program(command: &[String]) -> Option<String> {
    network_gate::classify(command).and_then(|gate| gate.program)
}

impl ApprovalContext {
    fn requires_human_approval(&self) -> bool {
        matches!(
            self.exec_requirement,
            Some(ExecApprovalRequirement::NeedsHumanApproval { .. })
        )
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub(crate) enum ApprovalAction {
    ExecCommand {
        id: String,
        environment_id: String,
        command: Vec<String>,
        #[serde(skip_serializing)]
        hook_command: String,
        cwd: PathUri,
        sandbox_permissions: SandboxPermissions,
        additional_permissions: Option<AdditionalPermissionProfile>,
        justification: Option<String>,
        tty: bool,
        proposed_execpolicy_amendment: Option<ExecPolicyAmendment>,
    },
    WriteStdin {
        id: String,
        approval_id: String,
        environment_id: String,
        process_id: i32,
        original_command: String,
        input: String,
        cwd: PathUri,
        tty: bool,
        sandbox_permissions: SandboxPermissions,
        additional_permissions: Option<AdditionalPermissionProfile>,
        #[serde(skip)]
        additional_permissions_preapproved: bool,
    },
    ApplyPatch {
        id: String,
        environment_id: String,
        cwd: PathUri,
        files: Vec<PathUri>,
        patch: String,
        #[serde(skip_serializing)]
        changes: Arc<HashMap<PathBuf, FileChange>>,
        /// boa-codex: folders the patch is applied under that hold more than the files of
        /// the patch. The prompt names them, because approving the patch opens them too.
        #[serde(skip_serializing)]
        folders_granted: Vec<PathUri>,
        permissions_preapproved: bool,
    },
    McpToolCall {
        id: String,
        environment_id: String,
        server: String,
        #[serde(skip_serializing)]
        server_key: codex_mcp::McpServerKey,
        tool_name: String,
        arguments: Option<serde_json::Value>,
        connector_id: Option<String>,
        connector_name: Option<String>,
        connector_description: Option<String>,
        connected_account_email: Option<String>,
        tool_title: Option<String>,
        tool_description: Option<String>,
        annotations: Option<crate::guardian::GuardianMcpAnnotations>,
        #[serde(skip_serializing)]
        hook_tool_name: HookToolName,
        approval_policy: AskForApproval,
        reviewer: ApprovalsReviewer,
        approval_mode: AppToolApproval,
        allow_session_remember: bool,
        allow_persistent_approval: bool,
        #[serde(skip_serializing)]
        prompt_permissions: Option<(String, Arc<codex_file_system::FileSystemSandboxContext>)>,
    },
    NetworkAccess {
        id: String,
        turn_id: String,
        environment_id: String,
        target: String,
        host: String,
        protocol: NetworkApprovalProtocol,
        port: u16,
        trigger: Option<GuardianNetworkAccessTrigger>,
        #[serde(skip_serializing)]
        hook_command: String,
        #[serde(skip_serializing)]
        hook_run_id: String,
        command: Vec<String>,
        cwd: AbsolutePathBuf,
    },
    RequestPermissions {
        id: String,
        environment_id: String,
        turn_id: String,
        reason: Option<String>,
        permissions: RequestPermissionProfile,
    },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum ApprovalCacheKey {
    ExecCommand(UnifiedExecApprovalKey),
    ApplyPatch(ApplyPatchApprovalKey),
}

impl ApprovalAction {
    fn hook_environment_id(&self) -> &str {
        match self {
            Self::ExecCommand { environment_id, .. }
            | Self::WriteStdin { environment_id, .. }
            | Self::ApplyPatch { environment_id, .. }
            | Self::McpToolCall { environment_id, .. }
            | Self::NetworkAccess { environment_id, .. }
            | Self::RequestPermissions { environment_id, .. } => environment_id,
        }
    }

    pub(crate) fn permission_request_payload(&self) -> PermissionRequestPayload {
        let mut payload = match self {
            Self::ExecCommand {
                hook_command,
                justification,
                cwd,
                ..
            } => PermissionRequestPayload::bash(
                hook_command.clone(),
                justification.clone(),
                cwd.clone(),
            ),
            Self::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command: _,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
                additional_permissions_preapproved: _,
            } => PermissionRequestPayload {
                tool_name: HookToolName::new("write_stdin"),
                tool_cwd: Some(cwd.clone()),
                tool_input: serde_json::json!({
                    "session_id": process_id,
                    "chars": input,
                    "parent_call_id": id,
                    "approval_id": approval_id,
                    "environment_id": environment_id,
                    "cwd": cwd,
                    "tty": tty,
                    "sandbox_permissions": sandbox_permissions,
                    "additional_permissions": additional_permissions,
                }),
            },
            Self::ApplyPatch { patch, .. } => PermissionRequestPayload {
                tool_name: HookToolName::apply_patch(),
                tool_cwd: None,
                tool_input: serde_json::json!({ "command": patch }),
            },
            Self::McpToolCall {
                hook_tool_name,
                arguments,
                ..
            } => PermissionRequestPayload {
                tool_name: hook_tool_name.clone(),
                tool_cwd: None,
                tool_input: arguments
                    .clone()
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
            },
            Self::NetworkAccess {
                hook_command,
                target,
                cwd,
                trigger,
                ..
            } => PermissionRequestPayload::bash(
                hook_command.clone(),
                Some(format!("network-access {target}")),
                trigger.as_ref().map_or_else(
                    || PathUri::from_abs_path(cwd),
                    |trigger| trigger.cwd.clone(),
                ),
            ),
            Self::RequestPermissions {
                reason,
                permissions,
                ..
            } => PermissionRequestPayload {
                tool_name: HookToolName::new("request_permissions"),
                tool_cwd: None,
                tool_input: serde_json::json!({
                    "reason": reason,
                    "permissions": permissions,
                }),
            },
        };
        // Command hooks run on the host. Keep remote paths in the action's
        // original tool input, but never use them as the hook's top-level cwd.
        if matches!(
            self,
            Self::ExecCommand { environment_id, .. }
                | Self::WriteStdin { environment_id, .. }
                | Self::NetworkAccess { environment_id, .. }
                if environment_id != codex_exec_server::LOCAL_ENVIRONMENT_ID
        ) {
            payload.tool_cwd = None;
        }
        payload
    }

    /// The cache key for one scope of this command: a tool prefix or the exact command.
    fn exec_cache_key(&self, scope: Vec<String>, network: bool) -> Option<ApprovalCacheKey> {
        let Self::ExecCommand {
            environment_id,
            command,
            cwd,
            tty,
            sandbox_permissions,
            additional_permissions,
            ..
        } = self
        else {
            return None;
        };
        let escalated = sandbox_permissions.requires_escalated_permissions();
        Some(ApprovalCacheKey::ExecCommand(UnifiedExecApprovalKey {
            environment_id: environment_id.clone(),
            executable: command.first().cloned(),
            command: scope,
            cwd: cwd.clone(),
            tty: *tty,
            sandbox_permissions: exec_key_sandbox_permissions(escalated, network),
            additional_permissions: if escalated {
                additional_permissions.clone()
            } else {
                exec_key_network(network)
            },
        }))
    }

    /// boa-codex: what an approval for the session remembers. A plain "don't ask again"
    /// remembers [`Self::cache_keys`]. With prefixes chosen by the user, each tool the
    /// command runs is remembered under the shortest chosen prefix it starts with, and a
    /// tool none of them fits under its default scope; a prefix that fits no tool of
    /// this command is ignored, so an answer can never approve something the command
    /// did not show. No prefixes remembers this exact command line.
    pub(crate) fn session_store_keys(&self, decision: &ReviewDecision) -> Vec<ApprovalCacheKey> {
        let prefixes = match decision {
            ReviewDecision::ApprovedForSession => return self.cache_keys(),
            ReviewDecision::ApprovedPrefixesForSession { prefixes } => prefixes,
            _ => return Vec::new(),
        };
        let Self::ExecCommand {
            command,
            sandbox_permissions,
            additional_permissions,
            ..
        } = self
        else {
            return Vec::new();
        };
        // Outside the sandbox the scope is not the user's to widen.
        if sandbox_permissions.requires_escalated_permissions() {
            return self.cache_keys();
        }
        let network = wants_network(additional_permissions.as_ref());
        // A pipeline approval: the chosen `curl` prefix, for a later pipeline headed by it,
        // up to the classifier verdict its marker names. It is remembered alone, and only
        // when this command is such a pipeline and its `curl` starts with the prefix.
        if let Some(pipe) = prefixes.iter().find(|prefix| {
            prefix
                .first()
                .is_some_and(|word| PIPE_MARKERS.contains(&word.as_str()))
        }) {
            let fits = codex_shell_command::session_scope::pipe_head(command)
                .is_some_and(|head| head.starts_with(&pipe[1..]));
            return if fits {
                self.exec_cache_key(pipe.clone(), network)
                    .into_iter()
                    .collect()
            } else {
                Vec::new()
            };
        }
        // Only the tools a chosen prefix covers: the rest of the command asks again.
        let only_chosen = prefixes.iter().any(|prefix| prefix.as_slice() == [ONLY_CHOSEN]);
        let uses = codex_shell_command::session_scope::session_tool_uses(command, network);
        let scopes: Vec<Vec<String>> = match uses {
            Some(uses) if !prefixes.is_empty() => uses
                .iter()
                .filter_map(|tool_use| {
                    let chosen = prefixes
                        .iter()
                        .filter(|prefix| tool_use.starts_with(prefix))
                        .min_by_key(|prefix| prefix.len())
                        .cloned();
                    match (chosen, only_chosen) {
                        (Some(prefix), _) => Some(prefix),
                        (None, false) => Some(tool_use.default_scope()),
                        (None, true) => None,
                    }
                })
                .collect(),
            _ => vec![exact_approval_scope(command)],
        };
        let gated = network.then(|| gated_program(command)).flatten();
        // An answer that named its own depths remembers those and nothing more: the command
        // line as a whole would carry the network for the other tools of the line too.
        self.session_keys(scopes, command, gated.as_deref(), network, /*remember_line*/ false)
    }

    /// boa-codex: the keys of a pipeline approval ([`PIPE_MARKERS`]) that cover this command,
    /// when it is one pipeline headed by a `curl` that only reads from this machine
    /// (`codex_shell_command::session_scope::pipe_head`). `verdict` is the classifier's
    /// verdict for it: a marker covers the command only up to the verdict it names, and with
    /// no verdict only the marker that ignores it does. Empty for any other command.
    ///
    /// One of these keys stands for the whole command, so the caller adds them to every
    /// probe group: (A or P) and (B or P) is (A and B) or P.
    pub(crate) fn pipe_probe_keys(&self, verdict: Option<RiskLevel>) -> Vec<ApprovalCacheKey> {
        let Self::ExecCommand {
            command,
            sandbox_permissions,
            additional_permissions,
            ..
        } = self
        else {
            return Vec::new();
        };
        if sandbox_permissions.requires_escalated_permissions() {
            return Vec::new();
        }
        let Some(head) = codex_shell_command::session_scope::pipe_head(command) else {
            return Vec::new();
        };
        let network = wants_network(additional_permissions.as_ref());
        let markers: &[&str] = match verdict {
            Some(RiskLevel::Green) => &PIPE_MARKERS,
            Some(RiskLevel::Yellow) => &PIPE_MARKERS[1..],
            Some(RiskLevel::Orange | RiskLevel::Red) | None => &PIPE_MARKERS[2..],
        };
        let mut keys = Vec::new();
        for marker in markers {
            for length in head.min_len..=head.words.len() {
                let scope: Vec<String> = std::iter::once(marker.to_string())
                    .chain(head.words[..length].iter().cloned())
                    .collect();
                keys.extend(self.exec_cache_key(scope.clone(), network));
                // An approval given with the network covers the same pipeline without it.
                if !network {
                    keys.extend(self.exec_cache_key(scope, /*network*/ true));
                }
            }
        }
        keys
    }

    /// True when this command could be covered by a pipeline approval, so its classifier
    /// verdict is worth working out before the approval cache is asked.
    pub(crate) fn may_be_a_pipe_approval(&self) -> bool {
        matches!(
            self,
            Self::ExecCommand { command, sandbox_permissions, .. }
                if !sandbox_permissions.requires_escalated_permissions()
                    && codex_shell_command::session_scope::pipe_head(command).is_some()
        )
    }

    /// The keys an answer for the session remembers for `scopes`.
    ///
    /// Each scope keeps the network only where a gate recognised the program that needs it
    /// ([`scope_keeps_network`]). Where the network went to one program alone, the command
    /// line as a whole is remembered with it as well (`remember_line`, which a plain
    /// "don't ask again" answers with): the same line asked again is the same answer, while
    /// another script that runs one of the other tools with the network is a new question.
    fn session_keys(
        &self,
        scopes: Vec<Vec<String>>,
        command: &[String],
        gated: Option<&str>,
        network: bool,
        remember_line: bool,
    ) -> Vec<ApprovalCacheKey> {
        let mut keys: Vec<ApprovalCacheKey> = scopes
            .into_iter()
            .filter_map(|scope| {
                let keeps = scope_keeps_network(&scope, gated, network);
                self.exec_cache_key(scope, keeps)
            })
            .collect();
        if network && remember_line && gated.is_some() {
            if let Some(exact) = self.exec_cache_key(exact_approval_scope(command), true)
                && !keys.contains(&exact)
            {
                keys.push(exact);
            }
        }
        keys
    }

    pub(crate) fn cache_keys(&self) -> Vec<ApprovalCacheKey> {
        match self {
            Self::ExecCommand {
                command,
                sandbox_permissions,
                additional_permissions,
                ..
            } => {
                // Local patch (M1.7): one key per tool the command runs (program +
                // subcommand), not the exact argv.
                let escalated = sandbox_permissions.requires_escalated_permissions();
                let network = !escalated && wants_network(additional_permissions.as_ref());
                let gated = network.then(|| gated_program(command)).flatten();
                self.session_keys(
                    session_approval_scopes(command, escalated, network),
                    command,
                    gated.as_deref(),
                    network,
                    /*remember_line*/ true,
                )
            }
            Self::McpToolCall { .. }
            | Self::NetworkAccess { .. }
            | Self::RequestPermissions { .. }
            | Self::WriteStdin { .. } => Vec::new(),
            Self::ApplyPatch {
                environment_id,
                files,
                ..
            } => files
                .iter()
                .map(|path| {
                    // Local patch (M1.7 c2): remember the containing directory, so one
                    // "don't ask again for this session" answer covers that whole subtree.
                    ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
                        environment_id: environment_id.clone(),
                        path: patch_approval_scope(path),
                    })
                })
                .collect(),
        }
    }

    /// Alternative keys per thing the request needs approved, for a cache probe that is wider
    /// than the grant [`Self::cache_keys`] stores. A group is satisfied when any of its keys
    /// was approved for the session, and the prompt is skipped only when every group is.
    ///
    /// `apply_patch` probes the directory holding each file plus every ancestor of it, so a
    /// grant stored for `repo/src` covers both `repo/src/a.rs` and `repo/src/nested/b.rs`.
    pub(crate) fn cache_probe_groups(&self) -> Vec<Vec<ApprovalCacheKey>> {
        match self {
            Self::ApplyPatch {
                environment_id,
                files,
                ..
            } => files
                .iter()
                .map(|path| {
                    patch_approval_scope_probes(path)
                        .into_iter()
                        .map(|scope| ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
                            environment_id: environment_id.clone(),
                            path: scope,
                        }))
                        .collect()
                })
                .collect(),
            // boa-codex: a tool is covered by an approval of any prefix of its words
            // (`aws`, `aws ssm`, `aws ssm get-command-invocation`, ...), with the default
            // scope first, or by an approval of this exact command line. An approval with
            // the network covers the same thing without it.
            Self::ExecCommand {
                command,
                sandbox_permissions,
                additional_permissions,
                ..
            } => {
                let escalated = sandbox_permissions.requires_escalated_permissions();
                let network = !escalated && wants_network(additional_permissions.as_ref());
                let with_alternatives = |scopes: Vec<Vec<String>>| -> Vec<ApprovalCacheKey> {
                    scopes
                        .into_iter()
                        .flat_map(|scope| {
                            let without = self.exec_cache_key(scope.clone(), network);
                            let with = (!escalated && !network)
                                .then(|| self.exec_cache_key(scope, /*network*/ true))
                                .flatten();
                            without.into_iter().chain(with)
                        })
                        .collect()
                };
                let uses = (!escalated)
                    .then(|| {
                        codex_shell_command::session_scope::session_tool_uses(command, network)
                    })
                    .flatten();
                match uses {
                    // Harmless words need no approval of their own: a command made of
                    // them only has no group, so it is asked about for a new path, and for
                    // the network by `request_user_approval`, which finds no answer there
                    // to point at.
                    Some(uses) => uses
                        .iter()
                        .filter(|tool_use| !tool_use.harmless)
                        .map(|tool_use| {
                            let mut scopes = vec![tool_use.default_scope()];
                            scopes.extend(
                                // Never shorter than the tool allows: `aws` alone would
                                // cover every profile.
                                (tool_use.min_len..=tool_use.words.len())
                                    .filter(|length| *length != tool_use.default_len)
                                    .map(|length| tool_use.words[..length].to_vec()),
                            );
                            scopes.push(exact_approval_scope(command));
                            with_alternatives(scopes)
                        })
                        .collect(),
                    None => session_approval_scopes(command, escalated, network)
                        .into_iter()
                        .map(|scope| with_alternatives(vec![scope]))
                        .collect(),
                }
            }
            _ => self
                .cache_keys()
                .into_iter()
                .map(|key| vec![key])
                .collect(),
        }
    }

    pub(crate) fn into_guardian_request(
        self,
        exec_command_cwd_convention: Option<PathConvention>,
    ) -> std::io::Result<crate::guardian::GuardianApprovalRequest> {
        Ok(match self {
            Self::ExecCommand {
                id,
                environment_id,
                command,
                cwd,
                sandbox_permissions,
                additional_permissions,
                justification,
                tty,
                ..
            } => crate::guardian::GuardianApprovalRequest::ExecCommand {
                id,
                environment_id,
                command,
                guardian_cwd: codex_utils_path_uri::LegacyAppPathString::from_path_uri(
                    &cwd,
                    exec_command_cwd_convention.ok_or_else(|| {
                        std::io::Error::other("missing exec command cwd convention")
                    })?,
                )
                .map_err(std::io::Error::other)?,
                cwd,
                sandbox_permissions,
                additional_permissions,
                justification,
                tty,
            },
            Self::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
                additional_permissions_preapproved: _,
            } => crate::guardian::GuardianApprovalRequest::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                original_command,
                input,
                cwd,
                tty,
                sandbox_permissions,
                additional_permissions,
            },
            Self::ApplyPatch {
                id,
                environment_id,
                cwd,
                files,
                patch,
                ..
            } => crate::guardian::GuardianApprovalRequest::ApplyPatch {
                id,
                environment_id,
                cwd,
                files,
                patch,
            },
            Self::McpToolCall {
                id,
                server,
                tool_name,
                arguments,
                connector_id,
                connector_name,
                connector_description,
                connected_account_email,
                tool_title,
                tool_description,
                annotations,
                prompt_permissions,
                ..
            } => crate::guardian::GuardianApprovalRequest::McpToolCall {
                id,
                server,
                tool_name,
                arguments,
                connector_id,
                connector_name,
                connector_description,
                connected_account_email,
                tool_title,
                tool_description,
                annotations,
                prompt_permissions,
            },
            Self::NetworkAccess {
                id,
                turn_id,
                environment_id,
                target,
                host,
                protocol,
                port,
                trigger,
                ..
            } => crate::guardian::GuardianApprovalRequest::NetworkAccess {
                id,
                turn_id,
                environment_id,
                target,
                host,
                protocol,
                port,
                trigger,
            },
            Self::RequestPermissions {
                id,
                environment_id,
                turn_id,
                reason,
                permissions,
            } => crate::guardian::GuardianApprovalRequest::RequestPermissions {
                id,
                environment_id,
                turn_id,
                reason,
                permissions,
            },
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalResolutionSource {
    Hook,
    Guardian,
    User,
}

/// Preserves the approval path even when the decision becomes a tool error.
/// The source identifies the reviewer, not the actor that caused cancellation.
#[must_use]
pub(crate) struct ApprovalResult {
    pub(crate) result: Result<ReviewDecision, ToolError>,
    pub(crate) source: Option<ApprovalResolutionSource>,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalResolution {
    pub(crate) decision: ReviewDecision,
    pub(crate) source: ApprovalResolutionSource,
    pub(crate) cancellation_reason: Option<McpApprovalCancellationReason>,
}

impl ApprovalResolution {
    pub(super) fn user(decision: ReviewDecision) -> Self {
        Self {
            decision,
            source: ApprovalResolutionSource::User,
            cancellation_reason: None,
        }
    }

    fn into_tool_result(self, model_info: &ModelInfo) -> Result<ReviewDecision, ToolError> {
        let source = self.source;
        match self.decision {
            ReviewDecision::ApprovedMcpPolicyAmendment => {
                error!("Tool approval received ApprovedMcpPolicyAmendment");
                Err(ToolError::Rejected(
                    "Error while requesting approval".to_string(),
                ))
            }
            ReviewDecision::NetworkPolicyAmendment {
                network_policy_amendment,
            } if network_policy_amendment.action == NetworkPolicyRuleAction::Deny => {
                let rejection = match source {
                    ApprovalResolutionSource::Hook => "rejected by configuration",
                    ApprovalResolutionSource::Guardian => {
                        "automatic approval review denied the action"
                    }
                    ApprovalResolutionSource::User => "rejected by user",
                };
                Err(ToolError::Rejected(rejection.to_string()))
            }
            ReviewDecision::Denied { rejection } => Err(ToolError::Rejected(rejection)),
            ReviewDecision::TimedOut => Err(ToolError::Rejected(
                ResolvedModelMessages::from_model(model_info)
                    .auto_review()
                    .timeout_instructions
                    .to_string(),
            )),
            ReviewDecision::Abort => Err(ToolError::Codex(CodexErr::TurnAborted)),
            decision => Ok(decision),
        }
    }
}

/// Local patch (M1.7 c2): the scope a patch "don't ask again for this session" answer covers.
///
/// The answer is remembered for the directory that held the approved file, so later patches in
/// that directory and below it are covered. Inside the session CWD subtree `apply_patch`
/// normally never prompts (`assess_patch_safety` auto-approves it); this is about the targets
/// that do prompt, which are the ones outside it.
fn patch_approval_scope(path: &PathUri) -> PathUri {
    if patch_path_is_protected(path) {
        return path.clone();
    }
    match path.parent() {
        // Keep exact-file granularity when the containing directory is a native path root or
        // the user's home directory, so one answer can never cover everything below it.
        Some(parent) if parent.parent().is_some() && !is_home_dir(&parent) => parent,
        _ => path.clone(),
    }
}

/// The folders of a patch approval, in display order and without repeats.
fn distinct_folders(folders: &[PathUri]) -> Vec<PathUri> {
    let mut folders: Vec<PathUri> = folders.to_vec();
    folders.sort_by_key(PathUri::to_string);
    folders.dedup();
    folders
}

/// boa-codex: the folder a patch approval asks the user to open besides the files it
/// changes. One folder is shown as a folder grant of its own; several are named in the
/// description instead, because the approval event carries only a single root.
fn patch_folder_grant_root(folders: &[PathUri]) -> Option<PathBuf> {
    let folders = distinct_folders(folders);
    let [folder] = folders.as_slice() else {
        return None;
    };
    Some(
        folder
            .to_abs_path()
            .map(|path| path.into_path_buf())
            .unwrap_or_else(|_| PathBuf::from(folder.to_string())),
    )
}

/// The description of a patch approval, which names every folder the patch opens when the
/// prompt has no folder grant of its own to show.
fn patch_approval_reason(reason: Option<String>, folders: &[PathUri]) -> Option<String> {
    let folders = distinct_folders(folders);
    if folders.len() < 2 {
        return reason;
    }
    let names = folders
        .iter()
        .map(|folder| folder.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let note = format!(
        "This patch also opens write on {} folders for the rest of the session: {names}",
        folders.len()
    );
    Some(match reason {
        Some(reason) => format!("{reason}. {note}"),
        None => note,
    })
}

/// Local patch (M1.7, owner decision: `.git`/`.codex`/`.agents`/`.aws` stay protected): a path
/// inside one of the protected metadata directories is only ever approved file by file, and a
/// directory grant above it does not cover it.
pub(crate) fn patch_path_is_protected(path: &PathUri) -> bool {
    path.ancestors().any(|ancestor| {
        ancestor.basename().is_some_and(|name| {
            codex_protocol::permissions::is_protected_metadata_name(std::ffi::OsStr::new(&name))
        })
    })
}

fn is_home_dir(dir: &PathUri) -> bool {
    dirs::home_dir().is_some_and(|home| dir.to_path_buf() == home)
}

/// Every stored scope that can cover `path`: the directory holding it and each ancestor
/// directory, deepest first. A protected path is covered only by its own exact grant.
fn patch_approval_scope_probes(path: &PathUri) -> Vec<PathUri> {
    if patch_path_is_protected(path) {
        return vec![path.clone()];
    }
    patch_approval_scope(path).ancestors().collect()
}

impl Session {
    async fn check_approval_requirement(&self, ctx: &ApprovalContext) -> Result<(), ToolError> {
        if ctx.requires_human_approval() {
            if let Some(reason) = prompt_is_rejected_by_policy(
                ctx.review_context.approval_policy,
                /*prompt_is_rule*/ true,
            ) {
                return Err(ToolError::Rejected(reason.to_string()));
            }
            let config = self.get_config().await;
            let requirements = config.config_layer_stack.requirements();
            if ctx.strict_auto_review
                || ctx.review_context.turn().strict_auto_review_enabled()
                || requirements
                    .approvals_reviewer
                    .can_set(&ApprovalsReviewer::User)
                    .is_err()
                || requirements.auto_review_required_for_model(&ctx.review_context.model_info.slug)
            {
                return Err(ToolError::Rejected("Managed command policy requires human approval, but this session requires automatic review.".to_string()));
            }
        }
        Ok(())
    }

    pub(crate) async fn request_approval(
        self: &Arc<Self>,
        action: ApprovalAction,
        ctx: ApprovalContext,
    ) -> ApprovalResult {
        self.request_approval_with_user_prompt(
            &action,
            &ctx,
            self.request_user_approval(&action, &ctx),
        )
        .await
    }

    pub(super) async fn request_approval_with_user_prompt(
        self: &Arc<Self>,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResult {
        if let Err(err) = self.check_approval_requirement(ctx).await {
            return ApprovalResult {
                result: Err(err),
                source: None,
                cancellation_reason: None,
            };
        }
        // Retained authority outside current grants needs a new sandbox approval.
        // Current grants permit review of the input; they never approve the input itself.
        let policy = ctx.review_context.turn().approval_policy();
        if matches!(action, ApprovalAction::WriteStdin { sandbox_permissions, additional_permissions_preapproved, .. }
            if sandbox_permissions.requests_sandbox_override()
                && (!additional_permissions_preapproved || matches!(policy, AskForApproval::Never)))
            && !(ctx.strict_auto_review && matches!(policy, AskForApproval::Never))
            && let Some(reason) =
                prompt_is_rejected_by_policy(policy, /*prompt_is_rule*/ false)
        {
            return ApprovalResult {
                result: Err(ToolError::Rejected(reason.to_string())),
                source: None,
                cancellation_reason: None,
            };
        }
        let is_mcp_tool_call = matches!(action, ApprovalAction::McpToolCall { .. });
        let is_network_approval = matches!(action, ApprovalAction::NetworkAccess { .. });
        let permission_request_run_id = match action {
            ApprovalAction::NetworkAccess { hook_run_id, .. } => hook_run_id.clone(),
            _ if ctx.retry_reason.is_some() => format!("{}:retry", ctx.call_id),
            _ => ctx.call_id.clone(),
        };

        // Hook denials always win. Managed checkpoints require a person even
        // when a hook allows the action or the session uses automatic review.
        let mut resolution = match run_permission_request_hooks(
            self,
            &ctx.review_context,
            &permission_request_run_id,
            action.permission_request_payload(),
            action.hook_environment_id(),
        )
        .await
        {
            Some(PermissionRequestDecision::Allow) if !ctx.requires_human_approval() => {
                ApprovalResolution {
                    decision: ReviewDecision::Approved,
                    source: ApprovalResolutionSource::Hook,
                    cancellation_reason: None,
                }
            }
            Some(PermissionRequestDecision::Deny { message }) => ApprovalResolution {
                decision: ReviewDecision::denied(message),
                source: ApprovalResolutionSource::Hook,
                cancellation_reason: None,
            },
            Some(PermissionRequestDecision::Allow) | None => {
                self.request_reviewer_approval(action, ctx, user_prompt)
                    .await
            }
        };
        if resolution.decision == ReviewDecision::Approved {
            if let Err(ToolError::Rejected(reason)) = self.check_approval_requirement(ctx).await {
                resolution.decision = ReviewDecision::denied(reason);
            }
            if ctx.requires_human_approval()
                && ctx
                    .cancellation_token
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
            {
                resolution.decision = ReviewDecision::Abort;
            }
        }
        // Network approvals record their final telemetry after validation and persistence.
        if !is_network_approval {
            record_resolution(ctx, &resolution);
        }
        let source = Some(resolution.source);
        let cancellation_reason = resolution.cancellation_reason;
        if is_mcp_tool_call && resolution.decision == ReviewDecision::ApprovedMcpPolicyAmendment {
            return ApprovalResult {
                result: Ok(resolution.decision),
                source,
                cancellation_reason,
            };
        }
        if is_network_approval {
            match (&resolution.decision, resolution.source) {
                (
                    ReviewDecision::NetworkPolicyAmendment {
                        network_policy_amendment,
                    },
                    _,
                ) if network_policy_amendment.action == NetworkPolicyRuleAction::Deny => {
                    return ApprovalResult {
                        result: Ok(resolution.decision),
                        source,
                        cancellation_reason,
                    };
                }
                (ReviewDecision::Abort, ApprovalResolutionSource::Guardian) => {
                    return ApprovalResult {
                        result: Err(ToolError::Rejected(
                            "automatic approval review was cancelled".to_string(),
                        )),
                        source,
                        cancellation_reason,
                    };
                }
                _ => {}
            }
        }
        ApprovalResult {
            result: resolution.into_tool_result(ctx.review_context.turn().model_info()),
            source,
            cancellation_reason,
        }
    }

    async fn request_reviewer_approval(
        self: &Arc<Self>,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
        user_prompt: impl Future<Output = ApprovalResolution>,
    ) -> ApprovalResolution {
        if ctx.requires_human_approval() {
            user_prompt.await
        } else if let Some(decision) = self.request_guardian_approval(action.clone(), ctx).await {
            ApprovalResolution {
                cancellation_reason: (decision == ReviewDecision::Abort)
                    .then_some(McpApprovalCancellationReason::Interrupted),
                decision,
                source: ApprovalResolutionSource::Guardian,
            }
        } else {
            user_prompt.await
        }
    }

    pub(crate) async fn request_guardian_approval(
        self: &Arc<Self>,
        action: ApprovalAction,
        ctx: &ApprovalContext,
    ) -> Option<ReviewDecision> {
        let mut context = ctx.review_context.clone();
        if let ApprovalAction::McpToolCall {
            approval_policy,
            reviewer,
            ..
        } = &action
        {
            context.approval_policy = *approval_policy;
            context.approvals_reviewer = *reviewer;
        }
        let is_network_approval = matches!(&action, ApprovalAction::NetworkAccess { .. });
        let review_id = new_guardian_review_id();
        let action = crate::guardian::from_approval_action(action, &context);

        let reasons = ApprovalRequestReasons {
            approval: ctx.approval_reason.clone(),
            retry: ctx.retry_reason.clone(),
        };
        let options = GuardianReviewOptions {
            require_guardian: ctx.strict_auto_review,
            plugin_attribution_override: None,
            approval_request_source: GuardianApprovalRequestSource::MainTurn,
            external_cancel: ctx.cancellation_token.clone(),
            require_synchronous_review: false,
        };
        if ctx.cancellation_token.is_some() {
            spawn_approval_decision(
                Arc::clone(self),
                context,
                review_id,
                action,
                reasons,
                options,
            )
            .await
            .unwrap_or_else(|_| {
                Some(ReviewDecision::denied(
                    "automatic approval review could not complete",
                ))
            })
        } else if is_network_approval {
            let review_cancel = CancellationToken::new();
            let review_cancel_guard = review_cancel.clone().drop_guard();
            let review = tokio::spawn(decide_approval(
                Arc::clone(self),
                context,
                review_id,
                action,
                reasons,
                GuardianReviewOptions {
                    external_cancel: Some(review_cancel),
                    ..options
                },
            ));
            let decision = review.await.unwrap_or_else(|err| {
                warn!("network Guardian review task failed: {err}");
                Some(ReviewDecision::denied(
                    "automatic approval review could not complete",
                ))
            });
            drop(review_cancel_guard.disarm());
            decision
        } else {
            decide_approval(
                Arc::clone(self),
                context,
                review_id,
                action,
                reasons,
                options,
            )
            .await
        }
    }

    pub(super) async fn request_user_approval(
        &self,
        action: &ApprovalAction,
        ctx: &ApprovalContext,
    ) -> ApprovalResolution {
        let decision = match action {
            ApprovalAction::ExecCommand {
                environment_id,
                command,
                cwd,
                sandbox_permissions,
                additional_permissions,
                justification,
                proposed_execpolicy_amendment,
                ..
            } => {
                let reason = ctx
                    .retry_reason
                    .clone()
                    .or_else(|| ctx.approval_reason.clone())
                    .or_else(|| justification.clone());
                let human_once = ctx.requires_human_approval();
                let policy_fingerprint = ctx
                    .review_context
                    .environments()
                    .turn_environments()
                    .find(|environment| environment.selection.environment_id == *environment_id)
                    .and_then(|environment| environment.config().exec_policy.as_ref())
                    .map(codex_execpolicy::RequirementsExecPolicy::fingerprint);
                // boa-codex: tell the prompt which permissions are new; display only.
                let permission_origins = ctx
                    .review_context
                    .environments()
                    .turn_environments()
                    .find(|environment| environment.selection.environment_id == *environment_id)
                    .and_then(|environment| {
                        crate::tools::permission_origins::for_request(
                            ctx.review_context.turn(),
                            environment,
                            Some(command),
                            additional_permissions.as_ref(),
                        )
                    });
                // boa-codex: the prompt is skipped when every tool the command runs was
                // approved for the session. A request for a path that is not granted yet
                // gets a group nothing satisfies, so it is always shown; the answer is
                // remembered all the same.
                // boa-codex: a pipeline approval covers the whole command up to the classifier
                // verdict it was given for, so the verdict is worked out first, and only for a
                // command such an approval could cover.
                let pipe_keys = if action.may_be_a_pipe_approval() {
                    let verdict = self
                        .command_risk(
                            ctx.review_context.turn(),
                            ExecApprovalKind::Command,
                            command,
                            cwd,
                        )
                        .await
                        .map(|risk| risk.level);
                    action.pipe_probe_keys(verdict)
                } else {
                    Vec::new()
                };
                let probe_groups: Vec<Vec<_>> = action
                    .cache_probe_groups()
                    .into_iter()
                    .map(|group| {
                        group
                            .into_iter()
                            .chain(pipe_keys.iter().cloned())
                            .map(|key| (key, &policy_fingerprint))
                            .collect()
                    })
                    .collect();
                let new_paths =
                    asks_for_new_paths(additional_permissions.as_ref(), permission_origins.as_ref());
                // boa-codex: the network is never free. A command with no tool that an
                // approval can name (a script of harmless words only, or an empty one) has
                // no group to probe, so nothing remembered could be said to cover it: with
                // the network asked for, it goes to the user every time.
                //
                // The same holds without the network. An empty probe is the absence of an
                // answer, not every group satisfied: read the other way, the first harmless
                // command of a session answered itself, and took with it the prompt that a
                // `prompt` exec-policy rule or the policy of an untrusted project
                // (`AskForApproval::UnlessTrusted`) had asked the user for.
                let nothing_names_this_command = probe_groups.is_empty();
                // Say why the user is asked although they may have answered "don't ask
                // again" before: which tools that answer did not cover.
                let mut already_approved = false;
                let reason = if human_once {
                    reason
                } else {
                    let unapproved: Vec<&ApprovalCacheKey> = {
                        let store = self.services.tool_approvals.lock().await;
                        probe_groups
                            .iter()
                            .filter(|group| {
                                !group.iter().any(|key| {
                                    matches!(
                                        store.get(key),
                                        Some(ReviewDecision::ApprovedForSession)
                                    )
                                })
                            })
                            .filter_map(|group| group.first().map(|(key, _)| key))
                            .collect()
                    };
                    already_approved =
                        unapproved.is_empty() && !new_paths && !nothing_names_this_command;
                    // Outside the sandbox nothing is added: the prompt says so itself.
                    let why = if sandbox_permissions.requires_escalated_permissions() {
                        None
                    } else {
                        let network = wants_network(additional_permissions.as_ref());
                        let exact = codex_shell_command::session_scope::session_tool_scopes(
                            command,
                            network,
                        )
                        .is_none();
                        why_asked(&unapproved, exact, network, new_paths)
                    };
                    match (why, reason) {
                        (Some(why), Some(reason)) => Some(format!("{why} {reason}")),
                        (why, reason) => why.or(reason),
                    }
                };
                let request = || async {
                    self.request_command_approval(
                        ctx.review_context.turn(),
                        if human_once {
                            ExecApprovalKind::HumanCommand
                        } else {
                            ExecApprovalKind::Command
                        },
                        ctx.review_context.model_context(),
                        ctx.call_id.clone(),
                        Some(&ctx.call_id),
                        human_once.then(|| uuid::Uuid::new_v4().to_string()),
                        Some(environment_id.clone()),
                        command.clone(),
                        cwd.clone(),
                        reason,
                        if human_once {
                            None
                        } else {
                            ctx.network_approval_context
                                .clone()
                                .map(|context| (context, NetworkApprovalTurn::AnyActive))
                        },
                        if human_once {
                            None
                        } else {
                            proposed_execpolicy_amendment.clone()
                        },
                        additional_permissions.clone(),
                        permission_origins.clone(),
                        if human_once {
                            Some(vec![
                                ReviewDecision::Approved,
                                ReviewDecision::denied("rejected by user"),
                                ReviewDecision::Abort,
                            ])
                        } else if additional_permissions.is_some() {
                            // boa-codex: a command with extra permissions can be approved
                            // for the session too. What is remembered is the tool, with
                            // or without the network; the paths are remembered on their
                            // own, and a path not granted yet always asks.
                            Some(vec![
                                ReviewDecision::Approved,
                                ReviewDecision::ApprovedForSession,
                                ReviewDecision::Abort,
                            ])
                        } else {
                            None
                        },
                        /*plugin_attribution_override*/ None,
                    )
                    .await
                };
                if human_once {
                    request().await
                } else {
                    if already_approved {
                        ReviewDecision::ApprovedForSession
                    } else {
                        let decision = request().await;
                        self.services.session_telemetry.counter(
                            "codex.approval.requested",
                            /*inc*/ 1,
                            &[
                                ("tool", "unified_exec"),
                                ("approved", decision.to_opaque_string()),
                            ],
                        );
                        let keys = action.session_store_keys(&decision);
                        if !keys.is_empty() {
                            let mut store = self.services.tool_approvals.lock().await;
                            for key in keys {
                                store.put((key, &policy_fingerprint), ReviewDecision::ApprovedForSession);
                            }
                        }
                        // How much was remembered is settled here; to the rest of the
                        // turn it is an approval for the session.
                        match decision {
                            ReviewDecision::ApprovedPrefixesForSession { .. } => {
                                ReviewDecision::ApprovedForSession
                            }
                            decision => decision,
                        }
                    }
                }
            }
            ApprovalAction::WriteStdin {
                id,
                approval_id,
                environment_id,
                process_id,
                input,
                cwd,
                additional_permissions,
                ..
            } => {
                self.request_command_approval(
                    ctx.review_context.turn(),
                    ExecApprovalKind::WriteStdin,
                    ctx.review_context.model_context(),
                    id.clone(),
                    Some(&ctx.call_id),
                    Some(approval_id.clone()),
                    Some(environment_id.clone()),
                    vec![
                        "write_stdin".to_string(),
                        "--session-id".to_string(),
                        process_id.to_string(),
                        input.clone(),
                    ],
                    cwd.clone(),
                    ctx.approval_reason.clone(),
                    /*network_approval*/ None,
                    /*proposed_execpolicy_amendment*/ None,
                    additional_permissions.clone(),
                    /*permission_origins*/ None,
                    Some(vec![ReviewDecision::Approved, ReviewDecision::Abort]),
                    /*plugin_attribution_override*/ None,
                )
                .await
            }
            ApprovalAction::ApplyPatch {
                changes,
                permissions_preapproved,
                folders_granted,
                ..
            } => {
                let reason = patch_approval_reason(
                    ctx.retry_reason.clone().or_else(|| ctx.approval_reason.clone()),
                    folders_granted,
                );
                let grant_root = patch_folder_grant_root(folders_granted);
                if *permissions_preapproved && reason.is_none() {
                    ReviewDecision::Approved
                } else if ctx.requires_human_approval() {
                    // A managed human decision is never satisfied by an earlier session grant.
                    self.request_patch_approval(
                        ctx.review_context.turn(),
                        ctx.call_id.clone(),
                        changes.as_ref().clone(),
                        reason,
                        grant_root,
                    )
                    .await
                } else {
                    // Local patch (M1.7 c2 + c4): the session grant is looked up by directory
                    // subtree, and a retry after a sandbox denial consults the same cache
                    // instead of prompting again for a patch this session already allowed.
                    with_cached_approval_scoped(
                        &self.services,
                        "apply_patch",
                        action.cache_probe_groups(),
                        action.cache_keys(),
                        || async {
                            self.request_patch_approval(
                                ctx.review_context.turn(),
                                ctx.call_id.clone(),
                                changes.as_ref().clone(),
                                reason.clone(),
                                grant_root.clone(),
                            )
                            .await
                        },
                    )
                    .await
                }
            }
            ApprovalAction::McpToolCall { .. } => {
                return request_mcp_tool_user_approval(
                    self,
                    ctx.review_context.turn(),
                    &ctx.call_id,
                    action,
                )
                .await;
            }
            ApprovalAction::NetworkAccess {
                environment_id,
                command,
                cwd,
                trigger,
                ..
            } => {
                self.request_command_approval(
                    ctx.review_context.turn(),
                    ExecApprovalKind::Command,
                    ctx.review_context.model_context(),
                    ctx.call_id.clone(),
                    trigger.as_ref().map(|trigger| trigger.call_id.as_str()),
                    /*approval_id*/ None,
                    Some(environment_id.clone()),
                    command.clone(),
                    cwd.clone().into(),
                    ctx.approval_reason.clone(),
                    ctx.network_approval_context
                        .clone()
                        .map(|context| (context, NetworkApprovalTurn::Originating)),
                    /*proposed_execpolicy_amendment*/ None,
                    /*additional_permissions*/ None,
                    /*permission_origins*/ None,
                    /*available_decisions*/ None,
                    /*plugin_attribution_override*/ None,
                )
                .await
            }
            ApprovalAction::RequestPermissions { .. } => {
                unreachable!("permission requests are routed directly to Guardian")
            }
        };
        ApprovalResolution::user(decision)
    }
}

fn record_resolution(ctx: &ApprovalContext, resolution: &ApprovalResolution) {
    let source = match resolution.source {
        ApprovalResolutionSource::Hook => ToolDecisionSource::Config,
        ApprovalResolutionSource::Guardian => ToolDecisionSource::AutomatedReviewer,
        ApprovalResolutionSource::User => ToolDecisionSource::User,
    };
    ctx.review_context.turn().session_telemetry.tool_decision(
        &ctx.tool_name,
        &ctx.call_id,
        &resolution.decision,
        Some(source),
    );
}

#[cfg(all(test, unix))]
#[path = "approvals_tests.rs"]
mod tests;
