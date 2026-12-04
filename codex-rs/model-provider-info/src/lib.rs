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
const DEFAULT_AWS_AUTH_REFRESH_TIMEOUT_MS: u64 = 300_000;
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
pub const AMAZON_BEDROCK_GPT_5_5_MODEL_ID: &str = "openai.gpt-5.5";
pub const AMAZON_BEDROCK_GPT_5_6_SOL_MODEL_ID: &str = "openai.gpt-5.6-sol";
pub const AMAZON_BEDROCK_GPT_6_1_SOL_MODEL_ID: &str = "openai.gpt-6.1-sol";
pub const AMAZON_BEDROCK_GPT_6_1_TERRA_MODEL_ID: &str = "openai.gpt-6.1-terra";
pub const AMAZON_BEDROCK_GPT_6_2_ASTRA_MODEL_ID: &str = "openai.gpt-6.2-astra";
pub const AMAZON_BEDROCK_GPT_6_2_SOL_MODEL_ID: &str = "openai.gpt-6.2-sol";
pub const AMAZON_BEDROCK_GPT_6_SOL_MODEL_ID: &str = "openai.gpt-6-sol";
pub const AMAZON_BEDROCK_GPT_6_LUNA_MODEL_ID: &str = "openai.gpt-6-luna";
pub const AMAZON_BEDROCK_GPT_6_ASTRA_MODEL_ID: &str = "openai.gpt-6-astra";
pub const AMAZON_BEDROCK_GPT_5_6_TERRA_MODEL_ID: &str = "openai.gpt-5.6-terra";
pub const AMAZON_BEDROCK_GPT_5_6_LUNA_MODEL_ID: &str = "openai.gpt-5.6-luna";
pub const AMAZON_BEDROCK_RUNTIME_GLOBAL_GPT_5_6_TERRA_MODEL_ID: &str =
    "global.openai.gpt-5.6-terra";
pub const AMAZON_BEDROCK_RUNTIME_GLOBAL_GPT_5_6_LUNA_MODEL_ID: &str = "global.openai.gpt-5.6-luna";
pub const AMAZON_BEDROCK_DEFAULT_BASE_URL: &str =
    "https://bedrock-mantle.us-east-1.api.aws/openai/v1";
const AMAZON_BEDROCK_MANTLE_CLIENT_AGENT_HEADER: &str = "x-amzn-mantle-client-agent";
const AMAZON_BEDROCK_MANTLE_CLIENT_AGENT_VALUE: &str = "codex";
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
    /// AWS SigV4 auth configuration for this provider.
    pub aws: Option<ModelProviderAwsAuthInfo>,
    /// Google Cloud project ID for the built-in GCP provider. Takes precedence
    /// over `GOOGLE_CLOUD_PROJECT` when deriving the Vertex AI endpoint.
    pub project_id: Option<String>,
    /// Google Cloud location for the built-in GCP provider. Takes precedence
    /// over `GOOGLE_CLOUD_LOCATION`; defaults to `global` when neither is set.
    pub location: Option<String>,
    /// Absolute path to a Google ADC credential file. For GCP, overrides
    /// GOOGLE_APPLICATION_CREDENTIALS in the auth command's environment only.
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
    /// Runtime-only opt-in for internal metadata, independent of the destination check.
    /// This cannot be loaded from or written to serialized provider configuration.
    #[serde(skip)]
    #[schemars(skip)]
    pub include_internal_metadata: bool,
}

/// AWS SigV4 auth configuration for a model provider.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ModelProviderAwsAuthInfo {
    /// AWS profile name to use. When unset, the AWS SDK default chain decides.
    pub profile: Option<String>,
    /// AWS region to use for provider-specific endpoints.
    pub region: Option<String>,
    /// Optional command whose exported credentials replace the AWS SDK credential chain.
    pub credential_export: Option<AwsCredentialExportConfig>,
    /// Optional command used to reauthenticate after a refreshable AWS auth failure.
    pub auth_refresh: Option<AwsAuthRefreshConfig>,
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

pub type AwsCredentialExportConfig = CredentialExportConfig;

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

/// Command used to refresh AWS credentials for a model provider.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct AwsAuthRefreshConfig {
    /// Executable to invoke directly, without a shell.
    pub command: String,
    /// Arguments passed to the refresh command.
    #[serde(default)]
    pub args: Vec<RedactedString>,
    /// Maximum time to wait for the refresh command to complete.
    #[serde(default = "default_aws_auth_refresh_timeout_ms")]
    pub timeout_ms: NonZeroU64,
}

