#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use base64::Engine;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ModelsResponse;
use futures::SinkExt;
use futures::StreamExt;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio::sync::watch;
use tokio_tungstenite::accept_hdr_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::extensions::ExtensionsConfig;
use tokio_tungstenite::tungstenite::extensions::compression::deflate::DeflateConfig;
use tokio_tungstenite::tungstenite::handshake::server::Request;
use tokio_tungstenite::tungstenite::handshake::server::Response;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use wiremock::BodyPrintLimit;
use wiremock::Match;
use wiremock::Mock;
use wiremock::MockBuilder;
use wiremock::MockServer;
use wiremock::Respond;
use wiremock::ResponseTemplate;
use wiremock::http::HeaderName;
use wiremock::http::HeaderValue;
use wiremock::matchers::header;
use wiremock::matchers::method;
use wiremock::matchers::path_regex;

#[derive(Debug, Clone)]
pub struct ResponseMock {
    requests: Arc<Mutex<Vec<ResponsesRequest>>>,
}

impl ResponseMock {
    fn new() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn single_request(&self) -> ResponsesRequest {
        let requests = self.requests.lock().unwrap();
        if requests.len() != 1 {
            panic!("expected 1 request, got {}", requests.len());
        }
        requests.first().unwrap().clone()
    }

    pub fn requests(&self) -> Vec<ResponsesRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn last_request(&self) -> Option<ResponsesRequest> {
        self.requests.lock().unwrap().last().cloned()
    }

    /// Returns true if any captured request contains a `function_call` with the
    /// provided `call_id`.
    pub fn saw_function_call(&self, call_id: &str) -> bool {
        self.requests()
            .iter()
            .any(|req| req.has_function_call(call_id))
    }

    /// Returns the `output` string for a matching `function_call_output` with
    /// the provided `call_id`, searching across all captured requests.
    pub fn function_call_output_text(&self, call_id: &str) -> Option<String> {
        self.requests()
            .iter()
            .find_map(|req| req.function_call_output_text(call_id))
    }
}

/// Asserts that a recorded request does not name the turn that owns it.
///
/// `expected` is the parent turn the host holds; it must be nowhere in the request metadata.
pub fn assert_parent_turn(body: &Value, expected: Option<&str>) -> Result<()> {
    assert_identity_absent(body, "parent_turn_id", expected)
}

/// Asserts that a recorded request does not name the causal root turn of the request.
pub fn assert_root_turn(body: &Value, expected: Option<&str>) -> Result<()> {
    assert_identity_absent(body, "root_turn_id", expected)
}

/// A model request carries no Codex identity.
///
/// There is no `x-codex-turn-metadata` blob and no `client_metadata` entry for the installation id,
/// the session, thread, turn or window id, so none of them may appear in the request metadata at
/// all. `key` and `value` name the identifier the host holds for this request, which must not appear
/// in it either.
pub fn assert_identity_absent(body: &Value, key: &str, value: Option<&str>) -> Result<()> {
    assert_no_codex_identity(body)?;
    if let Some(metadata) = body.get("client_metadata") {
        assert!(
            metadata.get(key).is_none(),
            "client_metadata must not carry {key}: {metadata}"
        );
    }
    if let Some(value) = value {
        assert!(
            !scrubbed_body_for_identity_scan(body).contains(value),
            "the request must not carry {key} {value}"
        );
    }
    Ok(())
}

/// The request body as text, minus the per-item turn marker.
///
/// `input[*].internal_chat_message_metadata_passthrough.turn_id` names the turn that produced an
/// input item so the endpoint can hand it back; it is a fresh id for one turn and Core needs it
/// echoed, so it is not treated as session identity. Dropping it from the scan leaves every place a
/// session, machine or repository identifier could otherwise appear.
pub fn scrubbed_body_for_identity_scan(body: &Value) -> String {
    let mut body = body.clone();
    if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(object) = item.as_object_mut() {
                object.remove("internal_chat_message_metadata_passthrough");
            }
        }
    }
    body.to_string()
}

/// The `client_metadata` entries a request may still carry: markers that change how the endpoint runs
/// the request, none of which names a user, a machine, a session or a repository.
///
/// `parent_response_id` names a response the reviewer endpoint itself issued and is being asked
/// about. `x-openai-subagent` says which kind of agent is asking (guardian, compact, review,
/// collab_spawn) and travels as a header too, because a configured endpoint is sent no
/// `client_metadata` at all. `misalignment_override` carries back the acknowledgement the endpoint
/// handed out for a block the user chose to continue past; it is opaque and never sent to a
/// configured endpoint. Everything else that used to be in `client_metadata` is gone: the
/// installation id, the session, thread, turn and window ids and the whole `x-codex-turn-metadata`
/// blob are identity, `guardian_credits_requested` asked OpenAI's service to pay for a Guardian
/// review, and `x-codex-ws-stream-request-start-ms` was a send-time stamp for OpenAI's servers.
pub const ALLOWED_CLIENT_METADATA_KEYS: &[&str] = &[
    "misalignment_override",
    "parent_response_id",
    "x-openai-subagent",
];

/// Asserts that a recorded request carries none of Codex's own identifiers, in any shape.
///
/// `client_metadata` may be present, but only with the endpoint-behavior flags above.
pub fn assert_no_codex_identity(body: &Value) -> Result<()> {
    if let Some(metadata) = body.get("client_metadata") {
        let entries = metadata
            .as_object()
            .unwrap_or_else(|| panic!("client_metadata must be an object, got {metadata}"));
        for key in entries.keys() {
            assert!(
                ALLOWED_CLIENT_METADATA_KEYS.contains(&key.as_str()),
                "client_metadata must not carry {key}: {metadata}"
            );
        }
    }
    for key in [
        "installation_id",
        "x-codex-installation-id",
        "session_id",
        "thread_id",
        "turn_id",
        "parent_turn_id",
        "root_turn_id",
        "window_id",
        "x-codex-window-id",
        "x-codex-turn-metadata",
        "x-codex-parent-thread-id",
        "workspaces",
    ] {
        assert!(
            body.get(key).is_none(),
            "the request body must not carry {key}: {body}"
        );
    }
    Ok(())
}

/// Asserts that a recorded request carries no Codex identity and no workspace facts.
///
/// The `x-codex-*` compatibility headers that copied the turn metadata blob are gone, the body has
/// no identity in `client_metadata`, and none of `secrets` appears anywhere in the request. A secret
/// is what the host holds for itself: an installation id, a window id, a git remote URL, a HEAD
/// commit, an absolute path. The absolute working directory stays in the conversation, where the
/// model needs it, and is not a secret; it must not appear in request metadata, which the check
/// above covers.
///
/// `secrets` must not name the session or the thread: the first-party endpoint is given those as
/// cache affinity (`session-id`, `thread-id`, `prompt_cache_key`), which the task keeps on purpose -
/// see [`ResponsesRequest::session_id_header`]. A configured endpoint gets neither, and a test for
/// one asserts that with `session_id_header()` and `thread_id_header()` instead.
pub fn assert_request_has_no_identity(request: &ResponsesRequest, secrets: &[&str]) {
    for header in [
        "x-codex-turn-metadata",
        "x-codex-window-id",
        "x-codex-parent-thread-id",
        "x-codex-installation-id",
        "x-codex-sandbox",
    ] {
        assert_eq!(
            request.header(header),
            None,
            "a request must not send the {header} header"
        );
    }
    let body = request.body_json();
    assert_no_codex_identity(&body).expect("a request body must not carry Codex identity");
    let mut recorded = scrubbed_body_for_identity_scan(&body);
    for name in request.header_names() {
        recorded.push_str(&name);
        if let Some(value) = request.header(&name) {
            recorded.push(' ');
            recorded.push_str(&value);
        }
        recorded.push('\n');
    }
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        assert!(
            !recorded.contains(secret),
            "the recorded request must not contain {secret}"
        );
    }
}

