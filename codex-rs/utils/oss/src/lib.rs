//! Local patch: discovery of local OpenAI-compatible inference endpoints (e.g. vLLM).
//!
//! At startup the endpoints named in `local_endpoints` are probed in parallel with
//! `GET <base_url>/models`, each with its own token. The response tells us whether the
//! server is up and which model it currently serves (vLLM also reports `max_model_len`),
//! so the user never has to configure a model name. Used by the TUI picker and by
//! `codex exec`.
//!
//! Only the listed ids are ever contacted (task 16): a `[model_providers.<id>]` block left
//! over from using someone else's service is not dialed with its token because it happens to
//! have a `base_url`. With no list there is nothing to probe, and the caller stops with
//! [`codex_model_provider_info::missing_local_endpoints_message`].

use std::collections::HashMap;
use std::time::Duration;

use codex_http_client::HttpClient;
use codex_http_client::HttpClientBuilder;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::built_in_model_providers;
use codex_model_provider_info::endpoint_ids;
use serde::Deserialize;

/// How long a single endpoint may take to answer `GET /models`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// An endpoint to probe: a model provider id plus the details needed to reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEndpointTarget {
    pub provider_id: String,
    pub name: String,
    pub base_url: String,
    /// Bearer token for the probe, taken from the provider's `env_key` if it is set.
    pub bearer_token: Option<String>,
}

/// One model served by an endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServedModel {
    pub id: String,
    /// Context length reported by the server (vLLM: `max_model_len`).
    pub context_window: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointStatus {
    Up(Vec<ServedModel>),
    Down(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointProbe {
    pub target: LocalEndpointTarget,
    pub status: EndpointStatus,
}

/// The choice made at startup: which provider and which of its served models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalModelSelection {
    pub provider_id: String,
    pub model: String,
    pub context_window: Option<i64>,
}

/// Endpoints to probe, in display order.
///
/// `configured_ids` comes from `local_endpoints` in config.toml (or the single id of
/// `oss_provider` / `--local-provider`). When it is absent nothing is returned: a probe sends
/// that provider's own bearer token, so an unlisted block is never contacted — see
/// [`unlisted_endpoint_ids`] for what the caller should report instead. Ids that resolve to
/// nothing, or to a provider without a `base_url`, are returned in the second value so the
/// caller can warn.
pub fn local_endpoint_targets(
    configured_ids: Option<&[String]>,
    configured_providers: &HashMap<String, ModelProviderInfo>,
) -> (Vec<LocalEndpointTarget>, Vec<String>) {
    let mut providers = built_in_model_providers();
    providers.extend(configured_providers.clone());
    let ids = match configured_ids {
        Some(configured_ids) => configured_ids.to_vec(),
        None => return (Vec::new(), Vec::new()),
    };
    let mut targets = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        let provider = providers.get(&id).cloned();
        match provider.and_then(|provider| {
            let base_url = provider.base_url.clone()?;
            let bearer_token = provider
                .env_key
                .as_deref()
                .and_then(|key| std::env::var(key).ok())
                .filter(|value| !value.trim().is_empty());
            Some((provider.name, base_url, bearer_token))
        }) {
            Some((name, base_url, bearer_token)) => targets.push(LocalEndpointTarget {
                provider_id: id,
                name,
                base_url,
                bearer_token,
            }),
            None => unknown.push(id),
        }
    }
    (targets, unknown)
}

/// Configured providers that have a `base_url` but are not in `local_endpoints`, sorted by id.
/// A caller that got no targets from [`local_endpoint_targets`] uses this to tell "nothing is
/// listed" apart from "no provider is configured at all".
pub fn unlisted_endpoint_ids(
    configured_ids: Option<&[String]>,
    configured_providers: &HashMap<String, ModelProviderInfo>,
) -> Vec<String> {
    let mut providers = built_in_model_providers();
    providers.extend(configured_providers.clone());
    let listed = configured_ids.unwrap_or_default();
    endpoint_ids(&providers, None)
        .into_iter()
        .filter(|id| !listed.contains(id))
        .collect()
}

