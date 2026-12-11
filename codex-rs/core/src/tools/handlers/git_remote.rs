//! boa-codex: the `git_remote` tool, the model's side of the git remote broker in
//! `crate::tools::git_remote`: checks the request, asks the user, and has Codex itself
//! run the fetch or push outside the sandbox.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::cwd_confinement;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ReviewDecision;
use codex_sandboxing::policy_transforms::effective_permission_profile;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use serde::Serialize;
use serde_json::json;

use crate::exec_policy::prompt_is_rejected_by_policy;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::git_remote;
use crate::tools::git_remote::BrokerMode;
use crate::tools::git_remote::GitRemoteArgs;
use crate::tools::git_remote::GitRemotePlan;
use crate::tools::git_remote::GitRemoteRequest;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::selected_executor;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::PreToolUsePayload;
use crate::tools::registry::ToolExecutor;
use crate::tools::sandboxing::with_cached_approval;

pub struct GitRemoteHandler;

pub(crate) fn create_git_remote_tool() -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "operation".to_string(),
            JsonSchema::string_enum(
                vec![json!("fetch"), json!("push")],
                Some("`fetch` downloads from the remote; `push` uploads one local branch.".to_string()),
            ),
        ),
        (
            "remote".to_string(),
            JsonSchema::string(Some(
                "Name of a remote that already exists in the repository, such as `origin`. Not a URL.".to_string(),
            )),
        ),
        (
            "branch".to_string(),
            JsonSchema::string(Some(
                "Push: the local branch to push (required). Fetch: the branch to fetch; omit to fetch what the remote is configured for.".to_string(),
            )),
        ),
        (
            "remote_branch".to_string(),
            JsonSchema::string(Some(
                "Push only: the branch name on the remote. Defaults to `branch`.".to_string(),
            )),
        ),
        (
            "force_with_lease".to_string(),
            JsonSchema::boolean(Some(
                "Push only: replace the remote branch if nobody else has pushed to it since the last fetch. Defaults to false.".to_string(),
            )),
        ),
        (
            "prune".to_string(),
            JsonSchema::boolean(Some(
                "Fetch only: also remove remote-tracking branches that were deleted on the remote.".to_string(),
            )),
        ),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: git_remote::TOOL_NAME.to_string(),
        description: "Fetches from or pushes to a git remote of the current repository. Use this instead of running `git push`, `git fetch` or `git pull` in the shell: it needs no extra permissions, no network access for the command and no credentials, because Codex runs the transfer itself with the user's own git sign-in after the user approves it. For a pull, call this with `fetch` and then run `git merge` or `git rebase` in the shell, which needs no network. It only fetches, or pushes one branch (optionally with force-with-lease): no tags, no deletes, no other options.".to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["operation".to_string(), "remote".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}

/// Why a session with this approval policy cannot use the tool, if it cannot: the tool
/// always asks, so a policy under which nobody can be asked refuses it. No setting
/// makes it run unasked.
pub(crate) fn policy_refusal(approval_policy: AskForApproval) -> Option<String> {
    prompt_is_rejected_by_policy(approval_policy, /*prompt_is_rule*/ false).map(|_| {
        format!(
            "git_remote always asks the user, and the approval policy ({approval_policy:?}) does not allow asking. It cannot be used in this session."
        )
    })
}

/// Whether the session may use the git directory `dir` (a resolved path): it lies in a
/// launch directory, or the user has made it writable, at startup or since.
pub(crate) fn git_dir_approved(
    dir: &Path,
    roots: &[PathBuf],
    policy: &FileSystemSandboxPolicy,
    cwd: &Path,
) -> bool {
    roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| dir.starts_with(root))
        || policy.can_write_local_path_with_cwd(dir, cwd)
}

/// What "don't ask again this session" covers for a fetch. A push is never remembered.
#[derive(Serialize, Clone)]
struct FetchApprovalKey {
    tool: &'static str,
    git_dir: PathBuf,
    remote: String,
    /// So that the answer does not carry over to another server under the same name.
    url: String,
}