impl AwsAuthRefreshConfig {
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.get())
    }
}

fn default_aws_auth_refresh_timeout_ms() -> NonZeroU64 {
    match NonZeroU64::new(DEFAULT_AWS_AUTH_REFRESH_TIMEOUT_MS) {
        Some(timeout_ms) => timeout_ms,
        None => panic!("AWS auth refresh timeout must be non-zero"),
    }
}

impl ModelProviderInfo {
    /// Checks that a configured Bedrock entry only customizes supported fields.
    /// Call this on the override before merging it with the built-in provider.
    pub fn validate_bedrock_override(&self) -> Result<(), String> {
        let unsupported_fields = Self {
            base_url: None,
            auth: None,
            aws: None,
            http_headers: None,
            ..self.clone()
        };
        if unsupported_fields != Self::default() {
            return Err("only supports changing \
`base_url`, `auth`, `http_headers`, `aws.profile`, `aws.region`, `aws.credential_export`, \
and `aws.auth_refresh`; \
other non-default provider fields are not supported"
                .to_string());
        }
        Ok(())
    }

    /// Checks the credential-file path for a GCP provider or built-in GCP override.
    pub fn validate_gcp_credential_file(&self) -> Result<(), String> {
        if let Some(credential_file) = &self.credential_file
            && !credential_file.is_absolute()
        {
            return Err("provider credential_file must be an absolute path".to_string());
        }
        Ok(())
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.is_gcp() {
            self.validate_gcp_credential_file()?;
        }
        if let Some(gateway) = &self.gateway_oauth {
            gateway.validate(self)?;
        }
        if let Some(aws) = self.aws.as_ref() {
            if self.supports_websockets {
                // TODO(celia-oai): Support AWS SigV4 signing for WebSocket
                // upgrade requests before allowing AWS-authenticated providers
                // to enable Responses-over-WebSocket.
                return Err("provider aws cannot be combined with supports_websockets".to_string());
            }

            let mut conflicts = Vec::new();
            if self.env_key.is_some() {
                conflicts.push("env_key");
            }
            if self.experimental_bearer_token.is_some() {
                conflicts.push("experimental_bearer_token");
            }
            if self.auth.is_some() {
                conflicts.push("auth");
            }
            if self.requires_openai_auth {
                conflicts.push("requires_openai_auth");
            }

            if !conflicts.is_empty() {
                return Err(format!(
                    "provider aws cannot be combined with {}",
                    conflicts.join(", ")
                ));
            }

            if let Some(credential_export) = aws.credential_export.as_ref() {
                if aws.profile.is_some() {
                    return Err(
                        "provider aws.credential_export cannot be combined with aws.profile"
                            .to_string(),
                    );
                }
                credential_export.validate("aws.credential_export")?;
            }

            if let Some(auth_refresh) = aws.auth_refresh.as_ref() {
                if auth_refresh.command.trim().is_empty() {
                    return Err("provider aws.auth_refresh.command must not be empty".to_string());
                }
                if auth_refresh.command != "aws" {
                    return Err("provider aws.auth_refresh.command must be `aws`".to_string());
                }
            }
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
        let base_url = self
            .base_url
            .clone()
            .unwrap_or_else(|| default_base_url.to_string());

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
            aws: None,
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
            include_internal_metadata: true,
        }
    }

    pub fn create_amazon_bedrock_provider(
        aws: Option<ModelProviderAwsAuthInfo>,
    ) -> ModelProviderInfo {
        ModelProviderInfo {
            name: AMAZON_BEDROCK_PROVIDER_NAME.into(),
            // The runtime provider derives the regional Mantle endpoint when
            // this is unset. A configured value is therefore unambiguously an
            // endpoint override.
            base_url: None,
            model_catalog_url: None,
            env_key: None,
            env_key_instructions: None,
            experimental_bearer_token: None,
            auth: None,
            gateway_oauth: None,
            aws: Some(aws.unwrap_or(ModelProviderAwsAuthInfo {
                profile: None,
                region: None,
                credential_export: None,
                auth_refresh: None,
            })),
            wire_api: WireApi::Responses,
            query_params: None,
            http_headers: Some(HashMap::from([(
                AMAZON_BEDROCK_MANTLE_CLIENT_AGENT_HEADER.to_string(),
                AMAZON_BEDROCK_MANTLE_CLIENT_AGENT_VALUE.into(),
            )])),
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
            include_internal_metadata: false,
        }
    }

