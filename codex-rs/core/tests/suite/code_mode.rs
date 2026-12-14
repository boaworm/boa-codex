#![allow(clippy::unwrap_used)]

#[path = "code_mode_dynamic_tools_tests.rs"]
mod dynamic_tools;


use anyhow::Result;
use codex_core::StartThreadOptions;
use codex_core::TurnInputRequest;
use codex_features::Feature;
use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::user_input::UserInput;
#[cfg(unix)]
use core_test_support::responses;
use core_test_support::responses::ResponseMock;
use core_test_support::responses::ResponsesRequest;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_custom_tool_call;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::namespace_child_tool;
use core_test_support::responses::sse;
use core_test_support::skip_if_no_network;
use core_test_support::skip_if_wine_exec;
use core_test_support::test_codex::TestCodex;
use core_test_support::test_codex::TestCodexBuilder;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use core_test_support::wait_for_mcp_server;
use pretty_assertions::assert_eq;
use serde_json::Value;
use test_case::test_case;
use wiremock::MockServer;

use super::rmcp_client::remote_aware_environment_id;
use super::rmcp_client::remote_aware_stdio_server_bin;

fn custom_tool_output_items(req: &ResponsesRequest, call_id: &str) -> Vec<Value> {
    match req.custom_tool_call_output(call_id).get("output") {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::String(text)) => {
            vec![serde_json::json!({ "type": "input_text", "text": text })]
        }
        _ => panic!("custom tool output should be serialized as text or content items"),
    }
}

