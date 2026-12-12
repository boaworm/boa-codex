use super::effective_file_system_sandbox_policy;
use super::intersect_permission_profiles_with_context;
use super::materialize_additional_permissions_with_context;
use super::merge_file_system_policy_with_additional_permissions;
use super::normalize_additional_permissions;
use super::normalize_additional_permissions_with_context;
use super::should_require_platform_sandbox;
use codex_protocol::models::AdditionalPermissionProfile as PermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::NetworkPermissions;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSandboxPolicyContext;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use dunce::canonicalize;
use pretty_assertions::assert_eq;
use std::path::Path;
use tempfile::TempDir;

#[cfg(unix)]
fn symlink_dir(original: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(original, link)
}

fn intersect_permission_profiles_with_local_cwd(
    requested: PermissionProfile,
    granted: PermissionProfile,
    cwd: &Path,
) -> PermissionProfile {
    let cwd = PathUri::from_host_native_path(cwd).expect("cwd URI");
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: None,
    };
    intersect_permission_profiles_with_context(requested, granted, &context)
}

#[test]
fn full_access_restricted_policy_skips_platform_sandbox_when_network_is_enabled() {
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::Root,
        },
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    assert_eq!(
        should_require_platform_sandbox(
            &policy,
            NetworkSandboxPolicy::Enabled,
            /*has_managed_network_requirements*/ false
        ),
        false
    );
}

#[test]
fn root_write_policy_with_carveouts_still_uses_platform_sandbox() {
    let blocked = AbsolutePathBuf::resolve_path_against_base(
        "blocked",
        std::env::current_dir().expect("current dir"),
    );
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    assert_eq!(
        should_require_platform_sandbox(
            &policy,
            NetworkSandboxPolicy::Enabled,
            /*has_managed_network_requirements*/ false
        ),
        true
    );
}

#[test]
fn full_access_restricted_policy_still_uses_platform_sandbox_for_restricted_network() {
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::Root,
        },
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    assert_eq!(
        should_require_platform_sandbox(
            &policy,
            NetworkSandboxPolicy::Restricted,
            /*has_managed_network_requirements*/ false
        ),
        true
    );
}

#[test]
fn normalize_additional_permissions_preserves_network() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let path = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let permissions = normalize_additional_permissions(PermissionProfile {
        network: Some(NetworkPermissions {
            enabled: Some(true),
        }),
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![path.clone()]),
            Some(vec![path.clone()]),
        )),
    })
    .expect("permissions");

    assert_eq!(
        permissions.network,
        Some(NetworkPermissions {
            enabled: Some(true),
        })
    );
    assert_eq!(
        permissions.file_system,
        Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![path.clone()]),
            Some(vec![path]),
        ))
    );
}

#[test]
fn normalize_additional_permissions_only_checks_convention_with_context() {
    let windows_path = PathUri::parse("file:///C:/workspace/out").expect("Windows path URI");
    let permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry::new(
                FileSystemPath::Path { path: windows_path },
                FileSystemAccessMode::Write,
            )],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        normalize_additional_permissions(permissions.clone()).expect("context-free permissions"),
        permissions
    );

    let cwd = PathUri::parse("file:///workspace").expect("POSIX cwd URI");
    let workspace_roots = [cwd.clone()];
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: &workspace_roots,
        user_home_dir: None,
        temporary_directories: None,
    };
    assert!(
        normalize_additional_permissions_with_context(permissions.clone(), &context).is_err(),
        "context-aware normalization should reject mismatched conventions"
    );

    let cwd = LegacyAppPathString::from_string(
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\workspace",
    )
    .to_path_uri(PathConvention::Windows)
    .expect("opaque Windows cwd");
    assert!(cwd.is_opaque(), "volume GUID cwd should stay opaque");
    let workspace_roots = [cwd.clone()];
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: &workspace_roots,
        user_home_dir: None,
        temporary_directories: None,
    };

    assert_eq!(
        normalize_additional_permissions_with_context(permissions.clone(), &context)
            .expect("absolute path with opaque cwd"),
        permissions
    );
}

#[cfg(unix)]
#[test]
fn normalize_additional_permissions_preserves_symlinked_write_paths() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let real_root = temp_dir.path().join("real");
    let link_root = temp_dir.path().join("link");
    let write_dir = real_root.join("write");
    std::fs::create_dir_all(&write_dir).expect("create write dir");
    symlink_dir(&real_root, &link_root).expect("create symlinked root");

    let link_write_dir =
        AbsolutePathBuf::from_absolute_path(link_root.join("write")).expect("link write dir");
    let permissions = normalize_additional_permissions(PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![]),
            Some(vec![link_write_dir]),
        )),
        ..Default::default()
    })
    .expect("permissions");

    assert_eq!(
        permissions.file_system,
        Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![]),
            Some(vec![
                AbsolutePathBuf::from_absolute_path(link_root.join("write"))
                    .expect("link write dir"),
            ]),
        ))
    );
}