    pub fn create_amazon_bedrock_runtime_provider(
        aws: Option<ModelProviderAwsAuthInfo>,
    ) -> ModelProviderInfo {
        let mut provider = Self::create_amazon_bedrock_provider(aws);
        provider.name = AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME.into();
        provider
    }

    pub fn create_gcp_provider() -> ModelProviderInfo {
        ModelProviderInfo {
            name: GCP_PROVIDER_NAME.into(),
            base_url: None,
            model_catalog_url: None,
            env_key: None,
            env_key_instructions: None,
            experimental_bearer_token: None,
            // Config loading supplies default command auth after resolving its working directory.
            auth: None,
            gateway_oauth: None,
            aws: None,
            capabilities: None,
            wire_api: WireApi::Responses,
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
            project_id: None,
            location: None,
            credential_file: None,
            include_internal_metadata: false,
        }
    }

    /// Whether explicit Cyber programs may be selected and forwarded to this provider.
    /// Use the configured provider ID, never its user-controlled display name, for defaults.
    pub fn supports_cyber_access_programs(&self, provider_id: &str) -> bool {
        self.capabilities
            .and_then(|capabilities| capabilities.cyber_access_programs)
            .unwrap_or(provider_id == OPENAI_PROVIDER_ID)
    }

    pub fn is_openai(&self) -> bool {
        self.name == OPENAI_PROVIDER_NAME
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

    pub fn is_amazon_bedrock(&self) -> bool {
        self.name == AMAZON_BEDROCK_PROVIDER_NAME
            || self.name == AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME
    }

    pub fn is_amazon_bedrock_runtime(&self) -> bool {
        self.name == AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME
    }

    pub fn is_gcp(&self) -> bool {
        self.name == GCP_PROVIDER_NAME
    }

    pub fn has_command_auth(&self) -> bool {
        self.auth.is_some()
    }
}

/// A local OpenAI-compatible inference server (e.g. vLLM) that is probed at startup.
///
/// Local patch: replaces the upstream Ollama / LM Studio built-ins. Endpoints are read
/// from `$CODEX_HOME/boa-config.json` (see [`BOA_CONFIG_FILE`]). Each endpoint becomes a
/// model provider with this `id`; the served model is discovered at startup from
/// `GET <base_url>/models` (see `codex-utils-oss`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalEndpoint {
    pub id: String,
    pub name: String,
    pub base_url: String,
    /// Environment variable holding a bearer token for this endpoint.
    #[serde(default)]
    pub env_key: Option<String>,
}

/// File in `CODEX_HOME` (default `~/.codex`) that lists the local endpoints.
pub const BOA_CONFIG_FILE: &str = "boa-config.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoaConfig {
    #[serde(default)]
    endpoints: Vec<LocalEndpoint>,
}

/// Local patch (M1.10 item 6): display names that still switch on the first-party, AWS or
/// Vertex code paths — `ModelProviderInfo::is_openai()`, `is_amazon_bedrock()` and `is_gcp()`
/// all compare `self.name` against these. With the built-in entries deleted those stacks are
/// only reachable through a name, so user configuration may not use them; otherwise a
/// `[model_providers.whatever] name = "Amazon Bedrock"` block is one config block away from
/// AWS SigV4 or `api.openai.com`.
pub fn is_reserved_provider_name(name: &str) -> bool {
    matches!(
        name,
        OPENAI_PROVIDER_NAME
            | AMAZON_BEDROCK_PROVIDER_NAME
            | AMAZON_BEDROCK_RUNTIME_PROVIDER_NAME
            | GCP_PROVIDER_NAME
    )
}

