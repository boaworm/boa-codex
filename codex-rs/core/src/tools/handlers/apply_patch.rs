use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::apply_patch;
use crate::apply_patch::convert_apply_patch_to_protocol;
use crate::function_tool::FunctionCallError;
use crate::safety::PatchPolicyMatcher;
use crate::safety::PatchSandboxRoute;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::ApplyPatchToolOutput;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::SharedTurnDiffTracker;
use crate::tools::context::ToolEnvironments;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::events::ToolEmitter;
use crate::tools::events::ToolEventCtx;
use crate::tools::handlers::apply_granted_turn_permissions;
use crate::tools::handlers::apply_patch_spec::ApplyPatchToolArgs;
use crate::tools::handlers::apply_patch_spec::create_apply_patch_freeform_tool;
use crate::tools::handlers::apply_patch_spec::create_apply_patch_json_tool;
use crate::tools::handlers::file_system_sandbox_policy_context_for_cwd;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::resolve_tool_environment;
use crate::tools::handlers::selected_executor;
use crate::tools::handlers::updated_hook_command;
use crate::tools::hook_names::HookToolName;
use crate::tools::orchestrator::ToolOrchestrator;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::PostToolUsePayload;
use crate::tools::registry::PreToolUsePayload;
use crate::tools::registry::ToolArgumentDiffConsumer;
use crate::tools::registry::ToolExecutor;
use crate::tools::runtimes::apply_patch::ApplyPatchRequest;
use crate::tools::runtimes::apply_patch::ApplyPatchRuntime;
use crate::tools::sandboxing::ExecApprovalRequirement;
use crate::tools::sandboxing::ToolCtx;
use crate::windows_sandbox::windows_sandbox_level_for_legacy_checks;
use codex_apply_patch::ApplyPatchAction;
use codex_apply_patch::ApplyPatchFileChange;
use codex_apply_patch::Hunk;
use codex_apply_patch::StreamingPatchParser;
use codex_exec_server::ExecutorFileSystem;
use codex_features::Feature;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::openai_models::ApplyPatchToolType;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::FileChange;
use codex_protocol::protocol::PatchApplyUpdatedEvent;
use codex_sandboxing::policy_transforms::effective_file_system_sandbox_policy;
use codex_sandboxing::policy_transforms::normalize_additional_permissions;
use codex_sandboxing::policy_transforms::normalize_additional_permissions_with_context;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_path_uri::PathUri;

const APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL: Duration = Duration::from_millis(500);

/// Handles `apply_patch` requests and routes verified patches to the selected
/// environment filesystem.
///
/// The patch arrives either as a freeform `custom` tool call or as a function call
/// whose `input` argument holds the patch, depending on `apply_patch_tool_type`.
#[derive(Default)]
pub struct ApplyPatchHandler {
    multi_environment: bool,
    apply_patch_tool_type: ApplyPatchToolType,
}

impl ApplyPatchHandler {
    pub(crate) fn new(
        apply_patch_tool_type: ApplyPatchToolType,
        multi_environment: bool,
    ) -> Self {
        Self {
            multi_environment,
            apply_patch_tool_type,
        }
    }
}

#[derive(Default)]
struct ApplyPatchArgumentDiffConsumer {
    parser: StreamingPatchParser,
    last_sent_at: Option<Instant>,
    pending: Option<PatchApplyUpdatedEvent>,
}

impl ToolArgumentDiffConsumer for ApplyPatchArgumentDiffConsumer {
    fn consume_diff(
        &mut self,
        turn: &TurnContext,
        call_id: String,
        diff: &str,
    ) -> Option<EventMsg> {
        if !turn
            .config
            .features
            .enabled(Feature::ApplyPatchStreamingEvents)
        {
            return None;
        }

        self.push_delta(call_id, diff)
            .map(EventMsg::PatchApplyUpdated)
    }