/// Asserts that a recorded websocket frame carries no Codex identity.
///
/// A websocket frame has no headers, so `client_metadata` is where the markers a frame needs travel:
/// the subagent role label, the server-issued turn routing token and, when tracing is on, the W3C
/// trace pair. Those are the keys a frame may keep; every key in [`FRAME_IDENTITY_KEYS`] fails the
/// check instead - in particular `session_id` and `thread_id`, the websocket form of the affinity
/// headers, which no test endpoint is given affinity for. The Responses Lite flag and the send-time
/// stamp are gone: the first is said by the shape of the frame, and the second was timing telemetry
/// for OpenAI's servers. None of `secrets` may appear in the frame either.
pub fn assert_frame_has_no_identity(request: &WebSocketRequest, secrets: &[&str]) -> Result<()> {
    let body = request.body_json();
    if let Some(metadata) = body.get("client_metadata") {
        let entries = metadata
            .as_object()
            .unwrap_or_else(|| panic!("client_metadata must be an object, got {metadata}"));
        for key in entries.keys() {
            assert!(
                !FRAME_IDENTITY_KEYS.contains(&key.as_str()),
                "a frame must not carry {key}: {metadata}"
            );
        }
    }
    for key in FRAME_IDENTITY_KEYS {
        assert!(
            body.get(key).is_none(),
            "a frame must not carry {key}: {body}"
        );
    }
    let recorded = scrubbed_body_for_identity_scan(&body);
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        assert!(
            !recorded.contains(secret),
            "the recorded frame must not contain {secret}"
        );
    }
    Ok(())
}

/// The keys in a websocket frame that name a session, a machine or a repository.
///
/// See [`assert_frame_has_no_identity`] for the transport markers a frame may keep.
const FRAME_IDENTITY_KEYS: &[&str] = &[
    "installation_id",
    "x-codex-installation-id",
    "session_id",
    "thread_id",
    "turn_id",
    "parent_turn_id",
    "root_turn_id",
    "window_id",
    "x-codex-window-id",
    "x-codex-turn-metadata",
    "x-codex-parent-thread-id",
    "workspaces",
];

#[derive(Debug, Clone)]
pub struct ResponsesRequest(wiremock::Request);

pub async fn received_analytics_events(server: &MockServer, event_type: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|request| request.url.path() == "/codex/analytics-events/events")
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .flat_map(|payload| payload["events"].as_array().cloned().unwrap_or_default())
        .filter(|event| event["event_type"] == event_type)
        .collect()
}

pub async fn received_responses_requests(server: &MockServer) -> Vec<ResponsesRequest> {
    server
        .received_requests()
        .await
        .expect("wiremock request recording is enabled")
        .into_iter()
        .filter(|request| {
            request.method.as_str() == "POST" && request.url.path().ends_with("/responses")
        })
        .map(ResponsesRequest)
        .collect()
}

fn is_zstd_encoding(value: &str) -> bool {
    value
        .split(',')
        .any(|entry| entry.trim().eq_ignore_ascii_case("zstd"))
}

/// Wrap a request that a server outside wiremock recorded, so the assertions written for a mock
/// server can read it too.
///
/// A session has one endpoint, and a provider request is never replayed to a redirect, so a test
/// that needs a gated stream has to use [`crate::streaming_sse::StreamingSseServer`] as that
/// endpoint and can no longer record the request with a mock. The streaming server keeps the route,
/// the headers and the body, which is everything a [`ResponsesRequest`] reads.
pub fn responses_request(
    path: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> ResponsesRequest {
    let mut request = wiremock::Request {
        url: wiremock::http::Url::parse(&format!("http://127.0.0.1{path}"))
            .expect("recorded request route is a path"),
        method: wiremock::http::Method::POST,
        headers: wiremock::http::HeaderMap::new(),
        body,
    };
    for (name, value) in headers {
        let (Ok(name), Ok(value)) = (
            wiremock::http::HeaderName::from_bytes(name.as_bytes()),
            wiremock::http::HeaderValue::from_bytes(value.as_bytes()),
        ) else {
            continue;
        };
        request.headers.insert(name, value);
    }
    ResponsesRequest(request)
}

fn decode_body_bytes(body: &[u8], content_encoding: Option<&str>) -> Vec<u8> {
    if content_encoding.is_some_and(is_zstd_encoding) {
        zstd::stream::decode_all(std::io::Cursor::new(body))
            .expect("failed to decode zstd request body")
    } else {
        body.to_vec()
    }
}

/// Returns a response item without internal transport metadata for semantic assertions.
pub fn strip_metadata(mut item: ResponseItem) -> ResponseItem {
    item.clear_internal_chat_message_metadata_passthrough();
    item
}

/// Returns response items without internal transport metadata for semantic assertions.
pub fn strip_metadata_from_items(items: &[ResponseItem]) -> Vec<ResponseItem> {
    items.iter().cloned().map(strip_metadata).collect()
}

/// Returns a response item without its Responses API item ID for semantic assertions.
pub fn strip_response_item_id(mut item: ResponseItem) -> ResponseItem {
    item.set_id(/*new_id*/ None);
    item
}

/// Returns response items without their Responses API item IDs for semantic assertions.
pub fn strip_response_item_ids(items: &[ResponseItem]) -> Vec<ResponseItem> {
    items.iter().cloned().map(strip_response_item_id).collect()
}

/// Returns JSON without IDs on recognized Responses API items.
pub fn strip_response_item_ids_from_json(value: Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(strip_response_item_ids_from_json)
                .collect(),
        ),
        Value::Object(mut map) => {
            let is_response_item =
                serde_json::from_value::<ResponseItem>(Value::Object(map.clone()))
                    .is_ok_and(|item| !matches!(item, ResponseItem::Other));
            if is_response_item {
                map.remove("id");
            }
            Value::Object(
                map.into_iter()
                    .map(|(key, value)| (key, strip_response_item_ids_from_json(value)))
                    .collect(),
            )
        }
        value => value,
    }
}

/// Returns JSON without internal transport metadata for semantic assertions.
pub fn strip_metadata_from_json(value: Value) -> Value {
    match value {
        Value::Array(values) => {
            Value::Array(values.into_iter().map(strip_metadata_from_json).collect())
        }
        Value::Object(mut map) => {
            map.remove("internal_chat_message_metadata_passthrough");
            Value::Object(
                map.into_iter()
                    .map(|(key, value)| (key, strip_metadata_from_json(value)))
                    .collect(),
            )
        }
        value => value,
    }
}

impl ResponsesRequest {
    pub fn body_json(&self) -> Value {
        let body = decode_body_bytes(
            &self.0.body,
            self.0
                .headers
                .get("content-encoding")
                .and_then(|value| value.to_str().ok()),
        );
        serde_json::from_slice(&body).unwrap()
    }

