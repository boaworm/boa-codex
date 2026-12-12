//! boa-codex: the Codex home holds the credentials of this user and what the other sessions
//! said. Nothing else on the machine may read it.
//!
//! The confinement keeps a confined command from reading these paths. This module is the other
//! half: the modes, so that a second account on this host - or a process that was never
//! confined at all, like an MCP server or a hook - cannot read them either.

use std::io;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::cwd_confinement::codex_home_secret_paths;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path::OWNER_ONLY_DIR_MODE;
use codex_utils_path::OWNER_ONLY_FILE_MODE;
use codex_utils_path::set_owner_only_mode;

/// The folders of the Codex home whose contents are of the same kind as the folder itself:
/// rollouts, memories, logs and credentials, all of them private.
const SECRET_FOLDERS: &[&str] = &[
    "sessions",
    "archived_sessions",
    "secrets",
    "log",
    "memories",
    "memories_v2",
];

/// Files that are not denied to a confined command but are nobody else's business either, so
/// that a home left behind by an older Codex is repaired here as well.
const PRIVATE_FILES: &[&str] = &["installation_id"];

/// The same for a folder and what is in it. `shell_snapshots` is not on the deny list, because
/// the sandboxed shell sources its session's snapshot before it runs the model's command — but a
/// confined command runs as this user, so an owner-only mode does not stop it, while another
/// account on this host is kept out of what a login shell exported.
const PRIVATE_FOLDERS: &[&str] = &["shell_snapshots"];

