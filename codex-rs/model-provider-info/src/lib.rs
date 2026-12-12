//! Registry of model providers supported by Codex.
//!
//! Providers can be defined in two places:
//!   1. Built-in defaults compiled into the binary so Codex works out-of-the-box.
//!   2. User-defined entries inside `~/.codex/config.toml` under the `model_providers`
//!      key. These override or extend the defaults at runtime.
//!
//! API provider construction applies the process-wide managed residency policy also
//! used by default HTTP headers.

use codex_client::OPENAI_ORGANIZATION_HEADER;
use codex_client::OPENAI_PROJECT_HEADER;
use codex_client::Provider as ApiProvider;
use codex_client::RetryConfig as ApiRetryConfig;
use codex_protocol::auth::AuthMode;
use codex_protocol::config_types::ModelProviderAuthInfo;
use codex_protocol::error::CodexErr;
use codex_protocol::error::EnvVarError;
use codex_protocol::error::Result as CodexResult;
use codex_utils_redacted_string::RedactedString;
use http::HeaderMap;
use http::header::HeaderName;
use http::header::HeaderValue;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU64;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::sync::PoisonError;
use std::sync::RwLock;
use std::time::Duration;
use url::Url;

mod capabilities;
mod gateway_oauth;
mod oauth_session;
pub use capabilities::ModelProviderCapabilities;
pub use capabilities::RemoteCompactionSupport;
pub use gateway_oauth::GatewayOAuthConfig;
pub use gateway_oauth::GatewayOAuthDelivery;
pub use gateway_oauth::GatewayOAuthSettings;
pub use oauth_session::OAuthCredentialsStore;
pub use oauth_session::OAuthSessionConfig;

pub const RESIDENCY_HEADER_NAME: &str = "x-openai-internal-codex-residency";

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ResidencyRequirement {
    Us,
}

static REQUIREMENTS_RESIDENCY: RwLock<Option<ResidencyRequirement>> = RwLock::new(None);

/// Sets the process-wide residency requirement loaded from managed configuration.
pub fn set_managed_residency_requirement(enforce_residency: Option<ResidencyRequirement>) {
    // Recover the stored policy if the lock is poisoned rather than silently disabling it.
    *REQUIREMENTS_RESIDENCY
        .write()
        .unwrap_or_else(PoisonError::into_inner) = enforce_residency;
}

/// Returns the current process-wide managed residency requirement.
pub fn read_managed_residency_requirement() -> Option<ResidencyRequirement> {
    *REQUIREMENTS_RESIDENCY
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_STREAM_MAX_RETRIES: u64 = 5;
const DEFAULT_REQUEST_MAX_RETRIES: u64 = 4;
const DEFAULT_CREDENTIAL_EXPORT_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_WEBSOCKET_CONNECT_TIMEOUT_MS: u64 = 15_000;
/// Hard cap for user-configured `stream_max_retries`.
const MAX_STREAM_MAX_RETRIES: u64 = 100;
/// Hard cap for user-configured `request_max_retries`.
const MAX_REQUEST_MAX_RETRIES: u64 = 100;

pub const OPENAI_PROVIDER_NAME: &str = "OpenAI";
const OPENAI_ACTOR_AUTHORIZATION_HEADER: &str = "x-openai-actor-authorization";
pub const OPENAI_PROVIDER_ID: &str = "openai";
pub const CHATGPT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const AMAZON_BEDROCK_PROVIDER_NAME: &str = "Amazon Bedrock";
pub const AMAZON_BEDROCK_PROVIDER_ID: &str = "amazon-bedrock";
pub const AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME: &str = "Amazon Bedrock Runtime";
pub const AMAZON_BEDROCK_RUNTIME_PROVIDER_ID: &str = "amazon-bedrock-runtime";
pub const GCP_PROVIDER_NAME: &str = "Google Cloud Vertex AI";
pub const GCP_PROVIDER_ID: &str = "gcp";
const CHAT_WIRE_API_REMOVED_ERROR: &str = "`wire_api = \"chat\"` is no longer supported.\nHow to fix: set `wire_api = \"responses\"` in your provider config.\nMore info: https://github.com/openai/codex/discussions/7782";
pub const LEGACY_OLLAMA_CHAT_PROVIDER_ID: &str = "ollama-chat";
pub const OLLAMA_CHAT_PROVIDER_REMOVED_ERROR: &str = "`ollama-chat` is no longer supported.\nHow to fix: replace `ollama-chat` with `ollama` in `model_provider`, `oss_provider`, or `--local-provider`.\nMore info: https://github.com/openai/codex/discussions/7782";

/// Wire protocol that the provider speaks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WireApi {
    /// The Responses API exposed by OpenAI at `/v1/responses`.
    #[default]
    Responses,
}