    pub fn body_bytes(&self) -> Vec<u8> {
        self.0.body.clone()
    }

    pub fn body_contains_text(&self, text: &str) -> bool {
        let json_fragment = serde_json::to_string(text)
            .expect("serialize text to JSON")
            .trim_matches('"')
            .to_string();
        self.body_json().to_string().contains(&json_fragment)
    }

    pub fn tool_by_name(&self, namespace: &str, tool_name: &str) -> Option<Value> {
        namespace_child_tool(&self.body_json(), namespace, tool_name).cloned()
    }

    pub fn instructions_text(&self) -> String {
        self.message_input_texts("developer")
            .into_iter()
            .next()
            .expect("base instructions developer message")
    }

    /// Returns all `input_text` spans from `message` inputs for the provided role.
    pub fn message_input_texts(&self, role: &str) -> Vec<String> {
        self.inputs_of_type("message")
            .into_iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
            .filter_map(|item| item.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_text"))
            .filter_map(|span| span.get("text").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    /// Returns `input_text` spans grouped by `message` input for the provided role.
    pub fn message_input_text_groups(&self, role: &str) -> Vec<Vec<String>> {
        self.inputs_of_type("message")
            .into_iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
            .filter_map(|item| item.get("content").and_then(Value::as_array).cloned())
            .map(|content| {
                content
                    .into_iter()
                    .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_text"))
                    .filter_map(|span| span.get("text").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .collect()
    }

    pub fn has_message_with_input_texts(
        &self,
        role: &str,
        predicate: impl Fn(&[String]) -> bool,
    ) -> bool {
        self.message_input_text_groups(role)
            .iter()
            .any(|texts| predicate(texts))
    }

    /// Returns all `input_image` `image_url` spans from `message` inputs for the provided role.
    pub fn message_input_image_urls(&self, role: &str) -> Vec<String> {
        self.inputs_of_type("message")
            .into_iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
            .filter_map(|item| item.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_image"))
            .filter_map(|span| {
                span.get("image_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect()
    }

    /// Returns all `input_audio` `audio_url` spans from `message` inputs for the provided role.
    pub fn message_input_audio_urls(&self, role: &str) -> Vec<String> {
        self.inputs_of_type("message")
            .into_iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
            .filter_map(|item| item.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_audio"))
            .filter_map(|span| {
                span.get("audio_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect()
    }

    /// Returns all `input_audio` `file_id` spans from `message` inputs for the provided role.
    pub fn message_input_audio_file_ids(&self, role: &str) -> Vec<String> {
        self.inputs_of_type("message")
            .into_iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some(role))
            .filter_map(|item| item.get("content").and_then(Value::as_array).cloned())
            .flatten()
            .filter(|span| span.get("type").and_then(Value::as_str) == Some("input_audio"))
            .filter_map(|span| {
                span.get("file_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect()
    }

    pub fn input(&self) -> Vec<Value> {
        self.body_json()["input"]
            .as_array()
            .expect("input array not found in request")
            .clone()
    }

    /// Returns whether an input item's content annotations exactly match the given sequence.
    pub fn has_content_kinds(&self, kinds: &[&str]) -> bool {
        self.input().into_iter().any(|item| {
            item["internal_chat_message_metadata_passthrough"]["content_item_kinds"]
                .as_array()
                .is_some_and(|actual| {
                    actual.len() == kinds.len()
                        && actual
                            .iter()
                            .zip(kinds)
                            .all(|(actual, expected)| actual.as_str() == Some(*expected))
                })
        })
    }

    pub fn inputs_of_type(&self, ty: &str) -> Vec<Value> {
        self.input()
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some(ty))
            .cloned()
            .collect()
    }

    pub fn function_call_output(&self, call_id: &str) -> Value {
        self.call_output(call_id, "function_call_output")
    }

    pub fn custom_tool_call_output(&self, call_id: &str) -> Value {
        self.call_output(call_id, "custom_tool_call_output")
    }

    pub fn tool_search_output(&self, call_id: &str) -> Value {
        self.call_output(call_id, "tool_search_output")
    }

    pub fn call_output(&self, call_id: &str, call_type: &str) -> Value {
        self.input()
            .iter()
            .find(|item| {
                item.get("type").unwrap() == call_type && item.get("call_id").unwrap() == call_id
            })
            .cloned()
            .expect("function call output item not found in request")
    }

    /// Returns true if this request's `input` contains a `function_call` with
    /// the specified `call_id`.
    pub fn has_function_call(&self, call_id: &str) -> bool {
        self.input().iter().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call")
                && item.get("call_id").and_then(Value::as_str) == Some(call_id)
        })
    }

    /// If present, returns the `output` string of the `function_call_output`
    /// entry matching `call_id` in this request's `input`.
    pub fn function_call_output_text(&self, call_id: &str) -> Option<String> {
        let binding = self.input();
        let item = binding.iter().find(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call_output")
                && item.get("call_id").and_then(Value::as_str) == Some(call_id)
        })?;
        item.get("output")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    pub fn function_call_output_content_and_success(
        &self,
        call_id: &str,
    ) -> Option<(Option<String>, Option<bool>)> {
        self.call_output_content_and_success(call_id, "function_call_output")
    }

    pub fn custom_tool_call_output_content_and_success(
        &self,
        call_id: &str,
    ) -> Option<(Option<String>, Option<bool>)> {
        self.call_output_content_and_success(call_id, "custom_tool_call_output")
    }

    fn call_output_content_and_success(
        &self,
        call_id: &str,
        call_type: &str,
    ) -> Option<(Option<String>, Option<bool>)> {
        let output = self
            .call_output(call_id, call_type)
            .get("output")
            .cloned()
            .unwrap_or(Value::Null);
        match output {
            Value::String(_) | Value::Array(_) => Some((output_value_to_text(&output), None)),
            Value::Object(obj) => Some((
                obj.get("content")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                obj.get("success").and_then(Value::as_bool),
            )),
            _ => Some((None, None)),
        }
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.0
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    /// The names of every header the client sent, for assertions that a header is absent.
    pub fn header_names(&self) -> Vec<String> {
        self.0
            .headers
            .keys()
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    /// The session this request was routed with, or `None` when the endpoint gets no affinity.
    ///
    /// `session-id` and `thread-id` are cache affinity for the first-party service, which is the only
    /// place a session identifier still travels. A configured endpoint sends neither header, so a
    /// test that used to read a session or thread id from `client_metadata` reads it here instead -
    /// and asserts it is absent for an endpoint Codex does not give an identifier to.
    pub fn session_id_header(&self) -> Option<String> {
        self.header("session-id")
    }

    /// The thread this request was routed with; see [`Self::session_id_header`].
    pub fn thread_id_header(&self) -> Option<String> {
        self.header("thread-id")
    }

    /// The role label of the agent that sent the request (`guardian`, `compact`, `collab_spawn`,
    /// ...), or `None` when the root agent sent it.
    ///
    /// This is the only thing a request says about who sent it, and unlike the session affinity
    /// headers it is sent to every endpoint: a configured endpoint is given no `client_metadata` at
    /// all, so a test that has to pick the reviewer out of the requests it recorded reads the label
    /// here rather than `body["client_metadata"]["x-openai-subagent"]`.
    pub fn subagent_role(&self) -> Option<String> {
        self.header("x-openai-subagent")
    }

    /// Whether the Guardian reviewer sent this request; see [`Self::subagent_role`].
    pub fn is_guardian_review(&self) -> bool {
        self.subagent_role().as_deref() == Some("guardian")
    }

    /// The turn markers carried by the request's input items, in order.
    ///
    /// A per-item `internal_chat_message_metadata_passthrough.turn_id` ties an item to the turn that
    /// produced it and is the only turn marker a request still carries.
    pub fn item_turn_ids(&self) -> Vec<String> {
        body_item_turn_ids(&self.body_json())
    }

    pub fn path(&self) -> String {
        self.0.url.path().to_string()
    }

    pub fn query_param(&self, name: &str) -> Option<String> {
        self.0
            .url
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.to_string())
    }
}

/// The turn markers carried by the input items of a recorded request body, in order.
///
/// See [`ResponsesRequest::item_turn_ids`]; this is the same read for a body that was captured
/// without its headers.
pub fn body_item_turn_ids(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item["internal_chat_message_metadata_passthrough"]["turn_id"]
                        .as_str()
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn output_value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => match items.as_slice() {
            [item] if item.get("type").and_then(Value::as_str) == Some("input_text") => {
                item.get("text").and_then(Value::as_str).map(str::to_string)
            }
            [_] | [] | [_, _, ..] => None,
        },
        Value::Object(_) | Value::Number(_) | Value::Bool(_) | Value::Null => None,
    }
}

pub fn namespace_child_tool<'a>(
    body: &'a Value,
    namespace: &str,
    tool_name: &str,
) -> Option<&'a Value> {
    let tools = body.get("tools")?.as_array()?;
    for tool in tools {
        if tool.get("name").and_then(Value::as_str) != Some(namespace)
            || tool.get("type").and_then(Value::as_str) != Some("namespace")
        {
            continue;
        }

        let child_tools = tool.get("tools")?.as_array()?;
        if let Some(child_tool) = child_tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(tool_name))
        {
            return Some(child_tool);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use wiremock::http::HeaderMap;
    use wiremock::http::Method;

    fn request_with_input(input: Value) -> ResponsesRequest {
        ResponsesRequest(wiremock::Request {
            url: "http://localhost/v1/responses"
                .parse()
                .expect("valid request url"),
            method: Method::POST,
            headers: HeaderMap::new(),
            body: serde_json::to_vec(&serde_json::json!({ "input": input }))
                .expect("serialize request body"),
        })
    }

    #[test]
    fn call_output_content_and_success_returns_only_single_text_content_item() {
        let single_text = request_with_input(serde_json::json!([
            {
                "type": "function_call_output",
                "call_id": "call-1",
                "output": [{ "type": "input_text", "text": "hello" }]
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call-2",
                "output": [{ "type": "input_text", "text": "world" }]
            }
        ]));
        assert_eq!(
            single_text.function_call_output_content_and_success("call-1"),
            Some((Some("hello".to_string()), None))
        );
        assert_eq!(
            single_text.custom_tool_call_output_content_and_success("call-2"),
            Some((Some("world".to_string()), None))
        );

        let mixed_content = request_with_input(serde_json::json!([
            {
                "type": "function_call_output",
                "call_id": "call-3",
                "output": [
                    { "type": "input_text", "text": "hello" },
                    { "type": "input_image", "image_url": "data:image/png;base64,abc" }
                ]
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call-4",
                "output": [{ "type": "input_image", "image_url": "data:image/png;base64,abc" }]
            }
        ]));
        assert_eq!(
            mixed_content.function_call_output_content_and_success("call-3"),
            Some((None, None))
        );
        assert_eq!(
            mixed_content.custom_tool_call_output_content_and_success("call-4"),
            Some((None, None))
        );
    }
}

#[derive(Debug, Clone)]
pub struct WebSocketRequest {
    body: Value,
}

impl WebSocketRequest {
    pub fn body_json(&self) -> Value {
        self.body.clone()
    }
}

#[derive(Debug, Clone)]
pub struct WebSocketHandshake {
    uri: String,
    headers: Vec<(String, String)>,
}

impl WebSocketHandshake {
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// The names of every header the websocket handshake sent, for assertions that one is absent.
    pub fn header_names(&self) -> Vec<String> {
        self.headers.iter().map(|(name, _)| name.clone()).collect()
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    }
}

#[derive(Debug, Clone)]
pub struct WebSocketConnectionConfig {
    pub requests: Vec<Vec<Value>>,
    pub response_headers: Vec<(String, String)>,
    /// Optional delay inserted before accepting the websocket handshake.
    ///
    /// Tests use this to force websocket setup into an in-flight state so first-turn warmup paths
    /// can be exercised deterministically.
    pub accept_delay: Option<Duration>,
    /// Whether the server should send a websocket close frame after all scripted responses.
    ///
    /// Tests can disable this to simulate a peer that surfaces a terminal event but never
    /// completes the close handshake.
    pub close_after_requests: bool,
}

pub struct WebSocketTestServer {
    uri: String,
    response_gates: Arc<Mutex<HashMap<String, oneshot::Receiver<()>>>>,
    connections: Arc<Mutex<Vec<Vec<WebSocketRequest>>>>,
    handshakes: Arc<Mutex<Vec<WebSocketHandshake>>>,
    request_log_updated: Arc<Notify>,
    closed_connections: watch::Receiver<usize>,
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl WebSocketTestServer {
    /// Pause before the next matching event until the sender is released.
    /// Install the gate before submitting the request that produces the event.
    pub fn gate_response_event(&self, event: &Value) -> oneshot::Sender<()> {
        let (release, gate) = oneshot::channel();
        assert!(
            self.response_gates
                .lock()
                .unwrap()
                .insert(event.to_string(), gate)
                .is_none()
        );
        release
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn connections(&self) -> Vec<Vec<WebSocketRequest>> {
        self.connections.lock().unwrap().clone()
    }

    pub fn single_connection(&self) -> Vec<WebSocketRequest> {
        let connections = self.connections.lock().unwrap();
        if connections.len() != 1 {
            panic!("expected 1 connection, got {}", connections.len());
        }
        connections.first().cloned().unwrap_or_default()
    }

    pub async fn wait_for_connections(&self, expected: usize, timeout: Duration) -> bool {
        tokio::time::timeout(timeout, async {
            while self.connections.lock().unwrap().len() < expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok()
    }

    pub async fn wait_for_request(
        &self,
        connection_index: usize,
        request_index: usize,
    ) -> WebSocketRequest {
        loop {
            let notified = self.request_log_updated.notified();
            if let Some(request) = self
                .connections
                .lock()
                .unwrap()
                .get(connection_index)
                .and_then(|connection| connection.get(request_index))
                .cloned()
            {
                return request;
            }
            notified.await;
        }
    }

    /// Waits for the server to finish reading any frames preceding the socket close.
    pub async fn wait_for_closed_connections(&self, expected: usize, timeout: Duration) -> bool {
        let mut closed_connections = self.closed_connections.clone();
        tokio::time::timeout(
            timeout,
            closed_connections.wait_for(|count| *count >= expected),
        )
        .await
        .is_ok_and(|result| result.is_ok())
    }

    pub fn handshakes(&self) -> Vec<WebSocketHandshake> {
        self.handshakes.lock().unwrap().clone()
    }

    /// Waits until at least `expected` websocket handshakes have been observed or timeout elapses.
    ///
    /// Uses a short bounded polling interval so tests can deterministically wait for background
    /// websocket activity without busy-spinning.
    pub async fn wait_for_handshakes(&self, expected: usize, timeout: Duration) -> bool {
        if self.handshakes.lock().unwrap().len() >= expected {
            return true;
        }

        let deadline = tokio::time::Instant::now() + timeout;
        let poll_interval = Duration::from_millis(10);
        loop {
            if self.handshakes.lock().unwrap().len() >= expected {
                return true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let sleep_for = std::cmp::min(poll_interval, deadline.saturating_duration_since(now));
            tokio::time::sleep(sleep_for).await;
        }
    }
    pub fn single_handshake(&self) -> WebSocketHandshake {
        let handshakes = self.handshakes.lock().unwrap();
        if handshakes.len() != 1 {
            panic!("expected 1 handshake, got {}", handshakes.len());
        }
        handshakes.first().cloned().unwrap()
    }

    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let mut task = self.task;
        if tokio::time::timeout(Duration::from_secs(10), &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModelsMock {
    requests: Arc<Mutex<Vec<wiremock::Request>>>,
}

impl ModelsMock {
    fn new() -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn requests(&self) -> Vec<wiremock::Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn single_request_path(&self) -> String {
        let requests = self.requests.lock().unwrap();
        if requests.len() != 1 {
            panic!("expected 1 request, got {}", requests.len());
        }
        requests.first().unwrap().url.path().to_string()
    }
}

impl Match for ModelsMock {
    fn matches(&self, request: &wiremock::Request) -> bool {
        self.requests.lock().unwrap().push(request.clone());
        true
    }
}

impl Match for ResponseMock {
    fn matches(&self, request: &wiremock::Request) -> bool {
        self.requests
            .lock()
            .unwrap()
            .push(ResponsesRequest(request.clone()));

        // Enforce invariant checks on every request body captured by the mock.
        // Panic on orphan tool outputs or calls to catch regressions early.
        validate_request_body_invariants(request);
        true
    }
}

/// Build an SSE stream body from a list of JSON events.
pub fn sse(events: Vec<Value>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for ev in events {
        let kind = ev.get("type").and_then(|v| v.as_str()).unwrap();
        writeln!(&mut out, "event: {kind}").unwrap();
        if !ev.as_object().map(|o| o.len() == 1).unwrap_or(false) {
            write!(&mut out, "data: {ev}\n\n").unwrap();
        } else {
            out.push('\n');
        }
    }
    out
}

pub fn sse_completed(id: &str) -> String {
    sse(vec![ev_response_created(id), ev_completed(id)])
}

/// Convenience: SSE event for a completed response with a specific id.
pub fn ev_completed(id: &str) -> Value {
    serde_json::json!({
        "type": "response.completed",
        "response": {
            "id": id,
            "usage": {"input_tokens":0,"input_tokens_details":null,"output_tokens":0,"output_tokens_details":null,"total_tokens":0}
        }
    })
}

/// Convenience: SSE event for a created response with a specific id.
pub fn ev_response_created(id: &str) -> Value {
    serde_json::json!({
        "type": "response.created",
        "response": {
            "id": id,
        }
    })
}

pub fn ev_model_verification_metadata(id: &str, verifications: Vec<&str>) -> Value {
    serde_json::json!({
        "type": "response.metadata",
        "sequence_number": 1,
        "response_id": id,
        "metadata": {
            "openai_verification_recommendation": verifications,
        }
    })
}

pub fn ev_completed_with_tokens(id: &str, total_tokens: i64) -> Value {
    serde_json::json!({
        "type": "response.completed",
        "response": {
            "id": id,
            "usage": {
                "input_tokens": total_tokens,
                "input_tokens_details": null,
                "output_tokens": 0,
                "output_tokens_details": null,
                "total_tokens": total_tokens
            }
        }
    })
}

/// Convenience: SSE event for a single assistant message output item.
pub fn ev_assistant_message(id: &str, text: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "message",
            "role": "assistant",
            "id": id,
            "content": [{"type": "output_text", "text": text}]
        }
    })
}

pub fn user_message_item(text: &str) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

pub fn ev_message_item_added(id: &str, text: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.added",
        "item": {
            "type": "message",
            "role": "assistant",
            "id": id,
            "content": [{"type": "output_text", "text": text}]
        }
    })
}

pub fn ev_output_text_delta(delta: &str) -> Value {
    serde_json::json!({
        "type": "response.output_text.delta",
        "delta": delta,
    })
}

pub fn ev_reasoning_item(id: &str, summary: &[&str], raw_content: &[&str]) -> Value {
    let summary_entries: Vec<Value> = summary
        .iter()
        .map(|text| serde_json::json!({"type": "summary_text", "text": text}))
        .collect();

    let overhead = "b".repeat(550);
    let raw_content_joined = raw_content.join("");
    let encrypted_content =
        base64::engine::general_purpose::STANDARD.encode(overhead + raw_content_joined.as_str());

    let mut event = serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "reasoning",
            "id": id,
            "summary": summary_entries,
            "encrypted_content": encrypted_content,
        }
    });

    if !raw_content.is_empty() {
        let content_entries: Vec<Value> = raw_content
            .iter()
            .map(|text| serde_json::json!({"type": "reasoning_text", "text": text}))
            .collect();
        event["item"]["content"] = Value::Array(content_entries);
    }

    event
}

pub fn ev_reasoning_item_added(id: &str, summary: &[&str]) -> Value {
    let summary_entries: Vec<Value> = summary
        .iter()
        .map(|text| serde_json::json!({"type": "summary_text", "text": text}))
        .collect();

    serde_json::json!({
        "type": "response.output_item.added",
        "item": {
            "type": "reasoning",
            "id": id,
            "summary": summary_entries,
        }
    })
}

pub fn ev_reasoning_summary_text_delta(delta: &str) -> Value {
    serde_json::json!({
        "type": "response.reasoning_summary_text.delta",
        "delta": delta,
        "summary_index": 0,
    })
}

pub fn ev_reasoning_text_delta(delta: &str) -> Value {
    serde_json::json!({
        "type": "response.reasoning_text.delta",
        "delta": delta,
        "content_index": 0,
    })
}

pub fn ev_web_search_call_added_partial(id: &str, status: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.added",
        "item": {
            "type": "web_search_call",
            "id": id,
            "status": status
        }
    })
}

pub fn ev_web_search_call_done(id: &str, status: &str, query: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "web_search_call",
            "id": id,
            "status": status,
            "action": {"type": "search", "query": query}
        }
    })
}

pub fn ev_image_generation_call(
    id: &str,
    status: &str,
    revised_prompt: &str,
    result: &str,
) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "image_generation_call",
            "id": id,
            "status": status,
            "revised_prompt": revised_prompt,
            "result": result,
        }
    })
}

pub fn ev_function_call(call_id: &str, name: &str, arguments: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "function_call",
            "call_id": call_id,
            "name": name,
            "arguments": arguments
        }
    })
}

