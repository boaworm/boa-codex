//! Private file creation for trace bundles.
//!
//! A rollout trace bundle contains full request bodies, tool output and model output. The
//! `CODEX_ROLLOUT_TRACE_ROOT` switch only names a directory, so the files it writes must not
//! land in the world-readable default that the process umask would otherwise give them.

use std::fs::DirBuilder;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Write;
use std::path::Path;

/// Creates `path` and its missing parents for this user only (`0700` on Unix).
///
/// An existing directory is accepted; tightening a directory that already had contents is not
/// attempted, because the trace writer only creates a bundle directory it does not own.
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(0o700);
        match builder.create(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(err) => Err(err),
        }
    }
    #[cfg(not(unix))]
    {
        DirBuilder::new().recursive(true).create(path)
    }
}

/// Creates a new file for this user only (`0600` on Unix), failing when it already exists.
pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        File::create_new(path)
    }
}

/// Writes `contents` to `path` with this-user-only permissions (`0600` on Unix).
///
/// A pre-existing file is replaced and re-secured, so a bundle rewritten in place cannot keep
/// permissions that were set by an earlier umask.
pub(crate) fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = match create_private_file(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let file = OpenOptions::new().write(true).create(true).truncate(true).open(path)?;
            restrict_existing_file(&file)?;
            file
        }
        Err(err) => return Err(err),
    };
    file.write_all(contents)?;
    file.flush()
}

#[cfg(unix)]
fn restrict_existing_file(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    file.set_permissions(std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_existing_file(_file: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::create_private_dir;
    use super::create_private_file;
    use super::write_private_file;

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path)
            .expect("path should exist")
            .permissions()
            .mode()
            & 0o777
    }

    #[test]
    fn bundle_paths_are_private_to_the_user() {
        let root = TempDir::new().expect("tempdir");
        let bundle = root.path().join("bundle");
        create_private_dir(&bundle).expect("create bundle dir");
        create_private_dir(&bundle.join("payloads")).expect("create payloads dir");
        create_private_file(&bundle.join("raw.jsonl")).expect("create event log");
        write_private_file(&bundle.join("manifest.json"), b"{}").expect("write manifest");

        assert_eq!(mode(&bundle), 0o700);
        assert_eq!(mode(&bundle.join("payloads")), 0o700);
        assert_eq!(mode(&bundle.join("raw.jsonl")), 0o600);
        assert_eq!(mode(&bundle.join("manifest.json")), 0o600);
    }

    #[test]
    fn rewriting_a_manifest_keeps_it_private() {
        let root = TempDir::new().expect("tempdir");
        let manifest = root.path().join("manifest.json");
        std::fs::write(&manifest, b"{}").expect("seed a shared manifest");
        write_private_file(&manifest, b"{\"replaced\":true}").expect("rewrite manifest");
        assert_eq!(mode(&manifest), 0o600);
        assert_eq!(
            std::fs::read_to_string(&manifest).expect("read manifest"),
            "{\"replaced\":true}"
        );
    }
}
