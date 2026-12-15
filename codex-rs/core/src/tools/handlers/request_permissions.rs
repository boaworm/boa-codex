use std::path::Path;

use codex_protocol::models::FileSystemPermissions;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxPolicyContext;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::request_permissions::RequestPermissionProfile;
use codex_protocol::request_permissions::RequestPermissionsArgs;
use codex_sandboxing::policy_transforms::normalize_additional_permissions_with_context;
use codex_utils_path_uri::LegacyAppPathString;
use serde_json::Value;

use crate::function_tool::FunctionCallError;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::function_tool_environment;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::selected_executor;
use crate::tools::handlers::shell_spec::create_request_permissions_tool;
use crate::tools::handlers::shell_spec::request_permissions_tool_description;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use crate::tools::registry::with_updated_function_input;
use crate::tools::sandboxing::ApprovalAction;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use serde::Deserialize;

pub struct RequestPermissionsHandler;

/// Literal paths are resolved in the selected environment. Entries such as
/// `project_roots` stay symbolic until the grant is applied.
pub(crate) struct PreparedPermissionRequest {
    pub(crate) environment_id: String,
    pub(crate) reason: Option<String>,
    pub(crate) permissions: RequestPermissionProfile,
}

impl PreparedPermissionRequest {
    /// The caller selects the executor from the tool arguments before resolving permission paths.
    pub(crate) fn parse(
        arguments: &str,
        turn_environment: &TurnEnvironment,
    ) -> Result<Self, FunctionCallError> {
        let sandbox_context =
            turn_environment.sandbox_context(/*additional_permissions*/ None);
        let context = sandbox_context.policy_context();
        let mut arguments: Value = parse_arguments(arguments)?;
        resolve_permission_path_strings(&mut arguments, &context)?;
        let mut args: RequestPermissionsArgs =
            serde_json::from_value(arguments).map_err(|err| {
                FunctionCallError::RespondToModel(format!(
                    "failed to parse function arguments: {err}"
                ))
            })?;
        args.permissions =
            normalize_additional_permissions_with_context(args.permissions.into(), &context)
                .map(RequestPermissionProfile::from)
                .map_err(FunctionCallError::RespondToModel)?;
        // boa-codex: while confined, a grant made here lasts for the session, and the
        // network is never given for longer than one command. A request that asks for it is
        // refused as a whole, also when it asks for files too: granting the files and dropping
        // the network without a word left the model believing it had the network, and every
        // command after that failed with what looked like a DNS fault.
        if codex_protocol::cwd_confinement::active().is_some() {
            refuse_session_network(&mut args.permissions)
                .map_err(FunctionCallError::RespondToModel)?;
        }
        if args.permissions.is_empty() {
            return Err(FunctionCallError::RespondToModel(
                "request_permissions requires at least one permission".to_string(),
            ));
        }
        // boa-codex: the answer to a request lasts for the session, so the request has to
        // name something a person can judge. A write on `/`, on the home directory or on a
        // folder above the launch directory is not a permission but the machine: every file
        // below it, including the ones the confinement exists to keep out.
        if codex_protocol::cwd_confinement::active().is_some()
            && let Some(target) = broad_write_target(
                args.permissions.file_system.as_ref(),
                codex_protocol::cwd_confinement::too_broad_write_target,
            )
        {
            return Err(FunctionCallError::RespondToModel(format!(
                "request_permissions cannot ask to write {target}: the whole filesystem, \
                 the user's home directory and a folder above the working directory each \
                 cover every file below them. Ask for the one file you need."
            )));
        }
        Ok(Self {
            environment_id: turn_environment.selection.environment_id.clone(),
            reason: args.reason,
            permissions: args.permissions,
        })
    }

    pub(crate) fn approval_action(&self, call_id: &str, turn_id: &str) -> ApprovalAction {
        ApprovalAction::RequestPermissions {
            id: call_id.to_owned(),
            environment_id: self.environment_id.clone(),
            turn_id: turn_id.to_owned(),
            reason: self.reason.clone(),
            permissions: self.permissions.clone(),
        }
    }
}

/// boa-codex: what a confined session does with the network part of a `request_permissions`
/// call. The network is approved one command at a time, so a request that asks for it is
/// refused as a whole, with what to do instead, also when it asks for files as well. A network
/// entry that asks for nothing (`enabled` unset or false) is dropped.
pub(crate) fn refuse_session_network(
    permissions: &mut RequestPermissionProfile,
) -> Result<(), String> {
    match permissions.network.take() {
        Some(network) if network.enabled == Some(true) => {
            Err(network_is_per_command_message(!permissions.is_empty()))
        }
        _ => Ok(()),
    }
}

/// What the model is told when it asks `request_permissions` for the network while confined.
/// `with_other_permissions` says the request named files too, none of which were granted.
fn network_is_per_command_message(with_other_permissions: bool) -> String {
    let mut message = String::from(
        "network access cannot be requested for the session; it is approved one command at a \
         time. Run the command that needs it with `sandbox_permissions: \
         \"with_additional_permissions\"` and `additional_permissions: {\"network\": \
         {\"enabled\": true}}`.",
    );
    if with_other_permissions {
        message.push_str(
            " Nothing in this request was granted: ask for the file permissions again in a \
             request without `network`.",
        );
    }
    message
}

