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

/// boa-codex: a request for files and the network together used to grant the files and drop
/// the network without a word, so the model went on as if it had the network, and every
/// command after that failed with what looked like a DNS fault. The whole request is refused,
/// and the model is told that nothing was granted and what to do instead.
#[test]
fn a_session_request_with_network_is_refused_as_a_whole() {
    let network = || {
        Some(codex_protocol::models::NetworkPermissions {
            enabled: Some(true),
        })
    };

    let mut with_files = request(&[], &["/work/project/cache"]);
    with_files.network = network();
    let message = refuse_session_network(&mut with_files).expect_err("refused");
    assert!(
        message.contains("network access cannot be requested for the session")
            && message.contains("Nothing in this request was granted"),
        "{message}"
    );

    let mut network_only = RequestPermissionProfile {
        network: network(),
        ..Default::default()
    };
    let message = refuse_session_network(&mut network_only).expect_err("refused");
    assert!(
        message.contains("approved one command at a time")
            && !message.contains("Nothing in this request was granted"),
        "a request for the network alone has nothing else to ask again for: {message}"
    );

    let mut files_only = request(&[], &["/work/project/cache"]);
    let expected = files_only.clone();
    assert_eq!(refuse_session_network(&mut files_only), Ok(()));
    assert_eq!(files_only, expected);

    let mut network_off = request(&[], &["/work/project/cache"]);
    network_off.network = Some(codex_protocol::models::NetworkPermissions {
        enabled: Some(false),
    });
    assert_eq!(refuse_session_network(&mut network_off), Ok(()));
    assert_eq!(
        network_off, expected,
        "an entry that asks for no network is dropped"
    );
}