impl ToolExecutor<ToolInvocation> for GitRemoteHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(git_remote::TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        create_git_remote_tool()
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(async move {
            let respond = FunctionCallError::RespondToModel;
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(respond(
                    "git_remote handler received unsupported payload".to_string(),
                ));
            };
            let args: GitRemoteArgs = parse_arguments(arguments)?;
            let request = GitRemoteRequest::from_args(args).map_err(respond)?;

            let Some(confinement) = cwd_confinement::active() else {
                return Err(respond(
                    "git_remote is only available while commands are confined to the launch directory; run git in the shell.".to_string(),
                ));
            };
            let step = &invocation.step_context;
            if let Some(refusal) = policy_refusal(step.settings.approval_policy()) {
                return Err(respond(refusal));
            }
            let environment = selected_executor(&invocation.environments, &step.environments)?;
            if environment.environment().is_remote() {
                return Err(respond(
                    "git_remote only works for a repository on this machine.".to_string(),
                ));
            }
            let cwd = environment.cwd().to_abs_path().map_err(|err| {
                respond(format!("git_remote: the working directory is not a local path: {err}"))
            })?;

            let granted = invocation
                .turn
                .granted_permissions(&environment.selection.environment_id);
            let policy = effective_permission_profile(
                environment.permission_profile(),
                granted.as_ref(),
            )
            .file_system_sandbox_policy();
            let roots: Vec<PathBuf> = confinement
                .roots()
                .iter()
                .map(|root| root.as_path().to_path_buf())
                .collect();
            let approved =
                |dir: &Path| git_dir_approved(dir, &roots, &policy, cwd.as_path());
            // What the session could still change while it runs. A configuration file
            // git is about to read must not be one of those: the check is worth only as
            // much as the file it read, and a background loop can win the gap between.
            let config_is_writable =
                |path: &Path| policy.can_write_local_path_with_cwd(path, cwd.as_path());
            let plan = git_remote::prepare(
                cwd.as_path(),
                request.clone(),
                &approved,
                &config_is_writable,
                BrokerMode::Product,
            )
            .map_err(respond)?;

            let decision = ask(&invocation, &plan).await.map_err(respond)?;
            if !matches!(
                decision,
                ReviewDecision::Approved | ReviewDecision::ApprovedForSession
            ) {
                return Err(respond(format!(
                    "The user did not approve this git_remote {}. Nothing was run.",
                    if plan.request.is_push() { "push" } else { "fetch" }
                )));
            }

            // Checked again: the repository may have changed while the user was reading.
            let current = git_remote::prepare(
                cwd.as_path(),
                request,
                &approved,
                &config_is_writable,
                BrokerMode::Product,
            )
            .map_err(respond)?;
            if !plan.same_operation(&current) {
                return Err(respond(
                    "git_remote refused: the repository's configuration changed while the user was being asked. Nothing was run; call the tool again.".to_string(),
                ));
            }

            let output = git_remote::execute(
                &plan,
                &invocation.cancellation_token,
                git_remote::GIT_COMMAND_TIMEOUT,
            )
            .await;
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                output.text,
                Some(output.success),
            )))
        })
    }
}

/// Asks the user through the exec approval prompt. The prompt shows the reason line and
/// the exact commands, and no permissions: the tool asks the sandbox for none.
///
/// A push is a `HumanCommand`: a fresh decision by a person every time, which no rule,
/// reviewer or earlier answer can stand in for, and "for the session" is not offered (an
/// answer of that kind from a client is turned into a refusal by the session). A fetch
/// may be remembered for the session, for this git directory, remote and URL.
async fn ask(invocation: &ToolInvocation, plan: &GitRemotePlan) -> Result<ReviewDecision, String> {
    let command = plan.approval_command()?;
    let top = AbsolutePathBuf::from_absolute_path(&plan.repo.worktree_top)
        .map_err(|err| format!("git_remote: {err}"))?;
    let push = plan.request.is_push();
    let request = || async move {
        invocation
            .session
            .request_command_approval(
                invocation.turn.as_ref(),
                if push {
                    ExecApprovalKind::HumanCommand
                } else {
                    ExecApprovalKind::Command
                },
                invocation.step_context.model_context(),
                invocation.call_id.clone(),
                Some(&invocation.call_id),
                // An approval of its own, not the start of a command item: Codex runs
                // this, not the command runtime.
                Some(uuid::Uuid::new_v4().to_string()),
                /*environment_id*/ None,
                command,
                PathUri::from(top),
                Some(plan.approval_reason()),
                /*network_approval*/ None,
                /*proposed_execpolicy_amendment*/ None,
                /*additional_permissions*/ None,
                /*permission_origins*/ None,
                Some(if push {
                    vec![
                        ReviewDecision::Approved,
                        ReviewDecision::denied("rejected by user"),
                        ReviewDecision::Abort,
                    ]
                } else {
                    vec![
                        ReviewDecision::Approved,
                        ReviewDecision::ApprovedForSession,
                        ReviewDecision::denied("rejected by user"),
                        ReviewDecision::Abort,
                    ]
                }),
                /*plugin_attribution_override*/ None,
            )
            .await
    };
    if push {
        return Ok(request().await);
    }
    let key = FetchApprovalKey {
        tool: git_remote::TOOL_NAME,
        git_dir: plan.repo.git_dir.clone(),
        remote: plan.request.remote().to_string(),
        url: plan.display_url.clone(),
    };
    Ok(with_cached_approval(
        &invocation.session.services,
        git_remote::TOOL_NAME,
        vec![key],
        request,
    )
    .await)
}

impl CoreToolRuntime for GitRemoteHandler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }

    fn pre_tool_use_payload(&self, _invocation: &ToolInvocation) -> Option<PreToolUsePayload> {
        None
    }
}

#[cfg(test)]
#[path = "git_remote_tests.rs"]
mod tests;
