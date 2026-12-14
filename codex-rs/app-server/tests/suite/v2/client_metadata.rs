use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_fake_parented_rollout_with_source;
use app_test_support::create_fake_rollout;
use app_test_support::write_models_cache_with_models;
use codex_app_server_protocol::ReviewDelivery;
use codex_app_server_protocol::ReviewStartParams;
use codex_app_server_protocol::ReviewStartResponse;
use codex_app_server_protocol::ReviewTarget;
use codex_app_server_protocol::SessionSource as ApiSessionSource;
use codex_app_server_protocol::ThreadForkParams;
use codex_app_server_protocol::ThreadForkResponse;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadSource;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStartResponse;
use codex_app_server_protocol::TurnSteerParams;
use codex_app_server_protocol::TurnSteerResponse;
use codex_app_server_protocol::UserInput as V2UserInput;
use codex_features::Feature;
use codex_protocol::ThreadId as CoreThreadId;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use tempfile::TempDir;
use tokio::time::timeout;

// Bazel CI can spend tens of seconds starting app-server subprocesses or
// processing turn RPCs under load.
const DEFAULT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

// A host's `responsesapi_client_metadata` enriches the local turn snapshot that hooks and tools
// see; no `client_metadata` is sent to an endpoint, so none of it reaches the network.
#[tokio::test]
async fn turn_start_client_metadata_stays_out_of_the_responses_request_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            thread_source: Some(ThreadSource::Feature("automation".to_string())),
            ..Default::default()
        })
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(thread_req)).await??;

    let client_metadata = HashMap::from([
        (
            "parent_response_id".to_string(),
            "client-correlation".to_string(),
        ),
        ("fiber_run_id".to_string(), "fiber-start-123".to_string()),
        ("origin".to_string(), "gaas".to_string()),
        (
            "context_window_id".to_string(),
            "client-supplied".to_string(),
        ),
        ("turn_trigger".to_string(), "client-supplied".to_string()),
    ]);
    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Hello".to_string(),
                text_elements: Vec::new(),
            }],
            turn_trigger: Some("user".to_string()),
            responsesapi_client_metadata: Some(client_metadata.clone()),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    // The request is a plain model request: no turn metadata header, no `client_metadata` body
    // field, and none of the identifiers the host and Codex hold for this turn.
    for header in [
        "x-codex-turn-metadata",
        "x-codex-window-id",
        "x-codex-installation-id",
    ] {
        assert_eq!(
            request.header(header),
            None,
            "a request must not send the {header} header"
        );
    }
    let body = request.body_json();
    responses::assert_no_codex_identity(&body).expect("the body carries no identity");
    for value in [
        "client-correlation",
        "fiber-start-123",
        "gaas",
        turn.id.as_str(),
    ] {
        assert!(
            !body.to_string().contains(value),
            "the request body must not carry {value}"
        );
    }

    Ok(())
}

#[tokio::test]
async fn turn_start_sends_no_fork_lineage_for_thread_fork_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let source_thread_id = create_fake_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let ThreadForkResponse { thread, .. } =
        fork_fake_rollout_thread(&mut mcp, source_thread_id.clone()).await?;

    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Continue".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    // A fork keeps its lineage locally; the endpoint is not told which thread was forked, which
    // request is whose child, or even which thread or turn it is serving.
    responses::assert_request_has_no_identity(
        &request,
        &[
            source_thread_id.as_str(),
            thread.id.as_str(),
            turn.id.as_str(),
        ],
    );

    Ok(())
}

#[tokio::test]
async fn review_start_sends_no_parent_lineage_for_thread_fork_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let review_payload = serde_json::json!({
        "findings": [],
        "overall_correctness": "good",
        "overall_explanation": "Done",
        "overall_confidence_score": 0.5
    })
    .to_string();
    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", &review_payload),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let source_thread_id = create_fake_rollout(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved user message",
        Some("mock_provider"),
        /*git_info*/ None,
    )?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let ThreadForkResponse { thread, .. } =
        fork_fake_rollout_thread(&mut mcp, source_thread_id.clone()).await?;

    let review_req = mcp
        .send_review_start_request(ReviewStartParams {
            thread_id: thread.id.clone(),
            delivery: Some(ReviewDelivery::Inline),
            target: ReviewTarget::Custom {
                instructions: "Review the fork".to_string(),
            },
        })
        .await?;
    let ReviewStartResponse {
        review_thread_id, ..
    } = timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(review_req)).await??;
    assert_eq!(review_thread_id, thread.id);

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    // A review is still marked as a subagent request, but it names no parent thread.
    assert_eq!(
        request.header("x-openai-subagent").as_deref(),
        Some("review")
    );
    responses::assert_request_has_no_identity(&request, &[review_thread_id.as_str()]);

    Ok(())
}