/// Probe all endpoints concurrently. The result keeps the order of `targets`.
pub async fn probe_local_endpoints(targets: &[LocalEndpointTarget]) -> Vec<EndpointProbe> {
    // Direct connections (no proxy discovery): these are the user's own servers.
    // Keep the custom-CA fallback so a broken inherited CA bundle does not hide them.
    // A redirect is never followed: the probe carries the provider's bearer token, and a
    // `302` to another host would take it there (task 16).
    #[allow(deprecated)]
    let client = HttpClientBuilder::new()
        .without_redirects()
        .build_direct_with_custom_ca_fallback();
    futures::future::join_all(targets.iter().map(|target| probe_one(&client, target))).await
}

/// Pick the first served model of the first endpoint that is up (non-interactive use).
pub fn first_available(probes: &[EndpointProbe]) -> Option<LocalModelSelection> {
    probes.iter().find_map(|probe| match &probe.status {
        EndpointStatus::Up(models) => models.first().map(|model| LocalModelSelection {
            provider_id: probe.target.provider_id.clone(),
            model: model.id.clone(),
            context_window: model.context_window,
        }),
        EndpointStatus::Down(_) => None,
    })
}

/// Human-readable summary of every probe, for error messages.
pub fn describe_probes(probes: &[EndpointProbe]) -> String {
    probes
        .iter()
        .map(|probe| match &probe.status {
            EndpointStatus::Up(models) if models.is_empty() => format!(
                "  {} ({}): up, but serves no models",
                probe.target.provider_id, probe.target.base_url
            ),
            EndpointStatus::Up(models) => format!(
                "  {} ({}): up, serving {}",
                probe.target.provider_id,
                probe.target.base_url,
                models
                    .iter()
                    .map(|model| model.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            EndpointStatus::Down(reason) => format!(
                "  {} ({}): down ({reason})",
                probe.target.provider_id, probe.target.base_url
            ),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Deserialize)]
struct ModelsResponse {
    data: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    id: String,
    #[serde(default)]
    max_model_len: Option<i64>,
}

async fn probe_one(client: &HttpClient, target: &LocalEndpointTarget) -> EndpointProbe {
    let status = match fetch_models(client, target).await {
        Ok(models) => EndpointStatus::Up(models),
        Err(reason) => EndpointStatus::Down(reason),
    };
    EndpointProbe {
        target: target.clone(),
        status,
    }
}

async fn fetch_models(
    client: &HttpClient,
    target: &LocalEndpointTarget,
) -> Result<Vec<ServedModel>, String> {
    let url = format!("{}/models", target.base_url.trim_end_matches('/'));
    let mut request = client.get(&url).timeout(PROBE_TIMEOUT);
    if let Some(token) = &target.bearer_token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|err| short_error(&err.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let body: ModelsResponse = response.json().await.map_err(|err| {
        format!(
            "unexpected /models response: {}",
            short_error(&err.to_string())
        )
    })?;
    Ok(body
        .data
        .into_iter()
        .map(|entry| ServedModel {
            id: entry.id,
            context_window: entry.max_model_len.filter(|len| *len > 0),
        })
        .collect())
}

/// Keep probe errors to one short line for the picker.
fn short_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return "timed out".to_string();
    }
    if lower.contains("connection refused") {
        return "connection refused".to_string();
    }
    if lower.contains("dns") || lower.contains("failed to lookup") {
        return "host not found".to_string();
    }
    let first = message.lines().next().unwrap_or(message);
    if first.chars().count() > 80 {
        format!("{}…", first.chars().take(80).collect::<String>())
    } else {
        first.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn configured_ids_resolve_against_config_providers() {
        // Uses ids defined in the test itself, so a config.toml on the machine
        // running the tests does not matter.
        let providers = HashMap::from([(
            "boa-test-box".to_string(),
            codex_model_provider_info::create_oss_provider_with_base_url(
                "http://10.0.0.5:8000/v1",
                codex_model_provider_info::WireApi::Responses,
            ),
        )]);
        let ids = vec![
            "boa-test-box".to_string(),
            "boa-test-missing".to_string(),
        ];
        let (targets, unknown) = local_endpoint_targets(Some(&ids), &providers);
        assert_eq!(
            targets
                .iter()
                .map(|target| (target.provider_id.as_str(), target.base_url.as_str()))
                .collect::<Vec<_>>(),
            vec![("boa-test-box", "http://10.0.0.5:8000/v1")]
        );
        assert_eq!(unknown, vec!["boa-test-missing".to_string()]);
    }

    #[test]
    fn first_available_skips_down_endpoints() {
        let target = |id: &str| LocalEndpointTarget {
            provider_id: id.to_string(),
            name: id.to_string(),
            base_url: format!("http://{id}/v1"),
            bearer_token: None,
        };
        let probes = vec![
            EndpointProbe {
                target: target("a"),
                status: EndpointStatus::Down("connection refused".to_string()),
            },
            EndpointProbe {
                target: target("b"),
                status: EndpointStatus::Up(vec![ServedModel {
                    id: "qwen".to_string(),
                    context_window: Some(262144),
                }]),
            },
        ];
        assert_eq!(
            first_available(&probes),
            Some(LocalModelSelection {
                provider_id: "b".to_string(),
                model: "qwen".to_string(),
                context_window: Some(262144),
            })
        );
    }

    /// The probe sends the provider's own bearer token, so a block that merely exists is not
    /// contacted: only `local_endpoints` says which addresses may be dialed at startup.
    #[test]
    fn nothing_is_probed_until_an_endpoint_is_listed() {
        let provider = |base_url: &str| {
            codex_model_provider_info::create_oss_provider_with_base_url(
                base_url,
                codex_model_provider_info::WireApi::Responses,
            )
        };
        let providers = HashMap::from([
            (
                "leftover".to_string(),
                provider("https://someone-else.example/openai/v1"),
            ),
            ("spark".to_string(), provider("http://192.168.1.143:8000/v1")),
            ("no-address".to_string(), provider("http://127.0.0.1:1/v1")),
        ]);

        let (targets, unknown) = local_endpoint_targets(None, &providers);
        assert!(targets.is_empty(), "an unlisted block must not be probed");
        assert!(unknown.is_empty());
        let mut unlisted = unlisted_endpoint_ids(None, &providers);
        unlisted.sort();
        assert_eq!(
            unlisted,
            vec!["leftover".to_string(), "no-address".to_string(), "spark".to_string()]
        );

        // Listing one probes that one alone; a listed id without a `base_url` is reported
        // rather than silently dropped.
        let listed = vec!["spark".to_string(), "missing".to_string()];
        let (targets, unknown) = local_endpoint_targets(Some(&listed), &providers);
        assert_eq!(
            targets
                .iter()
                .map(|target| target.provider_id.as_str())
                .collect::<Vec<_>>(),
            vec!["spark"]
        );
        assert_eq!(unknown, vec!["missing".to_string()]);
        assert_eq!(
            unlisted_endpoint_ids(Some(&listed), &providers),
            vec!["leftover".to_string(), "no-address".to_string()]
        );
    }

    #[tokio::test]
    async fn probe_reads_vllm_models_response() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/v1/models"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "object": "list",
                    "data": [{"id": "qwen", "object": "model", "max_model_len": 262144}]
                })),
            )
            .mount(&server)
            .await;
        let target = LocalEndpointTarget {
            provider_id: "test".to_string(),
            name: "test".to_string(),
            base_url: format!("{}/v1", server.uri()),
            bearer_token: None,
        };
        let probes = probe_local_endpoints(&[target]).await;
        assert_eq!(
            probes[0].status,
            EndpointStatus::Up(vec![ServedModel {
                id: "qwen".to_string(),
                context_window: Some(262144),
            }])
        );
    }
}
