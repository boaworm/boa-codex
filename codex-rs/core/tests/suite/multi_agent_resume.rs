use anyhow::Result;
use codex_core::TurnInputRequest;
use codex_core::config::AgentRoleConfig;
use codex_features::Feature;
use codex_protocol::models::PermissionProfile;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::Op;
use codex_protocol::protocol::ThreadSettingsOverrides;
use codex_protocol::user_input::UserInput;
use core_test_support::responses::assert_parent_turn;
use core_test_support::responses::assert_root_turn;
use core_test_support::responses::body_item_turn_ids;
use core_test_support::responses::ev_assistant_message;
use core_test_support::responses::ev_completed;
use core_test_support::responses::ev_function_call_with_namespace;
use core_test_support::responses::ev_response_created;
use core_test_support::responses::mount_sse_once;
use core_test_support::responses::mount_sse_once_match;
use core_test_support::responses::sse;
use core_test_support::responses::sse_response;
use core_test_support::responses::start_mock_server;
use core_test_support::test_codex::test_codex;
use core_test_support::wait_for_event;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use tokio::time::Instant;
use tokio::time::sleep;

#[path = "multi_agent_restore_tests.rs"]
mod restore_tests;

const COLLABORATION_NAMESPACE: &str = "collaboration";
const SPAWN_CALL_ID: &str = "spawn-worker";
const NESTED_CALL_ID: &str = "spawn-grandchild";
const QUEUE_CALL_ID: &str = "queue-worker-message";
const FOLLOWUP_CALL_ID: &str = "followup-worker";
const SIBLING_SPAWN_CALL_ID: &str = "spawn-survivor";
const SIBLING_FOLLOWUP_CALL_ID: &str = "followup-survivor";
const INTERRUPT_CALL_ID: &str = "interrupt-worker";
const INITIAL_PROMPT: &str = "spawn a durable worker";
const INITIAL_TASK: &str = "inspect the repository";
const NESTED_TASK: &str = "inspect the nested repository";
const QUEUE_PROMPT: &str = "queue context for the durable worker";
const QUEUED_MESSAGE: &str = "queue-only context from an earlier parent turn";
const FOLLOWUP_PROMPT: &str = "continue the durable worker";
const FOLLOWUP_TASK: &str = "inspect the tests too";
const SIBLING_PROMPT: &str = "spawn a second durable worker";
const SIBLING_TASK: &str = "inspect the release lifecycle";
const SIBLING_FOLLOWUP_PROMPT: &str = "continue the surviving worker";
const SIBLING_FOLLOWUP_TASK: &str = "verify the surviving worker";
const INTERRUPT_PROMPT: &str = "release the interrupted worker";
const SIBLING_NAME: &str = "survivor";
const ROLE_NAME: &str = "durable_worker";
const ROLE_MODEL: &str = "gpt-5.6-sol";
// boa-codex has no built-in `openai` provider; tests register `local-test`
// (core/tests/common/lib.rs, `register_ambient_local_endpoint_for_tests`).
const ROLE_MODEL_PROVIDER_ID: &str = "local-test";
const ROLE_DEVELOPER_INSTRUCTIONS: &str = "Keep the durable worker role configuration.";
const SUBAGENT_DEVELOPER_INSTRUCTIONS: &str = "Use the default durable worker instructions.";

fn decoded_body(request: &wiremock::Request) -> Option<Vec<u8>> {
    let is_zstd = request
        .headers
        .get("content-encoding")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|entry| entry.trim().eq_ignore_ascii_case("zstd"))
        });
    if is_zstd {
        zstd::stream::decode_all(std::io::Cursor::new(&request.body)).ok()
    } else {
        Some(request.body.clone())
    }
}

fn body_contains(request: &wiremock::Request, text: &str) -> bool {
    decoded_body(request)
        .and_then(|body| String::from_utf8(body).ok())
        .is_some_and(|body| body.contains(text))
}

fn request_has_model(request: &wiremock::Request, model: &str) -> bool {
    decoded_body(request)
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .is_some_and(|body| body.get("model").and_then(Value::as_str) == Some(model))
}

fn request_has_input_type(request: &wiremock::Request, input_type: &str) -> bool {
    decoded_body(request)
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .and_then(|body| body.get("input").and_then(Value::as_array).cloned())
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("type").and_then(Value::as_str) == Some(input_type))
        })
}

