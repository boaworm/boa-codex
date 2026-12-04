//! Local patch (M1.7): lets the model stop a process it started with `exec_command`.
//!
//! Shelling out to `kill` cannot reach an earlier sandboxed process (each sandboxed command
//! runs in its own PID namespace) and then turns into an approval prompt. This tool goes
//! through the unified-exec process manager, which only knows processes this session
//! started, so it can never signal anything else and needs no approval.

use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::PreToolUsePayload;
use crate::tools::registry::ToolExecutor;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use serde::Deserialize;

use super::super::shell_spec::create_terminate_process_tool;

#[derive(Debug, Deserialize)]
struct TerminateProcessArgs {
    session_id: i32,
}

pub struct TerminateProcessHandler;

impl ToolExecutor<ToolInvocation> for TerminateProcessHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("terminate_process")
    }

    fn spec(&self) -> ToolSpec {
        create_terminate_process_tool()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(async move {
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(FunctionCallError::RespondToModel(
                    "terminate_process handler received unsupported payload".to_string(),
                ));
            };
            let args: TerminateProcessArgs = parse_arguments(arguments)?;
            let terminated = invocation
                .session
                .services
                .unified_exec_manager
                .terminate_process(args.session_id)
                .await;
            let text = if terminated {
                format!("Process {} terminated.", args.session_id)
            } else {
                format!(
                    "No running process with session_id {} was started by this session.",
                    args.session_id
                )
            };
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                text,
                Some(terminated),
            )))
        })
    }
}

impl CoreToolRuntime for TerminateProcessHandler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }

    fn pre_tool_use_payload(&self, _invocation: &ToolInvocation) -> Option<PreToolUsePayload> {
        None
    }
}
