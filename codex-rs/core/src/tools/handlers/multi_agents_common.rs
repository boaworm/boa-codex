use crate::agent::types::SpawnAgentForkMode;
use crate::config::DEFAULT_MULTI_AGENT_V2_MIN_WAIT_TIMEOUT_MS;
use crate::config::HARD_MAX_MULTI_AGENT_V2_TIMEOUT_MS;
use crate::function_tool::FunctionCallError;
use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::outside_access;
use codex_exec_server::GetMetadataOptions;
use codex_exec_server::ReadFileOptions;
use codex_otel::SessionTelemetry;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::user_input::UserInput;
use codex_user_input::ResolvedUserInput;
use codex_user_input::audio_data_url_for_path;
use codex_user_input::audio_mime_for_path;
use codex_user_input::image_bytes_for_prompt;
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Minimum wait timeout to prevent tight polling loops from burning CPU.
pub(crate) const MIN_WAIT_TIMEOUT_MS: i64 = DEFAULT_MULTI_AGENT_V2_MIN_WAIT_TIMEOUT_MS;
pub(crate) const DEFAULT_WAIT_TIMEOUT_MS: i64 = 30_000;
pub(crate) const MAX_WAIT_TIMEOUT_MS: i64 = HARD_MAX_MULTI_AGENT_V2_TIMEOUT_MS;
pub(crate) fn function_arguments(payload: ToolPayload) -> Result<String, FunctionCallError> {
    match payload {
        ToolPayload::Function { arguments } => Ok(arguments),
        _ => Err(FunctionCallError::RespondToModel(
            "collab handler received unsupported payload".to_string(),
        )),
    }
}

pub(crate) fn tool_output_json_text<T>(value: &T, tool_name: &str) -> String
where
    T: Serialize,
{
    serde_json::to_string(value).unwrap_or_else(|err| {
        JsonValue::String(format!("failed to serialize {tool_name} result: {err}")).to_string()
    })
}

pub(crate) fn tool_output_response_item<T>(
    call_id: &str,
    payload: &ToolPayload,
    value: &T,
    success: Option<bool>,
    tool_name: &str,
) -> ResponseInputItem
where
    T: Serialize,
{
    FunctionToolOutput::from_text(tool_output_json_text(value, tool_name), success)
        .to_response_item(call_id, payload)
}

pub(crate) fn tool_output_code_mode_result<T>(value: &T, tool_name: &str) -> JsonValue
where
    T: Serialize,
{
    serde_json::to_value(value).unwrap_or_else(|err| {
        JsonValue::String(format!("failed to serialize {tool_name} result: {err}"))
    })
}

pub(crate) fn collab_spawn_error(err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::UnsupportedOperation(message) if message == "thread manager dropped" => {
            FunctionCallError::RespondToModel("collab manager unavailable".to_string())
        }
        CodexErrorDetails::UnsupportedOperation(message) => {
            FunctionCallError::RespondToModel(message.clone())
        }
        _ => FunctionCallError::RespondToModel(format!("collab spawn failed: {err}")),
    }
}

pub(crate) fn record_collab_spawn_failure(
    telemetry: &SessionTelemetry,
    product_sku: Option<&str>,
    err: &CodexErr,
    call_id: &str,
    turn_id: &str,
    fork_mode: Option<&SpawnAgentForkMode>,
    multi_agent_version: MultiAgentVersion,
) {
    let reason = match err.details() {
        CodexErrorDetails::AgentLimitReached { .. } => "limit_reached",
        CodexErrorDetails::InvalidRequest(_) => "invalid_request",
        CodexErrorDetails::ThreadNotFound(_) => "thread_not_found",
        CodexErrorDetails::UnsupportedOperation(_) => "unsupported_operation",
        _ => "internal",
    };
    let fork_mode = match fork_mode {
        None => "none",
        Some(SpawnAgentForkMode::FullHistory) => "all",
    };
    let multi_agent_version = match multi_agent_version {
        MultiAgentVersion::Disabled => "disabled",
        MultiAgentVersion::V1 => "v1",
        MultiAgentVersion::V2 => "v2",
    };
    telemetry
        .clone()
        .with_product_sku(product_sku)
        .record_multi_agent_spawn_failure(
            reason,
            err,
            call_id,
            turn_id,
            fork_mode,
            multi_agent_version,
        );
}

pub(crate) fn collab_agent_error(agent_id: ThreadId, err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::ThreadNotFound(id) => {
            FunctionCallError::RespondToModel(format!("agent with id {id} not found"))
        }
        CodexErrorDetails::InternalAgentDied => {
            FunctionCallError::RespondToModel(format!("agent with id {agent_id} is closed"))
        }
        CodexErrorDetails::UnsupportedOperation(_) => {
            FunctionCallError::RespondToModel("collab manager unavailable".to_string())
        }
        _ => FunctionCallError::RespondToModel(format!("collab tool failed: {err}")),
    }
}

/// Keeps V2 request validation distinct from a dropped local manager.
pub(crate) fn collab_v2_agent_error(agent_id: ThreadId, err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::UnsupportedOperation(message) if message != "thread manager dropped" => {
            FunctionCallError::RespondToModel(message.clone())
        }
        _ => collab_agent_error(agent_id, err),
    }
}

pub(crate) fn thread_spawn_source(
    parent_thread_id: ThreadId,
    parent_session_source: &SessionSource,
    depth: i32,
    agent_role: Option<&str>,
    task_name: Option<String>,
) -> Result<SessionSource, FunctionCallError> {
    let agent_path = task_name
        .as_deref()
        .map(|task_name| {
            parent_session_source
                .get_agent_path()
                .unwrap_or_else(AgentPath::root)
                .join(task_name)
                .map_err(FunctionCallError::RespondToModel)
        })
        .transpose()?;
    Ok(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id,
        depth,
        agent_path,
        agent_nickname: None,
        agent_role: agent_role.map(str::to_string),
    }))
}