#[tokio::test]
async fn turn_start_sends_no_nested_subagent_lineage_after_cold_thread_resume_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let server = responses::start_mock_server().await;
    let response_mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_web_search_call_added_partial("resumed-search", "in_progress"),
            responses::ev_web_search_call_done("resumed-search", "completed", "test query"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .with_root_config(&format!("chatgpt_base_url = \"{}\"", server.uri()))
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let root_thread_id = CoreThreadId::new();
    let root_thread_id_str = root_thread_id.to_string();
    let parent_thread_id = CoreThreadId::new();
    let parent_thread_id_str = parent_thread_id.to_string();
    let subagent_thread_id = create_fake_parented_rollout_with_source(
        codex_home.path(),
        "2025-01-05T12-00-00",
        "2025-01-05T12:00:00Z",
        "Saved subagent message",
        Some("mock_provider"),
        /*git_info*/ None,
        SessionSource::SubAgent(SubAgentSource::Other("guardian".to_string())),
        root_thread_id.into(),
        parent_thread_id,
    )?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_auto_env()
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let resume_req = mcp
        .send_thread_resume_request(ThreadResumeParams {
            thread_id: subagent_thread_id.clone(),
            ..Default::default()
        })
        .await?;
    let ThreadResumeResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(resume_req)).await??;
    assert_eq!(thread.id, subagent_thread_id);
    assert_eq!(thread.session_id, root_thread_id_str);
    assert_eq!(thread.parent_thread_id, Some(parent_thread_id_str.clone()));
    assert_eq!(
        thread.source,
        ApiSessionSource::SubAgent(SubAgentSource::Other("guardian".to_string()))
    );

    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![V2UserInput::Text {
                text: "Continue".to_string(),
                text_elements: Vec::new(),
            }],
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let request = response_mock.single_request();
    // The resumed subagent still runs as its own thread, but the endpoint is told nothing about
    // the lineage: no parent thread, no session, no thread, no turn.
    responses::assert_request_has_no_identity(
        &request,
        &[
            parent_thread_id_str.as_str(),
            thread.session_id.as_str(),
            thread.id.as_str(),
            turn.id.as_str(),
        ],
    );

    Ok(())
}

#[test_case::test_case(false; "replacement")]
#[test_case::test_case(true; "patch")]
#[tokio::test]
async fn turn_steer_sends_no_client_metadata_on_follow_up_responses_request_v2(
    patch_steer: bool,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let codex_home = TempDir::new()?;

    let server = responses::start_mock_server().await;
    let first_response = responses::sse_response(responses::sse(vec![
        responses::ev_response_created("resp-1"),
        responses::ev_assistant_message("msg-1", "Working"),
        responses::ev_completed("resp-1"),
    ]))
    .set_delay(std::time::Duration::from_secs(2));
    let second_response = responses::sse_response(responses::sse(vec![
        responses::ev_response_created("resp-2"),
        responses::ev_assistant_message("msg-2", "Done"),
        responses::ev_completed("resp-2"),
    ]));
    let request_log =
        responses::mount_response_sequence(&server, vec![first_response, second_response]).await;

    MockResponsesConfig::new(&server.uri())
        .with_root_config(&format!("chatgpt_base_url = \"{}\"", server.uri()))
        .with_provider_config("supports_websockets = false")
        .write(codex_home.path())?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams::default())
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(thread_req)).await??;

    let start_metadata = HashMap::from([
        ("fiber_run_id".to_string(), "fiber-start-123".to_string()),
        ("codex_app_used_dictation".to_string(), "false".to_string()),
        ("source".to_string(), "snapshot-source".to_string()),
        ("start_only".to_string(), "start-value".to_string()),
        (
            "misalignment_override".to_string(),
            r#"{"review_target":"RB._~:-opaque"}"#.to_string(),
        ),
    ]);
    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Run sleep".to_string(),
                text_elements: Vec::new(),
            }],
            turn_trigger: Some("user".to_string()),
            responsesapi_client_metadata: Some(start_metadata),
            responsesapi_client_metadata_patch: Some(HashMap::from([(
                "source".to_string(),
                "initial-source".to_string(),
            )])),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;
    let turn_id = turn.id.clone();

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/started"),
    )
    .await??;
    wait_for_request_count(&request_log, /*expected*/ 1).await?;

    let steer_metadata = HashMap::from([
        ("fiber_run_id".to_string(), "fiber-steer-456".to_string()),
        ("codex_app_used_dictation".to_string(), "true".to_string()),
        ("origin".to_string(), "gaas".to_string()),
        ("source".to_string(), "steer-source".to_string()),
        (
            "misalignment_override".to_string(),
            r#"{"review_target":"RC"}"#.to_string(),
        ),
    ]);
    let (responsesapi_client_metadata, responsesapi_client_metadata_patch) = if patch_steer {
        (None, Some(steer_metadata))
    } else {
        (Some(steer_metadata), None)
    };
    let steer_req = mcp
        .send_turn_steer_request(TurnSteerParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Focus on the failure".to_string(),
                text_elements: Vec::new(),
            }],
            responsesapi_client_metadata,
            responsesapi_client_metadata_patch,
            additional_context: None,
            expected_turn_id: turn_id.clone(),
        })
        .await?;
    let _turn: TurnSteerResponse =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(steer_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let requests = request_log.requests();
    assert_eq!(
        requests.len(),
        2,
        "both the replaced and the patched case send two requests (patch_steer={patch_steer})"
    );
    // A steer that patches or replaces the host's metadata changes nothing on the wire: neither
    // request carries `client_metadata`, the turn id, or any of the host's own values.
    for request in &requests {
        responses::assert_request_has_no_identity(request, &[turn_id.as_str()]);
        let body = request.body_json().to_string();
        for value in [
            "fiber-start-123",
            "fiber-steer-456",
            "initial-source",
            "steer-source",
            "gaas",
            "start-value",
        ] {
            assert!(
                !body.contains(value),
                "a follow-up request must not carry the host value {value}"
            );
        }
    }

    Ok(())
}

