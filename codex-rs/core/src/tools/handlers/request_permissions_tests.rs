use super::*;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::request_permissions::RequestPermissionProfile;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;
use std::path::PathBuf;

/// A request for these paths, as `request_permissions` leaves them after resolving.
fn request(read: &[&str], write: &[&str]) -> RequestPermissionProfile {
    let paths = |list: &[&str]| -> Option<Vec<AbsolutePathBuf>> {
        (!list.is_empty()).then(|| {
            list.iter()
                .map(|path| AbsolutePathBuf::from_absolute_path(path).expect("absolute path"))
                .collect()
        })
    };
    RequestPermissionProfile::from(AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            paths(read),
            paths(write),
        )),
        ..Default::default()
    })
}

/// The confinement of a session launched in `/work/project`, whose user's home is
/// `/users/someone`. Given to the check as an argument, because installing a confinement
/// would change every other test in this binary.
fn too_broad(path: &Path) -> bool {
    codex_protocol::cwd_confinement::too_broad_write_target_with(
        path,
        Some(PathBuf::from("/users/someone")),
        &[PathBuf::from("/work/project")],
    )
}

/// The refusal this request would get, with the confinement above.
fn refused(request: &RequestPermissionProfile) -> Option<String> {
    broad_write_target(request.file_system.as_ref(), too_broad)
}

#[test]
fn a_request_to_write_the_whole_machine_is_not_askable() {
    // A file the command could not write: what the user is being asked about.
    assert_eq!(refused(&request(&[], &["/work/project/src/a.rs"])), None);
    // The root, the home directory, a folder above the launch directory, and everything
    // directly below the root.
    for broad in [
        "/",
        "/users",
        "/users/someone",
        "/work",
        "/work/project",
        "/tmp",
    ] {
        assert_eq!(
            refused(&request(&[], &[broad])).as_deref(),
            Some(broad),
            "writing {broad} is not a permission a user can answer for"
        );
    }
    // A read of the same path is not this check's business: the confinement narrows reads
    // on its own, and the folder answer exists for them.
    assert_eq!(refused(&request(&["/users/someone"], &[])), None);
    // A folder below the home directory is a request the user can judge, and it is what
    // `mkdir -p` needs; the rule is about the top of the tree, not about every directory.
    assert_eq!(refused(&request(&[], &["/users/someone/.ssh"])), None);
}

/// A request for `:root`, which is the whole filesystem in another spelling.
fn special_root(access: FileSystemAccessMode) -> RequestPermissionProfile {
    RequestPermissionProfile::from(AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry::new(
                FileSystemPath::Special {
                    value: FileSystemSpecialPath::Root,
                },
                access,
            )],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    })
}

#[test]
fn the_whole_filesystem_as_a_special_path_is_refused_too() {
    assert_eq!(
        refused(&special_root(FileSystemAccessMode::Write)).as_deref(),
        Some("the whole filesystem")
    );

    // Reading `:root` is the usual "read everything" answer, which the user may give.
    assert_eq!(refused(&special_root(FileSystemAccessMode::Read)), None);
}