    fn finish(&mut self) -> Result<Option<EventMsg>, FunctionCallError> {
        self.finish_update_on_complete()
            .map(|event| event.map(EventMsg::PatchApplyUpdated))
    }
}

impl ApplyPatchArgumentDiffConsumer {
    fn push_delta(&mut self, call_id: String, delta: &str) -> Option<PatchApplyUpdatedEvent> {
        let hunks = self.parser.push_delta(delta).ok()?;
        if hunks.is_empty() {
            return None;
        }
        let changes = convert_apply_patch_hunks_to_protocol(&hunks);
        let event = PatchApplyUpdatedEvent { call_id, changes };
        let now = Instant::now();
        match self.last_sent_at {
            Some(last_sent_at)
                if now.duration_since(last_sent_at) < APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL =>
            {
                self.pending = Some(event);
                None
            }
            Some(_) | None => {
                self.pending = None;
                self.last_sent_at = Some(now);
                Some(event)
            }
        }
    }

    fn finish_update_on_complete(
        &mut self,
    ) -> Result<Option<PatchApplyUpdatedEvent>, FunctionCallError> {
        self.parser.finish().map_err(|err| {
            FunctionCallError::RespondToModel(format!("failed to parse apply_patch: {err}"))
        })?;

        let event = self.pending.take();
        if event.is_some() {
            self.last_sent_at = Some(Instant::now());
        }
        Ok(event)
    }
}

fn convert_apply_patch_hunks_to_protocol(hunks: &[Hunk]) -> HashMap<PathBuf, FileChange> {
    hunks
        .iter()
        .map(|hunk| {
            let path = hunk_source_path(hunk).to_path_buf();
            let change = match hunk {
                Hunk::AddFile { contents, .. } => FileChange::Add {
                    content: contents.clone(),
                },
                Hunk::DeleteFile { .. } => FileChange::Delete {
                    content: String::new(),
                },
                Hunk::UpdateFile {
                    chunks, move_path, ..
                } => FileChange::Update {
                    unified_diff: format_update_chunks_for_progress(chunks),
                    move_path: move_path.clone(),
                },
            };
            (path, change)
        })
        .collect()
}

fn hunk_source_path(hunk: &Hunk) -> &Path {
    match hunk {
        Hunk::AddFile { path, .. } | Hunk::DeleteFile { path } | Hunk::UpdateFile { path, .. } => {
            path
        }
    }
}

fn format_update_chunks_for_progress(chunks: &[codex_apply_patch::UpdateFileChunk]) -> String {
    let mut unified_diff = String::new();
    for chunk in chunks {
        match &chunk.change_context {
            Some(context) => {
                unified_diff.push_str("@@ ");
                unified_diff.push_str(context);
                unified_diff.push('\n');
            }
            None => {
                unified_diff.push_str("@@");
                unified_diff.push('\n');
            }
        }
        for line in &chunk.old_lines {
            unified_diff.push('-');
            unified_diff.push_str(line);
            unified_diff.push('\n');
        }
        for line in &chunk.new_lines {
            unified_diff.push('+');
            unified_diff.push_str(line);
            unified_diff.push('\n');
        }
        if chunk.is_end_of_file {
            unified_diff.push_str("*** End of File");
            unified_diff.push('\n');
        }
    }
    unified_diff
}

fn file_paths_for_action(action: &ApplyPatchAction) -> Vec<PathUri> {
    let mut keys = Vec::new();
    for (path, change) in action.changes() {
        keys.push(path.clone());

        if let ApplyPatchFileChange::Update { move_path, .. } = change
            && let Some(dest) = move_path
        {
            keys.push(dest.clone());
        }
    }

    keys
}

/// boa-codex: what one patch target needs from the write permission the user answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PatchWriteNeed {
    /// Rewrite the contents of a file that is already there. A grant on that file alone is
    /// enough, and it opens nothing else in its folder.
    Contents,
    /// Create or remove the name in the folder that holds the file. Only write on that
    /// folder can do this, so the answer is wider than the file in the patch.
    Folder,
}

