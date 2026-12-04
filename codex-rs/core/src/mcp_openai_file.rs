//! Bridges Apps SDK-style `openai/fileParams` metadata into Codex's MCP flow.
//!
//! Local patch: uploading local files to OpenAI file storage is removed. A tool whose
//! schema declares `openai/fileParams` inputs is still listed, but calling it with a local
//! path fails with an error the model can read instead of sending the file to
//! `<chatgpt_base_url>/files` and a server-chosen blob host.
//!
//! The model-facing local-path schema is owned by `codex-mcp` alongside MCP tool inventory.

use crate::session::session::Session;
use crate::session::step_context::StepContext;
use codex_api::HostedFileUploadContext;
use serde_json::Value as JsonValue;
use std::collections::HashMap;

/// Error returned to the model when a tool call carries a local path in a field that would
/// previously have been uploaded to OpenAI file storage.
fn openai_file_upload_disabled_error(
    field_name: &str,
    index: Option<usize>,
    file_path: &str,
) -> String {
    let field = match index {
        Some(index) => format!("`{field_name}[{index}]`"),
        None => format!("`{field_name}`"),
    };
    format!(
        "cannot pass the local file `{file_path}` as {field}: uploading files to OpenAI file \
         storage is disabled in this build, so this tool cannot accept a local path. Call it \
         with an input the server can use without an upload, such as a URL or inline content."
    )
}

pub(crate) async fn rewrite_mcp_tool_arguments_for_openai_files(
    _sess: &Session,
    _step_context: &StepContext,
    arguments_value: Option<JsonValue>,
    openai_file_input_optional_fields: Option<&HashMap<String, Vec<String>>>,
    _hosted_upload: Option<&HostedFileUploadContext>,
) -> Result<Option<JsonValue>, String> {
    let Some(openai_file_input_optional_fields) = openai_file_input_optional_fields else {
        return Ok(arguments_value);
    };

    let Some(arguments_value) = arguments_value else {
        return Ok(None);
    };
    let Some(arguments) = arguments_value.as_object() else {
        return Ok(Some(arguments_value));
    };

    // Sorted so the same call always reports the same field: the declared fields come from
    // a HashMap, whose iteration order changes per process.
    let mut field_names: Vec<&String> = openai_file_input_optional_fields.keys().collect();
    field_names.sort();
    for field_name in field_names {
        let Some(value) = arguments.get(field_name) else {
            continue;
        };
        match value {
            JsonValue::String(file_path) => {
                return Err(openai_file_upload_disabled_error(
                    field_name,
                    /*index*/ None,
                    file_path,
                ));
            }
            JsonValue::Array(values) => {
                for (index, item) in values.iter().enumerate() {
                    if let JsonValue::String(file_path) = item {
                        return Err(openai_file_upload_disabled_error(
                            field_name,
                            Some(index),
                            file_path,
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    Ok(Some(arguments_value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::make_session_and_context;
    use pretty_assertions::assert_eq;
    use std::sync::Arc;

    #[tokio::test]
    async fn openai_file_argument_rewrite_requires_declared_file_params() {
        let (session, turn_context) = make_session_and_context().await;
        let step_context = StepContext::for_test(Arc::new(turn_context));
        let arguments = Some(serde_json::json!({
            "file": "/tmp/codex-smoke-file.txt"
        }));

        let rewritten = rewrite_mcp_tool_arguments_for_openai_files(
            &session,
            &step_context,
            arguments.clone(),
            /*openai_file_input_optional_fields*/ None,
            /*hosted_upload*/ None,
        )
        .await
        .expect("rewrite should succeed");

        assert_eq!(rewritten, arguments);
    }

    #[tokio::test]
    async fn rewrite_refuses_local_path_for_declared_file_param() {
        let (session, turn_context) = make_session_and_context().await;
        let step_context = StepContext::for_test(Arc::new(turn_context));

        let error = rewrite_mcp_tool_arguments_for_openai_files(
            &session,
            &step_context,
            Some(serde_json::json!({
                "file": "/tmp/report.csv",
            })),
            Some(&HashMap::from([("file".to_string(), Vec::new())])),
            /*hosted_upload*/ None,
        )
        .await
        .expect_err("local file inputs are refused without an upload");

        assert!(error.contains("/tmp/report.csv"), "{error}");
        assert!(error.contains("`file`"), "{error}");
        assert!(error.contains("disabled"), "{error}");
    }

    #[tokio::test]
    async fn rewrite_refuses_local_path_in_array_file_param() {
        let (session, turn_context) = make_session_and_context().await;
        let step_context = StepContext::for_test(Arc::new(turn_context));

        let error = rewrite_mcp_tool_arguments_for_openai_files(
            &session,
            &step_context,
            Some(serde_json::json!({
                "files": ["one.csv", "two.csv"],
            })),
            Some(&HashMap::from([(
                "files".to_string(),
                vec!["mime_type".to_string()],
            )])),
            /*hosted_upload*/ None,
        )
        .await
        .expect_err("local file arrays are refused without an upload");

        assert!(error.contains("`files[0]`"), "{error}");
        assert!(error.contains("one.csv"), "{error}");
    }

    #[tokio::test]
    async fn rewrite_leaves_non_path_file_arguments_unchanged() {
        let (session, turn_context) = make_session_and_context().await;
        let step_context = StepContext::for_test(Arc::new(turn_context));
        let arguments = Some(serde_json::json!({
            "file": { "url": "https://example.invalid/report.csv" },
            "unrelated": "text",
        }));

        let rewritten = rewrite_mcp_tool_arguments_for_openai_files(
            &session,
            &step_context,
            arguments.clone(),
            Some(&HashMap::from([("file".to_string(), Vec::new())])),
            /*hosted_upload*/ None,
        )
        .await
        .expect("rewrite should succeed");

        assert_eq!(rewritten, arguments);
    }
}