impl fmt::Display for WireApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::Responses => "responses",
        };
        f.write_str(value)
    }
}

impl<'de> Deserialize<'de> for WireApi {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "responses" => Ok(Self::Responses),
            "chat" => Err(serde::de::Error::custom(CHAT_WIRE_API_REMOVED_ERROR)),
            _ => Err(serde::de::Error::unknown_variant(&value, &["responses"])),
        }
    }
}

/// Serializable representation of a provider definition.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ModelProviderInfo {
    /// Friendly display name.
    #[serde(default)]
    pub name: String,
    /// Base URL for the provider's OpenAI-compatible API.
    pub base_url: Option<String>,
    /// Optional full URL for a Codex-native model catalog. When unset, OpenAI discovery
    /// uses the Codex backend unless `base_url` overrides the inference endpoint.
    /// The endpoint must serve the Codex catalog format, not the public `/v1/models` API.
    ///
    /// Local patch (M1.10 item 6): read from a provider you declare under
    /// `[model_providers.<id>]`. It also used to be accepted as an override of the
    /// built-in OpenAI provider; that entry is deleted, so the override is gone with it.
    /// With `gateway_oauth` configured the URL must share the gateway's origin.
    ///
    /// Catalog requests use the provider's credentials, including an API key or ChatGPT
    /// access token. Only configure an endpoint you trust with those credentials.
    /// Setting this URL does not grant catalog access or guarantee that the endpoint
    /// accepts a regional API key. Existing discovery gates and entitlement checks apply.
    pub model_catalog_url: Option<RedactedString>,
    /// Environment variable that stores the user's API key for this provider.
    pub env_key: Option<String>,

    /// Optional instructions to help the user get a valid value for the
    /// variable and set it.
    pub env_key_instructions: Option<String>,
    /// Value to use with `Authorization: Bearer <token>` header. Use of this
    /// config is discouraged in favor of `env_key` for security reasons, but
    /// this may be necessary when using this programmatically.
    pub experimental_bearer_token: Option<RedactedString>,
    /// Command-backed bearer-token configuration for this provider.
    pub auth: Option<ModelProviderAuthInfo>,
    /// Gateway access token from OAuth or a credential export command.
    pub gateway_oauth: Option<GatewayOAuthConfig>,
    /// Google Cloud project ID.
    ///
    /// Local patch (job V): the Vertex AI provider stack is deleted, so nothing reads this
    /// field any more. It stays accepted so an existing config keeps loading.
    pub project_id: Option<String>,
    /// Google Cloud location. Same status as `project_id`: accepted, never read.
    pub location: Option<String>,
    /// Absolute path to a Google ADC credential file. Same status as `project_id`:
    /// accepted, never read, and no longer validated as an absolute path.
    pub credential_file: Option<PathBuf>,
    /// Which wire protocol this provider expects.
    #[serde(default)]
    pub wire_api: WireApi,
    /// Optional API capability overrides for a custom Responses-compatible provider.
    /// Unspecified capabilities retain their existing provider defaults.
    pub capabilities: Option<ModelProviderCapabilities>,
    /// Optional query parameters to append to the base URL.
    pub query_params: Option<HashMap<String, RedactedString>>,
    /// Additional HTTP headers to include in requests to this provider where
    /// the (key, value) pairs are the header name and value.
    pub http_headers: Option<HashMap<String, RedactedString>>,
    /// Optional HTTP headers to include in requests to this provider where the
    /// (key, value) pairs are the header name and _environment variable_ whose
    /// value should be used. If the environment variable is not set, or the
    /// value is empty, the header will not be included in the request.
    pub env_http_headers: Option<HashMap<String, String>>,
    /// Maximum number of times to retry a failed HTTP request to this provider.
    pub request_max_retries: Option<u64>,
    /// Number of times to retry reconnecting a dropped streaming response before failing.
    pub stream_max_retries: Option<u64>,
    /// Idle timeout (in milliseconds) to wait for activity on a streaming response before treating
    /// the connection as lost.
    pub stream_idle_timeout_ms: Option<u64>,
    /// Maximum time (in milliseconds) to wait for a websocket connection attempt before treating
    /// it as failed.
    pub websocket_connect_timeout_ms: Option<u64>,
    /// Does this provider require an OpenAI API key or ChatGPT login token? If true,
    /// the user is presented with a login screen on first run, and credentials are
    /// stored using the backend selected by `cli_auth_credentials_store`.
    /// If false (the default), the login screen is skipped, and the API key
    /// (if needed) comes from the environment variable specified by `env_key`.
    #[serde(default)]
    pub requires_openai_auth: bool,
    /// Whether this provider supports the Responses API WebSocket transport.
    #[serde(default)]
    pub supports_websockets: bool,
    /// Whether this provider supports the standalone web-search endpoint.
    #[serde(default)]
    pub supports_standalone_web_search: bool,
    /// boa-codex (task 16): accept plain `http://` to a local-network *name* — a single label
    /// such as `spark`, or a name ending in `.local`, `.lan`, `.internal` or `.home.arpa` —
    /// for an endpoint that carries a credential. Such a name is whatever the network you are
    /// standing on says it is, so setting this is a statement that whoever answers for it is
    /// your server. Loopback and private addresses do not need it, and a routable address
    /// (a public IP or a dotted public name) is never accepted, with or without it.
    #[serde(default)]
    pub allow_plain_http: bool,
    /// boa-codex (task 16): how this provider's requests use a proxy named in `HTTPS_PROXY` /
    /// `ALL_PROXY`. Unset (the default) connects directly to an endpoint on this machine or on
    /// a private address and follows the environment proxy everywhere else; `true` always
    /// follows the environment proxy; `false` never uses one.
    pub proxy: Option<bool>,
    /// Runtime-only opt-in for internal metadata, independent of the destination check.
    /// This cannot be loaded from or written to serialized provider configuration.
    #[serde(skip)]
    #[schemars(skip)]
    pub include_internal_metadata: bool,
}