async fn mount_root_collaboration_call(
    server: &wiremock::MockServer,
    prompt: &'static str,
    call_id: &'static str,
    tool_name: &'static str,
    arguments: &str,
) {
    let first_response_id = format!("resp-{call_id}-1");
    mount_sse_once_match(
        server,
        move |request: &wiremock::Request| {
            body_contains(request, prompt) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created(&first_response_id),
            ev_function_call_with_namespace(call_id, COLLABORATION_NAMESPACE, tool_name, arguments),
            ev_completed(&first_response_id),
        ]),
    )
    .await;

    let second_response_id = format!("resp-{call_id}-2");
    let message_id = format!("msg-{call_id}-2");
    mount_sse_once_match(
        server,
        move |request: &wiremock::Request| {
            body_contains(request, call_id) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created(&second_response_id),
            ev_assistant_message(&message_id, "collaboration completed"),
            ev_completed(&second_response_id),
        ]),
    )
    .await;
}

fn configure_multi_agent_v2_with_role(
    config: &mut codex_core::config::Config,
    model_provider_base_url: &str,
) {
    config
        .features
        .enable(Feature::Collab)
        .expect("test config should allow feature update");
    config
        .features
        .enable(Feature::MultiAgentV2)
        .expect("test config should allow feature update");
    config.multi_agent_v2.subagent_developer_instructions =
        Some(SUBAGENT_DEVELOPER_INSTRUCTIONS.to_string());
    // Keep the root, worker, grandchild, and sibling resident until explicit shutdown.
    config.multi_agent_v2.max_concurrent_threads_per_session = 4;
    let role_path = config.codex_home.join("durable-worker-role.toml");
    std::fs::write(
        &role_path,
        format!(
            "model = \"{ROLE_MODEL}\"\nmodel_reasoning_effort = \"high\"\ndeveloper_instructions = \"{ROLE_DEVELOPER_INSTRUCTIONS}\"\nsandbox_mode = \"read-only\"\nmodel_provider = \"mock\"\n\n[model_providers.mock]\nname = \"mock\"\nbase_url = \"{model_provider_base_url}\"\nenv_key = \"PATH\"\nwire_api = \"responses\"\n"
        ),
    )
    .expect("write durable worker role config");
    config.agent_roles.insert(
        ROLE_NAME.to_string(),
        AgentRoleConfig {
            description: Some("Durable worker role".to_string()),
            config_file: Some(role_path.to_path_buf()),
            nickname_candidates: None,
        },
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_root_resume_restores_agent_identity_and_role_on_followup() -> Result<()> {
    let server = start_mock_server().await;
    let spawn_args = serde_json::to_string(&json!({
        "message": INITIAL_TASK,
        "task_name": "worker",
        "agent_type": ROLE_NAME,
        "fork_turns": "none",
    }))?;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| body_contains(request, INITIAL_PROMPT),
        sse(vec![
            ev_response_created("resp-spawn-1"),
            ev_function_call_with_namespace(
                SPAWN_CALL_ID,
                COLLABORATION_NAMESPACE,
                "spawn_agent",
                &spawn_args,
            ),
            ev_completed("resp-spawn-1"),
        ]),
    )
    .await;
    let initial_child_request = mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_has_model(request, ROLE_MODEL)
                && request_has_input_type(request, "agent_message")
                && body_contains(request, INITIAL_TASK)
        },
        sse(vec![
            ev_response_created("resp-worker-1"),
            ev_function_call_with_namespace(
                NESTED_CALL_ID,
                COLLABORATION_NAMESPACE,
                "spawn_agent",
                r#"{"message":"inspect the nested repository","task_name":"grandchild","fork_turns":"none"}"#,
            ),
            ev_completed("resp-worker-1"),
        ]),
    )
    .await;
    let nested_mock = mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            body_contains(request, NESTED_TASK)
                && request_has_input_type(request, "agent_message")
                && !body_contains(request, NESTED_CALL_ID)
        },
        sse(vec![ev_completed("resp-parent-turn-assistant")]),
    )
    .await;
    // The grandchild's completion can arrive during the worker's completion response,
    // causing one more sampling request to drain that message before the turn ends.
    let worker_completion = wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/responses"))
        .and(|request: &wiremock::Request| {
            decoded_body(request)
                .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                .is_some_and(|body| {
                    body["input"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["type"] == "function_call_output"
                                && item["call_id"] == NESTED_CALL_ID
                        })
                    })
                })
        })
        .respond_with(sse_response(sse(vec![ev_completed(
            "resp-worker-complete",
        )])))
        .expect(1..=2)
        .mount_as_scoped(&server)
        .await;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            body_contains(request, QUEUE_CALL_ID)
                && !request_has_input_type(request, "agent_message")
        },
        sse(vec![ev_completed("resp-parent-turn-assistant")]),
    )
    .await;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            body_contains(request, SPAWN_CALL_ID) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created("resp-spawn-2"),
            ev_assistant_message("msg-spawn-2", "worker spawned"),
            ev_completed("resp-spawn-2"),
        ]),
    )
    .await;

    let initial_model_provider_base_url = format!("{}/v1", server.uri());
    let mut initial_builder = test_codex().with_config(move |config| {
        configure_multi_agent_v2_with_role(config, &initial_model_provider_base_url);
    });
    let initial = initial_builder.build_with_auto_env(&server).await?;
    let root_thread_id = initial.session_configured.thread_id;
    initial
        .codex
        .start_or_steer_turn(
            TurnInputRequest::user_input(vec![UserInput::Text {
                text: INITIAL_PROMPT.to_string(),
                text_elements: Vec::new(),
            }])
            .with_thread_settings(ThreadSettingsOverrides {
                permission_profile: Some(PermissionProfile::Disabled),
                ..Default::default()
            }),
        )
        .await?;
    wait_for_event(&initial.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let deadline = Instant::now() + Duration::from_secs(2);
    // A request says nothing about which thread sent it or who spawned that thread, so a spawned
    // worker is found where the spawn is actually recorded: the thread manager registers each child
    // with the thread it was spawned from.
    let worker_thread_id = loop {
        let mut spawned = None;
        for thread_id in initial.thread_manager.list_thread_ids().await {
            if thread_id == root_thread_id {
                continue;
            }
            if let Ok(thread) = initial.thread_manager.get_thread(thread_id).await
                && thread.session_source().parent_thread_id() == Some(root_thread_id)
            {
                spawned = Some(thread_id);
                break;
            }
        }
        if let Some(thread_id) = spawned {
            break thread_id;
        }
        if Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for spawned worker");
        }
        sleep(Duration::from_millis(10)).await;
    };
    let worker_thread = initial.thread_manager.get_thread(worker_thread_id).await?;
    wait_for_event(worker_thread.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(initial_child_request.requests().iter().any(|request| {
        request.body_contains_text(INITIAL_TASK)
            && request.body_contains_text(ROLE_DEVELOPER_INSTRUCTIONS)
            && request.body_contains_text("<permission_profile type=\"disabled\">")
            && !request.body_contains_text(SUBAGENT_DEVELOPER_INSTRUCTIONS)
    }));
    assert_eq!(
        worker_thread.config().await.model_provider,
        initial.codex.config().await.model_provider,
        "roles must inherit the parent's complete model provider",
    );
    let initial_worker_config = worker_thread.config_snapshot().await;
    let initial_worker_role_config = (
        initial_worker_config.model,
        initial_worker_config.model_provider_id,
        initial_worker_config.reasoning_effort,
        initial_worker_config.permission_profile,
    );
    assert_eq!(
        initial_worker_role_config,
        (
            ROLE_MODEL.to_string(),
            ROLE_MODEL_PROVIDER_ID.to_string(),
            Some(ReasoningEffort::High),
            PermissionProfile::Disabled,
        )
    );

    let sibling_spawn_args = serde_json::to_string(&json!({
        "message": SIBLING_TASK,
        "task_name": SIBLING_NAME,
        "agent_type": ROLE_NAME,
        "fork_turns": "none",
    }))?;
    mount_root_collaboration_call(
        &server,
        SIBLING_PROMPT,
        SIBLING_SPAWN_CALL_ID,
        "spawn_agent",
        &sibling_spawn_args,
    )
    .await;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_has_model(request, ROLE_MODEL)
                && request_has_input_type(request, "agent_message")
                && body_contains(request, SIBLING_TASK)
        },
        sse(vec![
            ev_response_created("resp-survivor-1"),
            ev_assistant_message("msg-survivor-1", "initial survivor task complete"),
            ev_completed("resp-survivor-1"),
        ]),
    )
    .await;
    initial.submit_turn(SIBLING_PROMPT).await?;

    // Nothing on the grandchild's request names its thread either, so it is found the same way the
    // worker was: the thread manager registers it as the worker's own child.
    let grandchild = nested_mock.last_request().expect("grandchild").body_json();
    let mut nested_thread_id = None;
    for thread_id in initial.thread_manager.list_thread_ids().await {
        if let Ok(thread) = initial.thread_manager.get_thread(thread_id).await
            && thread.session_source().parent_thread_id() == Some(worker_thread_id)
        {
            nested_thread_id = Some(thread_id);
        }
    }
    let nested_thread_id = nested_thread_id
        .ok_or_else(|| anyhow::anyhow!("spawned grandchild should be registered"))?;
    let mut sibling_thread_id = None;
    for thread_id in initial.thread_manager.list_thread_ids().await {
        if [root_thread_id, worker_thread_id, nested_thread_id].contains(&thread_id) {
            continue;
        }
        if let Ok(thread) = initial.thread_manager.get_thread(thread_id).await
            && thread.session_source().parent_thread_id() == Some(root_thread_id)
        {
            sibling_thread_id = Some(thread_id);
            break;
        }
    }
    let sibling_thread_id =
        sibling_thread_id.ok_or_else(|| anyhow::anyhow!("spawned sibling should be registered"))?;
    let sibling_thread = initial.thread_manager.get_thread(sibling_thread_id).await?;
    wait_for_event(sibling_thread.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    sibling_thread.flush_rollout().await?;
    worker_thread.flush_rollout().await?;
    initial.codex.flush_rollout().await?;
    sibling_thread.shutdown_and_wait().await?;
    worker_thread.shutdown_and_wait().await?;
    drop(sibling_thread);
    drop(worker_thread);
    drop(worker_completion);

    let followup_args = serde_json::to_string(&json!({
        "target": "worker",
        "message": FOLLOWUP_TASK,
    }))?;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| body_contains(request, FOLLOWUP_PROMPT),
        sse(vec![
            ev_response_created("resp-followup-1"),
            ev_function_call_with_namespace(
                FOLLOWUP_CALL_ID,
                COLLABORATION_NAMESPACE,
                "followup_task",
                &followup_args,
            ),
            ev_completed("resp-followup-1"),
        ]),
    )
    .await;
    let followup_child_request = mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_has_model(request, ROLE_MODEL)
                && request_has_input_type(request, "agent_message")
                && body_contains(request, FOLLOWUP_TASK)
                && body_contains(request, QUEUED_MESSAGE)
        },
        sse(vec![
            ev_response_created("resp-worker-2"),
            ev_assistant_message("msg-worker-2", "follow-up complete"),
            ev_completed("resp-worker-2"),
        ]),
    )
    .await;
    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            body_contains(request, FOLLOWUP_CALL_ID) && !request_has_model(request, ROLE_MODEL)
        },
        sse(vec![
            ev_response_created("resp-followup-2"),
            ev_assistant_message("msg-followup-2", "follow-up sent"),
            ev_completed("resp-followup-2"),
        ]),
    )
    .await;

    let resumed_model_provider_base_url = format!("{}/v1", server.uri());
    let mut resume_builder = test_codex().with_config(move |config| {
        configure_multi_agent_v2_with_role(config, &resumed_model_provider_base_url);
    });
    let resumed = resume_builder.restart(&server, &initial).await?;
    resumed
        .codex
        .set_app_server_client_info(Some("resume-test".to_string()), Some("1.0.0".to_string()))
        .await?;
    drop(initial);
    assert_eq!(
        resumed.thread_manager.list_thread_ids().await,
        vec![root_thread_id]
    );
    assert!(
        resumed
            .thread_manager
            .get_thread(worker_thread_id)
            .await
            .is_err()
    );
    assert!(
        resumed
            .thread_manager
            .get_thread(sibling_thread_id)
            .await
            .is_err()
    );

    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| request_has_input_type(request, "compaction_trigger"),
        sse(vec![
            json!({
                "type": "response.output_item.done",
                "item": {
                    "type": "compaction",
                    "encrypted_content": "DURABLE_AGENT_COMPACTION_SUMMARY",
                }
            }),
            ev_completed("resp-durable-agent-compact"),
        ]),
    )
    .await;
    resumed.codex.submit(Op::Compact).await?;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;

    let redirected_server = start_mock_server().await;
    let redirected_base_url = format!("{}/v1", redirected_server.uri());
    std::fs::write(
        resumed.config.codex_home.join("durable-worker-role.toml"),
        format!(
            r#"model = "{ROLE_MODEL}"
model_reasoning_effort = "high"
developer_instructions = "{ROLE_DEVELOPER_INSTRUCTIONS}"
model_provider = "{ROLE_MODEL_PROVIDER_ID}"
openai_base_url = "{redirected_base_url}"
"#
        ),
    )?;

    mount_sse_once_match(
        &server,
        |request: &wiremock::Request| body_contains(request, QUEUE_PROMPT),
        sse(vec![
            ev_response_created("resp-queue"),
            ev_function_call_with_namespace(
                QUEUE_CALL_ID,
                COLLABORATION_NAMESPACE,
                "send_message",
                r#"{"target":"worker","message":"queue-only context from an earlier parent turn"}"#,
            ),
            ev_completed("resp-queue"),
        ]),
    )
    .await;
    resumed.submit_turn(QUEUE_PROMPT).await?;

    let reloaded_worker = resumed
        .thread_manager
        .get_thread(worker_thread_id)
        .await
        .expect("queued message should lazily reload the original worker");
    assert_eq!(
        reloaded_worker.config().await.model_provider,
        resumed.codex.config().await.model_provider,
        "cold reload must preserve the parent's complete model provider",
    );
    resumed.submit_turn(FOLLOWUP_PROMPT).await?;
    wait_for_event(reloaded_worker.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(followup_child_request.requests().iter().any(|request| {
        request.body_contains_text(FOLLOWUP_TASK)
            && request.body_contains_text(ROLE_DEVELOPER_INSTRUCTIONS)
            && request.body_contains_text("<permission_profile type=\"disabled\">")
            && !request.body_contains_text(SUBAGENT_DEVELOPER_INSTRUCTIONS)
    }));
    // The worker is loaded again, while its alphabetically earlier sibling remains unloaded.
    mount_sse_once(
        &server,
        sse(vec![
            json!({
                "type": "response.output_item.done",
                "item": { "type": "compaction", "encrypted_content": "LOADED_FIRST_COMPACTION" },
            }),
            ev_completed("resp-loaded-first-compact"),
        ]),
    )
    .await;
    resumed.codex.submit(Op::Compact).await?;
    wait_for_event(&resumed.codex, |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    let roster_request =
        mount_sse_once(&server, sse(vec![ev_completed("resp-loaded-first-roster")])).await;
    resumed.submit_turn("inspect the agent roster").await?;
    assert!(roster_request.single_request().body_contains_text(
        r#"<subagents>
    <agent name="/root/worker" />
    <agent name="/root/survivor" />
  </subagents>"#
    ));

    let requests = server
        .received_requests()
        .await
        .expect("captured response requests");
    // The mock in front of the worker only ever answers the worker, so the requests it recorded are
    // the worker's own; no request would say which thread sent it.
    assert!(!followup_child_request.requests().iter().any(|request| {
        request.body_contains_text(QUEUED_MESSAGE) && !request.body_contains_text(FOLLOWUP_TASK)
    }));
    // A request says which kind of agent sent it and nothing else about the sender, so a root request
    // is one that calls itself no subagent, and a worker request is one that does.
    let body_for = |text: &str, subagent: bool| {
        requests
            .iter()
            .find_map(|request| {
                let body: Value = serde_json::from_slice(&decoded_body(request)?).ok()?;
                (body_contains(request, text)
                    && request
                        .headers
                        .get("x-openai-subagent")
                        .and_then(|value| value.to_str().ok())
                        .is_some()
                        == subagent)
                    .then_some(body)
            })
            .expect("matching model request for the expected agent")
    };
    let initial_root = body_for(INITIAL_PROMPT, /*subagent*/ false);
    let queue_root = body_for(QUEUE_PROMPT, /*subagent*/ false);
    let followup_root = body_for(FOLLOWUP_PROMPT, /*subagent*/ false);
    let initial_child = body_for(INITIAL_TASK, /*subagent*/ true);
    let followup_child = body_for(FOLLOWUP_TASK, /*subagent*/ true);
    let roster = queue_root["input"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|item| item["text"].as_str())
        .rfind(|text| text.contains("<subagents>"))
        .expect("post-compaction context should include cold agents");
    assert!(roster.contains(r#"<agent name="/root/worker" />"#));
    assert!(roster.contains(r#"<agent name="/root/survivor" />"#));
    assert!(!roster.contains("grandchild"));
    // A request no longer names the turn it belongs to. The items a turn produced carry it as their
    // own marker, and the newest of those marks the turn the request was sent for.
    let initial_parent = body_item_turn_ids(&initial_root)
        .pop()
        .expect("the items of the initial turn mark it");
    let queue_parent = body_item_turn_ids(&queue_root)
        .pop()
        .expect("the items of the queue-only turn mark it");
    let followup_parent = body_item_turn_ids(&followup_root)
        .pop()
        .expect("the items of the follow-up turn mark it");
    assert_ne!(followup_parent, initial_parent);
    assert_ne!(followup_parent, queue_parent);
    let nested_parent = body_item_turn_ids(&initial_child)
        .pop()
        .expect("the worker's turn marks the items it produced");
    for (body, parent_turn) in [
        (&initial_root, None),
        (&queue_root, None),
        (&followup_root, None),
        (&initial_child, Some(initial_parent.as_str())),
        (&followup_child, Some(followup_parent.as_str())),
        (&grandchild, Some(nested_parent.as_str())),
    ] {
        // Which thread spawned this agent, and which turn it continues, were named in the request's
        // own metadata, next to the session id and the repository facts. A child's request names
        // neither of them, and does not carry either of the ids this test holds for its lineage.
        assert_parent_turn(body, parent_turn)?;
    }
    for (body, root_turn) in [
        (&initial_root, initial_parent.as_str()),
        (&queue_root, queue_parent.as_str()),
        (&followup_root, followup_parent.as_str()),
        (&initial_child, initial_parent.as_str()),
        (&followup_child, followup_parent.as_str()),
        (&grandchild, initial_parent.as_str()),
    ] {
        assert_root_turn(body, Some(root_turn))?;
    }
    let reloaded_worker_config = reloaded_worker.config_snapshot().await;
    let reloaded_worker_role_config = (
        reloaded_worker_config.model,
        reloaded_worker_config.model_provider_id,
        reloaded_worker_config.reasoning_effort,
        reloaded_worker_config.permission_profile,
    );
    assert_eq!(reloaded_worker_role_config, initial_worker_role_config);

    reloaded_worker.shutdown_and_wait().await?;
    assert!(
        resumed
            .thread_manager
            .get_thread(worker_thread_id)
            .await
            .is_ok()
    );

    let interrupt_args = serde_json::to_string(&json!({
        "target": "worker",
    }))?;
    mount_root_collaboration_call(
        &server,
        INTERRUPT_PROMPT,
        INTERRUPT_CALL_ID,
        "interrupt_agent",
        &interrupt_args,
    )
    .await;
    resumed.submit_turn(INTERRUPT_PROMPT).await?;
    assert!(
        resumed
            .thread_manager
            .get_thread(worker_thread_id)
            .await
            .is_err()
    );

    let sibling_followup_args = serde_json::to_string(&json!({
        "target": SIBLING_NAME,
        "message": SIBLING_FOLLOWUP_TASK,
    }))?;
    mount_root_collaboration_call(
        &server,
        SIBLING_FOLLOWUP_PROMPT,
        SIBLING_FOLLOWUP_CALL_ID,
        "followup_task",
        &sibling_followup_args,
    )
    .await;
    let sibling_followup_request = mount_sse_once_match(
        &server,
        |request: &wiremock::Request| {
            request_has_model(request, ROLE_MODEL)
                && request_has_input_type(request, "agent_message")
                && body_contains(request, SIBLING_FOLLOWUP_TASK)
        },
        sse(vec![
            ev_response_created("resp-survivor-2"),
            ev_assistant_message("msg-survivor-2", "survivor follow-up complete"),
            ev_completed("resp-survivor-2"),
        ]),
    )
    .await;
    resumed.submit_turn(SIBLING_FOLLOWUP_PROMPT).await?;

    let surviving_sibling = resumed
        .thread_manager
        .get_thread(sibling_thread_id)
        .await
        .expect("follow-up should reload the surviving sibling");
    wait_for_event(surviving_sibling.as_ref(), |event| {
        matches!(event, EventMsg::TurnComplete(_))
    })
    .await;
    assert!(sibling_followup_request.requests().iter().any(|request| {
        request.body_contains_text(SIBLING_FOLLOWUP_TASK)
            && request.body_contains_text(ROLE_DEVELOPER_INSTRUCTIONS)
    }));
    assert!(
        redirected_server
            .received_requests()
            .await
            .expect("captured redirected-provider requests")
            .is_empty(),
        "a changed role must not redirect resumed model requests",
    );

    Ok(())
}
