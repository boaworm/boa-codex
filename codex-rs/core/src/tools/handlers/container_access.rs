//! boa-codex: the `request_container_access` tool. Confined commands cannot reach a
//! container runtime; the model asks, the user decides, and the answer lasts for the session.
//!
//! Access to a container runtime is access to the whole machine (a container can mount any
//! host path), so the prompt says so. See `codex_protocol::container_runtime` for what is
//! granted on each system.

use std::collections::BTreeMap;

use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::container_runtime;
use codex_protocol::container_runtime::ContainerRuntime;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::ReviewDecision;
use codex_protocol::request_permissions::PermissionGrantScope;
use codex_sandboxing::policy_transforms::effective_permission_profile;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_path_uri::PathUri;
use serde::Deserialize;
use serde_json::json;

use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::PreparedPermissionRequest;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::selected_executor;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::PreToolUsePayload;
use crate::tools::registry::ToolExecutor;

pub const TOOL_NAME: &str = "request_container_access";

pub struct ContainerAccessHandler;

/// Why a session with this approval policy cannot use the tool, if it cannot: the grant is
/// made only by asking the user, so under a policy where nobody may be asked the tool has
/// no way to succeed and no way to record an answer. Nothing makes containers available
/// without that answer.
pub(crate) fn policy_refusal(approval_policy: AskForApproval) -> Option<String> {
    crate::exec_policy::prompt_is_rejected_by_policy(approval_policy, /*prompt_is_rule*/ false)
        .map(|_| {
            format!(
                "request_container_access always asks the user, and the approval policy \
             ({approval_policy:?}) does not allow asking. Containers are not available in \
             this session; carry on without them and tell the user what to run themselves."
            )
        })
}

#[derive(Deserialize)]
struct ContainerAccessArgs {
    reason: String,
}

