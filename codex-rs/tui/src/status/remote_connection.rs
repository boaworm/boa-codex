//! Formats connection metadata and notices, preserving unavailable server versions as absent.

use crate::AppServerTarget;
use crate::update_versions::ServerVersionNoticeKind;
use sha2::Digest;
use sha2::Sha256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteConnectionStatus {
    pub(crate) address: String,
    pub(crate) version: Option<String>,
    pub(crate) is_local_daemon: bool,
    pub(crate) is_managed_daemon: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerVersionNotice {
    pub(crate) message: String,
}

/// Local patch: the app-server always runs in this process, so there is no out-of-process
/// connection to describe.
pub(crate) fn remote_connection_status_value(
    _app_server_target: &AppServerTarget,
    _server_version: Option<&str>,
) -> Option<RemoteConnectionStatus> {
    None
}

pub(crate) fn server_version_notice(client: &str, server: Option<&str>) -> Option<String> {
    let server = server?;
    let comparison = match crate::update_versions::server_version_notice_kind(client, server)? {
        ServerVersionNoticeKind::Older => "older than",
        ServerVersionNoticeKind::Different => "different from",
    };
    Some(format!(
        "A background Codex service is running v{server}, {comparison} your Codex CLI v{client}."
    ))
}

pub(crate) fn server_version_notice_for_tui(
    settings: &codex_config::types::Tui,
    client: &str,
    server: Option<&str>,
) -> Option<String> {
    if settings.show_server_version_notice {
        server_version_notice(client, server)
    } else {
        None
    }
}

fn hash_identity_part(hasher: &mut Sha256, tag: &[u8], value: &[u8]) {
    hasher.update(tag);
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

pub(crate) fn server_version_notice_key(
    server_home: Option<&str>,
    client: &str,
    server: Option<&str>,
) -> Option<String> {
    let server = server?;
    server_version_notice(client, Some(server))?;
    let mut hasher = Sha256::new();
    if let Some(server_home) = server_home {
        hash_identity_part(&mut hasher, b"server-home:", server_home.as_bytes());
    }
    hash_identity_part(&mut hasher, b"embedded:", b"");
    Some(format!("{:x}:{client}-{server}", hasher.finalize()))
}

pub(crate) fn pending_server_version_notice(
    settings: &codex_config::types::Tui,
    server_home: Option<&str>,
    client: &str,
    server: Option<&str>,
    last_shown: Option<&str>,
) -> Option<(ServerVersionNotice, String)> {
    let message = server_version_notice_for_tui(settings, client, server)?;
    let notice = ServerVersionNotice { message };
    let key = server_version_notice_key(server_home, client, server)?;
    (last_shown != Some(key.as_str())).then_some((notice, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn embedded_sessions_have_no_connection_status() {
        assert_eq!(
            remote_connection_status_value(&AppServerTarget::Embedded, Some("1.2.3")),
            None
        );
    }

    #[test]
    fn server_version_notice_uses_client_release_policy() {
        assert_eq!(
            server_version_notice("0.153.0", Some("0.152.1")),
            Some("A background Codex service is running v0.152.1, older than your Codex CLI v0.153.0.".to_string())
        );
        assert_eq!(server_version_notice("0.153.0", Some("0.153.0")), None);
        assert_eq!(
            server_version_notice("0.0.0", Some("0.152.1")),
            Some("A background Codex service is running v0.152.1, different from your Codex CLI v0.0.0.".to_string())
        );
        assert_eq!(server_version_notice("0.153.0", /*server*/ None), None);
        assert_eq!(
            server_version_notice("0.153.0-alpha.10", Some("0.153.0-alpha.9")),
            Some("A background Codex service is running v0.153.0-alpha.9, older than your Codex CLI v0.153.0-alpha.10.".to_string())
        );
        for server in ["0.153.0-alpha.10", "0.153.0-alpha.11", "0.153.0"] {
            assert_eq!(
                server_version_notice("0.153.0-alpha.10", Some(server)),
                None
            );
        }
        assert_eq!(
            server_version_notice("0.155.0-alpha.12", Some("0.156.0")),
            Some("A background Codex service is running v0.156.0, different from your Codex CLI v0.155.0-alpha.12.".to_string())
        );
    }

    #[test]
    fn notice_key_identifies_server_home() {
        let key = |server_home| server_version_notice_key(server_home, "0.153.0", Some("0.152.0"));
        assert_eq!(key(Some("/a")), key(Some("/a")));
        assert_ne!(key(Some("/a")), key(Some("/b")));
        assert_ne!(key(Some("/aunix:/b")), key(Some("/a")));
    }
}