#[test]
fn normalize_additional_permissions_rejects_glob_read_grants() {
    let err = normalize_additional_permissions(PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry {
                path: FileSystemPath::GlobPattern {
                    pattern: "**/*.env".to_string(),
                },
                access: FileSystemAccessMode::Read,
                missing_path_behavior: None,
            }],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    })
    .expect_err("read glob permissions are unsupported");

    assert_eq!(
        err,
        "glob file system permissions only support deny-read entries"
    );
}

/// boa-codex: a read entry is granted where its name opens, so the location a symlink
/// opens becomes an entry of its own. That is what the sandbox enforces and what the
/// prompt shows next to the name the command asked for; an entry whose name is already
/// the real location leaves the profile as it was.
#[cfg(unix)]
#[test]
fn normalize_additional_permissions_adds_the_target_of_a_symlinked_read_path() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let base = canonicalize(temp_dir.path()).expect("canonical temp dir");
    let outside = base.join("outside");
    let keys = base.join("keys");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    symlink_dir(&outside, &keys).expect("create symlinked keys");

    let cwd = PathUri::from_host_native_path(&base).expect("cwd URI");
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: None,
    };
    let read_paths = |permissions: &PermissionProfile| -> Vec<std::path::PathBuf> {
        permissions
            .file_system
            .iter()
            .flat_map(|file_system| file_system.entries.iter())
            .filter(|entry| entry.access == FileSystemAccessMode::Read)
            .filter_map(|entry| match &entry.path {
                FileSystemPath::Path { path } => Some(path.to_abs_path().ok()?.into_path_buf()),
                _ => None,
            })
            .collect()
    };
    let requested = |paths: Vec<AbsolutePathBuf>| PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(paths),
            /*write*/ None,
        )),
        ..Default::default()
    };

    let normalized = normalize_additional_permissions_with_context(
        requested(vec![
            AbsolutePathBuf::from_absolute_path(&keys).expect("keys path"),
        ]),
        &context,
    )
    .expect("normalized permissions");
    assert_eq!(
        read_paths(&normalized),
        vec![keys.clone(), outside.clone()],
        "the name asked for, then the location it opens"
    );
    // Normalizing again changes nothing: the location is already an entry.
    assert_eq!(
        normalize_additional_permissions_with_context(normalized.clone(), &context)
            .expect("normalized again"),
        normalized
    );

    // A name that is already the real location keeps the profile as it was.
    let ordinary = requested(vec![
        AbsolutePathBuf::from_absolute_path(&outside).expect("outside path"),
    ]);
    assert_eq!(
        normalize_additional_permissions_with_context(ordinary.clone(), &context)
            .expect("ordinary normalized"),
        ordinary
    );
}

/// boa-codex: writes are refused across a symlink component rather than followed, so a
/// write entry keeps the name it was given.
#[cfg(unix)]
#[test]
fn normalize_additional_permissions_adds_nothing_for_a_symlinked_write_path() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let base = canonicalize(temp_dir.path()).expect("canonical temp dir");
    let outside = base.join("outside");
    let keys = base.join("keys");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    symlink_dir(&outside, &keys).expect("create symlinked keys");

    let cwd = PathUri::from_host_native_path(&base).expect("cwd URI");
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: None,
    };
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![
                AbsolutePathBuf::from_absolute_path(&keys).expect("keys path"),
            ]),
        )),
        ..Default::default()
    };

    assert_eq!(
        normalize_additional_permissions_with_context(requested.clone(), &context)
            .expect("normalized permissions"),
        requested
    );
}

#[test]
fn normalize_additional_permissions_preserves_deny_globs() {
    let permissions = normalize_additional_permissions(PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry {
                path: FileSystemPath::GlobPattern {
                    pattern: "**/*.env".to_string(),
                },
                access: FileSystemAccessMode::Deny,
                missing_path_behavior: None,
            }],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        }),
        ..Default::default()
    })
    .expect("deny glob permissions are supported");

    assert_eq!(
        permissions,
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![FileSystemSandboxEntry {
                    path: FileSystemPath::GlobPattern {
                        pattern: "**/*.env".to_string(),
                    },
                    access: FileSystemAccessMode::Deny,
                    missing_path_behavior: None,
                }],
                glob_scan_max_depth: std::num::NonZeroUsize::new(2),
            }),
            ..Default::default()
        }
    );
}