/// Command used to export credentials for a model provider.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct CredentialExportConfig {
    /// Executable to invoke directly, without a shell.
    pub command: String,
    /// Arguments passed to the credential export command.
    #[serde(default)]
    pub args: Vec<RedactedString>,
    /// Maximum time to wait for the credential export command to complete.
    #[serde(default = "default_credential_export_timeout_ms")]
    pub timeout_ms: NonZeroU64,
}

impl CredentialExportConfig {
    pub fn validate(&self, field: &str) -> Result<(), String> {
        if self.command.trim().is_empty() {
            return Err(format!("provider {field}.command must not be empty"));
        }
        let path = Path::new(&self.command);
        let mut components = path.components();
        let bare = matches!((components.next(), components.next()),
            (Some(Component::Normal(name)), None) if name == path.as_os_str());
        if !path.is_absolute() && !bare {
            return Err(format!(
                "provider {field}.command must be an absolute path or a bare executable name"
            ));
        }
        Ok(())
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.get())
    }
}

fn default_credential_export_timeout_ms() -> NonZeroU64 {
    match NonZeroU64::new(DEFAULT_CREDENTIAL_EXPORT_TIMEOUT_MS) {
        Some(timeout_ms) => timeout_ms,
        None => panic!("credential export timeout must be non-zero"),
    }
}

/// boa-codex: true when `base_url` is plain `http://` to a host that is not this machine or a
/// private address, so a credential would cross the network unencrypted.
///
/// Allowed without TLS: loopback, private, link-local and unspecified addresses, plus
/// `localhost`. The URL is parsed with the `url` crate the HTTP client uses, so
/// `http://134744072` is `8.8.8.8`, and `http://evil.com@localhost` is the userinfo of
/// `evil.com` rather than the host `localhost`. Plain-`http` that does not parse, has no host,
/// or hides userinfo counts as exposed: this decides whether to refuse a configuration, so
/// nothing that cannot be shown to be local gets a free pass.
///
/// Single-label names (`spark`) and the `.local` / `.lan` / `.internal` / `.home.arpa` suffixes
/// are refused here: on a foreign network they are whoever answers for them. A provider that
/// means to use one opts in with `allow_plain_http` — see
/// [`ModelProviderInfo::exposes_credentials_in_clear`].
pub fn sends_credentials_in_clear(base_url: &str) -> bool {
    match plain_http_host(base_url) {
        None => false,
        Some(host) => host.is_empty() || !codex_http_client::host_is_local_or_private(&host),
    }
}

/// Host of a plain-`http` URL: `None` when the URL is not plain http, and `Some(String::new())`
/// when it cannot be parsed, has no host, or hides a secret in userinfo.
fn plain_http_host(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    let Ok(url) = Url::parse(trimmed) else {
        return starts_with_plain_http(trimmed).then(String::new);
    };
    if !url.scheme().eq_ignore_ascii_case("http") {
        return None;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Some(String::new());
    }
    Some(
        url.host_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase(),
    )
}