/// The first entry in `file_system` that asks to write more than one can answer for: the
/// whole filesystem (`:root`), or a path for which `too_broad` holds. `None` when the
/// request is about files. `too_broad` is a parameter so that a test can say what the
/// launch directories are without installing a confinement for the whole test binary.
///
/// Both doors a model can name a path through are checked with this: `request_permissions`
/// and `exec_command`'s `additional_permissions`.
pub(crate) fn broad_write_target(
    file_system: Option<&FileSystemPermissions>,
    too_broad: impl Fn(&Path) -> bool,
) -> Option<String> {
    file_system
        .iter()
        .flat_map(|file_system| &file_system.entries)
        .filter(|entry| entry.access == FileSystemAccessMode::Write)
        .find_map(|entry| match &entry.path {
            FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            } => Some("the whole filesystem".to_string()),
            FileSystemPath::Path { path } => path
                .to_abs_path()
                .ok()
                .filter(|path| too_broad(path.as_path()))
                .map(|path| path.as_path().display().to_string()),
            FileSystemPath::GlobPattern { .. } => None,
            FileSystemPath::Special { .. } => None,
        })
}

#[derive(Deserialize)]
struct RequestPermissionsEnvironmentArgs {
    #[serde(alias = "environmentId")]
    environment_id: Option<String>,
}

impl ToolExecutor<ToolInvocation> for RequestPermissionsHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("request_permissions")
    }

    fn spec(&self) -> ToolSpec {
        create_request_permissions_tool(request_permissions_tool_description())
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl RequestPermissionsHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            environments,
            session,
            step_context,
            cancellation_token,
            call_id,
            payload,
            ..
        } = invocation;

        let arguments = match payload {
            ToolPayload::Function { arguments } => arguments,
            _ => {
                return Err(FunctionCallError::RespondToModel(
                    "request_permissions handler received unsupported payload".to_string(),
                ));
            }
        };

        let turn_environment = selected_executor(&environments, &step_context.environments)?;
        let request = PreparedPermissionRequest::parse(&arguments, turn_environment)?;
        let response = session
            .request_permissions_for_environment(
                &step_context,
                call_id,
                request,
                cancellation_token,
            )
            .await
            .ok_or_else(|| {
                FunctionCallError::RespondToModel(
                    "request_permissions was cancelled before receiving a response".to_string(),
                )
            })?;

        let content = serde_json::to_string(&response).map_err(|err| {
            FunctionCallError::Fatal(format!(
                "failed to serialize request_permissions response: {err}"
            ))
        })?;

        Ok(boxed_tool_output(FunctionToolOutput::from_text(
            content,
            Some(true),
        )))
    }
}

impl CoreToolRuntime for RequestPermissionsHandler {
    fn environments_for_input(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        function_tool_environment(invocation, |args: RequestPermissionsEnvironmentArgs| {
            args.environment_id
        })
    }

    fn with_updated_hook_input(
        &self,
        invocation: ToolInvocation,
        mut updated_input: Value,
    ) -> Result<ToolInvocation, FunctionCallError> {
        // The public permission tool accepts either spelling of this selector.
        if let Some(args) = updated_input.as_object_mut()
            && let Some(alias) = args.remove("environmentId")
            && args.insert("environment_id".to_string(), alias).is_some()
        {
            return Err(FunctionCallError::RespondToModel(
                "duplicate field `environment_id`".to_string(),
            ));
        }
        with_updated_function_input(invocation, updated_input)
    }
}

#[cfg(test)]
#[path = "request_permissions_tests.rs"]
mod tests;

fn resolve_permission_path_strings(
    arguments: &mut Value,
    context: &FileSystemSandboxPolicyContext<'_>,
) -> Result<(), FunctionCallError> {
    let Some(file_system) = arguments
        .pointer_mut("/permissions/file_system")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let mut legacy_entries = Vec::new();
    for (field, access) in [("read", "read"), ("write", "write")] {
        if let Some(paths) = file_system.remove(field) {
            if paths.is_null() {
                continue;
            }
            let Value::Array(paths) = paths else {
                file_system.insert(field.to_string(), paths);
                continue;
            };
            for mut path in paths {
                resolve_permission_path_string(&mut path, context)?;
                legacy_entries.push(serde_json::json!({
                    "path": {"type": "path", "path": path},
                    "access": access,
                }));
            }
        }
    }
    if !legacy_entries.is_empty() {
        file_system
            .entry("entries".to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| {
                FunctionCallError::RespondToModel(
                    "request_permissions file_system.entries must be an array".to_string(),
                )
            })?
            .extend(legacy_entries);
    }
    if let Some(entries) = file_system.get_mut("entries").and_then(Value::as_array_mut) {
        for entry in entries {
            if entry.pointer("/path/type").and_then(Value::as_str) == Some("path")
                && let Some(path) = entry.pointer_mut("/path/path")
            {
                resolve_permission_path_string(path, context)?;
            }
        }
    }
    Ok(())
}

fn resolve_permission_path_string(
    value: &mut Value,
    context: &FileSystemSandboxPolicyContext<'_>,
) -> Result<(), FunctionCallError> {
    let Some(path) = value.as_str() else {
        return Ok(());
    };
    let cwd = context.cwd;
    let convention = cwd.infer_path_convention().ok_or_else(|| {
        FunctionCallError::RespondToModel(format!(
            "request_permissions cwd `{cwd}` has no path convention"
        ))
    })?;
    let path = LegacyAppPathString::from_string(path)
        .resolve_against(cwd, context.user_home_dir)
        .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?;
    if path.is_opaque() || std::str::from_utf8(&path.decoded_path_bytes()).is_err() {
        return Err(FunctionCallError::RespondToModel(
            "permission path cannot be represented losslessly".to_string(),
        ));
    }
    let path = LegacyAppPathString::from_path_uri(&path, convention)
        .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?;
    *value = Value::String(path.into_string());
    Ok(())
}