#[test]
fn normalize_additional_permissions_drops_empty_nested_profiles() {
    let permissions = normalize_additional_permissions(PermissionProfile {
        network: Some(NetworkPermissions { enabled: None }),
        file_system: Some(FileSystemPermissions::default()),
    })
    .expect("permissions");

    assert_eq!(permissions, PermissionProfile::default());
}

#[test]
fn materialize_additional_permissions_preserves_authority_and_constraints() {
    use FileSystemAccessMode::Deny;
    use FileSystemAccessMode::Read;
    use FileSystemAccessMode::Write;

    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let home = PathUri::from_host_native_path("~").expect("host home");
    let cwd_uri = PathUri::from(cwd.clone());
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd_uri,
        workspace_roots: std::slice::from_ref(&cwd_uri),
        user_home_dir: Some(&home),
        temporary_directories: None,
    };
    let project_path = |subpath: &str| FileSystemPath::Special {
        value: FileSystemSpecialPath::project_roots(Some(subpath.to_owned())),
    };
    let deny_glob = |pattern: String| {
        FileSystemSandboxEntry::new(FileSystemPath::GlobPattern { pattern }, Deny)
    };
    let profile = |entries| PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries,
            glob_scan_max_depth: std::num::NonZeroUsize::new(/*n*/ 3),
        }),
        ..Default::default()
    };
    let reopened = FileSystemSandboxEntry::new(cwd.join("private/reopened").into(), Write);
    let requested = profile(vec![
        FileSystemSandboxEntry::new(project_path("."), Write),
        FileSystemSandboxEntry::new(project_path("private"), Deny),
        FileSystemSandboxEntry::skip_missing_path(project_path("readonly"), Read),
        FileSystemSandboxEntry::new(project_path("private/reopened"), Write),
        reopened.clone(),
        deny_glob("**/*.env".to_owned()),
        deny_glob("~".to_owned()),
        deny_glob("~/private/*.env".to_owned()),
    ]);
    let expected = profile(vec![
        FileSystemSandboxEntry::new(cwd.clone().into(), Write),
        FileSystemSandboxEntry::new(cwd.join("private").into(), Deny),
        FileSystemSandboxEntry::skip_missing_path(cwd.join("readonly").into(), Read),
        reopened,
        deny_glob(cwd.join("**/*.env").to_string_lossy().into_owned()),
        deny_glob(home.inferred_native_path_string()),
        deny_glob(
            home.join("private/*.env")
                .expect("home-relative deny glob")
                .inferred_native_path_string(),
        ),
    ]);

    assert_eq!(
        materialize_additional_permissions_with_context(requested, &context)
            .expect("materialized permissions"),
        expected
    );
}

#[test]
fn materialize_additional_permissions_ignores_empty_tmpdir_deny() {
    let cwd = PathUri::parse("file:///workspace").expect("cwd URI");
    let workspace_roots = [cwd.clone()];
    let temporary_directories = [];
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: &workspace_roots,
        user_home_dir: None,
        temporary_directories: Some(&temporary_directories),
    };
    let write = FileSystemSandboxEntry::new(
        FileSystemPath::Path { path: cwd.clone() },
        FileSystemAccessMode::Write,
    );
    let permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![
                write.clone(),
                FileSystemSandboxEntry::new(
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::Tmpdir,
                    },
                    FileSystemAccessMode::Deny,
                ),
            ],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        materialize_additional_permissions_with_context(permissions, &context)
            .expect("permissions"),
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![write],
                glob_scan_max_depth: None,
            }),
            ..Default::default()
        }
    );
}

#[test]
fn intersect_permission_profiles_preserves_explicit_empty_requested_reads() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let path = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![]),
            Some(vec![path]),
        )),
        ..Default::default()
    };
    let granted = requested.clone();

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested.clone(), granted, temp_dir.path()),
        requested
    );
}