/// boa-codex: the write permissions a patch is applied under, and the folders among them.
#[derive(Debug)]
pub(crate) struct PatchWritePermissions {
    pub(crate) permissions: Option<AdditionalPermissionProfile>,
    /// The grants that hold more than the files of the patch. The approval prompt names
    /// these, because approving the patch opens them as well.
    pub(crate) folders: Vec<PathUri>,
}

/// The need of every patch target: an existing file is rewritten in place, while adding or
/// deleting one is an operation in the folder that holds it.
fn patch_write_targets(action: &ApplyPatchAction) -> Vec<(PathUri, PatchWriteNeed)> {
    let mut targets = Vec::new();
    for (path, change) in action.changes() {
        match change {
            ApplyPatchFileChange::Add { .. } => {
                targets.push((path.clone(), write_need_for_target(path)));
            }
            ApplyPatchFileChange::Delete { .. } => {
                // Removing a file writes its containing folder, not the file.
                targets.push((path.clone(), PatchWriteNeed::Folder));
            }
            ApplyPatchFileChange::Update { move_path, .. } => match move_path {
                None => targets.push((path.clone(), PatchWriteNeed::Contents)),
                Some(destination) => {
                    // A move writes the destination and then removes the source.
                    targets.push((destination.clone(), write_need_for_target(destination)));
                    targets.push((path.clone(), PatchWriteNeed::Folder));
                }
            },
        }
    }
    targets
}

/// A name that is already there is opened; a name that is not has to be created. A target
/// this process cannot stat (a path in another executor, say) is taken to be new.
fn write_need_for_target(path: &PathUri) -> PatchWriteNeed {
    match path.to_abs_path() {
        Ok(local) if local.as_path().symlink_metadata().is_ok() => PatchWriteNeed::Contents,
        _ => PatchWriteNeed::Folder,
    }
}

/// The folder a patch target lives in, lexically. Host path rules can recover the parent of
/// an opaque local path: `to_abs_path` verifies that the target round-trips losslessly.
fn target_folder(path: &PathUri, sandbox_route: PatchSandboxRoute) -> Option<PathUri> {
    path.parent().or_else(|| match sandbox_route {
        PatchSandboxRoute::Platform(_) => path.to_abs_path().ok()?.parent().map(PathUri::from),
        PatchSandboxRoute::ExecutorManaged => None,
    })
}

/// boa-codex: the folders a patch may be given write access to. Handing out a folder is the
/// one answer that is wider than what was asked for, so it keeps the limits of the
/// "the whole folder" answer (see [`codex_protocol::cwd_confinement::folder_grant_uri`]):
/// never the home directory or anything above it, and never a folder directly below the
/// root. A folder holding protected metadata (`.git`, `.codex`, ...) is never granted
/// either, because those paths are approved file by file.
fn allowed_folder_grant(path: &PathUri, folder: &PathUri) -> io::Result<PathUri> {
    let refused = |reason| {
        io::Error::other(format!(
            "apply_patch cannot change {path}: it needs write on the folder {folder}, which is never granted ({reason})"
        ))
    };
    if crate::tools::approvals::patch_path_is_protected(path) {
        return Err(refused("the path is inside a protected metadata folder"));
    }
    if codex_protocol::cwd_confinement::folder_grant_uri(path).is_none() {
        return Err(refused(
        "it is the home directory or above, or a folder directly below the root",
    ));
    }
    Ok(folder.clone())
}