fn tool_names(body: &Value) -> Vec<String> {
    body.get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| {
                    tool.get("name")
                        .or_else(|| tool.get("type"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn custom_tool_output_body_and_success(
    req: &ResponsesRequest,
    call_id: &str,
) -> (String, Option<bool>) {
    let (content, success) = req
        .custom_tool_call_output_content_and_success(call_id)
        .expect("custom tool output should be present");
    let items = custom_tool_output_items(req, call_id);
    let text_items = items
        .iter()
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>();
    let output = match text_items.as_slice() {
        [] => content.unwrap_or_default(),
        [only] => (*only).to_string(),
        [_, rest @ ..] => rest.concat(),
    };
    (output, success)
}

async fn run_code_mode_turn_with_builder(
    server: &MockServer,
    prompt: &str,
    code: &str,
    mut builder: TestCodexBuilder,
) -> Result<(TestCodex, ResponseMock)> {
    let test = builder.build(server).await?;

    responses::mount_sse_once(
        server,
        sse(vec![
            ev_response_created("resp-1"),
            ev_custom_tool_call("call-1", "exec", code),
            ev_completed("resp-1"),
        ]),
    )
    .await;

    let second_mock = responses::mount_sse_once(
        server,
        sse(vec![
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-2"),
        ]),
    )
    .await;

    test.submit_turn(prompt).await?;
    Ok((test, second_mock))
}

async fn run_unavailable_code_mode_turn(
    server: &MockServer,
    test: &TestCodex,
) -> Result<(Value, Vec<String>)> {
    let response_mock = responses::mount_sse_once(
        server,
        sse(vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-1"),
        ]),
    )
    .await;

    test.codex
        .start_or_steer_turn(TurnInputRequest::user_input(vec![UserInput::Text {
            text: "list available tools".to_string(),
            text_elements: Vec::new(),
        }]))
        .await?;

    let mut warnings = Vec::new();
    loop {
        match wait_for_event(&test.codex, |_| true).await {
            EventMsg::Warning(warning) => warnings.push(warning.message),
            EventMsg::TurnComplete(_) => break,
            _ => {}
        }
    }

    Ok((response_mock.single_request().body_json(), warnings))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_process_host_falls_back_to_direct_tools_and_warns_once() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let mut builder = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_code_mode_host_program("codex-code-mode-host-does-not-exist".into())
        .with_config(|config| {
            config
                .features
                .enable(Feature::CodeMode)
                .expect("code mode should be enabled");
        });
    let test = builder.build_with_auto_env(&server).await?;
    let (first_body, first_warnings) = run_unavailable_code_mode_turn(&server, &test).await?;
    let first_tools = tool_names(&first_body);
    assert!(
        first_tools
            .iter()
            .all(|name| name != "exec" && name != "wait"),
        "unavailable code mode must not expose code-mode tools: {first_tools:?}"
    );
    assert!(
        first_warnings.iter().any(|warning| {
            warning.contains("Code Mode is unavailable")
                && warning.contains("codex-code-mode-host-does-not-exist")
        }),
        "missing host should produce an actionable warning: {first_warnings:?}"
    );

    let (_, second_warnings) = run_unavailable_code_mode_turn(&server, &test).await?;
    assert!(
        second_warnings
            .iter()
            .all(|warning| !warning.contains("Code Mode is unavailable")),
        "host availability warning should be emitted once per thread: {second_warnings:?}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_process_host_keeps_code_mode_only_and_fails_closed() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let builder = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_code_mode_host_program("codex-code-mode-host-does-not-exist".into())
        .with_config(|config| {
            config
                .features
                .enable(Feature::CodeModeOnly)
                .expect("code mode should be enabled");
        });
    let (_test, follow_up_mock) = run_code_mode_turn_with_builder(
        &server,
        "Run required code mode",
        "text('unreachable')",
        builder,
    )
    .await?;
    let request = follow_up_mock.single_request();
    let tools = tool_names(&request.body_json());
    assert!(
        tools.iter().any(|name| name == "exec") && tools.iter().any(|name| name == "wait"),
        "code-mode-only must retain code-mode tools: {tools:?}"
    );
    assert!(
        tools
            .iter()
            .all(|name| !matches!(name.as_str(), "shell" | "exec_command")),
        "code-mode-only must never expose direct shell tools: {tools:?}"
    );
    let (output, _) = custom_tool_output_body_and_success(&request, "call-1");
    assert!(
        output.contains("codex-code-mode-host-does-not-exist"),
        "code-mode-only must report the host failure: {output}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_process_host_fails_closed_when_direct_fallback_is_disabled() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let builder = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_code_mode_host_program("codex-code-mode-host-does-not-exist".into())
        .with_config(|config| {
            config
                .features
                .enable(Feature::CodeMode)
                .expect("code mode should be enabled");
            config.code_mode.disable_in_process_fallback = true;
        });
    let (_test, follow_up_mock) = run_code_mode_turn_with_builder(
        &server,
        "Run required code mode",
        "text('unreachable')",
        builder,
    )
    .await?;
    let request = follow_up_mock.single_request();
    let tools = tool_names(&request.body_json());
    assert!(
        tools.iter().any(|name| name == "exec") && tools.iter().any(|name| name == "wait"),
        "disabled fallback must retain code-mode tools: {tools:?}"
    );
    let (output, _) = custom_tool_output_body_and_success(&request, "call-1");
    assert!(
        output.contains("codex-code-mode-host-does-not-exist"),
        "disabled fallback must report the host failure: {output}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_process_host_with_fallback_disabled_attempts_the_host() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let builder = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_config(|config| {
            config
                .features
                .enable(Feature::CodeMode)
                .expect("code mode should be enabled");
            config
                .features
                .disable(Feature::CodeModeHost)
                .expect("code-mode host should be disabled");
            config.code_mode.disable_in_process_fallback = true;
        });
    let (_test, follow_up_mock) = run_code_mode_turn_with_builder(
        &server,
        "Run required code mode",
        "text('unreachable')",
        builder,
    )
    .await?;
    let request = follow_up_mock.single_request();
    let (output, _) = custom_tool_output_body_and_success(&request, "call-1");
    assert!(
        output.contains("failed to spawn code-mode host"),
        "disabled fallback must still attempt the standalone host: {output}"
    );

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_only_restricts_prompt_tools() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let resp_mock = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("resp-1"),
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-1"),
        ]),
    )
    .await;

    let mut builder = test_codex().with_config(|config| {
        let _ = config.features.enable(Feature::CodeModeOnly);
    });
    let test = builder.build(&server).await?;
    test.submit_turn("list tools in code mode only").await?;

    let first_body = resp_mock.single_request().body_json();
    assert_eq!(
        tool_names(&first_body),
        vec![
            "exec".to_string(),
            "wait".to_string(),
            // boa-codex: no hosted `web_search` tool for a configured endpoint
            // (`ProviderCapabilities::default()`, model-provider/src/capabilities.rs, cleanup 24).
            "request_user_input".to_string()
        ]
    );

    Ok(())
}

// Give each independent MCP/session setup its own test identity and timeout budget.
#[test_case::test_matrix(
    [
        &["code_mode"][..],
        &["deferred"][..],
        &["direct"][..],
        &["code_mode", "deferred"][..],
        &["code_mode", "direct"][..],
        &["deferred", "direct"][..],
        &["code_mode", "deferred", "direct"][..],
        &[][..],
    ],
    [false, true],
    [false, true],
    [false, true]
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_code_mode_exclusion_does_not_change_direct_mode_tool_exposure(
    omit_tools_from: &'static [&'static str],
    supports_search_tool: bool,
    non_prefixed_mcp_tool_names: bool,
    direct_only_namespace: bool,
) -> Result<()> {
    skip_if_wine_exec!(
        Ok(()),
        "requires a Windows test_stdio_server in the Wine-exec environment"
    );
    skip_if_no_network!(Ok(()));

    let namespace = if non_prefixed_mcp_tool_names {
        "rmcp"
    } else {
        "mcp__rmcp"
    };
    let visible_directly = !omit_tools_from.contains(&"direct")
        && (!supports_search_tool
            || omit_tools_from.contains(&"deferred")
            || direct_only_namespace);
    let server = responses::start_mock_server().await;
    let response = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("resp-1"),
            if visible_directly {
                responses::ev_function_call_with_namespace(
                    "call-1",
                    namespace,
                    "echo",
                    r#"{"message":"ping"}"#,
                )
            } else {
                ev_assistant_message("msg-1", "done")
            },
            ev_completed("resp-1"),
        ]),
    )
    .await;
    let follow_up_response = if visible_directly {
        Some(
            responses::mount_sse_once(
                &server,
                sse(vec![
                    ev_assistant_message("msg-1", "done"),
                    ev_completed("resp-2"),
                ]),
            )
            .await,
        )
    } else {
        None
    };
    let rmcp_test_server_bin = remote_aware_stdio_server_bin()?;
    let environment_id = remote_aware_environment_id();
    let mut builder = test_codex()
        .with_model_info_override("gpt-5.4", move |model| {
            model.supports_search_tool = supports_search_tool;
        })
        .with_config(move |config| {
            if non_prefixed_mcp_tool_names {
                config
                    .features
                    .enable(Feature::NonPrefixedMcpToolNames)
                    .expect("test config should allow unprefixed MCP tools");
            }
            if direct_only_namespace {
                config.code_mode.direct_only_tool_namespaces = vec![
                    if non_prefixed_mcp_tool_names {
                        "rmcp"
                    } else {
                        "mcp__rmcp"
                    }
                    .to_string(),
                ];
            }

            let mut servers = config.mcp_servers.get().clone();
            servers.insert(
                "rmcp".to_string(),
                serde_json::from_value(serde_json::json!({
                    "command": rmcp_test_server_bin,
                    "environment_id": environment_id,
                    "cwd": config.cwd,
                    "omit_tools_from": omit_tools_from,
                }))
                .expect("test MCP server config should be valid"),
            );
            config
                .mcp_servers
                .set(servers)
                .expect("test config should allow MCP servers");
        });
    let test = builder.build_with_auto_env(&server).await?;
    wait_for_mcp_server(&test.codex, "rmcp").await?;
    test.submit_turn("inspect ordinary direct-mode MCP tool exposure")
        .await?;

    let body = response.single_request().body_json();
    assert_eq!(
        namespace_child_tool(&body, namespace, "echo").is_some(),
        visible_directly,
        "MCP omissions must determine direct-mode tool exposure; \
     omit_tools_from={omit_tools_from:?}, \
     supports_search_tool={supports_search_tool}, \
     direct_only_namespace={direct_only_namespace}, namespace={namespace}, tools={:?}",
        tool_names(&body)
    );
    assert_eq!(
        tool_names(&body).iter().any(|name| name == "tool_search"),
        supports_search_tool,
        "MCP omissions must not disable tool search for other tools; \
     omit_tools_from={omit_tools_from:?}, \
     supports_search_tool={supports_search_tool}, \
     direct_only_namespace={direct_only_namespace}, namespace={namespace}, tools={:?}",
        tool_names(&body)
    );
    if let Some(follow_up_response) = follow_up_response {
        let output = follow_up_response
            .single_request()
            .function_call_output("call-1");
        assert!(
            output["output"]
                .as_str()
                .is_some_and(|output| output.contains("ECHOING: ping")),
            "the advertised MCP tool must remain callable; \
             omit_tools_from={omit_tools_from:?}, \
             supports_search_tool={supports_search_tool}, \
             direct_only_namespace={direct_only_namespace}, \
             namespace={namespace}, output={output:?}"
        );
    }

    Ok(())
}