#[test]
fn intersect_permission_profiles_drops_ungranted_nonempty_path_requests() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let path = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![path]),
            /*write*/ None,
        )),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            requested,
            PermissionProfile::default(),
            temp_dir.path()
        ),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_drops_explicit_empty_reads_without_grant() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let path = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![]),
            Some(vec![path]),
        )),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            requested,
            PermissionProfile::default(),
            temp_dir.path()
        ),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_preserves_parent_relative_project_root_restriction() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let root = AbsolutePathBuf::from_absolute_path(temp_dir.path()).expect("absolute temp dir");
    let cwd = root.join("project");
    let outside_child = root.join("outside/child");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry::new(
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::Root,
                    },
                    FileSystemAccessMode::Write,
                ),
                FileSystemSandboxEntry::new(
                    FileSystemPath::Special {
                        value: FileSystemSpecialPath::project_roots(Some("../outside".to_string())),
                    },
                    FileSystemAccessMode::Read,
                ),
            ],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![outside_child]),
        )),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted, cwd.as_path()),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_preserves_denies_for_unresolved_tmpdir() {
    let cwd = PathUri::parse("file:///workspace").expect("cwd URI");
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: None,
    };
    let write = FileSystemSandboxEntry::new(
        FileSystemPath::Special {
            value: FileSystemSpecialPath::Tmpdir,
        },
        FileSystemAccessMode::Write,
    );
    let deny = FileSystemSandboxEntry::new(
        PathUri::parse("file:///tmp/private").expect("deny").into(),
        FileSystemAccessMode::Deny,
    );
    let profile = |entries| PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries,
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };
    let grant = profile(vec![write.clone()]);
    let grant_with_deny = profile(vec![write, deny]);

    for (requested, granted) in [
        (grant_with_deny.clone(), grant.clone()),
        (grant, grant_with_deny.clone()),
        (grant_with_deny.clone(), grant_with_deny.clone()),
    ] {
        assert_eq!(
            intersect_permission_profiles_with_context(requested, granted, &context),
            grant_with_deny
        );
    }
}

#[test]
fn intersect_permission_profiles_preserves_rooted_first_segment_glob_deny() {
    use FileSystemAccessMode::Deny;
    use FileSystemAccessMode::Write;

    for (cwd_uri, grant_uri, pattern) in [
        ("file:///workspace", "file:///fooX", "/foo*/*"),
        ("file:///workspace", "file:///foo%5Cbar", r"/foo\\*/*"),
        ("file:///C:/workspace", "file:///C:/fooX", r"C:\foo*\*"),
        (
            "file://server/share/workspace",
            "file://server/share/fooX",
            r"\\server\share\foo*\*",
        ),
    ] {
        let cwd = PathUri::parse(cwd_uri).expect("cwd URI");
        let grant_path = PathUri::parse(grant_uri).expect("grant URI");
        let workspace_roots = [cwd.clone()];
        let context = FileSystemSandboxPolicyContext {
            cwd: &cwd,
            workspace_roots: &workspace_roots,
            user_home_dir: None,
            temporary_directories: None,
        };
        let grant_entry =
            FileSystemSandboxEntry::new(FileSystemPath::Path { path: grant_path }, Write);
        let deny_entry = FileSystemSandboxEntry::new(
            FileSystemPath::GlobPattern {
                pattern: pattern.to_string(),
            },
            Deny,
        );
        let profile = |entries| PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries,
                glob_scan_max_depth: None,
            }),
            ..Default::default()
        };

        assert_eq!(
            intersect_permission_profiles_with_context(
                profile(vec![grant_entry.clone(), deny_entry.clone()]),
                profile(vec![grant_entry.clone()]),
                &context,
            ),
            profile(vec![grant_entry, deny_entry]),
            "deny glob should survive for {pattern}",
        );
    }
}

#[test]
fn intersect_permission_profiles_preserves_opaque_child_deny() {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    use FileSystemAccessMode::Deny;
    use FileSystemAccessMode::Write;

    let temp_dir = TempDir::new().expect("create temp dir");
    let root = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    #[cfg(unix)]
    let opaque_name = OsString::from_vec(b"private-\xff".to_vec());
    let deny_path = root.join(opaque_name);
    let requested_write = FileSystemSandboxEntry::new(root.clone().into(), Write);
    let requested_deny = FileSystemSandboxEntry::new(deny_path.into(), Deny);
    let granted_write = FileSystemSandboxEntry::new(root.clone().into(), Write);
    let profile = |entries| PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries,
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            profile(vec![requested_write, requested_deny.clone()]),
            profile(vec![granted_write.clone()]),
            root.as_path(),
        ),
        profile(vec![granted_write, requested_deny])
    );
}

#[test]
fn intersect_permission_profiles_accepts_child_path_granted_for_requested_cwd() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let child = cwd.join("child");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                },
                access: FileSystemAccessMode::Write,
                missing_path_behavior: None,
            }],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![child]),
        )),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted.clone(), cwd.as_path()),
        granted
    );
}