#[test_case::test_case(false, "none"; "legacy")]
#[test_case::test_case(true, "none"; "v2 fresh")]
#[test_case::test_case(true, "all"; "v2 fork")]
#[tokio::test]
async fn subagents_inherit_spawn_metadata_without_live_parent_updates(
    multi_agent_v2: bool,
    fork_turns: &str,
) -> Result<()> {
    skip_if_no_network!(Ok(()));

    let spawn_args = if multi_agent_v2 {
        json!({"task_name": "worker", "message": "Inspect the example", "fork_turns": fork_turns})
    } else {
        json!({"message": "Inspect the example"})
    };
    let namespace = if multi_agent_v2 {
        "collaboration"
    } else {
        "multi_agent_v1"
    };
    let parent_wait = responses::ev_completed("parent-wait");
    let child_wait = responses::ev_response_created("child-spawn");
    let server = responses::start_websocket_server(vec![
        vec![
            vec![responses::ev_completed("parent-warm")],
            vec![
                responses::ev_function_call_with_namespace(
                    "spawn-worker",
                    namespace,
                    "spawn_agent",
                    &spawn_args.to_string(),
                ),
                responses::ev_completed("parent-spawn"),
            ],
            vec![parent_wait.clone()],
        ],
        vec![
            vec![responses::ev_completed("child-warm")],
            vec![
                child_wait.clone(),
                responses::ev_function_call_with_namespace(
                    "spawn-grandchild",
                    namespace,
                    "spawn_agent",
                    &spawn_args.to_string(),
                ),
                responses::ev_completed("child-spawn"),
            ],
            vec![responses::ev_completed("child-done")],
        ],
        vec![
            vec![responses::ev_completed("grandchild-warm")],
            vec![responses::ev_completed("grandchild-done")],
        ],
    ])
    .await;
    let _hold_parent = server.gate_response_event(&parent_wait);
    let release_child = server.gate_response_event(&child_wait);
    let codex_home = TempDir::new()?;
    let model = if multi_agent_v2 {
        "gpt-5.6-sol"
    } else {
        "gpt-5.6-luna"
    };
    MockResponsesConfig::new(&server.uri().replacen("ws://", "http://", 1))
        .with_model(model)
        .with_provider_config("supports_websockets = true")
        .with_provider_config("supports_standalone_web_search = true")
        .enable_feature(Feature::StandaloneWebSearch)
        .with_root_config("web_search = \"live\"")
        .with_extra_config(&format!(
            "[agents]\nmax_depth = 3\n[features.multi_agent_v2]\nenabled = {multi_agent_v2}"
        ))
        .write(codex_home.path())?;
    if multi_agent_v2 {
        // boa-codex: a provider whose `base_url` is the user's own server has no model catalog
        // (`model-provider-info/src/lib.rs`, `is_local_endpoint`), so the server builds a
        // one-entry catalog for the selected model out of local fallback metadata, whose
        // `multi_agent_version` is `None` (`core/src/config/local_endpoint_catalog.rs`,
        // `models-manager/src/model_info.rs`). A root thread gets the collaboration tools from
        // the `[features].multi_agent_v2` switch alone, but a child is only given them when its
        // *model* says v2 (`core/src/tools/spec_plan.rs`, `collab_tools_enabled`), so with no
        // catalog the child's `spawn_agent` call is refused
        // ("unsupported call: collaboration/spawn_agent") and no grandchild is ever asked for.
        // Say what the endpoint serves, the way `thread_fork_multi_agent_tests.rs` does, with the
        // entry the bundled catalog has for this model.
        let served = codex_models_manager::bundled_models_response()?
            .models
            .into_iter()
            .find(|entry| entry.slug == model)
            .ok_or_else(|| anyhow::anyhow!("the bundled catalog should describe {model}"))?;
        assert_eq!(
            served.multi_agent_version,
            Some(MultiAgentVersion::V2),
            "{model} has to be a multi-agent v2 model for this test to spawn a grandchild"
        );
        write_models_cache_with_models(codex_home.path(), vec![served]).await?;
    }
    let mut app_server = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = app_server
        .send_thread_start_request_with_auto_env(ThreadStartParams::default())
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(thread_req)).await??;
    let turn_req = app_server
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id.clone(),
            input: vec![V2UserInput::Text {
                text: "Delegate the example".to_string(),
                text_elements: Vec::new(),
            }],
            responsesapi_client_metadata: Some(HashMap::from([
                ("cost_center".to_string(), "before".to_string()),
                ("thread_id".to_string(), "spoofed-thread".to_string()),
                ("turn_id".to_string(), "spoofed-turn".to_string()),
                ("parent_response_id".to_string(), "root-only".to_string()),
                (
                    "mcp_request_meta".to_string(),
                    r#"{"selected_connector_ids":["parent-connector"]}"#.to_string(),
                ),
                (
                    "misalignment_override".to_string(),
                    r#"{"review_target":"root-only"}"#.to_string(),
                ),
            ])),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(turn_req)).await??;
    let child_first = timeout(
        DEFAULT_READ_TIMEOUT,
        server.wait_for_request(/*connection_index*/ 1, /*request_index*/ 1),
    )
    .await?;

    let steer_req = app_server
        .send_turn_steer_request(TurnSteerParams {
            thread_id: thread.id.clone(),
            client_user_message_id: None,
            expected_turn_id: turn.id.clone(),
            input: vec![V2UserInput::Text {
                text: "Update cost attribution".to_string(),
                text_elements: Vec::new(),
            }],
            responsesapi_client_metadata: Some(HashMap::from([(
                "cost_center".to_string(),
                "after".to_string(),
            )])),
            responsesapi_client_metadata_patch: None,
            additional_context: None,
        })
        .await?;
    let _: TurnSteerResponse =
        timeout(DEFAULT_READ_TIMEOUT, app_server.read_response(steer_req)).await??;
    release_child.send(()).expect("child response is waiting");
    let child_next = timeout(
        DEFAULT_READ_TIMEOUT,
        server.wait_for_request(/*connection_index*/ 1, /*request_index*/ 2),
    )
    .await?;
    let grandchild = timeout(
        DEFAULT_READ_TIMEOUT,
        server.wait_for_request(/*connection_index*/ 2, /*request_index*/ 1),
    )
    .await?;

    // boa-codex: this looked for a `### \`web__run\`` entry in the tool catalog a subagent is
    // sent. That tool can never be there, for a subagent or for the root. It is contributed by
    // the web-search extension and registered only while `standalone_web_search_enabled` holds
    // (`core/src/tools/spec_plan.rs`, `append_extension_tool_executors`), and that asks the
    // provider for `capabilities().web_search`, which every provider answers with `false`: a
    // hosted-search service belongs to OpenAI's own API and this build talks only to
    // self-hosted, OpenAI-compatible endpoints (`model-provider/src/capabilities.rs`,
    // `ProviderCapabilities::default`). The `[model_providers.<id>.capabilities]` table can
    // override `external_web_access` and `remote_compaction` only, so nothing in a
    // configuration can turn it on. The `supports_standalone_web_search = true` and
    // `web_search = "live"` above are what the extension itself reads, so the reachable half of
    // the wiring stays exercised and the tool stays absent.
    for request in [&child_first, &grandchild] {
        let body = request.body_json();
        let tools = body["input"]
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .rev()
                    .find(|item| item["type"] == "additional_tools")
            })
            .unwrap_or(&body)
            .to_string();
        assert!(
            !tools.contains("web__run"),
            "no provider in this build offers web search, so no agent is given `web__run`: {tools}"
        );
    }
    // A subagent request carries no identity of its own, so it can neither forward a spoofed
    // thread or turn id nor inherit the parent's live metadata: there is nothing to inherit.
    for request in [child_first, child_next, grandchild] {
        responses::assert_frame_has_no_identity(
            &request,
            &[
                thread.id.as_str(),
                turn.id.as_str(),
                "spoofed-thread",
                "spoofed-turn",
            ],
        )?;
    }
    Ok(())
}

