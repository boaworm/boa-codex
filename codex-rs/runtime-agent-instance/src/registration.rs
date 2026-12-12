//! The endpoint a runtime registration would go to, and why this build never sends one.
//!
//! A registered runtime signs the assertion header that first-party requests carry, so registering
//! is a credential-bearing POST to a host named by configuration. This product has no hosted
//! agent-registration service, so the client keeps the endpoint rules (no credentials, query or
//! fragment in the URL, and https or loopback http only) and refuses the request itself.

use http::StatusCode;
use serde::Deserialize;
use url::Url;

use crate::RuntimeRegistration;
use crate::RuntimeRegistrationResponse;

/// Applies the endpoint rules for one registration target.
pub struct RuntimeRegistrationClient {
    endpoint: Url,
}

impl RuntimeRegistrationClient {
    pub fn new(url: Url) -> Result<Self, RegistrationError> {
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host == "[::1]"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(RegistrationError::InvalidEndpoint);
        }
        Ok(Self { endpoint: url })
    }

    /// The validated endpoint, for callers that report where a registration would go.
    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub async fn register(
        &self,
        _registration: &RuntimeRegistration,
    ) -> Result<RuntimeRegistrationResponse, RegistrationError> {
        // boa-codex: registering would post the session's actor credential to `endpoint`, and this
        // product has no agent-registration service to receive it. The refusal is permanent, so
        // retries do not repeat and no runtime-backed request can be made.
        Err(RegistrationError::Disabled)
    }
}

/// Errors intentionally omit raw transport details and server messages, which can contain secrets.
///
/// `InvalidEndpoint` and `Disabled` are the only ones this build produces. The others describe the
/// response a registration would have returned; callers still classify them when they recover from
/// an earlier attempt, and `manager` tests that drive a local registration server use them.
#[derive(Clone, Debug, thiserror::Error)]
pub enum RegistrationError {
    #[error(
        "runtime registration requires a secure endpoint without credentials or query parameters"
    )]
    InvalidEndpoint,
    #[error(
        "no runtime registration endpoint is available: this build has no agent-registration service"
    )]
    Disabled,
    #[error("invalid runtime registration request")]
    InvalidRequest,
    #[error(transparent)]
    Policy(#[from] codex_http_client::NetworkPolicyDenied),
    #[error("runtime registration transport failed")]
    Transport,
    #[error("invalid runtime registration response")]
    InvalidResponse,
    #[error("runtime registration rejected ({status}, {code:?})")]
    Rejected {
        status: StatusCode,
        code: Option<RegistrationErrorCode>,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationErrorCode {
    TokenExpired,
    RuntimeActorInvalid,
    RuntimeInstanceRevoked,
    RuntimeActorSourceInactive,
    RuntimeInputInvalid,
    RuntimeIdempotencyKeyInvalid,
    RuntimeActorConflict,
    RuntimeHostConflict,
    RuntimeRegistrationConflict,
    RuntimeInputTooLarge,
    RuntimeRateLimited,
    RuntimeVerificationUnavailable,
    NotFound,
    #[serde(other)]
    Unknown,
}

#[cfg(test)]
#[path = "registration_tests.rs"]
mod tests;
