//! The request metadata guard.
//!
//! boa-codex talks to the endpoint the user runs and to nothing else, so every header and every
//! `client_metadata` key that leaves the process has to earn its place here. This test records the
//! whole request of a normal HTTP turn, of a websocket prewarm frame and of the websocket turn that
//! reuses it, and fails on anything outside the two lists below. Run it with `--nocapture` to print
//! the recorded inventory.
//!
//! What is deliberately *not* on the lists, and therefore fails the test:
//!
//! - `x-openai-internal-*` and its websocket projection
//!   `ws_request_header_x_openai_internal_codex_responses_lite`: a request-shape flag for OpenAI's
//!   own service. The shape of the request says it already.
//! - `guardian_credits_requested`: a request to OpenAI's service to pay for a Guardian review.
//! - `x-codex-ws-stream-request-start-ms`: a send-time stamp for OpenAI's transport telemetry.
//! - `session-id`, `thread-id`, `x-client-request-id`, `x-codex-routing-hint`,
//!   `x-codex-turn-metadata`, `x-codex-window-id`, `x-codex-parent-thread-id`,
//!   `x-codex-installation-id`, `chatgpt-account-id`: session, thread, window, machine and account
//!   identity, or routing hints built from them. Cache affinity of that kind belongs to the
//!   first-party service alone, which this build never contacts; a configured endpoint is given
//!   neither, and [`core_test_support::responses::ResponsesRequest::session_id_header`] is where the
//!   tests that care assert it.

use anyhow::Result;
use codex_core::config::Config;
use core_test_support::responses;
use core_test_support::skip_if_no_network;
use core_test_support::test_codex::test_codex;
use serde_json::Value;

/// One header or `client_metadata` key that a model request may carry, and why it may.
struct Allowed {
    name: &'static str,
    why: &'static str,
}

/// Every header a model request may carry: transport plumbing, the endpoint's own credential, and
/// markers that change how the endpoint runs the request while naming no one.
const ALLOWED_HEADERS: &[Allowed] = &[
    // Transport plumbing, which any HTTP client or websocket handshake needs.
    Allowed {
        name: "host",
        why: "the request target, required by HTTP/1.1",
    },
    Allowed {
        name: "content-length",
        why: "transport framing of the body",
    },
    Allowed {
        name: "content-type",
        why: "the body is JSON",
    },
    Allowed {
        name: "content-encoding",
        why: "zstd, when request compression is enabled",
    },
    Allowed {
        name: "accept",
        why: "the client asks for `text/event-stream`",
    },
    Allowed {
        name: "accept-encoding",
        why: "the compressions the client can read",
    },
    Allowed {
        name: "user-agent",
        why: "the client's name and version; standard, and no session",
    },
    Allowed {
        name: "connection",
        why: "websocket handshake: asks to upgrade",
    },
    Allowed {
        name: "upgrade",
        why: "websocket handshake: asks to upgrade",
    },
    Allowed {
        name: "sec-websocket-key",
        why: "websocket handshake: the protocol nonce",
    },
    Allowed {
        name: "sec-websocket-version",
        why: "websocket handshake: the protocol version",
    },
    Allowed {
        name: "sec-websocket-extensions",
        why: "websocket handshake: the extensions offered, e.g. permessage-deflate",
    },
    // The client, as a piece of software.
    Allowed {
        name: "originator",
        why: "the client's name and version (`boa-codex/<version>`), which is what an endpoint \
              offers different behavior on; no user, machine or session",
    },
    // The credential and the markers an endpoint acts on.
    Allowed {
        name: "authorization",
        why: "the endpoint's own credential; without it the request is refused",
    },
    Allowed {
        name: "version",
        why: "a header the endpoint's own `http_headers` configuration asks for (the built-in \
              provider sets it to the protocol version)",
    },
    Allowed {
        name: "openai-beta",
        why: "websocket handshake: the Responses websocket protocol revision asked for",
    },
    Allowed {
        name: "x-codex-beta-features",
        why: "the Codex beta-feature keys this build has on; names no user, session or machine, \
              and an endpoint ignores the keys it does not implement",
    },
    Allowed {
        name: "x-codex-turn-state",
        why: "an opaque token this endpoint issued on an earlier response for sticky routing",
    },
    Allowed {
        name: "x-openai-subagent",
        why: "which kind of agent is asking (guardian, compact, review, collab_spawn); a role, not \
              an identity",
    },
    Allowed {
        name: "x-openai-memgen-request",
        why: "marks a memory-consolidation request, the same kind of role marker as the label above",
    },
];

/// Every `client_metadata` key a model request may carry. A websocket frame has no headers, so what
/// a frame has to say travels here instead.
const ALLOWED_CLIENT_METADATA_KEYS: &[Allowed] = &[
    Allowed {
        name: "x-openai-subagent",
        why: "a frame has no headers, so the role label travels in the frame body",
    },
    Allowed {
        name: "x-codex-turn-state",
        why: "a frame has no headers, so the sticky-routing token this endpoint issued travels \
              in the frame body",
    },
    Allowed {
        name: "ws_request_header_traceparent",
        why: "W3C trace context, only when tracing is configured; it carries the trace this client \
              started, not who started it",
    },
    Allowed {
        name: "ws_request_header_tracestate",
        why: "the other half of the W3C trace context, same condition",
    },
    Allowed {
        name: "parent_response_id",
        why: "a response id this very endpoint issued and the review is about; an id of the \
              endpoint's own",
    },
    Allowed {
        name: "misalignment_override",
        why: "the acknowledgement this endpoint handed out for a block the user chose to continue \
              past; opaque, and only ever sent back to the endpoint that issued it",
    },
];