pub fn ev_function_call_with_namespace(
    call_id: &str,
    namespace: &str,
    name: &str,
    arguments: &str,
) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "function_call",
            "call_id": call_id,
            "namespace": namespace,
            "name": name,
            "arguments": arguments
        }
    })
}

pub fn ev_tool_search_call(call_id: &str, arguments: &serde_json::Value) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "tool_search_call",
            "call_id": call_id,
            "execution": "client",
            "arguments": arguments,
        }
    })
}

pub fn ev_custom_tool_call(call_id: &str, name: &str, input: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "custom_tool_call",
            "call_id": call_id,
            "name": name,
            "input": input
        }
    })
}

pub fn ev_custom_tool_call_with_namespace(
    call_id: &str,
    namespace: &str,
    name: &str,
    input: &str,
) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "custom_tool_call",
            "call_id": call_id,
            "namespace": namespace,
            "name": name,
            "input": input
        }
    })
}

/// Convenience: SSE event for an `apply_patch` custom tool call with raw patch
/// text. This mirrors the payload produced by the Responses API when the model
/// invokes `apply_patch` directly.
pub fn ev_apply_patch_custom_tool_call(call_id: &str, patch: &str) -> Value {
    serde_json::json!({
        "type": "response.output_item.done",
        "item": {
            "type": "custom_tool_call",
            "name": "apply_patch",
            "input": patch,
            "call_id": call_id
        }
    })
}