/// Parse the contents of `boa-config.json`.
pub fn parse_boa_config(text: &str) -> Result<Vec<LocalEndpoint>, String> {
    let config: BoaConfig = serde_json::from_str(text).map_err(|err| err.to_string())?;
    let mut seen = std::collections::HashSet::new();
    for endpoint in &config.endpoints {
        if endpoint.id.trim().is_empty() || endpoint.base_url.trim().is_empty() {
            return Err("every endpoint needs a non-empty `id` and `base_url`".to_string());
        }
        if is_reserved_provider_name(&endpoint.name) {
            return Err(format!(
                "endpoint name `{}` is reserved; it selects a first-party or cloud provider \
                 code path, choose a different name",
                endpoint.name
            ));
        }
        if !seen.insert(endpoint.id.as_str()) {
            return Err(format!("endpoint id `{}` appears more than once", endpoint.id));
        }
    }
    Ok(config.endpoints)
}

struct LoadedEndpoints {
    endpoints: Vec<LocalEndpoint>,
    error: Option<String>,
}

fn load_local_endpoints() -> LoadedEndpoints {
    let path = match codex_utils_home_dir::find_codex_home() {
        Ok(home) => home.as_path().join(BOA_CONFIG_FILE),
        Err(err) => {
            return LoadedEndpoints {
                endpoints: Vec::new(),
                error: Some(format!("cannot locate CODEX_HOME: {err}")),
            };
        }
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => match parse_boa_config(&text) {
            Ok(endpoints) => LoadedEndpoints {
                endpoints,
                error: None,
            },
            Err(err) => LoadedEndpoints {
                endpoints: Vec::new(),
                error: Some(format!("{}: {err}", path.display())),
            },
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => LoadedEndpoints {
            endpoints: Vec::new(),
            error: None,
        },
        Err(err) => LoadedEndpoints {
            endpoints: Vec::new(),
            error: Some(format!("{}: {err}", path.display())),
        },
    }
}

fn loaded_local_endpoints() -> &'static LoadedEndpoints {
    static LOADED: std::sync::OnceLock<LoadedEndpoints> = std::sync::OnceLock::new();
    LOADED.get_or_init(load_local_endpoints)
}

/// Provider id of the endpoint registered by [`set_test_local_endpoints`].
pub const TEST_LOCAL_ENDPOINT_ID: &str = "local-test";
const TEST_LOCAL_ENDPOINT_NAME: &str = "Local test endpoint";
/// Port 9 (discard): deliberately unroutable, so a test that forgets to point its
/// provider at its own mock server fails fast instead of reaching something real.
const TEST_LOCAL_ENDPOINT_BASE_URL: &str = "http://127.0.0.1:9/v1";

/// Local patch: endpoint set registered by a test binary, or `None` in every production
/// process.
///
/// [`set_test_local_endpoints`] fills it once per process and every read of
/// [`local_endpoints`] consults it, so registration order cannot matter and no test depends
/// on the `boa-config.json` of the machine running it.
static TEST_LOCAL_ENDPOINTS: std::sync::OnceLock<Option<Vec<LocalEndpoint>>> =
    std::sync::OnceLock::new();

/// Local patch: test hook that stands in for `$CODEX_HOME/boa-config.json`.
///
/// Registered from a `#[ctor]` in a test-support crate (see `core/tests/common/lib.rs` and
/// `test-provider-support`). The first call wins; every production binary leaves it unset.
#[doc(hidden)]
pub fn set_test_local_endpoints() {
    let _ = TEST_LOCAL_ENDPOINTS.set(Some(vec![LocalEndpoint {
        id: TEST_LOCAL_ENDPOINT_ID.to_string(),
        name: TEST_LOCAL_ENDPOINT_NAME.to_string(),
        base_url: TEST_LOCAL_ENDPOINT_BASE_URL.to_string(),
        env_key: None,
    }]));
}

fn test_local_endpoints() -> Option<&'static Vec<LocalEndpoint>> {
    TEST_LOCAL_ENDPOINTS.get()?.as_ref()
}

/// Endpoints from `$CODEX_HOME/boa-config.json`, read once per process.
/// Empty when the file is missing or invalid (see [`local_endpoints_error`]).
pub fn local_endpoints() -> &'static [LocalEndpoint] {
    match test_local_endpoints() {
        Some(endpoints) => endpoints.as_slice(),
        None => &loaded_local_endpoints().endpoints,
    }
}

/// Why `boa-config.json` could not be used, if it exists but is unreadable or invalid.
pub fn local_endpoints_error() -> Option<&'static str> {
    if test_local_endpoints().is_some() {
        return None;
    }
    loaded_local_endpoints().error.as_deref()
}

