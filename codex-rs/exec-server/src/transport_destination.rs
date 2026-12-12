//! Where an exec-server transport is allowed to point.
//!
//! A remote exec environment carries every shell command and file read/write of the session, so
//! its destination decides where the whole workspace goes. This build only ever connects to an
//! exec-server on this machine: the `CODEX_EXEC_SERVER_URL` / `CODEX_EXEC_SERVER_NOISE_*`
//! variables and `$CODEX_HOME/environments.toml` are read before any approval prompt exists, and
//! the OpenAI-hosted relay/registry they used to reach is not part of this product.

use url::Url;

/// True when `url` is a `ws(s)://` or `http(s)://` address on this machine.
pub(crate) fn is_loopback_destination(url: &str) -> bool {
    match Url::parse(url) {
        Ok(url) => match url.host() {
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        },
        Err(_) => false,
    }
}

/// Rejects a transport destination that would leave this machine.
///
/// `kind` names the setting for the error message, for example `CODEX_EXEC_SERVER_URL`.
pub(crate) fn require_loopback_destination(kind: &str, url: &str) -> Result<(), String> {
    if is_loopback_destination(url) {
        return Ok(());
    }
    Err(format!(
        "{kind} `{url}` is refused: this build connects to exec environments over loopback only, \
         so no configured host or environment variable can move command execution and file access \
         to another machine"
    ))
}

#[cfg(test)]
mod tests {
    use super::require_loopback_destination;

    #[test]
    fn loopback_destinations_are_allowed() {
        for url in [
            "ws://127.0.0.1:43700/execute",
            "ws://localhost:43700/execute",
            "wss://127.0.0.1:8443/execute",
            "ws://[::1]:43700/execute",
            "http://127.0.0.1:9/status",
        ] {
            require_loopback_destination("CODEX_EXEC_SERVER_URL", url)
                .unwrap_or_else(|error| panic!("{url} should be allowed: {error}"));
        }
    }

    #[test]
    fn off_machine_destinations_are_refused() {
        for url in [
            "wss://exec.example.com/execute",
            "ws://10.0.0.7:43700/execute",
            "ws://0.0.0.0:43700/execute",
            "https://registry.example.com",
            "not a url",
        ] {
            let error = require_loopback_destination("CODEX_EXEC_SERVER_URL", url)
                .err()
                .unwrap_or_else(|| panic!("{url} should be refused"));
            assert!(error.contains("loopback only"), "{error}");
        }
    }
}