#[test_case(false; "disabled")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_compaction_request_preserves_tool_inventory(
    metadata_enabled: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));
    let server = responses::start_mock_server().await;
    let mut builder = test_codex()
        .with_model("test-gpt-5.1-codex")
        .with_config(move |config| {
            config.features.enable(Feature::CodeMode).unwrap();
            config.features.enable(Feature::CodeModeHost).unwrap();
            config.code_mode.disable_in_process_fallback = true;
            config
                .features
                .set_enabled(Feature::ExecutedToolCallMetadata, metadata_enabled)
                .unwrap();
        });
    let test = builder.build_with_auto_env(&server).await?;
    responses::mount_sse_once(
        &server,
        sse(vec![
            ev_custom_tool_call(
                "call-exec",
                "exec",
                r#"await tools.test_sync_tool({}); text("done");"#,
            ),
            ev_completed("resp-exec"),
        ]),
    )
    .await;
    let follow_up = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("msg-done", "done"),
            ev_completed("resp-done"),
        ]),
    )
    .await;
    test.submit_turn("Run a nested tool").await?;
    let original = follow_up
        .single_request()
        .custom_tool_call_output("call-exec");
    assert_eq!(
        original["internal_chat_message_metadata_passthrough"]["tool_calls_complete"],
        if metadata_enabled {
            Value::Bool(true)
        } else {
            Value::Null
        },
    );
    if metadata_enabled {
        assert_eq!(
            original["internal_chat_message_metadata_passthrough"]["executed_tool_calls"],
            serde_json::json!([{ "name": "test_sync_tool", "arguments": {} }]),
        );
    }

    let summary = serde_json::json!({
        "type": "response.output_item.done",
        "item": {"type": "compaction", "encrypted_content": "compacted history"},
    });
    let compact =
        responses::mount_sse_once(&server, sse(vec![summary, ev_completed("resp-compact")])).await;
    test.codex.submit(Op::Compact).await?;
    wait_for_event(&test.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let request = compact.single_request();
    assert_eq!(request.inputs_of_type("compaction_trigger").len(), 1);
    assert_eq!(request.custom_tool_call_output("call-exec"), original);
    test.codex.shutdown_and_wait().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_renders_local_refs_in_outbound_exec_description() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-1"),
        ]),
    )
    .await;
    let mut builder = test_codex().with_config(|config| {
        config
            .features
            .enable(Feature::CodeModeOnly)
            .expect("code mode only should be enabled");
    });
    let base_test = builder.build_with_auto_env(&server).await?;
    let new_thread = base_test
        .thread_manager
        .start_thread(StartThreadOptions {
            dynamic_tools: vec![DynamicToolSpec::Function(DynamicToolFunctionSpec {
                name: "boolean_search".to_string(),
                description: "Search with nested Boolean clauses.".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "clauses": {
                            "type": "array",
                            "items": { "$ref": "#/$defs/Clause" }
                        }
                    },
                    "$defs": {
                        "Clause": {
                            "type": "object",
                            "properties": {
                                "query": {
                                    "oneOf": [
                                        { "type": "string" },
                                        {
                                            "type": "object",
                                            "properties": {
                                                "clauses": {
                                                    "type": "array",
                                                    "items": { "$ref": "#/$defs/Clause" }
                                                }
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }
                }),
                defer_loading: false,
            })],
            ..StartThreadOptions::new(base_test.config.clone())
        })
        .await?;
    let mut test = base_test;
    test.codex = new_thread.thread;
    test.session_configured = new_thread.session_configured;

    test.submit_turn("inspect the tool schema").await?;

    let body = response.single_request().body_json();
    let exec_description = body["tools"]
        .as_array()
        .expect("request should contain tools")
        .iter()
        .find_map(|tool| {
            (tool["name"].as_str() == Some("exec"))
                .then(|| tool["description"].as_str())
                .flatten()
        })
        .expect("Code Mode exec should remain available");
    assert!(exec_description.contains("query?: string | { clauses?: Array<"));

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn code_mode_only_keeps_mcp_tools_direct_when_nested_exposure_is_omitted() -> Result<()> {
    skip_if_wine_exec!(
        Ok(()),
        "requires a Windows test_stdio_server in the Wine-exec environment"
    );
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let rmcp_test_server_bin = remote_aware_stdio_server_bin()?;
    let environment_id = remote_aware_environment_id();
    let mut builder = test_codex()
        .with_model_info_override("gpt-5.4", |model| {
            model.supports_search_tool = true;
        })
        .with_config(move |config| {
            let _ = config.features.enable(Feature::CodeModeOnly);
            let mut servers = config.mcp_servers.get().clone();
            servers.insert(
                "rmcp".to_string(),
                serde_json::from_value(serde_json::json!({
                    "command": rmcp_test_server_bin,
                    "environment_id": environment_id,
                    "cwd": config.cwd,
                    "omit_tools_from": ["code_mode"],
                }))
                .expect("test MCP server config should be valid"),
            );
            config
                .mcp_servers
                .set(servers)
                .expect("test config should allow MCP servers");
        });
    let test = builder.build_with_auto_env(&server).await?;
    wait_for_mcp_server(&test.codex, "rmcp").await?;

    let first_mock = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_response_created("resp-1"),
            responses::ev_function_call_with_namespace(
                "call-1",
                "mcp__rmcp",
                "echo",
                r#"{"message":"ping"}"#,
            ),
            ev_completed("resp-1"),
        ]),
    )
    .await;
    let second_mock = responses::mount_sse_once(
        &server,
        sse(vec![
            ev_assistant_message("msg-1", "done"),
            ev_completed("resp-2"),
        ]),
    )
    .await;

    test.submit_turn("call the directly exposed MCP echo tool")
        .await?;

    let first_request = first_mock.single_request().body_json();
    assert!(
        namespace_child_tool(&first_request, "mcp__rmcp", "echo").is_some(),
        "an MCP tool omitted only from Code Mode must remain directly callable"
    );
    let exec_description = first_request["tools"]
        .as_array()
        .expect("request should contain tools")
        .iter()
        .find_map(|tool| {
            (tool["name"].as_str() == Some("exec"))
                .then(|| tool["description"].as_str())
                .flatten()
        })
        .expect("Code Mode exec should remain available");
    assert!(
        !exec_description.contains("mcp__rmcp__echo"),
        "an MCP tool omitted from Code Mode must not appear in the exec declaration"
    );

    let output = second_mock.single_request().function_call_output("call-1");
    assert!(
        output["output"]
            .as_str()
            .is_some_and(|output| output.contains("ECHOING: ping")),
        "the directly exposed MCP tool must execute successfully: {output:?}"
    );

    Ok(())
}