#[test]
fn intersect_permission_profiles_materializes_cwd_grant_for_reuse() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let request_cwd = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("request-cwd"))
        .expect("absolute request cwd");
    let later_cwd = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("later-cwd"))
        .expect("absolute later cwd");
    let cwd_write_permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                },
                access: FileSystemAccessMode::Write,
                missing_path_behavior: None,
            }],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    let intersected = intersect_permission_profiles_with_local_cwd(
        cwd_write_permissions.clone(),
        cwd_write_permissions,
        request_cwd.as_path(),
    );

    assert_eq!(
        intersected,
        PermissionProfile {
            file_system: Some(FileSystemPermissions::from_read_write_roots(
                /*read*/ None,
                Some(vec![request_cwd]),
            )),
            ..Default::default()
        }
    );
    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            PermissionProfile {
                file_system: Some(FileSystemPermissions::from_read_write_roots(
                    /*read*/ None,
                    Some(vec![later_cwd.join("child")]),
                )),
                ..Default::default()
            },
            intersected,
            later_cwd.as_path(),
        ),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_deduplicates_materialized_grants() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd =
        AbsolutePathBuf::from_absolute_path(temp_dir.path().join("cwd")).expect("absolute cwd");
    let permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                    },
                    access: FileSystemAccessMode::Write,
                    missing_path_behavior: None,
                },
                FileSystemSandboxEntry {
                    path: cwd.clone().into(),
                    access: FileSystemAccessMode::Write,
                    missing_path_behavior: None,
                },
            ],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            permissions.clone(),
            permissions,
            cwd.as_path()
        ),
        PermissionProfile {
            file_system: Some(FileSystemPermissions::from_read_write_roots(
                /*read*/ None,
                Some(vec![cwd]),
            )),
            ..Default::default()
        }
    );
}

#[test]
fn intersect_permission_profiles_materializes_cwd_deny_entries() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let request_cwd = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("request-cwd"))
        .expect("absolute request cwd");
    let permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::Root,
                    },
                    access: FileSystemAccessMode::Write,
                    missing_path_behavior: None,
                },
                FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                    },
                    access: FileSystemAccessMode::Deny,
                    missing_path_behavior: None,
                },
            ],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            permissions.clone(),
            permissions,
            request_cwd.as_path()
        ),
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![
                    FileSystemSandboxEntry {
                        path: FileSystemPath::Special {
                            value: FileSystemSpecialPath::Root,
                        },
                        access: FileSystemAccessMode::Write,
                        missing_path_behavior: None,
                    },
                    FileSystemSandboxEntry {
                        path: request_cwd.into(),
                        access: FileSystemAccessMode::Deny,
                        missing_path_behavior: None,
                    },
                ],
                glob_scan_max_depth: None,
            }),
            ..Default::default()
        }
    );
}

#[test]
fn intersect_permission_profiles_drops_deny_entries_without_filesystem_grants() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let secret = cwd.join("secret");
    let requested = PermissionProfile {
        network: Some(NetworkPermissions {
            enabled: Some(true),
        }),
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                    },
                    access: FileSystemAccessMode::Write,
                    missing_path_behavior: None,
                },
                FileSystemSandboxEntry {
                    path: secret.into(),
                    access: FileSystemAccessMode::Deny,
                    missing_path_behavior: None,
                },
            ],
            glob_scan_max_depth: None,
        }),
    };
    let granted = PermissionProfile {
        network: Some(NetworkPermissions {
            enabled: Some(true),
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted.clone(), cwd.as_path()),
        granted
    );
}

#[test]
fn intersect_permission_profiles_rejects_concrete_grants_matched_by_requested_deny_globs() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let env_file = cwd.join(".env");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry {
                    path: FileSystemPath::Special {
                        value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                    },
                    access: FileSystemAccessMode::Write,
                    missing_path_behavior: None,
                },
                FileSystemSandboxEntry {
                    path: FileSystemPath::GlobPattern {
                        pattern: "**/*.env".to_string(),
                    },
                    access: FileSystemAccessMode::Deny,
                    missing_path_behavior: None,
                },
            ],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        }),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![env_file]),
        )),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted, cwd.as_path()),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_materializes_relative_deny_globs_for_reuse() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let request_cwd = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("request-cwd"))
        .expect("absolute request cwd");
    let later_cwd = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("later-cwd"))
        .expect("absolute later cwd");
    let cwd_write = FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
        },
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    };
    let deny_env_files = FileSystemSandboxEntry {
        path: FileSystemPath::GlobPattern {
            pattern: "**/*.env".to_string(),
        },
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    };
    let permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![cwd_write, deny_env_files],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        }),
        ..Default::default()
    };

    let intersected = intersect_permission_profiles_with_local_cwd(
        permissions.clone(),
        permissions,
        request_cwd.as_path(),
    );

    assert_eq!(
        intersected,
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![
                    FileSystemSandboxEntry {
                        path: request_cwd.clone().into(),
                        access: FileSystemAccessMode::Write,
                        missing_path_behavior: None,
                    },
                    FileSystemSandboxEntry {
                        path: FileSystemPath::GlobPattern {
                            pattern: request_cwd.join("**/*.env").to_string_lossy().into_owned(),
                        },
                        access: FileSystemAccessMode::Deny,
                        missing_path_behavior: None,
                    },
                ],
                glob_scan_max_depth: std::num::NonZeroUsize::new(2),
            }),
            ..Default::default()
        }
    );
    assert_eq!(
        intersect_permission_profiles_with_local_cwd(
            PermissionProfile {
                file_system: Some(FileSystemPermissions::from_read_write_roots(
                    /*read*/ None,
                    Some(vec![later_cwd.join("token.env")]),
                )),
                ..Default::default()
            },
            intersected,
            later_cwd.as_path(),
        ),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_drops_broader_cwd_grant_for_requested_child_path() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let child = cwd.join("child");
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![child]),
        )),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
                },
                access: FileSystemAccessMode::Write,
                missing_path_behavior: None,
            }],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted, cwd.as_path()),
        PermissionProfile::default()
    );
}