pub fn ev_exec_command_call(call_id: &str, command: &str) -> Value {
    let args = serde_json::json!({ "cmd": command });
    ev_exec_command_call_with_args(call_id, &args)
}

pub fn ev_exec_command_call_with_args(call_id: &str, args: &serde_json::Value) -> Value {
    let arguments = serde_json::to_string(args).expect("serialize exec command arguments");
    ev_function_call(call_id, "exec_command", &arguments)
}

pub fn ev_apply_patch_exec_command_call_via_heredoc(call_id: &str, patch: &str) -> Value {
    let args = serde_json::json!({ "cmd": format!("apply_patch <<'EOF'\n{patch}\nEOF\n") });
    let arguments = serde_json::to_string(&args).expect("serialize apply_patch arguments");

    ev_function_call(call_id, "exec_command", &arguments)
}

pub fn sse_failed(id: &str, code: &str, message: &str) -> String {
    sse(vec![serde_json::json!({
        "type": "response.failed",
        "response": {
            "id": id,
            "error": {"code": code, "message": message}
        }
    })])
}

pub fn sse_response(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_raw(body, "text/event-stream")
}

pub async fn mount_response_once(server: &MockServer, response: ResponseTemplate) -> ResponseMock {
    let (mock, response_mock) = base_mock();
    mock.respond_with(response)
        .up_to_n_times(1)
        .mount(server)
        .await;
    response_mock
}