fn write_permissions_for_paths(
    targets: &[(PathUri, PatchWriteNeed)],
    matching: &PatchPolicyMatcher<'_>,
) -> io::Result<PatchWritePermissions> {
    let sandbox_route = matching.sandbox_route;
    let context = &matching.context;
    let mut write_paths = Vec::new();
    let mut folders = Vec::new();
    for (path, need) in targets {
        if matches!(need, PatchWriteNeed::Contents) {
            // The patch rewrites this file and nothing else, so the file is the whole grant.
            if !matching.can_write_path(path)? {
                write_paths.push(path.clone());
            }
            continue;
        }
        let Some(folder) = target_folder(path, sandbox_route) else {
            // No folder can be named for this target: grant the target itself.
            if !matching.can_write_path(path)? {
                write_paths.push(path.clone());
            }
            continue;
        };
        // Skip already-writable folders before deriving permissions. Otherwise, a writable
        // directory could grant access to its parent.
        if matching.can_write_path(&folder)? {
            continue;
        }
        let folder = allowed_folder_grant(path, &folder)?;
        if !folders.contains(&folder) {
            folders.push(folder.clone());
        }
        // Write on the folder covers the file in it, so only the folder is granted.
        write_paths.push(folder);
    }
    write_paths.sort_by_key(PathUri::to_string);
    write_paths.dedup();

    if write_paths.is_empty() {
        return Ok(PatchWritePermissions {
            permissions: None,
            folders,
        });
    }
    let permissions = AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_path_uris(
            Some(vec![]),
            Some(write_paths),
        )),
        ..Default::default()
    };

    Ok(PatchWritePermissions {
        permissions: match sandbox_route {
            PatchSandboxRoute::Platform(_) => normalize_additional_permissions(permissions).ok(),
            PatchSandboxRoute::ExecutorManaged => {
                normalize_additional_permissions_with_context(permissions, context).ok()
            }
        },
        folders,
    })
}

/// Extracts the patch text from either call shape: the freeform `custom` tool sends
/// the raw patch, the function tool sends it in the `input` argument.
pub(crate) fn patch_input_from_payload(payload: &ToolPayload) -> Result<String, FunctionCallError> {
    match payload {
        ToolPayload::Custom { input } => Ok(input.clone()),
        ToolPayload::Function { arguments } => {
            Ok(parse_arguments::<ApplyPatchToolArgs>(arguments)?.input)
        }
        _ => Err(FunctionCallError::RespondToModel(
            "apply_patch handler received unsupported payload".to_string(),
        )),
    }
}

/// Extracts the raw patch text used as the command-shaped hook input for apply_patch.
///
/// The apply_patch tool can arrive as the older JSON/function shape or as a
/// freeform custom tool call. Both represent the same file edit operation, so
/// hooks see the raw patch body in `tool_input.command` either way.
fn apply_patch_payload_command(payload: &ToolPayload) -> Option<String> {
    patch_input_from_payload(payload).ok()
}

impl ToolExecutor<ToolInvocation> for ApplyPatchHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("apply_patch")
    }

    fn spec(&self) -> ToolSpec {
        match self.apply_patch_tool_type {
            ApplyPatchToolType::Freeform => {
                create_apply_patch_freeform_tool(self.multi_environment)
            }
            ApplyPatchToolType::Function => create_apply_patch_json_tool(),
        }
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl ApplyPatchHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            environments,
            session,
            step_context,
            cancellation_token,
            tracker,
            call_id,
            tool_name,
            payload,
            ..
        } = invocation;

        let patch_input = patch_input_from_payload(&payload)?;
        let turn_environment = selected_executor(&environments, &step_context.environments)?;
        let request = prepare_patch_request(&patch_input, turn_environment, &step_context).await?;
        let tool_ctx = ToolCtx {
            session,
            step_context,
            cancellation_token,
            call_id,
            tool_name,
        };
        let content = execute_prepared_patch(request, Some(&tracker), tool_ctx).await?;
        Ok(boxed_tool_output(ApplyPatchToolOutput::from_text(content)))
    }
}