/// Path of `boa-config.json`, for messages.
pub fn boa_config_path_display() -> String {
    codex_utils_home_dir::find_codex_home()
        .map(|home| home.as_path().join(BOA_CONFIG_FILE).display().to_string())
        .unwrap_or_else(|_| format!("$CODEX_HOME/{BOA_CONFIG_FILE}"))
}

/// The provider id used when nothing selects one: the first `boa-config.json` endpoint.
///
/// Local patch: replaces the upstream `"openai"` provider-id fallback. `None` when
/// `boa-config.json` is missing, unreadable, invalid, or lists no endpoints.
pub fn default_local_provider_id() -> Option<&'static str> {
    local_endpoints().first().map(|endpoint| endpoint.id.as_str())
}

/// The provider entry for a local endpoint.
pub fn create_local_endpoint_provider(endpoint: &LocalEndpoint) -> ModelProviderInfo {
    ModelProviderInfo {
        name: endpoint.name.clone(),
        env_key: endpoint.env_key.clone(),
        ..create_oss_provider_with_base_url(&endpoint.base_url, WireApi::Responses)
    }
}

/// Built-in default provider list.
/// Local patch (M1.10 item 6): the default provider list is the endpoints in
/// `$CODEX_HOME/boa-config.json` and nothing else. Upstream seeded it with OpenAI plus the
/// cloud-hosted OpenAI backends (Amazon Bedrock, Amazon Bedrock Runtime, Google Cloud Vertex
/// AI); those entries are gone, so every provider a process can reach is one the user
/// configured. `openai_base_url` no longer reaches provider construction either; it still
/// feeds `credential_broker_base_url` in config loading.
pub fn built_in_model_providers() -> HashMap<String, ModelProviderInfo> {
    local_endpoints()
        .iter()
        .map(|endpoint| (endpoint.id.clone(), create_local_endpoint_provider(endpoint)))
        .collect()
}

/// Merge configured providers into the provider catalog.
///
/// Local patch (M1.10 item 6): only local endpoints and genuinely custom providers remain.
/// The retired built-in ids are rejected by
/// [`codex_config::validate_model_providers`](../codex_config/fn.validate_model_providers.html)
/// before this runs, so they never reach here.
pub fn merge_configured_model_providers(
    mut model_providers: HashMap<String, ModelProviderInfo>,
    configured_model_providers: HashMap<String, ModelProviderInfo>,
) -> Result<HashMap<String, ModelProviderInfo>, String> {
    for (key, provider) in configured_model_providers {
        if local_endpoints().iter().any(|endpoint| endpoint.id == key) {
            // Local endpoints are plain OpenAI-compatible servers: config replaces them.
            model_providers.insert(key, provider);
        } else {
            model_providers.entry(key).or_insert(provider);
        }
    }

    Ok(model_providers)
}

/// Validates GCP overrides and applies them when the built-in provider is present.
pub fn merge_gcp_provider_overrides(
    built_in: Option<&mut ModelProviderInfo>,
    mut overrides: ModelProviderInfo,
) -> Result<(), String> {
    overrides
        .validate_gcp_credential_file()
        .and_then(|()| overrides.validate())
        .map_err(|message| format!("model_providers.{GCP_PROVIDER_ID} {message}"))?;
    let base_url = overrides.base_url.take();
    let auth = overrides.auth.take();
    let credential_file = overrides.credential_file.take();
    let http_headers = overrides.http_headers.take();
    let project_id = overrides.project_id.take();
    let location = overrides.location.take();
    if overrides != ModelProviderInfo::default() {
        return Err(format!(
            "model_providers.{GCP_PROVIDER_ID} only supports changing \
`base_url`, `auth`, `http_headers`, `project_id`, `location`, and `credential_file`; other non-default provider fields are not supported"
        ));
    }

    if let Some(provider) = built_in {
        provider.project_id = project_id;
        provider.location = location;
        provider.credential_file = credential_file;
        if let Some(base_url) = base_url {
            provider.base_url = Some(base_url);
        }
        if let Some(auth) = auth {
            provider.auth = Some(auth);
        }
        if let Some(http_headers) = http_headers {
            provider
                .http_headers
                .get_or_insert_default()
                .extend(http_headers);
        }
    }
    Ok(())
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
        aws: None,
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
        include_internal_metadata: false,
    }
}

#[cfg(test)]
#[path = "model_provider_info_tests.rs"]
mod tests;