/// Create the Codex home when it is missing and make it, and everything in it that is not
/// meant to be shared, readable by the owner alone: the folder `0700`, every secret file
/// `0600`, every secret folder `0700`.
///
/// The folder is what closes the door: a file that some tool creates here later with the
/// umask's mode is still behind it. The files are set as well, because an older Codex left
/// several of them `0644`, and where a filesystem serves paths on its own (an NFS export, a
/// mounted image) the parent directory may not be part of the view.
///
/// A path that is not there is skipped; the code that creates it gives it the mode it needs.
/// The first failure is returned for the caller to log: a home whose modes cannot be changed,
/// because it belongs to another user or whose filesystem has no modes, must not stop Codex.
pub(crate) fn restrict_codex_home_to_owner(codex_home: &AbsolutePathBuf) -> io::Result<()> {
    let home = codex_home.as_path();
    std::fs::create_dir_all(home)?;
    set_owner_only_mode(home, OWNER_ONLY_DIR_MODE)?;

    for path in secret_paths(codex_home) {
        // A symbolic link is left alone: the mode worth setting is the mode of a file of this
        // home, not the mode of whatever a link here happens to point at.
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let mode = if metadata.is_dir() {
            OWNER_ONLY_DIR_MODE
        } else {
            OWNER_ONLY_FILE_MODE
        };
        match set_owner_only_mode(&path, mode) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// The secret entries of `codex_home` and what is inside the secret folders, one folder deep so
/// that the rollouts under `sessions/<date>/` are covered as well.
///
/// Two listings of a folder and no more: a home with ten thousand rollouts costs one listing of
/// each date folder, not a walk of the tree, because the startup of a session is not the moment
/// to catalogue a user's history.
fn secret_paths(codex_home: &AbsolutePathBuf) -> Vec<PathBuf> {
    let mut paths = codex_home_secret_paths(codex_home)
        .into_iter()
        .map(AbsolutePathBuf::into_path_buf)
        .collect::<Vec<_>>();
    paths.extend(PRIVATE_FILES.iter().map(|name| codex_home.as_path().join(name)));
    for folder in PRIVATE_FOLDERS {
        let folder = codex_home.as_path().join(folder);
        paths.extend(children(&folder).into_iter().map(|(child, _is_dir)| child));
        paths.push(folder);
    }
    for folder in SECRET_FOLDERS {
        for (path, is_dir) in children(&codex_home.as_path().join(folder)) {
            if is_dir {
                paths.extend(children(&path).into_iter().map(|(child, _)| child));
            }
            paths.push(path);
        }
    }
    paths
}

/// The entries of `folder` and whether each is a folder itself; nothing when it cannot be read.
///
/// `read_dir` does not follow a symbolic link, and `DirEntry::file_type` says what the entry is
/// rather than what it points at, so a link in the home is never walked into.
fn children(folder: &Path) -> Vec<(PathBuf, bool)> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let is_dir = entry.file_type().ok()?.is_dir();
            Some((entry.path(), is_dir))
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode_of(path: &Path) -> u32 {
        std::fs::metadata(path)
            .unwrap_or_else(|err| panic!("metadata {}: {err}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    fn home_in(dir: &Path) -> AbsolutePathBuf {
        let home = dir.join(".codex");
        std::fs::create_dir(&home).expect("create codex home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755))
            .expect("open codex home");
        AbsolutePathBuf::from_absolute_path(home.canonicalize().expect("canonical home"))
            .expect("absolute home")
    }

    /// A home written by an older Codex: the folder world-readable, the credentials next to it
    /// too, the databases world-readable, and one file that nobody has a reason to hide.
    #[test]
    fn the_home_and_its_secrets_become_owner_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = home_in(dir.path());
        let home = codex_home.as_path();
        std::fs::write(home.join("auth.json"), "{}").expect("auth.json");
        std::fs::write(home.join("state_5.sqlite"), "rows").expect("state db");
        std::fs::write(home.join("state_5.sqlite-wal"), "rows").expect("state wal");
        std::fs::write(home.join("installation_id"), "uuid").expect("installation id");
        std::fs::write(home.join("config.toml"), "").expect("config.toml");
        std::fs::create_dir_all(home.join("log")).expect("log dir");
        std::fs::write(home.join("log/logs_2.sqlite"), "rows").expect("logs db");
        std::fs::create_dir_all(home.join("secrets")).expect("secrets dir");
        std::fs::write(home.join("secrets/gateway_oauth.json"), "{}").expect("gateway token");
        std::fs::create_dir_all(home.join("sessions/2026-12-11")).expect("sessions");
        std::fs::write(home.join("sessions/2026-12-11/rollout-1.jsonl"), "{}").expect("rollout");
        std::fs::create_dir_all(home.join("shell_snapshots")).expect("snapshots");
        std::fs::write(home.join("shell_snapshots/thread.1.sh"), "export A=1").expect("snapshot");
        // Files readable by everyone, folders traversable by everyone: what an older Codex
        // leaves behind. A folder without its execute bit would hide its children from the sweep
        // below, which is not what a used home looks like.
        for path in [
            "auth.json",
            "state_5.sqlite",
            "state_5.sqlite-wal",
            "installation_id",
            "config.toml",
            "log/logs_2.sqlite",
            "secrets/gateway_oauth.json",
            "sessions/2026-12-11/rollout-1.jsonl",
            "shell_snapshots/thread.1.sh",
        ] {
            std::fs::set_permissions(home.join(path), std::fs::Permissions::from_mode(0o644))
                .expect("widen file mode");
        }
        for path in ["log", "secrets", "sessions", "sessions/2026-12-11", "shell_snapshots"] {
            std::fs::set_permissions(home.join(path), std::fs::Permissions::from_mode(0o755))
                .expect("widen folder mode");
        }

        restrict_codex_home_to_owner(&codex_home).expect("restrict home");

        assert_eq!(mode_of(home), 0o700);
        assert_eq!(mode_of(&home.join("auth.json")), 0o600);
        assert_eq!(mode_of(&home.join("state_5.sqlite")), 0o600);
        assert_eq!(mode_of(&home.join("state_5.sqlite-wal")), 0o600);
        assert_eq!(mode_of(&home.join("installation_id")), 0o600);
        assert_eq!(mode_of(&home.join("log")), 0o700);
        assert_eq!(mode_of(&home.join("log/logs_2.sqlite")), 0o600);
        assert_eq!(mode_of(&home.join("secrets")), 0o700);
        assert_eq!(mode_of(&home.join("secrets/gateway_oauth.json")), 0o600);
        assert_eq!(mode_of(&home.join("sessions")), 0o700);
        assert_eq!(mode_of(&home.join("sessions/2026-12-11")), 0o700);
        assert_eq!(mode_of(&home.join("sessions/2026-12-11/rollout-1.jsonl")), 0o600);
        // The snapshot folder is not denied to a confined command, but what a login shell
        // exported into it is still not another account's to read.
        assert_eq!(mode_of(&home.join("shell_snapshots")), 0o700);
        assert_eq!(mode_of(&home.join("shell_snapshots/thread.1.sh")), 0o600);
        // Nothing else is touched: `config.toml` is not a secret, and Codex is not the owner
        // of the tools that may read it.
        assert_eq!(mode_of(&home.join("config.toml")), 0o644);

        // Doing it twice changes nothing else.
        restrict_codex_home_to_owner(&codex_home).expect("restrict home again");
        assert_eq!(mode_of(home), 0o700);
    }

    /// A home that has never been used gets a private folder and no complaint about the files
    /// that are not in it yet.
    #[test]
    fn an_empty_home_is_made_private_without_creating_anything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = home_in(dir.path());

        restrict_codex_home_to_owner(&codex_home).expect("restrict home");

        assert_eq!(mode_of(codex_home.as_path()), 0o700);
        assert_eq!(
            std::fs::read_dir(codex_home.as_path())
                .expect("read home")
                .count(),
            0
        );
    }

    /// A link in a secret folder is not a secret file of this home: the mode worth setting is
    /// the mode of a file of the home, and what the link points at is not Codex's to change.
    #[test]
    fn a_symbolic_link_in_a_secret_folder_is_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = home_in(dir.path());
        let outside = dir.path().join("elsewhere.log");
        std::fs::write(&outside, "not codex's").expect("file outside the home");
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644))
            .expect("widen the outside file");
        std::fs::create_dir_all(codex_home.as_path().join("log")).expect("log dir");
        let link = codex_home.as_path().join("log").join("tui.log");
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");

        restrict_codex_home_to_owner(&codex_home).expect("restrict home");

        assert_eq!(mode_of(&outside), 0o644, "the target is not Codex's file");
        assert_eq!(
            std::fs::read_link(&link).expect("the link is still a link"),
            outside
        );
        assert_eq!(mode_of(&codex_home.as_path().join("log")), 0o700);
    }
}