pub(crate) fn parse_collab_input(
    message: Option<String>,
    items: Option<Vec<UserInput>>,
) -> Result<Vec<UserInput>, FunctionCallError> {
    match (message, items) {
        (Some(_), Some(_)) => Err(FunctionCallError::RespondToModel(
            "Provide either message or items, but not both".to_string(),
        )),
        (None, None) => Err(FunctionCallError::RespondToModel(
            "Provide one of: message or items".to_string(),
        )),
        (Some(message), None) => {
            if message.trim().is_empty() {
                return Err(FunctionCallError::RespondToModel(
                    "Empty message can't be sent to an agent".to_string(),
                ));
            }
            Ok(vec![UserInput::Text {
                text: message,
                text_elements: Vec::new(),
            }])
        }
        (None, Some(items)) => {
            if items.is_empty() {
                return Err(FunctionCallError::RespondToModel(
                    "Items can't be empty".to_string(),
                ));
            }
            Ok(items)
        }
    }
}

/// Prepares input the model named for another agent. Text carries over as it is; a
/// `local_image` or `local_audio` item names a path the model chose, and its content goes
/// into the child agent's prompt, so it is read the way `view_image` reads one: the
/// confinement check first (`outside_access`, which asks the user about a path outside the
/// launch directory), then the sandboxed file helper, which cannot reach a path the policy
/// does not allow. Reading it here in the host instead would let a model read any file on
/// the machine through a child agent, with no prompt on the way.
/// boa-codex (cleanup 18): whether a collab message names a local file the host has to read.
/// Only then does resolving it need an execution environment: a plain text message (or a
/// mention) is resolved as it is, so spawning while the environment is still being prepared keeps
/// working.
pub(crate) fn collab_input_reads_local_files(items: &[UserInput]) -> bool {
    items.iter().any(|item| {
        matches!(
            item,
            UserInput::LocalImage { .. } | UserInput::LocalAudio { .. }
        )
    })
}

pub(crate) async fn resolve_collab_input(
    session: &Arc<Session>,
    step_context: &Arc<StepContext>,
    environment: &TurnEnvironment,
    call_id: &str,
    cancellation_token: CancellationToken,
    items: Vec<UserInput>,
) -> Vec<ResolvedUserInput> {
    let mut resolved = Vec::with_capacity(items.len());
    for item in items {
        let (path, is_image, detail) = match item {
            UserInput::LocalImage { path, detail } => (path, true, Some(detail)),
            UserInput::LocalAudio { path } => (path, false, None),
            item => {
                resolved.push(ResolvedUserInput::from_client(item));
                continue;
            }
        };
        let captured = read_local_attachment(
            session,
            step_context,
            environment,
            &path,
            call_id,
            cancellation_token.clone(),
        )
        .await;
        let name = path.display().to_string();
        resolved.push(match (is_image, captured) {
            (true, Ok(bytes)) => ResolvedUserInput::local_image(
                path.clone(),
                detail.unwrap_or(None),
                image_bytes_for_prompt(bytes)
                    .map_err(|err| {
                        format!("Codex could not read the local image at `{name}`: {err}")
                    }),
            ),
            (true, Err(err)) => {
                ResolvedUserInput::local_image(path.clone(), detail.unwrap_or(None), Err(err))
            }
            (false, Ok(bytes)) => ResolvedUserInput::local_audio(path.clone(), {
                let audio_url = audio_data_url_for_path(&path, &bytes);
                audio_url.map_err(|err| {
                    if audio_mime_for_path(&path).is_none() {
                        format!(
                            "Codex cannot attach audio at `{name}`: unsupported audio format; use wav, mp3, m4a, webm, or ogg."
                        )
                    } else {
                        format!("Codex could not read the local audio at `{name}`: {err}")
                    }
                })
            }),
            (false, Err(err)) => ResolvedUserInput::local_audio(path.clone(), Err(err)),
        });
    }
    resolved
}

/// One `local_image` / `local_audio` path: asked about, then read under the sandbox.
async fn read_local_attachment(
    session: &Arc<Session>,
    step_context: &Arc<StepContext>,
    environment: &TurnEnvironment,
    path: &std::path::Path,
    call_id: &str,
    cancellation_token: CancellationToken,
) -> Result<Vec<u8>, String> {
    let name = path.display().to_string();
    let path_uri = environment.cwd().join(&name).map_err(|err| {
        format!(
            "unable to resolve `{name}` against the environment working directory `{}`: {err}",
            environment.cwd(),
        )
    })?;
    let granted = outside_access::ensure_readable(
        session,
        step_context,
        environment,
        &path_uri,
        call_id,
        cancellation_token,
    )
    .await;
    let sandbox = environment.sandbox_context(granted);
    let fs = environment.environment().get_filesystem();
    let shown = path_uri.inferred_native_path_string();
    let metadata = fs
        .get_metadata(&path_uri, GetMetadataOptions::default(), Some(&sandbox))
        .await
        .map_err(|err| format!("Codex could not locate the attachment at `{shown}`: {err}"))?;
    if !metadata.is_file {
        return Err(format!("the attachment at `{shown}` is not a file"));
    }
    fs.read_file(&path_uri, ReadFileOptions::default(), Some(&sandbox))
        .await
        .map_err(|err| format!("Codex could not read the attachment at `{shown}`: {err}"))
}

#[cfg(test)]
#[path = "multi_agents_media_tests.rs"]
mod multi_agents_media_tests;