/// Scheme test by text, for an address the URL parser refused, so an unparsable `http://…`
/// still counts as clear text while an unparsable `https://…` does not.
fn starts_with_plain_http(base_url: &str) -> bool {
    base_url
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
}

/// A name that can only mean a host on the network you are standing on: a single label
/// (`spark`) or one of the local-network suffixes. Only `allow_plain_http = true` accepts one,
/// and never instead of a routable address.
fn local_network_name(host: &str) -> bool {
    !host.is_empty()
        && host.parse::<std::net::IpAddr>().is_err()
        && (host.split('.').count() == 1
            || [".local", ".lan", ".internal", ".home.arpa"]
                .iter()
                .any(|suffix| host.ends_with(suffix)))
}

impl ModelProviderInfo {
    pub fn validate(&self) -> std::result::Result<(), String> {
        if let Some(gateway) = &self.gateway_oauth {
            gateway.validate(self)?;
        }
        if let Some(base_url) = &self.base_url
            && self.exposes_credentials_in_clear()
        {
            return Err(format!(
                "provider `{}` would send its credential over plain http to `{base_url}`; \
                 use https, or an address on this machine or the local network \
                 (`allow_plain_http = true` accepts a local network name)",
                self.name
            ));
        }
        let Some(auth) = self.auth.as_ref() else {
            return Ok(());
        };

        if auth.command.trim().is_empty() {
            return Err("provider auth.command must not be empty".to_string());
        }

        let mut conflicts = Vec::new();
        if self.env_key.is_some() {
            conflicts.push("env_key");
        }
        if self.experimental_bearer_token.is_some() {
            conflicts.push("experimental_bearer_token");
        }
        if self.requires_openai_auth {
            conflicts.push("requires_openai_auth");
        }

        if conflicts.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "provider auth cannot be combined with {}",
                conflicts.join(", ")
            ))
        }
    }

    /// Resolve configured request headers before choosing credentials or a runtime.
    pub fn build_header_map(&self) -> CodexResult<HeaderMap> {
        let capacity = self.http_headers.as_ref().map_or(0, HashMap::len)
            + self.env_http_headers.as_ref().map_or(0, HashMap::len);
        let mut headers = HeaderMap::with_capacity(capacity);
        if let Some(extra) = &self.http_headers {
            for (k, v) in extra {
                if let (Ok(name), Ok(value)) =
                    (HeaderName::try_from(k), HeaderValue::try_from(v.as_str()))
                {
                    headers.insert(name, value);
                }
            }
        }

        if let Some(env_headers) = &self.env_http_headers {
            for (header, env_var) in env_headers {
                if let Ok(val) = std::env::var(env_var)
                    && !val.trim().is_empty()
                    && let (Ok(name), Ok(value)) =
                        (HeaderName::try_from(header), HeaderValue::try_from(val))
                {
                    headers.insert(name, value);
                }
            }
        }

        Ok(headers)
    }

    /// Builds an API provider with managed residency taking precedence over configured headers.
    pub fn to_api_provider(&self, auth_mode: Option<AuthMode>) -> CodexResult<ApiProvider> {
        let default_base_url = if matches!(
            auth_mode,
            Some(
                AuthMode::Chatgpt
                    | AuthMode::ChatgptAuthTokens
                    | AuthMode::Headers
                    | AuthMode::AgentIdentity
                    | AuthMode::PersonalAccessToken
            )
        ) {
            CHATGPT_CODEX_BASE_URL
        } else {
            "https://api.openai.com/v1"
        };
        // boa-codex: a provider without a `base_url` used to mean "OpenAI's own servers".
        // Nothing here may reach them by default, so the address has to be written down.
        let _ = default_base_url;
        let base_url = self.base_url.clone().ok_or_else(|| {
            CodexErr::InvalidRequest(format!(
                "model provider `{}` has no `base_url`; set it to the address of your \
                 endpoint (there is no default server)",
                self.name
            ))
        })?;

        let mut headers = self.build_header_map()?;
        if let Some(requirement) = read_managed_residency_requirement() {
            let value = match requirement {
                ResidencyRequirement::Us => HeaderValue::from_static("us"),
            };
            headers.insert(RESIDENCY_HEADER_NAME, value);
        }
        let retry = ApiRetryConfig {
            max_attempts: self.request_max_retries(),
            base_delay: Duration::from_millis(200),
            retry_429: false,
            retry_5xx: true,
            retry_transport: true,
        };

        Ok(ApiProvider {
            name: self.name.clone(),
            base_url,
            query_params: self.query_params.clone().map(|params| {
                params
                    .into_iter()
                    .map(|(name, value)| (name, value.into_inner()))
                    .collect()
            }),
            headers,
            retry,
            stream_idle_timeout: self.stream_idle_timeout(),
        })
    }

    /// If `env_key` is Some, returns the API key for this provider if present
    /// (and non-empty) in the environment. If `env_key` is required but
    /// cannot be found, returns an error.
    pub fn api_key(&self) -> CodexResult<Option<String>> {
        match &self.env_key {
            Some(env_key) => {
                let api_key = std::env::var(env_key)
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| {
                        CodexErr::EnvVar(EnvVarError {
                            var: env_key.clone(),
                            instructions: self.env_key_instructions.clone(),
                        })
                    })?;
                Ok(Some(api_key))
            }
            None => Ok(None),
        }
    }

    /// Effective maximum number of request retries for this provider.
    pub fn request_max_retries(&self) -> u64 {
        self.request_max_retries
            .unwrap_or(DEFAULT_REQUEST_MAX_RETRIES)
            .min(MAX_REQUEST_MAX_RETRIES)
    }

    /// Effective maximum number of stream reconnection attempts for this provider.
    pub fn stream_max_retries(&self) -> u64 {
        self.stream_max_retries
            .unwrap_or(DEFAULT_STREAM_MAX_RETRIES)
            .min(MAX_STREAM_MAX_RETRIES)
    }

    /// Effective idle timeout for streaming responses.
    pub fn stream_idle_timeout(&self) -> Duration {
        self.stream_idle_timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(DEFAULT_STREAM_IDLE_TIMEOUT_MS))
    }

    /// Effective timeout for websocket connect attempts.
    pub fn websocket_connect_timeout(&self) -> Duration {
        self.websocket_connect_timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(DEFAULT_WEBSOCKET_CONNECT_TIMEOUT_MS))
    }

    pub fn create_openai_provider(base_url: Option<String>) -> ModelProviderInfo {
        ModelProviderInfo {
            name: OPENAI_PROVIDER_NAME.into(),
            base_url,
            model_catalog_url: None,
            env_key: None,
            env_key_instructions: None,
            experimental_bearer_token: None,
            auth: None,
            gateway_oauth: None,
            wire_api: WireApi::Responses,
            query_params: None,
            http_headers: Some(
                [("version".to_string(), env!("CARGO_PKG_VERSION").into())]
                    .into_iter()
                    .collect(),
            ),
            env_http_headers: Some(
                [
                    (
                        OPENAI_ORGANIZATION_HEADER.to_string(),
                        "OPENAI_ORGANIZATION".to_string(),
                    ),
                    (
                        OPENAI_PROJECT_HEADER.to_string(),
                        "OPENAI_PROJECT".to_string(),
                    ),
                ]
                .into_iter()
                .collect(),
            ),
            // Use global defaults for retry/timeout unless overridden in config.toml.
            request_max_retries: None,
            stream_max_retries: None,
            stream_idle_timeout_ms: None,
            websocket_connect_timeout_ms: None,
            requires_openai_auth: true,
            supports_websockets: true,
            supports_standalone_web_search: true,
            capabilities: None,
            project_id: None,
            location: None,
            credential_file: None,
            allow_plain_http: false,
            proxy: None,
            include_internal_metadata: true,
        }
    }

    pub fn is_openai(&self) -> bool {
        self.name == OPENAI_PROVIDER_NAME
    }

    /// boa-codex (task 15): whether requests go to OpenAI's own service, the only endpoint that is
    /// sent session affinity (`prompt_cache_key`, `session-id`, `thread-id`). The provider's name
    /// alone is not enough: a `[model_providers]` block named "OpenAI" that points at another
    /// server is a configured endpoint and gets no session identity. The built-in provider
    /// ([`Self::create_openai_provider`], marked by the runtime-only
    /// `include_internal_metadata`, which no config file can set) and a block whose `base_url` is
    /// an OpenAI host are first party.
    pub fn is_first_party_endpoint(&self) -> bool {
        self.is_openai()
            && (self.include_internal_metadata
                || self
                    .base_url
                    .as_deref()
                    .is_none_or(codex_http_client::is_openai_api_url))
    }

    pub fn supports_codex_backend_routes(&self) -> bool {
        self.is_openai()
            && self.base_url.as_deref().is_none_or(|base_url| {
                base_url
                    .trim_end_matches('/')
                    .ends_with("/backend-api/codex")
            })
    }

    pub fn uses_openai_actor_authorization(&self) -> bool {
        !self.requires_openai_auth
            && self.http_headers.as_ref().is_some_and(|headers| {
                headers.iter().any(|(name, value)| {
                    name.eq_ignore_ascii_case(OPENAI_ACTOR_AUTHORIZATION_HEADER)
                        && !value.trim().is_empty()
                })
            })
    }

    pub fn has_command_auth(&self) -> bool {
        self.auth.is_some()
    }

    /// Every secret this block can put on the wire: the bearer token and the variable that
    /// holds it, command-backed and gateway credentials, the configured request headers and
    /// query parameters, and the stored-login credential that `requires_openai_auth` asks for.
    /// Headers and query parameters count because a provider typically carries its API key or
    /// a signed URL fragment in them, not just in `env_key`.
    pub fn has_configured_credential(&self) -> bool {
        self.env_key.is_some()
            || self.experimental_bearer_token.is_some()
            || self.auth.is_some()
            || self.gateway_oauth.is_some()
            || self.requires_openai_auth
            || self.http_headers.as_ref().is_some_and(|headers| !headers.is_empty())
            || self
                .env_http_headers
                .as_ref()
                .is_some_and(|headers| !headers.is_empty())
            || self
                .query_params
                .as_ref()
                .is_some_and(|params| !params.is_empty())
    }

    /// Whether loading this provider would put one of its secrets on an unencrypted
    /// connection: [`sends_credentials_in_clear`] for the address, counted against
    /// [`Self::has_configured_credential`], with `allow_plain_http = true` re-admitting a
    /// local-network name. A routable address is never admitted.
    pub fn exposes_credentials_in_clear(&self) -> bool {
        let Some(base_url) = self.base_url.as_deref() else {
            return false;
        };
        if !self.has_configured_credential() {
            return false;
        }
        let Some(host) = plain_http_host(base_url) else {
            return false;
        };
        if host.is_empty() {
            return true;
        }
        if codex_http_client::host_is_local_or_private(&host) {
            return false;
        }
        !(self.allow_plain_http && local_network_name(&host))
    }

    /// Whether anything can hand this provider a model catalog to fetch: an explicit catalog
    /// URL, command-backed credentials, a gateway session, or the first-party backend routes.
    /// A provider with none of them has a static catalog, so no periodic refresh can discover
    /// anything (see the app server's model refresh worker).
    pub fn has_remote_catalog(&self) -> bool {
        self.model_catalog_url.is_some()
            || self.has_command_auth()
            || self.gateway_oauth.is_some()
            || self.supports_codex_backend_routes()
    }
}