#[test]
fn intersect_permission_profiles_uses_granted_bounded_glob_scan_depth() {
    let cwd = std::env::current_dir().expect("current dir");
    let root_write = FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::Root,
        },
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    };
    let deny_env_files = FileSystemSandboxEntry {
        path: FileSystemPath::GlobPattern {
            pattern: "**/*.env".to_string(),
        },
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    };
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![root_write.clone(), deny_env_files.clone()],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        }),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![root_write.clone(), deny_env_files],
            glob_scan_max_depth: std::num::NonZeroUsize::new(4),
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted, cwd.as_path()),
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![
                    root_write,
                    FileSystemSandboxEntry {
                        path: FileSystemPath::GlobPattern {
                            pattern: AbsolutePathBuf::resolve_path_against_base(
                                "**/*.env",
                                cwd.as_path()
                            )
                            .to_string_lossy()
                            .into_owned(),
                        },
                        access: FileSystemAccessMode::Deny,
                        missing_path_behavior: None,
                    },
                ],
                glob_scan_max_depth: std::num::NonZeroUsize::new(4),
            }),
            ..Default::default()
        }
    );
}

#[test]
fn intersect_permission_profiles_uses_granted_unbounded_glob_scan_depth() {
    let cwd = std::env::current_dir().expect("current dir");
    let root_write = FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::Root,
        },
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    };
    let deny_env_files = FileSystemSandboxEntry {
        path: FileSystemPath::GlobPattern {
            pattern: "**/*.env".to_string(),
        },
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    };
    let requested = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![root_write.clone(), deny_env_files.clone()],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        }),
        ..Default::default()
    };
    let granted = PermissionProfile {
        file_system: Some(FileSystemPermissions {
            entries: vec![root_write.clone(), deny_env_files],
            glob_scan_max_depth: None,
        }),
        ..Default::default()
    };

    assert_eq!(
        intersect_permission_profiles_with_local_cwd(requested, granted, cwd.as_path()),
        PermissionProfile {
            file_system: Some(FileSystemPermissions {
                entries: vec![
                    root_write,
                    FileSystemSandboxEntry {
                        path: FileSystemPath::GlobPattern {
                            pattern: AbsolutePathBuf::resolve_path_against_base(
                                "**/*.env",
                                cwd.as_path()
                            )
                            .to_string_lossy()
                            .into_owned(),
                        },
                        access: FileSystemAccessMode::Deny,
                        missing_path_behavior: None,
                    },
                ],
                glob_scan_max_depth: None,
            }),
            ..Default::default()
        }
    );
}

#[test]
fn merge_file_system_policy_with_additional_permissions_preserves_unreadable_roots() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let allowed_path = cwd.join("allowed");
    let denied_path = cwd.join("denied");
    let merged_policy = merge_file_system_policy_with_additional_permissions(
        &FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: FileSystemSpecialPath::Root,
                },
                access: FileSystemAccessMode::Read,
                missing_path_behavior: None,
            },
            FileSystemSandboxEntry {
                path: denied_path.clone().into(),
                access: FileSystemAccessMode::Deny,
                missing_path_behavior: None,
            },
        ]),
        &FileSystemPermissions::from_read_write_roots(
            Some(vec![allowed_path.clone()]),
            Some(Vec::new()),
        ),
    );

    assert_eq!(
        merged_policy.entries.contains(&FileSystemSandboxEntry {
            path: denied_path.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        }),
        true
    );
    assert_eq!(
        merged_policy.entries.contains(&FileSystemSandboxEntry {
            path: allowed_path.into(),
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        }),
        true
    );
}