#[tokio::test]
async fn turn_start_sends_no_client_metadata_in_the_responses_websocket_frame_v2() -> Result<()> {
    skip_if_no_network!(Ok(()));

    let websocket_server = responses::start_websocket_server(vec![vec![
        vec![
            responses::ev_response_created("warm-1"),
            responses::ev_completed("warm-1"),
        ],
        vec![
            responses::ev_response_created("resp-1"),
            responses::ev_assistant_message("msg-1", "Done"),
            responses::ev_completed("resp-1"),
        ],
    ]])
    .await;

    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&websocket_server.uri().replacen("ws://", "http://", 1))
        .with_provider_config("supports_websockets = true")
        .write(codex_home.path())?;

    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .build_initialized_with_timeout(DEFAULT_READ_TIMEOUT)
        .await?;

    let thread_req = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams {
            thread_source: Some(ThreadSource::Feature("automation".to_string())),
            ..Default::default()
        })
        .await?;
    let ThreadStartResponse { thread, .. } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(thread_req)).await??;

    let client_metadata = HashMap::from([
        (
            "parent_response_id".to_string(),
            "client-correlation".to_string(),
        ),
        ("fiber_run_id".to_string(), "fiber-start-123".to_string()),
        ("origin".to_string(), "gaas".to_string()),
    ]);
    let turn_req = mcp
        .send_turn_start_request(TurnStartParams {
            thread_id: thread.id,
            client_user_message_id: None,
            input: vec![V2UserInput::Text {
                text: "Hello".to_string(),
                text_elements: Vec::new(),
            }],
            turn_trigger: Some("user".to_string()),
            responsesapi_client_metadata: Some(client_metadata),
            ..Default::default()
        })
        .await?;
    let TurnStartResponse { turn } =
        timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(turn_req)).await??;

    timeout(
        DEFAULT_READ_TIMEOUT,
        mcp.read_stream_until_notification_message("turn/completed"),
    )
    .await??;

    let warmup = websocket_server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 0)
        .await
        .body_json();
    let request = websocket_server
        .wait_for_request(/*connection_index*/ 0, /*request_index*/ 1)
        .await
        .body_json();

    assert_eq!(warmup["type"].as_str(), Some("response.create"));
    assert_eq!(warmup["generate"].as_bool(), Some(false));
    assert_eq!(request["type"].as_str(), Some("response.create"));
    assert_eq!(request["previous_response_id"].as_str(), Some("warm-1"));

    // A frame carries at most the Responses Lite flag: no `client_metadata`, no host value and no
    // Codex identifier.
    responses::assert_no_codex_identity(&request)
        .expect("a websocket frame must not carry Codex identity");
    for value in [
        "client-correlation",
        "fiber-start-123",
        "gaas",
        turn.id.as_str(),
    ] {
        assert!(
            !request.to_string().contains(value),
            "a websocket frame must not carry {value}"
        );
    }

    websocket_server.shutdown().await;
    Ok(())
}

async fn fork_fake_rollout_thread(
    mcp: &mut TestAppServer,
    source_thread_id: String,
) -> Result<ThreadForkResponse> {
    let fork_req = mcp
        .send_thread_fork_request(ThreadForkParams {
            thread_id: source_thread_id,
            thread_source: Some(ThreadSource::User),
            ..Default::default()
        })
        .await?;
    timeout(DEFAULT_READ_TIMEOUT, mcp.read_response(fork_req)).await?
}

async fn wait_for_request_count(
    request_log: &core_test_support::responses::ResponseMock,
    expected: usize,
) -> Result<()> {
    timeout(DEFAULT_READ_TIMEOUT, async {
        loop {
            if request_log.requests().len() >= expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await?;
    Ok(())
}