impl CoreToolRuntime for ApplyPatchHandler {
    fn environments_for_input(
        &self,
        invocation: &ToolInvocation,
    ) -> Result<ToolEnvironments, FunctionCallError> {
        let patch_input = patch_input_from_payload(&invocation.payload)?;
        let args = codex_apply_patch::parse_patch(&patch_input).map_err(|err| {
            FunctionCallError::RespondToModel(format!("apply_patch verification failed: {err}"))
        })?;
        let environment_id =
            require_environment_id(args.environment_id.as_deref(), self.multi_environment)?;
        let environment = resolve_tool_environment(
            &invocation.step_context.environments,
            environment_id.as_deref(),
        )?;
        Ok(ToolEnvironments::single_executor(environment))
    }

    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(
            payload,
            ToolPayload::Function { .. } | ToolPayload::Custom { .. }
        )
    }

    fn create_diff_consumer(&self) -> Option<Box<dyn ToolArgumentDiffConsumer>> {
        Some(Box::<ApplyPatchArgumentDiffConsumer>::default())
    }

    fn pre_tool_use_payload(&self, invocation: &ToolInvocation) -> Option<PreToolUsePayload> {
        apply_patch_payload_command(&invocation.payload).map(|command| PreToolUsePayload {
            tool_name: HookToolName::apply_patch(),
            tool_input: serde_json::json!({ "command": command }),
        })
    }

    fn with_updated_hook_input(
        &self,
        mut invocation: ToolInvocation,
        updated_input: serde_json::Value,
    ) -> Result<ToolInvocation, FunctionCallError> {
        let patch = updated_hook_command(&updated_input)?;
        let args = codex_apply_patch::parse_patch(patch).map_err(|err| {
            FunctionCallError::RespondToModel(format!("apply_patch verification failed: {err}"))
        })?;
        if let Some(id) =
            require_environment_id(args.environment_id.as_deref(), self.multi_environment)?
            && Some(id.as_str()) != invocation.environments.single_id()
        {
            return Err(FunctionCallError::RespondToModel(
                "PreToolUse hook cannot change the tool environment".to_string(),
            ));
        }
        invocation.payload = match invocation.payload {
            ToolPayload::Custom { .. } => ToolPayload::Custom {
                input: patch.to_string(),
            },
            ToolPayload::Function { .. } => ToolPayload::Function {
                arguments: serde_json::to_string(&ApplyPatchToolArgs {
                    input: patch.to_string(),
                })
                .map_err(|err| {
                    FunctionCallError::Fatal(format!(
                        "failed to serialize updated apply_patch arguments: {err}"
                    ))
                })?,
            },
            payload => payload,
        };
        Ok(invocation)
    }

    fn post_tool_use_payload(
        &self,
        invocation: &ToolInvocation,
        result: &dyn crate::tools::context::ToolOutput,
    ) -> Option<PostToolUsePayload> {
        let tool_response =
            result.post_tool_use_response(&invocation.call_id, &invocation.payload)?;
        Some(PostToolUsePayload {
            tool_cwd: result.post_tool_use_cwd(),
            tool_name: HookToolName::apply_patch(),
            tool_use_id: invocation.call_id.clone(),
            tool_input: serde_json::json!({
                "command": apply_patch_payload_command(&invocation.payload)?,
            }),
            tool_response,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn intercept_apply_patch(
    command: &[String],
    cwd: &PathUri,
    fs: &dyn ExecutorFileSystem,
    turn_environment: &TurnEnvironment,
    session: Arc<Session>,
    step_context: Arc<StepContext>,
    cancellation_token: CancellationToken,
    tracker: Option<&SharedTurnDiffTracker>,
    call_id: &str,
    tool_name: &str,
) -> Result<Option<FunctionToolOutput>, FunctionCallError> {
    let Some(request) =
        prepare_intercepted_patch(command, cwd, fs, turn_environment, &step_context).await?
    else {
        return Ok(None);
    };
    let tool_ctx = ToolCtx {
        session,
        step_context,
        cancellation_token,
        call_id: call_id.to_string(),
        tool_name: ToolName::plain(tool_name),
    };
    let content = execute_prepared_patch(request, tracker, tool_ctx).await?;
    Ok(Some(FunctionToolOutput::from_text(content, Some(true))))
}

pub(crate) async fn prepare_intercepted_patch(
    command: &[String],
    cwd: &PathUri,
    fs: &dyn ExecutorFileSystem,
    turn_environment: &TurnEnvironment,
    step_context: &StepContext,
) -> Result<Option<ApplyPatchRequest>, FunctionCallError> {
    let sandbox = turn_environment.sandbox_context(/*additional_permissions*/ None);
    match codex_apply_patch::maybe_parse_apply_patch_verified(command, cwd, fs, Some(&sandbox))
        .await
    {
        codex_apply_patch::MaybeApplyPatchVerified::Body(changes) => {
            prepare_verified_patch(changes, turn_environment.clone(), step_context).map(Some)
        }
        codex_apply_patch::MaybeApplyPatchVerified::CorrectnessError(parse_error) => {
            Err(FunctionCallError::RespondToModel(format!(
                "apply_patch verification failed: {parse_error}"
            )))
        }
        codex_apply_patch::MaybeApplyPatchVerified::ShellParseError(error) => {
            tracing::trace!("Failed to parse apply_patch input, {error:?}");
            Ok(None)
        }
        codex_apply_patch::MaybeApplyPatchVerified::NotApplyPatch => Ok(None),
    }
}

pub(crate) async fn prepare_patch_request(
    patch_input: &str,
    turn_environment: &TurnEnvironment,
    step_context: &StepContext,
) -> Result<ApplyPatchRequest, FunctionCallError> {
    let args = match codex_apply_patch::parse_patch(patch_input) {
        Ok(args) => args,
        Err(parse_error) => {
            return Err(FunctionCallError::RespondToModel(format!(
                "apply_patch verification failed: {parse_error}"
            )));
        }
    };
    let fs = turn_environment.environment().get_filesystem();
    let sandbox = turn_environment.sandbox_context(/*additional_permissions*/ None);
    match codex_apply_patch::verify_apply_patch_args(
        args,
        turn_environment.cwd(),
        fs.as_ref(),
        Some(&sandbox),
    )
    .await
    {
        codex_apply_patch::MaybeApplyPatchVerified::Body(changes) => {
            prepare_verified_patch(changes, turn_environment.clone(), step_context)
        }
        codex_apply_patch::MaybeApplyPatchVerified::CorrectnessError(parse_error) => {
            Err(FunctionCallError::RespondToModel(format!(
                "apply_patch verification failed: {parse_error}"
            )))
        }
        codex_apply_patch::MaybeApplyPatchVerified::ShellParseError(error) => {
            tracing::trace!("Failed to parse apply_patch input, {error:?}");
            Err(FunctionCallError::RespondToModel(
                "apply_patch handler received invalid patch input".to_string(),
            ))
        }
        codex_apply_patch::MaybeApplyPatchVerified::NotApplyPatch => {
            Err(FunctionCallError::RespondToModel(
                "apply_patch handler received non-apply_patch input".to_string(),
            ))
        }
    }
}

fn prepare_verified_patch(
    action: ApplyPatchAction,
    turn_environment: TurnEnvironment,
    step_context: &StepContext,
) -> Result<ApplyPatchRequest, FunctionCallError> {
    let cwd = action.cwd.clone();
    let sandbox_context = turn_environment.sandbox_context(/*additional_permissions*/ None);
    let policy_context = file_system_sandbox_policy_context_for_cwd(&sandbox_context, &cwd);
    let sandbox_route = if turn_environment.environment().is_remote() {
        PatchSandboxRoute::ExecutorManaged
    } else {
        PatchSandboxRoute::Platform(windows_sandbox_level_for_legacy_checks(
            turn_environment.config().windows_sandbox_type,
            turn_environment.config().windows_sandbox_level,
        ))
    };
    let environment_id = turn_environment.selection.environment_id.as_str();
    let file_paths = file_paths_for_action(&action);
    let granted_permissions = step_context.turn.granted_permissions(environment_id);
    let base_file_system_sandbox_policy = turn_environment
        .permission_profile()
        .file_system_sandbox_policy();
    let file_system_sandbox_policy = effective_file_system_sandbox_policy(
        &base_file_system_sandbox_policy,
        granted_permissions.as_ref(),
    );
    let matching = sandbox_route
        .prepare_matching(&file_system_sandbox_policy, &policy_context)
        .map_err(|error| {
            FunctionCallError::RespondToModel(format!(
                "failed to prepare patch permissions: {error}"
            ))
        })?;
    let write_permissions =
        write_permissions_for_paths(&patch_write_targets(&action), &matching)
            .map_err(|error| FunctionCallError::RespondToModel(error.to_string()))?;
    let additional_permissions = write_permissions.permissions;
    let effective_additional_permissions = apply_granted_turn_permissions(
        step_context,
        &turn_environment,
        &cwd,
        crate::sandboxing::SandboxPermissions::UseDefault,
        additional_permissions,
    );
    let exec_approval_requirement = apply_patch::patch_approval_requirement(
        step_context,
        &turn_environment,
        &matching,
        &action,
    )?;
    let changes = convert_apply_patch_to_protocol(&action);
    Ok(ApplyPatchRequest {
        turn_environment,
        action,
        file_paths,
        changes: Arc::new(changes),
        exec_approval_requirement,
        additional_permissions: effective_additional_permissions.additional_permissions,
        folders_granted: write_permissions.folders,
        permissions_preapproved: effective_additional_permissions.permissions_preapproved,
    })
}
async fn execute_prepared_patch(
    request: ApplyPatchRequest,
    tracker: Option<&SharedTurnDiffTracker>,
    tool_ctx: ToolCtx,
) -> Result<String, FunctionCallError> {
    let emitter = ToolEmitter::apply_patch_for_environment(
        request.changes.as_ref().clone(),
        matches!(
            request.exec_approval_requirement,
            ExecApprovalRequirement::Skip { .. }
        ),
        request.turn_environment.selection.environment_id.clone(),
    );
    let event_ctx = ToolEventCtx::new(
        tool_ctx.session.as_ref(),
        tool_ctx.step_context.turn.as_ref(),
        &tool_ctx.step_context.settings.model_info,
        &tool_ctx.call_id,
        tracker,
    );
    emitter.begin(event_ctx).await;

    let mut orchestrator = ToolOrchestrator::new();
    let mut runtime = ApplyPatchRuntime::new();
    let result = orchestrator
        .run(&mut runtime, &request, &tool_ctx)
        .await
        .map(|result| result.output);
    let (result, delta) = match result {
        Ok(output) => (Ok(output.exec_output), Some(output.delta)),
        Err(error) => (Err(error), Some(runtime.committed_delta().clone())),
    };
    let event_ctx = ToolEventCtx::new(
        tool_ctx.session.as_ref(),
        tool_ctx.step_context.turn.as_ref(),
        &tool_ctx.step_context.settings.model_info,
        &tool_ctx.call_id,
        tracker,
    );
    emitter.finish(event_ctx, result, delta.as_ref()).await
}

fn require_environment_id(
    parsed_environment_id: Option<&str>,
    allow_environment_id: bool,
) -> Result<Option<String>, FunctionCallError> {
    match parsed_environment_id {
        Some(_) if !allow_environment_id => Err(FunctionCallError::RespondToModel(
            "apply_patch environment selection is unavailable for this turn".to_string(),
        )),
        Some(environment_id) => Ok(Some(environment_id.to_string())),
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "apply_patch_tests.rs"]
mod tests;