/// Provider, model and context length that the server reported at startup.
static PROBED_CONTEXT_WINDOW: std::sync::OnceLock<(String, String, i64)> =
    std::sync::OnceLock::new();

/// Records what the endpoint chosen at startup reported for its model.
pub fn set_probed_context_window(provider_id: &str, model: &str, context_window: i64) {
    let _ = PROBED_CONTEXT_WINDOW.set((provider_id.to_string(), model.to_string(), context_window));
}

/// A warning for a configured `model_context_window` that is not what the server reported
/// for this provider and model. The configured value stays in effect.
pub fn context_window_warning(provider_id: &str, model: &str, configured: i64) -> Option<String> {
    let (probed_provider, probed_model, served) = PROBED_CONTEXT_WINDOW.get()?;
    if probed_provider != provider_id || probed_model != model || *served == configured {
        return None;
    }
    let effect = if configured > *served {
        "requests can be rejected before Codex compacts the conversation"
    } else {
        "Codex compacts the conversation earlier than it has to"
    };
    Some(format!(
        "model_context_window is set to {configured}, but the server reports {served} for {model}: {effect}. Remove the setting to use the server's value."
    ))
}

/// Local patch (M1.10 item 6): display names that a user-written `[model_providers.<id>]`
/// block may not take. `ModelProviderInfo::is_openai()` still compares `self.name`, so
/// `name = "OpenAI"` is one config block away from `api.openai.com` /
/// `chatgpt.com/backend-api/codex`. The Bedrock and Vertex names are kept on the list after
/// those stacks were deleted (job V) so an existing config that still carries one of the
/// retired product names fails with this message instead of looking like a working provider.
pub fn is_reserved_provider_name(name: &str) -> bool {
    matches!(
        name,
        OPENAI_PROVIDER_NAME
            | AMAZON_BEDROCK_PROVIDER_NAME
            | AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME
            | GCP_PROVIDER_NAME
    )
}