/// The endpoint boa-codex actually talks to: a server the user configured, not OpenAI's service.
fn configured_endpoint(config: &mut Config) {
    config.model_provider.name = "Local endpoint (test)".to_string();
}

fn allowed_names(allowed: &[Allowed]) -> Vec<&'static str> {
    allowed.iter().map(|entry| entry.name).collect()
}

fn describe(allowed: &[Allowed]) -> String {
    allowed
        .iter()
        .map(|entry| format!("  {} - {}", entry.name, entry.why))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Checks one recorded request against the two lists and prints the inventory it saw.
///
/// `what` names the request for the failure message and the `--nocapture` listing.
fn assert_recorded_request(what: &str, headers: &[String], client_metadata: Option<&Value>) {
    let mut headers = headers.iter().cloned().collect::<Vec<_>>();
    headers.sort();
    let mut metadata_keys = client_metadata
        .and_then(Value::as_object)
        .map(|entries| entries.keys().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    metadata_keys.sort();
    println!("{what} headers: {headers:?}");
    println!("{what} client_metadata keys: {metadata_keys:?}");

    let allowed_headers = allowed_names(ALLOWED_HEADERS);
    let unexpected_headers = headers
        .iter()
        .filter(|header| !allowed_headers.contains(&header.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let allowed_metadata = allowed_names(ALLOWED_CLIENT_METADATA_KEYS);
    let unexpected_metadata = metadata_keys
        .iter()
        .filter(|key| !allowed_metadata.contains(&key.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        unexpected_headers.is_empty() && unexpected_metadata.is_empty(),
        "{what} sent metadata outside the allow-list\n\
         unexpected headers: {unexpected_headers:?}\n\
         unexpected client_metadata keys: {unexpected_metadata:?}\n\
         all headers: {headers:?}\n\
         all client_metadata: {}\n\
         allowed headers:\n{}\n\
         allowed client_metadata keys:\n{}",
        client_metadata.map(Value::to_string).unwrap_or_default(),
        describe(ALLOWED_HEADERS),
        describe(ALLOWED_CLIENT_METADATA_KEYS),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_request_carries_only_the_allowed_metadata() -> Result<()> {
    skip_if_no_network!(Ok(()));

    // A turn to a Responses Lite model, so the request shape that used to need a header of its own
    // is the one under test.
    let server = responses::start_mock_server().await;
    let mock = responses::mount_sse_once(
        &server,
        responses::sse(vec![
            responses::ev_response_created("resp-1"),
            responses::ev_completed("resp-1"),
        ]),
    )
    .await;
    let test = test_codex()
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(configured_endpoint)
        .build(&server)
        .await?;
    test.submit_turn("hello").await?;

    let requests = mock.requests();
    assert!(!requests.is_empty(), "the turn sent no model request");
    for (index, request) in requests.iter().enumerate() {
        assert_recorded_request(
            &format!("HTTP request {index} {}", request.path()),
            &request.header_names(),
            request.body_json().get("client_metadata"),
        );
    }

    // A websocket session: the handshake, the startup prewarm frame, and the turn frame that reuses
    // the socket. This is the shape an MCP-prewarm turn sends, the same prewarm frame with the first
    // turn on the same socket. The pair is scripted twice because a session may end up with more
    // than one socket; the assertions below cover every socket and every frame either way, so the
    // test does not depend on how many the session happens to open.
    let warm = vec![
        responses::ev_response_created("warm-1"),
        responses::ev_completed("warm-1"),
    ];
    let turn = vec![
        responses::ev_response_created("turn-1"),
        responses::ev_completed("turn-1"),
    ];
    let server = responses::start_websocket_server(vec![vec![warm, turn]; 2]).await;
    let test = test_codex()
        .with_model_info_override("gpt-5.4", |model_info| {
            model_info.use_responses_lite = true;
        })
        .with_config(configured_endpoint)
        .build_with_websocket_server(&server)
        .await?;
    test.submit_turn("hello again").await?;

    let handshakes = server.handshakes();
    assert!(
        !handshakes.is_empty(),
        "the session opened no websocket connection at all"
    );
    for (index, handshake) in handshakes.iter().enumerate() {
        assert_recorded_request(
            &format!("websocket handshake {index} {}", handshake.uri()),
            &handshake.header_names(),
            /*client_metadata*/ None,
        );
    }

    let mut saw_prewarm = false;
    let mut saw_turn = false;
    for (connection, frames) in server.connections().iter().enumerate() {
        for (index, frame) in frames.iter().enumerate() {
            let body = frame.body_json();
            let prewarm = body.get("generate").and_then(Value::as_bool) == Some(false);
            saw_prewarm |= prewarm;
            saw_turn |= !prewarm;
            assert_recorded_request(
                &format!(
                    "websocket frame {connection}.{index} ({})",
                    if prewarm { "prewarm" } else { "turn" }
                ),
                // A frame has no headers of its own; the handshake carried them.
                &[],
                body.get("client_metadata"),
            );
        }
    }
    assert!(
        saw_prewarm && saw_turn,
        "expected a prewarm frame and a turn frame: prewarm={saw_prewarm} turn={saw_turn}"
    );

    Ok(())
}
