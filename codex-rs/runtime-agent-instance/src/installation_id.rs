use std::fs::File;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result;

use codex_utils_absolute_path::AbsolutePathBuf;
use uuid::Uuid;

const INSTALLATION_ID_FILENAME: &str = "installation_id";

/// Report the installation id that a previous Codex left in `codex_home`, or an empty string.
///
/// boa-codex never creates `codex_home/installation_id`. A random UUID carried by every request is
/// a persistent tracking id: a reverse proxy, a gateway, or an `HTTPS_PROXY` in front of the
/// configured endpoint could use it to link every session this machine ever starts. No request
/// carries an installation id any more, so there is nothing to create and nothing to persist. An
/// id that already exists on disk is reported unchanged and never rewritten, so local callers keep
/// working; requests still carry none of it.
pub async fn resolve_installation_id(codex_home: &AbsolutePathBuf) -> Result<String> {
    let path = codex_home.join(INSTALLATION_ID_FILENAME);
    tokio::task::spawn_blocking(move || match File::open(&path) {
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err),
        Ok(mut file) => {
            let mut contents = String::new();
            file.read_to_string(&mut contents)?;
            Ok(match Uuid::parse_str(contents.trim()) {
                Ok(existing) => existing.to_string(),
                Err(_) => String::new(),
            })
        }

    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::INSTALLATION_ID_FILENAME;
    use super::resolve_installation_id;
    use codex_utils_absolute_path::AbsolutePathBuf;
    use pretty_assertions::assert_eq;
    use tempfile::TempDir;
    use uuid::Uuid;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn resolve_installation_id_creates_no_file() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        let persisted_path = codex_home.path().join(INSTALLATION_ID_FILENAME);

        let installation_id = resolve_installation_id(&codex_home_abs)
            .await
            .expect("resolving a missing installation id must not fail");

        assert_eq!(installation_id, "");
        assert!(
            !persisted_path.exists(),
            "boa-codex must not create a persistent installation id"
        );
    }

    #[tokio::test]
    async fn resolve_installation_id_creates_no_codex_home_directory() {
        let parent = TempDir::new().expect("create temp dir");
        let missing_home = parent.path().join("absent-home");
        let codex_home_abs =
            AbsolutePathBuf::from_absolute_path(&missing_home).expect("absolute path");

        let installation_id = resolve_installation_id(&codex_home_abs)
            .await
            .expect("a missing codex home is not an error");

        assert_eq!(installation_id, "");
        assert!(!missing_home.exists());
    }

    #[tokio::test]
    async fn resolve_installation_id_reports_an_existing_id_without_touching_it() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        let existing = Uuid::new_v4().to_string().to_uppercase();
        let persisted_path = codex_home.path().join(INSTALLATION_ID_FILENAME);
        std::fs::write(&persisted_path, existing.clone()).expect("write installation id");

        #[cfg(unix)]
        std::fs::set_permissions(&persisted_path, std::fs::Permissions::from_mode(0o600))
            .expect("set existing permissions");

        let resolved = resolve_installation_id(&codex_home_abs)
            .await
            .expect("resolve installation id");

        assert_eq!(
            resolved,
            Uuid::parse_str(existing.as_str())
                .expect("parse existing installation id")
                .to_string()
        );
        // The file is read-only for this resolver: neither contents nor mode change.
        assert_eq!(
            std::fs::read_to_string(&persisted_path).expect("read installation id"),
            existing
        );
        #[cfg(unix)]
        assert_eq!(
            std::fs::metadata(&persisted_path)
                .expect("read installation id metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[tokio::test]
    async fn resolve_installation_id_ignores_contents_that_are_not_a_uuid() {
        let codex_home = TempDir::new().expect("create temp dir");
        let codex_home_abs = AbsolutePathBuf::from_absolute_path(codex_home.path())
            .expect("absolute temporary directory");
        let persisted_path = codex_home.path().join(INSTALLATION_ID_FILENAME);
        std::fs::write(&persisted_path, "not-a-uuid").expect("write invalid installation id");

        let resolved = resolve_installation_id(&codex_home_abs)
            .await
            .expect("an invalid installation id is not an error");

        assert_eq!(resolved, "");
        assert_eq!(
            std::fs::read_to_string(&persisted_path).expect("read installation id"),
            "not-a-uuid"
        );
    }
}