pub(crate) fn create_container_access_tool() -> ToolSpec {
    let properties = BTreeMap::from([(
        "reason".to_string(),
        JsonSchema::string(Some(
            "What you need containers for, in one sentence. The user reads this when deciding."
                .to_string(),
        )),
    )]);
    // The host decides the tool, so the model is told the one that applies here and does not
    // have to try the other first.
    let host = if cfg!(target_os = "macos") {
        "This machine is a Mac: containers are Apple's `container` command line tool \
         (`container ls -a`, `container image list`, `container run`, `container build`). \
         There is no `container ps`. Do not use `docker`: it is not supported here and will \
         not work."
    } else {
        "This machine is Linux: containers are `docker` (and `docker compose`)."
    };
    ToolSpec::Function(ResponsesApiTool {
        name: TOOL_NAME.to_string(),
        description: format!(
            "Asks the user to let your shell commands use containers for the rest of this \
             session. Without it container commands fail inside the sandbox. {host} Call this \
             first, before any container command, when a task needs to list, build or run \
             containers. Containers can mount any folder of the machine, so the user is told \
             that this is full access to the machine, and may say no. If you get a refusal, \
             carry on without containers and tell the user what they can run themselves. \
             After a grant, run the normal commands in the shell."
        ),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["reason".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}

/// What the user is shown, above the model's own reason.
fn warning(runtime: &ContainerRuntime) -> String {
    let what = match runtime {
        ContainerRuntime::AppleContainer { .. } => {
            "Apple's `container` tool (all containers and images on this Mac)".to_string()
        }
        ContainerRuntime::Docker { socket } => {
            format!("Docker through {} (all containers, volumes and images)", socket.display())
        }
    };
    format!(
        "Allow commands to use {what} for the rest of this session? A container can mount any \
         folder of this machine and run as root in it, so this is full access to the machine, \
         not only to this folder."
    )
}

fn answer_for(runtime: &ContainerRuntime) -> String {
    match runtime {
        ContainerRuntime::AppleContainer { binary } => format!(
            "Granted for this session. Use the `container` command ({}), not docker, which \
             does not work here: for example `container ls -a` (there is no `container ps`), \
             `container image list`, `container run`, `container build`.",
            binary.display()
        ),
        // Only the real socket path is mounted, not the `/var/run/docker.sock` link that
        // docker looks at by default, so the command must name the socket.
        ContainerRuntime::Docker { socket } => format!(
            "Granted. Put `DOCKER_HOST=unix://{0}` in front of every docker command, for \
             example `DOCKER_HOST=unix://{0} docker ps` or `DOCKER_HOST=unix://{0} docker \
             compose up -d`: the default socket path is not available in the sandbox.",
            socket.display()
        ),
    }
}

impl ToolExecutor<ToolInvocation> for ContainerAccessHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        create_container_access_tool()
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(async move {
            let respond = FunctionCallError::RespondToModel;
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(respond(
                    "request_container_access received an unsupported payload".to_string(),
                ));
            };
            let args: ContainerAccessArgs = parse_arguments(arguments)?;
            let reply = |text: String, success: bool| {
                Ok(boxed_tool_output(FunctionToolOutput::from_text(
                    text,
                    Some(success),
                )))
            };

            // Ask before anything else: the tool is a prompt of its own, and a policy
            // that forbids the prompt forbids the tool.
            if let Some(refusal) =
                policy_refusal(invocation.step_context.settings.approval_policy())
            {
                return reply(refusal, false);
            }

            let Some(runtime) = container_runtime::detect() else {
                return reply(
                    if cfg!(target_os = "macos") {
                        "No container runtime found: Apple's `container` is not installed. \
                         Nothing was granted; tell the user what to install or run."
                    } else {
                        "No container runtime found: there is no Docker socket on this \
                         machine. Nothing was granted; tell the user what to install or run."
                    }
                    .to_string(),
                    false,
                );
            };

            let step = &invocation.step_context;
            let environment = selected_executor(&invocation.environments, &step.environments)?;
            if environment.environment().is_remote() {
                return reply(
                    "Containers can only be used on this machine, not in a remote environment."
                        .to_string(),
                    false,
                );
            }
            let cwd = environment.cwd().to_abs_path().map_err(|err| {
                respond(format!("the working directory is not a local path: {err}"))
            })?;
            let reason = format!("{}\n\nWhy: {}", warning(&runtime), args.reason.trim());

            match &runtime {
                ContainerRuntime::AppleContainer { .. } => {
                    if container_runtime::apple_container_granted() {
                        return reply(answer_for(&runtime), true);
                    }
                    let decision = invocation
                        .session
                        .request_command_approval(
                            invocation.turn.as_ref(),
                            ExecApprovalKind::Command,
                            invocation.step_context.model_context(),
                            invocation.call_id.clone(),
                            Some(&invocation.call_id),
                            // An approval of its own, not the start of a command item.
                            Some(uuid::Uuid::new_v4().to_string()),
                            /*environment_id*/ None,
                            vec!["(allow containers for this session)".to_string()],
                            PathUri::from(cwd),
                            Some(reason),
                            /*network_approval*/ None,
                            /*proposed_execpolicy_amendment*/ None,
                            /*additional_permissions*/ None,
                            /*permission_origins*/ None,
                            Some(vec![
                                ReviewDecision::ApprovedForSession,
                                ReviewDecision::denied("rejected by user"),
                                ReviewDecision::Abort,
                            ]),
                            /*plugin_attribution_override*/ None,
                        )
                        .await;
                    if !matches!(
                        decision,
                        ReviewDecision::Approved | ReviewDecision::ApprovedForSession
                    ) {
                        return reply(refusal(), false);
                    }
                    container_runtime::grant_apple_container();
                    reply(answer_for(&runtime), true)
                }
                ContainerRuntime::Docker { socket } => {
                    let granted = invocation
                        .turn
                        .granted_permissions(&environment.selection.environment_id);
                    let policy = effective_permission_profile(
                        environment.permission_profile(),
                        granted.as_ref(),
                    )
                    .file_system_sandbox_policy();
                    if policy.can_write_local_path_with_cwd(socket, cwd.as_path()) {
                        return reply(answer_for(&runtime), true);
                    }
                    // The socket is an ordinary write permission, so the user sees the
                    // usual permission prompt and the grant is recorded like any other.
                    let request = PreparedPermissionRequest::parse(
                        &json!({
                            "reason": reason,
                            "permissions": {"file_system": {"write": [socket]}},
                        })
                        .to_string(),
                        environment,
                    )?;
                    let response = invocation
                        .session
                        .request_permissions_for_environment(
                            &invocation.step_context,
                            invocation.call_id.clone(),
                            request,
                            invocation.cancellation_token.clone(),
                        )
                        .await
                        .ok_or_else(|| {
                            respond("request_container_access was cancelled".to_string())
                        })?;
                    if response.permissions.is_empty() {
                        return reply(refusal(), false);
                    }
                    if response.scope != PermissionGrantScope::Session {
                        return reply(
                            format!(
                                "{} It was granted for this turn only: ask again in the next \
                                 turn if containers are needed then.",
                                answer_for(&runtime)
                            ),
                            true,
                        );
                    }
                    reply(answer_for(&runtime), true)
                }
            }
        })
    }
}

fn refusal() -> String {
    "The user did not allow container access. Carry on without containers; tell the user \
     which commands to run themselves."
        .to_string()
}

impl CoreToolRuntime for ContainerAccessHandler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }

    fn pre_tool_use_payload(&self, _invocation: &ToolInvocation) -> Option<PreToolUsePayload> {
        None
    }
}

#[cfg(test)]
#[path = "container_access_tests.rs"]
mod tests;