#[test]
fn merge_file_system_policy_with_additional_permissions_carries_bounded_glob_scan_depth() {
    let deny_env_files = FileSystemSandboxEntry {
        path: FileSystemPath::GlobPattern {
            pattern: "**/*.env".to_string(),
        },
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    };
    let merged_policy = merge_file_system_policy_with_additional_permissions(
        &FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        }]),
        &FileSystemPermissions {
            entries: vec![deny_env_files.clone()],
            glob_scan_max_depth: std::num::NonZeroUsize::new(2),
        },
    );

    assert_eq!(merged_policy, {
        let mut policy = FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry {
                path: FileSystemPath::Special {
                    value: FileSystemSpecialPath::Root,
                },
                access: FileSystemAccessMode::Write,
                missing_path_behavior: None,
            },
            deny_env_files,
        ]);
        policy.glob_scan_max_depth = Some(2);
        policy
    });
}

#[test]
fn effective_file_system_sandbox_policy_returns_base_policy_without_additional_permissions() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let denied_path = cwd.join("denied");
    let base_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: denied_path.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let effective_policy =
        effective_file_system_sandbox_policy(&base_policy, /*additional_permissions*/ None);

    assert_eq!(effective_policy, base_policy);
}

#[test]
fn effective_file_system_sandbox_policy_merges_additional_write_roots() {
    let temp_dir = TempDir::new().expect("create temp dir");
    let cwd = AbsolutePathBuf::from_absolute_path(
        canonicalize(temp_dir.path()).expect("canonicalize temp dir"),
    )
    .expect("absolute temp dir");
    let allowed_path = cwd.join("allowed");
    let denied_path = cwd.join("denied");
    let base_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: denied_path.clone().into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);
    let additional_permissions = PermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![]),
            Some(vec![allowed_path.clone()]),
        )),
        ..Default::default()
    };

    let effective_policy =
        effective_file_system_sandbox_policy(&base_policy, Some(&additional_permissions));

    assert_eq!(
        effective_policy.entries.contains(&FileSystemSandboxEntry {
            path: denied_path.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        }),
        true
    );
    assert_eq!(
        effective_policy.entries.contains(&FileSystemSandboxEntry {
            path: allowed_path.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        }),
        true
    );
}

// boa-codex: grants on git directories, see `merge_file_system_policy_with_grants`.
fn git_dir_in_tempdir() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let repo = canonicalize(dir.path()).expect("canonical").join("repo");
    for folder in [".git/hooks", ".git/objects", ".git/refs", "sub"] {
        std::fs::create_dir_all(repo.join(folder)).expect("folder");
    }
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(repo.join(".git/config"), "").expect("config");
    (dir, repo)
}

fn write_grants(paths: &[std::path::PathBuf]) -> FileSystemPermissions {
    FileSystemPermissions::from_read_write_roots(
        /*read*/ None,
        Some(
            paths
                .iter()
                .map(|path| AbsolutePathBuf::from_absolute_path(path).expect("absolute path"))
                .collect(),
        ),
    )
}

fn launch_dir_policy(cwd: &Path) -> FileSystemSandboxPolicy {
    FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
        AbsolutePathBuf::from_absolute_path(cwd)
            .expect("absolute path")
            .into(),
        FileSystemAccessMode::Write,
    )])
}

#[test]
fn confined_grant_on_git_dir_keeps_config_and_hooks_read_only() {
    let (_dir, repo) = git_dir_in_tempdir();
    let cwd = repo.join("sub");
    let grants = write_grants(&[repo.join(".git")]);

    let policy = super::merge_file_system_policy_with_grants(
        &launch_dir_policy(&cwd),
        &grants,
        /*confined*/ true,
    );

    let writable = |path: &str| policy.can_write_local_path_with_cwd(&repo.join(path), &cwd);
    assert!(writable(".git/objects/ab/cd"));
    assert!(writable(".git/refs/heads/main"));
    assert!(!writable(".git/config"));
    assert!(!writable(".git/hooks/pre-commit"));
    assert!(policy.can_read_local_path_with_cwd(&repo.join(".git/config"), &cwd));
    // The platform sandbox gets the same answer: both are read-only parts of the root.
    let roots = policy.get_writable_roots_with_cwd(&cwd);
    let git_root = roots
        .iter()
        .find(|root| root.root.as_path() == repo.join(".git"))
        .expect("git dir is a writable root");
    let read_only: Vec<&Path> = git_root
        .read_only_subpaths
        .iter()
        .map(AbsolutePathBuf::as_path)
        .collect();
    assert!(read_only.contains(&repo.join(".git/config").as_path()));
    assert!(read_only.contains(&repo.join(".git/hooks").as_path()));
}