pub async fn mount_response_once_match<M>(
    server: &MockServer,
    matcher: M,
    response: ResponseTemplate,
) -> ResponseMock
where
    M: wiremock::Match + Send + Sync + 'static,
{
    let (mock, response_mock) = base_mock();
    mock.and(matcher)
        .respond_with(response)
        .up_to_n_times(1)
        .mount(server)
        .await;
    response_mock
}

/// Choose a response from the decoded request, including compressed requests.
pub async fn mount_response_handler(
    server: &MockServer,
    respond: impl Fn(ResponsesRequest) -> ResponseTemplate + Send + Sync + 'static,
) -> ResponseMock {
    let (mock, requests) = base_mock();
    mock.respond_with(move |request: &wiremock::Request| {
        respond(ResponsesRequest(request.clone()))
    })
    .mount(server)
    .await;
    requests
}

fn base_mock() -> (MockBuilder, ResponseMock) {
    let response_mock = ResponseMock::new();
    let mock = Mock::given(method("POST"))
        .and(path_regex(".*/responses$"))
        .and(response_mock.clone());
    (mock, response_mock)
}

fn models_mock() -> (MockBuilder, ModelsMock) {
    let models_mock = ModelsMock::new();
    let mock = Mock::given(method("GET"))
        .and(path_regex(".*/models$"))
        .and(models_mock.clone());
    (mock, models_mock)
}