/// Provider id of the endpoint registered by [`set_test_local_endpoints`].
pub const TEST_LOCAL_ENDPOINT_ID: &str = "local-test";
const TEST_LOCAL_ENDPOINT_NAME: &str = "Local test endpoint";
/// Port 9 (discard): deliberately unroutable, so a test that forgets to point its
/// provider at its own mock server fails fast instead of reaching something real.
const TEST_LOCAL_ENDPOINT_BASE_URL: &str = "http://127.0.0.1:9/v1";

/// Set by test binaries only; every production process leaves it unset.
static TEST_ENDPOINT: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// Local patch: test hook that gives a test binary a provider without a `config.toml`.
///
/// Registered from a `#[ctor]` in a test-support crate (see `core/tests/common/lib.rs` and
/// `test-provider-support`).
#[doc(hidden)]
pub fn set_test_local_endpoints() {
    let _ = TEST_ENDPOINT.set(());
}

/// What the last loaded `config.toml` says about providers, for code that has no config
/// at hand.
#[derive(Default)]
struct Registry {
    default_id: Option<String>,
    /// Never shrinks: a token variable stays secret for the life of the process.
    token_vars: std::collections::BTreeSet<String>,
}

static REGISTRY: std::sync::RwLock<Registry> = std::sync::RwLock::new(Registry {
    default_id: None,
    token_vars: std::collections::BTreeSet::new(),
});