#[test]
fn confined_grant_on_repository_and_git_dir_keeps_config_and_hooks_read_only() {
    let (_dir, repo) = git_dir_in_tempdir();
    let cwd = repo.join("sub");

    let policy = super::merge_file_system_policy_with_grants(
        &launch_dir_policy(&cwd),
        &write_grants(&[repo.clone(), repo.join(".git")]),
        /*confined*/ true,
    );

    let writable = |path: &str| policy.can_write_local_path_with_cwd(&repo.join(path), &cwd);
    assert!(writable("README.md"));
    assert!(writable(".git/objects/ab/cd"));
    assert!(!writable(".git/config"));
    assert!(!writable(".git/hooks/pre-commit"));
}

#[test]
fn confined_explicit_grant_on_git_config_is_writable() {
    let (_dir, repo) = git_dir_in_tempdir();
    let cwd = repo.join("sub");

    let policy = super::merge_file_system_policy_with_grants(
        &launch_dir_policy(&cwd),
        &write_grants(&[repo.join(".git"), repo.join(".git/config")]),
        /*confined*/ true,
    );

    assert!(policy.can_write_local_path_with_cwd(&repo.join(".git/config"), &cwd));
    assert!(!policy.can_write_local_path_with_cwd(&repo.join(".git/hooks/pre-commit"), &cwd));

    // In two steps, the read-only entry first: the explicit grant still wins.
    let first = super::merge_file_system_policy_with_grants(
        &launch_dir_policy(&cwd),
        &write_grants(&[repo.join(".git")]),
        /*confined*/ true,
    );
    let second = super::merge_file_system_policy_with_grants(
        &first,
        &write_grants(&[repo.join(".git/config")]),
        /*confined*/ true,
    );
    assert!(second.can_write_local_path_with_cwd(&repo.join(".git/config"), &cwd));
    assert!(!second.can_write_local_path_with_cwd(&repo.join(".git/hooks/pre-commit"), &cwd));
}

#[test]
fn unconfined_grant_on_git_dir_is_merged_as_it_was() {
    let (_dir, repo) = git_dir_in_tempdir();
    let cwd = repo.join("sub");
    let grants = write_grants(&[repo.join(".git")]);
    let base = launch_dir_policy(&cwd);

    let policy =
        super::merge_file_system_policy_with_grants(&base, &grants, /*confined*/ false);

    let mut expected = base;
    expected.entries.extend(grants.entries);
    assert_eq!(policy, expected);
}

/// The one branch of [`should_require_platform_sandbox`] that lets a command run with no
/// platform sandbox is "the network is enabled and every path is writable". The review
/// believed that is out of reach while the confinement is installed and did not prove it.
/// These are the profiles the confinement can be handed, and it leaves none of them in
/// that state: the writes stay inside the launch directories and the network is taken
/// away, so every command a confined session starts is sandboxed.
#[test]
fn a_confined_profile_always_needs_the_platform_sandbox() {
    use codex_protocol::cwd_confinement::CwdConfinement;
    use codex_protocol::models::PermissionProfile as Profile;

    let abs = |path: &str| AbsolutePathBuf::from_absolute_path(path).expect("absolute path");
    let profiles = [
        Profile::Disabled,
        Profile::workspace_write(),
        Profile::read_only(),
        Profile::from_runtime_permissions(
            &FileSystemSandboxPolicy::unrestricted(),
            NetworkSandboxPolicy::Enabled,
        ),
        Profile::External {
            network: NetworkSandboxPolicy::Enabled,
        },
    ];
    for allow_outside_reads in [false, true] {
        for profile in &profiles {
            let confinement = CwdConfinement::new(
                vec![abs("/work/project")],
                Vec::new(),
                allow_outside_reads,
                /*allow_outside_writes*/ false,
            )
            .expect("confined");
            let (policy, network) = confinement.apply(profile, None).to_runtime_permissions();

            assert!(
                !policy.has_full_disk_write_access(),
                "a confined profile must not be able to write everything: {profile:?}"
            );
            assert!(
                !network.is_enabled(),
                "a confined profile has no network of its own: {profile:?}"
            );
            assert!(
                should_require_platform_sandbox(
                    &policy,
                    network,
                    /*has_managed_network_requirements*/ false
                ),
                "a confined command always runs in a platform sandbox: {profile:?}"
            );
        }
    }
}