pub async fn mount_sse_once_match<M>(server: &MockServer, matcher: M, body: String) -> ResponseMock
where
    M: wiremock::Match + Send + Sync + 'static,
{
    let (mock, response_mock) = base_mock();
    mock.and(matcher)
        .respond_with(sse_response(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
    response_mock
}

pub async fn mount_sse_once(server: &MockServer, body: String) -> ResponseMock {
    let (mock, response_mock) = base_mock();
    mock.respond_with(sse_response(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
    response_mock
}

/// Mount a one-shot SSE response whose recorder holds only the request this mock answered.
///
/// [`mount_sse_once_match`] attaches its recorder *before* the caller's matcher, and a recorder
/// records every request it is asked about, so that recorder also keeps the requests that merely
/// fell through to this mock on their way to a mock mounted later. Where a test asserts on the one
/// request this mock answered, put the matcher first and the recorder last, as here: wiremock stops
/// at the first mock that matches, so the recorder then sees only the request that was answered.
pub async fn mount_sse_once_answered<M>(
    server: &MockServer,
    matcher: M,
    body: String,
) -> ResponseMock
where
    M: wiremock::Match + Send + Sync + 'static,
{
    let response_mock = ResponseMock::new();
    Mock::given(method("POST"))
        .and(path_regex(".*/responses$"))
        .and(matcher)
        .and(response_mock.clone())
        .respond_with(sse_response(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
    response_mock
}

pub async fn mount_models_once(server: &MockServer, body: ModelsResponse) -> ModelsMock {
    let (mock, models_mock) = models_mock();
    mock.respond_with(
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            .set_body_json(body.clone()),
    )
    .up_to_n_times(1)
    .mount(server)
    .await;
    models_mock
}

pub async fn mount_models_once_with_delay(
    server: &MockServer,
    body: ModelsResponse,
    delay: Duration,
) -> ModelsMock {
    let (mock, models_mock) = models_mock();
    mock.respond_with(
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            .set_body_json(body.clone())
            .set_delay(delay),
    )
    .up_to_n_times(1)
    .mount(server)
    .await;
    models_mock
}

pub async fn mount_models_once_with_etag(
    server: &MockServer,
    body: ModelsResponse,
    etag: &str,
) -> ModelsMock {
    let (mock, models_mock) = models_mock();
    mock.respond_with(
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            // ModelsClient reads the ETag header, not a JSON field.
            .insert_header("ETag", etag)
            .set_body_json(body.clone()),
    )
    .up_to_n_times(1)
    .mount(server)
    .await;
    models_mock
}

pub async fn start_mock_server() -> MockServer {
    let server = MockServer::builder()
        .body_print_limit(BodyPrintLimit::Limited(80_000))
        .start()
        .await;

    // Provide a default `/models` response so tests remain hermetic when the client queries it.
    let _ = mount_models_once(&server, ModelsResponse { models: Vec::new() }).await;

    server
}

/// Start a server for tests that serve Responses over HTTP/SSE only.
/// A 404 on WebSocket upgrade triggers retries; 426 selects the HTTP fallback immediately.
pub async fn start_sse_server() -> MockServer {
    let server = start_mock_server().await;
    Mock::given(method("GET"))
        .and(path_regex(".*/responses$"))
        .and(header("upgrade", "websocket"))
        .respond_with(ResponseTemplate::new(426))
        .mount(&server)
        .await;
    server
}

/// Starts a lightweight WebSocket server for `/v1/responses` tests.
///
/// Each connection consumes a queue of request/event sequences. For each
/// request message, the server records the payload and streams the matching
/// events as WebSocket text frames before moving to the next request.
pub async fn start_websocket_server(connections: Vec<Vec<Vec<Value>>>) -> WebSocketTestServer {
    let connections = connections
        .into_iter()
        .map(|requests| WebSocketConnectionConfig {
            requests,
            response_headers: Vec::new(),
            accept_delay: None,
            close_after_requests: true,
        })
        .collect();
    start_websocket_server_with_headers(connections).await
}

pub async fn start_websocket_server_with_headers(
    connections: Vec<WebSocketConnectionConfig>,
) -> WebSocketTestServer {
    let start = std::time::Instant::now();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind websocket server");
    let addr = listener.local_addr().expect("websocket server address");
    let uri = format!("ws://{addr}");
    let connections_log = Arc::new(Mutex::new(Vec::new()));
    let handshakes_log = Arc::new(Mutex::new(Vec::new()));
    let request_log_updated = Arc::new(Notify::new());
    let response_gates = Arc::new(Mutex::new(HashMap::new()));
    let gates = Arc::clone(&response_gates);
    let (closed_tx, closed_connections) = watch::channel(0);
    let requests = Arc::clone(&connections_log);
    let handshakes = Arc::clone(&handshakes_log);
    let request_log = Arc::clone(&request_log_updated);
    let connections = Arc::new(Mutex::new(VecDeque::from(connections)));
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

    let task = tokio::spawn(async move {
        let mut handlers = tokio::task::JoinSet::new();
        loop {
            let accept_res = tokio::select! {
                _ = &mut shutdown_rx => return,
                accept_res = listener.accept() => accept_res,
            };
            let (stream, _) = match accept_res {
                Ok(value) => value,
                Err(_) => return,
            };
            // Ordinary HTTP probes can share this listener with websocket tests. Only a
            // successful websocket handshake should consume a scripted connection.
            let connection = {
                let pending = connections.lock().unwrap();
                pending.front().cloned()
            };

            let Some(connection) = connection else {
                continue;
            };

            if let Some(delay) = connection.accept_delay {
                tokio::time::sleep(delay).await;
            }

            let response_headers = connection.response_headers.clone();
            let handshake_log = Arc::clone(&handshakes);
            let callback = move |req: &Request, mut response: Response| {
                let headers = req
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .to_str()
                            .ok()
                            .map(|value| (name.as_str().to_string(), value.to_string()))
                    })
                    .collect();
                handshake_log.lock().unwrap().push(WebSocketHandshake {
                    uri: req.uri().to_string(),
                    headers,
                });

                let headers_mut = response.headers_mut();
                for (name, value) in &response_headers {
                    if let (Ok(name), Ok(value)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(value),
                    ) {
                        headers_mut.insert(name, value);
                    }
                }

                Ok(response)
            };

            let mut ws_stream = match accept_hdr_async_with_config(
                stream,
                callback,
                Some(websocket_accept_config()),
            )
            .await
            {
                Ok(ws) => ws,
                Err(_) => continue,
            };
            connections.lock().unwrap().pop_front();

            let connection_index = {
                let mut log = requests.lock().unwrap();
                log.push(Vec::new());
                log.len() - 1
            };
            let requests = Arc::clone(&requests);
            let request_log = Arc::clone(&request_log);
            let gates = Arc::clone(&gates);
            let closed_tx = closed_tx.clone();
            handlers.spawn(async move {
                let close_after_requests = connection.close_after_requests;
                let mut response_complete = false;
                let mut batches = connection.requests.into_iter().peekable();
                while let Some(request_events) = batches.peek() {
                    let message = ws_stream.next().await;
                    let Some(Ok(message)) = message else {
                        break;
                    };
                    if let Some(body) = parse_ws_request_body(message) {
                        let late_interrupt = response_complete && body["type"] == "response.interrupt";
                        let mut log = requests.lock().unwrap();
                        if let Some(connection_log) = log.get_mut(connection_index) {
                            connection_log.push(WebSocketRequest { body });
                            let request_index = connection_log.len() - 1;
                            let request = &connection_log[request_index];
                            let request_body = request.body_json();
                            eprintln!(
                                "[ws test server +{}ms] connection={} received request={} type={:?} role={:?} text={:?} data={:?}",
                                start.elapsed().as_millis(),
                                connection_index,
                                request_index,
                                request_body.get("type").and_then(Value::as_str),
                                request_body
                                    .get("item")
                                    .and_then(|item| item.get("role"))
                                    .and_then(Value::as_str),
                                request_body
                                    .get("item")
                                    .and_then(|item| item.get("content"))
                                    .and_then(Value::as_array)
                                    .and_then(|content| content.first())
                                    .and_then(|content| content.get("text"))
                                    .and_then(Value::as_str),
                                request_body
                                    .get("item")
                                    .and_then(|item| item.get("content"))
                                    .and_then(Value::as_array)
                                    .and_then(|content| content.first())
                                    .and_then(|content| content.get("data"))
                                    .and_then(Value::as_str),
                            );
                        }
                        request_log.notify_waiters();
                        // A late interrupt cannot consume the next response's script.
                        if late_interrupt {
                            continue;
                        }
                    }

                    eprintln!(
                        "[ws test server +{}ms] connection={} sending batch_size={} event_types={:?} audio_data={:?}",
                        start.elapsed().as_millis(),
                        connection_index,
                        request_events.len(),
                        request_events
                            .iter()
                            .map(|event| event.get("type").and_then(Value::as_str))
                            .collect::<Vec<_>>(),
                        request_events
                            .iter()
                            .find_map(|event| event.get("delta").and_then(Value::as_str)),
                    );
                    for event in request_events {
                        let Ok(payload) = serde_json::to_string(event) else {
                            continue;
                        };
                        let gate = gates.lock().unwrap().remove(&payload);
                        if let Some(gate) = gate {
                            let _ = gate.await;
                        }
                        if ws_stream.send(Message::Text(payload.into())).await.is_err() {
                            break;
                        }
                        response_complete = matches!(
                            event["type"].as_str(),
                            Some("response.completed" | "response.incomplete" | "response.failed")
                        );
                    }
                    batches.next();
                }

                if close_after_requests {
                    let _ = ws_stream.close(None).await;
                    closed_tx.send_modify(|count| *count += 1);
                } else {
                    std::future::pending::<()>().await;
                }
            });

            if connections.lock().unwrap().is_empty() {
                tokio::select! {
                    _ = &mut shutdown_rx => {},
                    _ = handlers.join_all() => {},
                }
                return;
            }
        }
    });

    WebSocketTestServer {
        uri,
        response_gates,
        connections: connections_log,
        handshakes: handshakes_log,
        request_log_updated,
        closed_connections,
        shutdown: shutdown_tx,
        task,
    }
}

fn parse_ws_request_body(message: Message) -> Option<Value> {
    match message {
        Message::Text(text) => serde_json::from_str(&text).ok(),
        Message::Binary(bytes) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

fn websocket_accept_config() -> WebSocketConfig {
    let mut extensions = ExtensionsConfig::default();
    extensions.permessage_deflate = Some(DeflateConfig::default());

    let mut config = WebSocketConfig::default();
    config.extensions = extensions;
    config
}

#[derive(Clone)]
pub struct FunctionCallResponseMocks {
    pub function_call: ResponseMock,
    pub completion: ResponseMock,
}

pub async fn mount_function_call_agent_response(
    server: &MockServer,
    call_id: &str,
    arguments: &str,
    tool_name: &str,
) -> FunctionCallResponseMocks {
    let first_response = sse(vec![
        ev_response_created("resp-1"),
        ev_function_call(call_id, tool_name, arguments),
        ev_completed("resp-1"),
    ]);
    let function_call = mount_sse_once(server, first_response).await;

    let second_response = sse(vec![
        ev_assistant_message("msg-1", "done"),
        ev_completed("resp-2"),
    ]);
    let completion = mount_sse_once(server, second_response).await;

    FunctionCallResponseMocks {
        function_call,
        completion,
    }
}

/// Mounts a sequence of SSE response bodies and serves them in order for each
/// POST to `/v1/responses`. Panics if more requests are received than bodies
/// provided. Also asserts the exact number of expected calls.
pub async fn mount_sse_sequence(server: &MockServer, bodies: Vec<String>) -> ResponseMock {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    struct SeqResponder {
        num_calls: AtomicUsize,
        responses: Vec<String>,
    }

    impl Respond for SeqResponder {
        fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
            let call_num = self.num_calls.fetch_add(1, Ordering::SeqCst);
            let missing_response_message = format!("no response for {call_num}");
            let body = self
                .responses
                .get(call_num)
                .expect(&missing_response_message);
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body.clone())
        }
    }

    let num_calls = bodies.len();
    let responder = SeqResponder {
        num_calls: AtomicUsize::new(0),
        responses: bodies,
    };

    let (mock, response_mock) = base_mock();
    mock.respond_with(responder)
        .up_to_n_times(num_calls as u64)
        .expect(num_calls as u64)
        .mount(server)
        .await;

    response_mock
}

/// Mounts a sequence of responses for each POST to `/v1/responses`.
/// Panics if more requests are received than responses provided.
pub async fn mount_response_sequence(
    server: &MockServer,
    responses: Vec<ResponseTemplate>,
) -> ResponseMock {
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    struct SeqResponder {
        num_calls: AtomicUsize,
        responses: Vec<ResponseTemplate>,
    }

    impl Respond for SeqResponder {
        fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
            let call_num = self.num_calls.fetch_add(1, Ordering::SeqCst);
            self.responses
                .get(call_num)
                .expect("missing response for call")
                .clone()
        }
    }

    let num_calls = responses.len();
    let responder = SeqResponder {
        num_calls: AtomicUsize::new(0),
        responses,
    };

    let (mock, response_mock) = base_mock();
    mock.respond_with(responder)
        .up_to_n_times(num_calls as u64)
        .expect(num_calls as u64)
        .mount(server)
        .await;
    response_mock
}

/// Validate invariants on the request body sent to `/v1/responses`.
///
/// - A `function_call_output` with missing/empty `call_id` must have a nonempty `name`.
/// - No `custom_tool_call_output` with missing/empty `call_id`.
/// - `tool_search_output` must have a `call_id` unless it is a server-executed legacy item.
/// - Every `function_call_output` with a `call_id` must match a prior `function_call`
///   or `local_shell_call` with the same `call_id` in the same `input`.
/// - Every `custom_tool_call_output` must match a prior `custom_tool_call`.
/// - Every `tool_search_output` must match a prior `tool_search_call`.
/// - Additionally, enforce symmetry: every `function_call`/`custom_tool_call`/
///   `tool_search_call` in the `input` must have a matching output entry.
fn validate_request_body_invariants(request: &wiremock::Request) {
    // Skip GET requests (e.g., /models)
    if request.method != "POST" || !request.url.path().ends_with("/responses") {
        return;
    }
    let body_bytes = decode_body_bytes(
        &request.body,
        request
            .headers
            .get("content-encoding")
            .and_then(|value| value.to_str().ok()),
    );
    let Ok(body): Result<Value, _> = serde_json::from_slice(&body_bytes) else {
        return;
    };
    let items = body
        .get("input")
        .and_then(Value::as_array)
        .expect("input array not found in request");

    use std::collections::HashSet;

    fn get_call_id(item: &Value) -> Option<&str> {
        item.get("call_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
    }

    fn gather_ids(items: &[Value], kind: &str) -> HashSet<String> {
        items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some(kind))
            .filter_map(get_call_id)
            .map(str::to_string)
            .collect()
    }

    fn gather_output_ids(items: &[Value], kind: &str, missing_msg: &str) -> HashSet<String> {
        items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some(kind))
            .filter_map(|item| {
                if let Some(id) = get_call_id(item) {
                    return Some(id.to_string());
                }
                if kind == "function_call_output"
                    && item
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.is_empty())
                {
                    return None;
                }
                panic!("{missing_msg}");
            })
            .collect()
    }

    fn gather_tool_search_output_ids(items: &[Value]) -> HashSet<String> {
        items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("tool_search_output"))
            .filter_map(|item| {
                if let Some(id) = get_call_id(item) {
                    return Some(id.to_string());
                }
                if item.get("execution").and_then(Value::as_str) == Some("server") {
                    return None;
                }
                panic!("orphan tool_search_output with empty call_id should be dropped");
            })
            .collect()
    }

    let function_calls = gather_ids(items, "function_call");
    let tool_search_calls = gather_ids(items, "tool_search_call");
    let custom_tool_calls = gather_ids(items, "custom_tool_call");
    let local_shell_calls = gather_ids(items, "local_shell_call");
    let function_call_outputs = gather_output_ids(
        items,
        "function_call_output",
        "orphan function_call_output with empty call_id should be dropped",
    );
    let tool_search_outputs = gather_tool_search_output_ids(items);
    let custom_tool_call_outputs = gather_output_ids(
        items,
        "custom_tool_call_output",
        "orphan custom_tool_call_output with empty call_id should be dropped",
    );

    for cid in &function_call_outputs {
        assert!(
            function_calls.contains(cid) || local_shell_calls.contains(cid),
            "function_call_output without matching call in input: {cid}",
        );
    }
    for cid in &custom_tool_call_outputs {
        assert!(
            custom_tool_calls.contains(cid),
            "custom_tool_call_output without matching call in input: {cid}",
        );
    }
    for cid in &tool_search_outputs {
        assert!(
            tool_search_calls.contains(cid),
            "tool_search_output without matching call in input: {cid}",
        );
    }

    for cid in &function_calls {
        assert!(
            function_call_outputs.contains(cid),
            "Function call output is missing for call id: {cid}",
        );
    }
    for cid in &custom_tool_calls {
        assert!(
            custom_tool_call_outputs.contains(cid),
            "Custom tool call output is missing for call id: {cid}",
        );
    }
    for cid in &tool_search_calls {
        assert!(
            tool_search_outputs.contains(cid),
            "Tool search output is missing for call id: {cid}",
        );
    }
}