/// The providers to offer at startup: those named in `local_endpoints`, in that order,
/// else every provider that has a `base_url`, sorted by id.
pub fn endpoint_ids(
    providers: &HashMap<String, ModelProviderInfo>,
    listed: Option<&[String]>,
) -> Vec<String> {
    if let Some(listed) = listed {
        return listed.to_vec();
    }
    let mut ids: Vec<String> = providers
        .iter()
        .filter(|(_, provider)| provider.base_url.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids
}

/// Records the providers of a loaded configuration.
pub fn register_providers(
    providers: &HashMap<String, ModelProviderInfo>,
    listed: Option<&[String]>,
) {
    // boa-codex (task 16): only an id the user listed in `local_endpoints` may become the
    // provider a session falls back to. The old fallback was the alphabetically first block
    // with a `base_url`, which is the same hazard one step after the probe: inference (and the
    // provider's token) would go to whichever name came first.
    let default_id = listed.unwrap_or_default().iter().find(|id| {
        providers
            .get(*id)
            .is_some_and(|provider| provider.base_url.is_some())
    });
    let default_id = default_id.cloned();
    // The variables that hold a token for one of these endpoints: `env_key`, and the variables
    // named by `env_http_headers`. The names come from the user's configuration, so they need
    // not be credential-shaped to escape the default environment excludes.
    let token_vars = providers
        .values()
        .filter_map(|provider| provider.env_key.clone())
        .chain(
            providers
                .values()
                .filter_map(|provider| provider.env_http_headers.as_ref())
                .flat_map(|headers| headers.values().cloned()),
        )
        .collect::<Vec<_>>();
    let mut registry = REGISTRY
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registry.default_id = default_id;
    registry.token_vars.extend(token_vars.iter().cloned());
    drop(registry);
    // Shared with the environment builder, so every path that creates a child process drops
    // these names, not only the shell tool. See
    // [`codex_protocol::shell_environment::register_non_inheritable_env_vars`].
    codex_protocol::shell_environment::register_non_inheritable_env_vars(token_vars.iter());
}

/// The provider used when nothing selects one (see [`endpoint_ids`]).
pub fn default_local_provider_id() -> Option<String> {
    if TEST_ENDPOINT.get().is_some() {
        return Some(TEST_LOCAL_ENDPOINT_ID.to_string());
    }
    REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .default_id
        .clone()
}

/// Environment variables that hold a provider's token.
pub fn endpoint_token_vars() -> Vec<String> {
    REGISTRY
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .token_vars
        .iter()
        .cloned()
        .collect()
}

/// Whether `provider` is one of the user's own servers, which have no model catalog.
pub fn is_local_endpoint(id: &str, provider: &ModelProviderInfo) -> bool {
    if TEST_ENDPOINT.get().is_some() {
        return id == TEST_LOCAL_ENDPOINT_ID;
    }
    provider.base_url.is_some() && provider.model_catalog_url.is_none()
}

/// Path of `config.toml`, for messages.
pub fn config_toml_path_display() -> String {
    codex_utils_home_dir::find_codex_home()
        .map(|home| home.as_path().join("config.toml").display().to_string())
        .unwrap_or_else(|_| "$CODEX_HOME/config.toml".to_string())
}

/// What to tell a user who has configured no provider. With a `boa-config.json` left from
/// an earlier version, which is no longer read, this is its content in TOML.
pub fn no_provider_message() -> String {
    let path = config_toml_path_display();
    let old = codex_utils_home_dir::find_codex_home()
        .ok()
        .and_then(|home| std::fs::read_to_string(home.as_path().join("boa-config.json")).ok())
        .and_then(|text| boa_config_as_toml(&text));
    match old {
        Some(blocks) => format!(
            "no model provider is configured. boa-config.json is no longer read; add this to \
             {path}, with the ids of the blocks below:\n\nlocal_endpoints = [\"local\"]\n\n{blocks}"
        ),
        None => format!(
            "no model provider is configured: add this to {path}, with your server's \
             address:\n\nlocal_endpoints = [\"local\"]\n[model_providers.local]\nname = \"local\"\n\
             base_url = \"http://127.0.0.1:8000/v1\"\n"
        ),
    }
}

/// What to tell a user whose `config.toml` has provider blocks but no `local_endpoints`.
/// Nothing was contacted: Codex probes only the ids the list names, so a block left from using
/// someone else's service is never dialed with its own token (task 16).
pub fn missing_local_endpoints_message(ids: &[String]) -> String {
    let path = config_toml_path_display();
    let listed = ids
        .iter()
        .map(|id| format!("\"{id}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "no endpoint may be probed: `local_endpoints` is not set in {path}, and Codex contacts \
         only the ids listed there ({ids} are configured).\n\
         Add this to {path}:\n\nlocal_endpoints = [{listed}]\n",
        ids = if ids.is_empty() {
            "no providers".to_string()
        } else {
            listed.clone()
        }
    )
}

fn boa_config_as_toml(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut blocks = String::new();
    for endpoint in value.get("endpoints")?.as_array()? {
        let field = |name: &str| endpoint.get(name).and_then(serde_json::Value::as_str);
        let id = field("id")?;
        let bare = id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let key = if bare {
            id.to_string()
        } else {
            format!("{id:?}")
        };
        blocks.push_str(&format!("[model_providers.{key}]\n"));
        for name in ["name", "base_url", "env_key"] {
            if let Some(value) = field(name) {
                blocks.push_str(&format!("{name} = {value:?}\n"));
            }
        }
        blocks.push('\n');
    }
    (!blocks.is_empty()).then_some(blocks)
}

/// Built-in default provider list: empty. Every provider comes from `config.toml`.
/// (Test binaries get one, see [`set_test_local_endpoints`].)
pub fn built_in_model_providers() -> HashMap<String, ModelProviderInfo> {
    let mut providers = HashMap::new();
    if TEST_ENDPOINT.get().is_some() {
        providers.insert(
            TEST_LOCAL_ENDPOINT_ID.to_string(),
            ModelProviderInfo {
                name: TEST_LOCAL_ENDPOINT_NAME.to_string(),
                ..create_oss_provider_with_base_url(TEST_LOCAL_ENDPOINT_BASE_URL, WireApi::Responses)
            },
        );
    }
    providers
}

/// Merge configured providers into the provider catalog; configuration wins.
///
/// The retired built-in ids are rejected by
/// [`codex_config::validate_model_providers`](../codex_config/fn.validate_model_providers.html)
/// before this runs, so they never reach here.
pub fn merge_configured_model_providers(
    mut model_providers: HashMap<String, ModelProviderInfo>,
    configured_model_providers: HashMap<String, ModelProviderInfo>,
) -> Result<HashMap<String, ModelProviderInfo>, String> {
    model_providers.extend(configured_model_providers);
    Ok(model_providers)
}

pub fn create_oss_provider_with_base_url(base_url: &str, wire_api: WireApi) -> ModelProviderInfo {
    ModelProviderInfo {
        name: "gpt-oss".into(),
        base_url: Some(base_url.into()),
        model_catalog_url: None,
        env_key: None,
        env_key_instructions: None,
        experimental_bearer_token: None,
        auth: None,
        gateway_oauth: None,
        wire_api,
        query_params: None,
        http_headers: None,
        env_http_headers: None,
        request_max_retries: None,
        stream_max_retries: None,
        stream_idle_timeout_ms: None,
        websocket_connect_timeout_ms: None,
        requires_openai_auth: false,
        supports_websockets: false,
        supports_standalone_web_search: false,
        capabilities: None,
        project_id: None,
        location: None,
        credential_file: None,
        // boa-codex (task 16): a local endpoint is on the machine or the local network, which
        // is what the plain-http check and the proxy rule already know how to recognise.
        allow_plain_http: false,
        proxy: None,
        include_internal_metadata: false,
    }
}

#[cfg(test)]
#[path = "model_provider_info_tests.rs"]
mod tests;
