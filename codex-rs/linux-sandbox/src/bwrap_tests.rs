//! Verify bubblewrap arguments enforce filesystem, namespace, and network policies.

use super::*;

use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::FileSystemAccessMode;
use codex_protocol::protocol::FileSystemPath;
use codex_protocol::protocol::FileSystemSandboxEntry;
use codex_protocol::protocol::FileSystemSandboxPolicy;
use codex_protocol::protocol::FileSystemSpecialPath;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use tempfile::TempDir;

#[test]
fn default_unreadable_glob_scan_has_no_depth_cap() {
    assert_eq!(BwrapOptions::default().glob_scan_max_depth, None);
}

#[test]
fn pid_inheritance_and_legacy_proc_modes_read_only() {
    assert_pid_namespace_args(&PermissionProfile::read_only().file_system_sandbox_policy());
}

#[test]
fn pid_inheritance_and_legacy_proc_modes_full_filesystem() {
    assert_pid_namespace_args(&FileSystemSandboxPolicy::unrestricted());
}

fn assert_pid_namespace_args(policy: &FileSystemSandboxPolicy) {
    for (mount_proc, inherit_pid_namespace) in [(true, false), (false, false), (false, true)] {
        let args = create_bwrap_command_args(
            vec!["/bin/true".to_string()],
            policy,
            Path::new("/"),
            Path::new("/"),
            BwrapOptions {
                mount_proc,
                inherit_pid_namespace,
                network_mode: BwrapNetworkMode::Isolated,
                ..Default::default()
            },
        )
        .expect("create bwrap args")
        .args;

        assert_eq!(
            args.iter().any(|arg| arg == "--unshare-pid"),
            !inherit_pid_namespace
        );
        assert_eq!(args.iter().any(|arg| arg == "--proc"), mount_proc);
        assert!(args.iter().any(|arg| arg == "--unshare-user"));
        assert!(args.iter().any(|arg| arg == "--unshare-ipc"));
        assert!(args.iter().any(|arg| arg == "--unshare-net"));
        assert!(args.windows(2).any(|args| args == ["--cap-drop", "ALL"]));
    }
}

fn unreadable_glob_entry(pattern: String) -> FileSystemSandboxEntry {
    FileSystemSandboxEntry {
        path: FileSystemPath::GlobPattern { pattern },
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    }
}

fn default_policy_with_unreadable_glob(pattern: String) -> FileSystemSandboxPolicy {
    let mut policy = FileSystemSandboxPolicy::default();
    policy.entries.push(unreadable_glob_entry(pattern));
    policy
}

#[test]
fn full_disk_write_full_network_returns_unwrapped_command() {
    let command = vec!["/bin/true".to_string()];
    let args = create_bwrap_command_args(
        command.clone(),
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        BwrapOptions {
            mount_proc: true,
            network_mode: BwrapNetworkMode::FullAccess,
            ..Default::default()
        },
    )
    .expect("create bwrap args");

    assert_eq!(args.args, command);
}

#[test]
fn full_disk_write_proxy_only_keeps_full_filesystem_but_unshares_network() {
    let command = vec!["/bin/true".to_string()];
    let args = create_bwrap_command_args(
        command,
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        BwrapOptions {
            mount_proc: true,
            network_mode: BwrapNetworkMode::ProxyOnly,
            ..Default::default()
        },
    )
    .expect("create bwrap args");

    assert_eq!(
        args.args,
        vec![
            "--new-session".to_string(),
            "--die-with-parent".to_string(),
            "--bind".to_string(),
            "/".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
            "--bind-try".to_string(),
            "/dev/shm".to_string(),
            "/dev/shm".to_string(),
            "--unshare-user".to_string(),
            "--unshare-ipc".to_string(),
            "--unshare-pid".to_string(),
            "--unshare-net".to_string(),
            "--proc".to_string(),
            "/proc".to_string(),
            "--cap-drop".to_string(),
            "ALL".to_string(),
            "--".to_string(),
            "/bin/true".to_string(),
        ]
    );
}

#[test]
fn full_disk_write_with_unreadable_glob_still_wraps_and_masks_match() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root_env = temp_dir.path().join(".env");
    std::fs::write(&root_env, "secret").expect("write env");
    let root_alias = temp_dir.path().join("root-alias");
    std::os::unix::fs::symlink("/", &root_alias).expect("create root symlink");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        unreadable_glob_entry(format!("{}/**/*.env", temp_dir.path().display())),
        FileSystemSandboxEntry::new(
            AbsolutePathBuf::from_absolute_path(root_alias)
                .expect("absolute root alias")
                .into(),
            FileSystemAccessMode::Write,
        ),
        FileSystemSandboxEntry::new(
            AbsolutePathBuf::try_from("/dev/zero")
                .expect("device path")
                .into(),
            FileSystemAccessMode::Deny,
        ),
    ]);
    let command = vec!["/bin/true".to_string()];

    let args = create_bwrap_command_args(
        command.clone(),
        &policy,
        temp_dir.path(),
        temp_dir.path(),
        BwrapOptions::default(),
    )
    .expect("create bwrap args");

    assert_ne!(
        args.args, command,
        "full-write policy with unreadable globs must still use bwrap"
    );
    assert_file_masked(&args.args, &root_env);
    assert_file_masked(&args.args, Path::new("/dev/zero"));
    assert_eq!(
        args.args
            .windows(3)
            .filter(|window| *window == ["--bind", "/", "/"])
            .count(),
        1,
    );
    let writable_root = args
        .args
        .windows(3)
        .position(|window| window == ["--bind", "/", "/"])
        .expect("writable root");
    let devices = args
        .args
        .windows(5)
        .rposition(|window| window == ["--dev", "/dev", "--bind-try", "/dev/shm", "/dev/shm"])
        .expect("minimal device tree with shared memory");
    let device_mask = args
        .args
        .windows(3)
        .position(|window| window[0] == "--ro-bind-data" && window[2] == "/dev/zero")
        .expect("explicit device deny mask");
    assert!(writable_root < devices && devices < device_mask);
}

#[cfg(unix)]
#[test]
fn restricted_policy_chdirs_to_canonical_command_cwd() {
    let temp_dir = TempDir::new().expect("temp dir");
    let real_root = temp_dir.path().join("real");
    let real_subdir = real_root.join("subdir");
    let link_root = temp_dir.path().join("link");
    std::fs::create_dir_all(&real_subdir).expect("create real subdir");
    std::os::unix::fs::symlink(&real_root, &link_root).expect("create symlinked root");

    let sandbox_policy_cwd = AbsolutePathBuf::from_absolute_path(&link_root)
        .expect("absolute symlinked root")
        .to_path_buf();
    let command_cwd = link_root.join("subdir");
    let canonical_command_cwd = real_subdir
        .canonicalize()
        .expect("canonicalize command cwd");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &policy,
        sandbox_policy_cwd.as_path(),
        &command_cwd,
        BwrapOptions::default(),
    )
    .expect("create bwrap args");
    let canonical_sandbox_cwd = path_to_string(
        &real_root
            .canonicalize()
            .expect("canonicalize sandbox policy cwd"),
    );
    let canonical_command_cwd = path_to_string(&canonical_command_cwd);
    let link_sandbox_cwd = path_to_string(&link_root);
    let link_command_cwd = path_to_string(&command_cwd);

    assert!(
        args.args
            .windows(2)
            .any(|window| { window == ["--chdir", canonical_command_cwd.as_str()] })
    );
    assert!(args.args.windows(3).any(|window| {
        window
            == [
                "--ro-bind",
                canonical_sandbox_cwd.as_str(),
                canonical_sandbox_cwd.as_str(),
            ]
    }));
    assert!(
        !args
            .args
            .windows(2)
            .any(|window| { window == ["--chdir", link_command_cwd.as_str()] })
    );
    assert!(!args.args.windows(3).any(|window| {
        window
            == [
                "--ro-bind",
                link_sandbox_cwd.as_str(),
                link_sandbox_cwd.as_str(),
            ]
    }));
}

#[cfg(unix)]
#[test]
fn symlinked_writable_roots_bind_real_target_and_remap_carveouts() {
    let temp_dir = TempDir::new().expect("temp dir");
    let real_root = temp_dir.path().join("real");
    let link_root = temp_dir.path().join("link");
    let blocked = real_root.join("blocked");
    std::fs::create_dir_all(&blocked).expect("create blocked dir");
    std::os::unix::fs::symlink(&real_root, &link_root).expect("create symlinked root");

    let link_root =
        AbsolutePathBuf::from_absolute_path(&link_root).expect("absolute symlinked root");
    let link_blocked = link_root.join("blocked");
    let real_root_str = path_to_string(&real_root);
    let real_blocked_str = path_to_string(&blocked);
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: link_root.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: link_blocked.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert!(
        args.args
            .windows(3)
            .any(|window| { window == ["--bind", real_root_str.as_str(), real_root_str.as_str()] })
    );
    assert!(args.args.windows(6).any(|window| {
        window
            == [
                "--perms",
                "000",
                "--tmpfs",
                real_blocked_str.as_str(),
                "--remount-ro",
                real_blocked_str.as_str(),
            ]
    }));
}

#[cfg(unix)]
#[test]
fn writable_roots_under_symlinked_ancestors_bind_real_target() {
    let temp_dir = TempDir::new().expect("temp dir");
    let logical_home = temp_dir.path().join("home");
    let real_codex = temp_dir.path().join("real-codex");
    let logical_codex = logical_home.join(".codex");
    let real_memories = real_codex.join("memories");
    let logical_memories = logical_codex.join("memories");
    std::fs::create_dir_all(&logical_home).expect("create logical home");
    std::fs::create_dir_all(&real_memories).expect("create memories dir");
    std::os::unix::fs::symlink(&real_codex, &logical_codex).expect("create symlinked codex home");

    let logical_memories_root =
        AbsolutePathBuf::from_absolute_path(&logical_memories).expect("absolute memories");
    let real_memories_str = path_to_string(&real_memories);
    let logical_memories_str = path_to_string(&logical_memories);
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: logical_memories_root.into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert!(args.args.windows(3).any(|window| {
        window
            == [
                "--bind",
                real_memories_str.as_str(),
                real_memories_str.as_str(),
            ]
    }));
    assert!(!args.args.windows(3).any(|window| {
        window
            == [
                "--bind",
                logical_memories_str.as_str(),
                logical_memories_str.as_str(),
            ]
    }));
}

#[cfg(unix)]
#[test]
fn protected_symlinked_directory_subpaths_fail_closed() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().join("root");
    let agents_target = root.join("agents-target");
    let agents_link = root.join(".agents");
    std::fs::create_dir_all(&agents_target).expect("create agents target");
    std::os::unix::fs::symlink(&agents_target, &agents_link).expect("create symlinked .agents");

    let root = AbsolutePathBuf::from_absolute_path(&root).expect("absolute root");
    let agents_link_str = path_to_string(&agents_link);
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: root.into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let err = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect_err("protected symlinked subpath should fail closed");
    let message = err.to_string();

    assert!(
        message.contains("cannot enforce sandbox read-only path"),
        "{message}"
    );
    assert!(message.contains(&agents_link_str), "{message}");
}

/// boa-codex: a readable root inside a writable root can be a symlink the command made, or
/// one a cloned repository shipped. Binding what it opens hands the command the folder
/// behind the name, which is not the path the policy or the prompt named, and the command
/// could repoint the link at any time. Nothing is bound for such a root; the real location
/// is granted by its own entry, approved under its own name.
#[cfg(unix)]
#[test]
fn symlinked_readable_roots_under_a_writable_root_bind_nothing() {
    let temp_dir = TempDir::new().expect("temp dir");
    let base = temp_dir.path().canonicalize().expect("canonical temp dir");
    let root = base.join("root");
    let outside = base.join("outside");
    let ordinary = base.join("ordinary");
    std::fs::create_dir_all(&root).expect("create root");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    std::fs::create_dir_all(&ordinary).expect("create ordinary read dir");
    let keys = root.join("keys");
    std::os::unix::fs::symlink(&outside, &keys).expect("create symlinked keys");

    let entry = |path: &Path, access| FileSystemSandboxEntry {
        path: AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        access,
        missing_path_behavior: None,
    };
    let policy = FileSystemSandboxPolicy::restricted(vec![
        entry(&root, FileSystemAccessMode::Write),
        entry(&keys, FileSystemAccessMode::Read),
        entry(&ordinary, FileSystemAccessMode::Read),
    ]);

    // Today the read-only carveout check refuses this policy outright, because the read
    // entry crosses a symlink the command may write. Either way nothing behind the link
    // may be mounted: a refusal that names the link, or arguments that bind nothing for it.
    let args = match create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default()) {
        Err(err) => {
            let message = format!("{err:?}");
            assert!(
                message.contains(&path_to_string(&keys)),
                "the refusal names the link: {message}"
            );
            return;
        }
        Ok(args) => args,
    };

    let root_str = path_to_string(&root);
    assert!(
        args.args
            .windows(3)
            .any(|window| window == ["--bind", root_str.as_str(), root_str.as_str()]),
        "the writable root is still bound: {:?}",
        args.args
    );
    let outside_str = path_to_string(&outside);
    assert!(
        !args.args.iter().any(|arg| arg == &outside_str),
        "the folder the link opens is not mounted under its own name: {:?}",
        args.args
    );
    let keys_str = path_to_string(&keys);
    assert!(
        !args
            .args
            .windows(3)
            .any(|window| window == ["--ro-bind", keys_str.as_str(), keys_str.as_str()]),
        "nothing is granted through the link either: {:?}",
        args.args
    );
    let ordinary_str = path_to_string(&ordinary);
    assert!(
        args.args
            .windows(3)
            .any(|window| window == ["--ro-bind", ordinary_str.as_str(), ordinary_str.as_str()]),
        "an ordinary read root is unaffected: {:?}",
        args.args
    );
}

/// boa-codex: the same rule, on the decision for one readable root. This needs no daemon
/// socket directory, so it runs wherever the crate builds.
#[cfg(unix)]
#[test]
fn readable_root_mount_root_binds_nothing_opened_through_a_symlink() {
    let temp_dir = TempDir::new().expect("temp dir");
    let base = temp_dir.path().canonicalize().expect("canonical temp dir");
    let outside = base.join("outside");
    let ordinary = base.join("ordinary");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    std::fs::create_dir_all(&ordinary).expect("create ordinary dir");
    std::fs::create_dir_all(outside.join("sub")).expect("create a folder behind the link");
    let keys = base.join("keys");
    std::os::unix::fs::symlink(&outside, &keys).expect("create symlinked keys");

    assert_eq!(
        readable_root_mount_root(keys.clone(), Some(&base)),
        None,
        "the folder behind a name the command controls is not mounted"
    );
    assert_eq!(
        readable_root_mount_root(keys.join("sub"), Some(&base)),
        None,
        "a path below that link is opened through it too"
    );
    assert_eq!(
        readable_root_mount_root(keys.clone(), /*writable_root*/ None),
        Some(keys.clone()),
        "outside every writable root the name keeps its logical mount"
    );
    assert_eq!(
        readable_root_mount_root(ordinary.clone(), Some(&base)),
        Some(ordinary.clone()),
        "an ordinary root under a writable root still mounts where it is"
    );
    assert_eq!(
        readable_root_mount_root(ordinary.clone(), /*writable_root*/ None),
        Some(ordinary)
    );
    // A link in the writable root's own path was the user's choice, not a command's: the
    // root is mounted at the real location it opens, as the writable root itself is.
    assert_eq!(
        readable_root_mount_root(keys.clone(), Some(&keys)),
        Some(outside.clone()),
        "a writable root opened through a link keeps its read mount"
    );
    assert_eq!(
        readable_root_mount_root(keys.join("sub"), Some(&keys)),
        Some(outside.join("sub")),
        "and so does a root below it"
    );
}

#[cfg(unix)]
#[test]
fn symlinked_writable_roots_nested_symlink_escape_paths_fail_closed() {
    let temp_dir = TempDir::new().expect("temp dir");
    let real_root = temp_dir.path().join("real");
    let link_root = temp_dir.path().join("link");
    let outside = temp_dir.path().join("outside-private");
    let linked_private = real_root.join("linked-private");
    std::fs::create_dir_all(&real_root).expect("create real root");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    std::os::unix::fs::symlink(&real_root, &link_root).expect("create symlinked root");
    std::os::unix::fs::symlink(&outside, &linked_private).expect("create nested escape symlink");

    let link_root =
        AbsolutePathBuf::from_absolute_path(&link_root).expect("absolute symlinked root");
    let link_private = link_root.join("linked-private");
    let real_linked_private_str = path_to_string(&linked_private);
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: link_root.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: link_private.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let err = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect_err("deny-read path crossing writable symlink should fail closed");
    let message = err.to_string();

    assert!(
        message.contains("cannot enforce sandbox deny-read path"),
        "{message}"
    );
    assert!(message.contains(&real_linked_private_str), "{message}");
}

#[test]
fn registry_protection_precedes_denied_parent_mask() {
    let registry_root = synthetic_mount_registry_root();
    let temp_root = registry_root.parent().expect("registry parent");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::try_from(temp_root)
                .expect("absolute temp root")
                .into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, Path::new("/"), BwrapOptions::default())
        .expect("filesystem args");
    let registry_path = path_to_string(&registry_root);
    let temp_path = path_to_string(temp_root);
    let registry_bind = args
        .args
        .windows(3)
        .position(|args| args == ["--ro-bind", registry_path.as_str(), registry_path.as_str()]);
    let temp_mask = args
        .args
        .windows(2)
        .position(|args| args == ["--tmpfs", temp_path.as_str()]);
    assert!(
        registry_bind.expect("registry read-only bind") < temp_mask.expect("temp deny mask"),
        "registry protection must not reopen denied temp paths"
    );
}

#[test]
fn missing_read_only_subpath_uses_empty_file_bind_data() {
    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    let blocked = workspace.join("blocked");
    let second_blocked = workspace.join("second-blocked");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let workspace_root =
        AbsolutePathBuf::from_absolute_path(&workspace).expect("absolute workspace");
    let blocked_root = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: workspace_root.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked_root.into(),
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::from_absolute_path(&second_blocked)
                .expect("absolute second blocked")
                .into(),
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert_empty_file_bound_without_perms(&args.args, &blocked);
    assert_empty_file_bound_without_perms(&args.args, &second_blocked);
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".git"));
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".agents"));
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".codex"));
    assert_eq!(args.preserved_files.len(), 2);
    assert_bind_data_uses_distinct_preserved_fds(&args);
    assert_eq!(
        synthetic_mount_target_paths(&args),
        vec![
            blocked.clone(),
            second_blocked.clone(),
            workspace.join(".git"),
            workspace.join(".agents"),
            workspace.join(".codex"),
            workspace.join(".aws"),
        ]
    );
    assert!(
        !blocked.exists() && !second_blocked.exists(),
        "missing path mask should not materialize host-side metadata paths at arg construction time",
    );
}

/// boa-codex: a protected name that exists while the arguments are built is bound read-only, but
/// the bind reads a path that a writable root can write to, and the empty mount target left by a
/// sandbox that mounted over a *missing* name is removed again when that sandbox's command exits.
/// Bubblewrap stops on a bind source that is gone with "Can't find source path", which is how an
/// extra writable root without `.agents` failed a session at `thread/start`, so the source is
/// read again before the exec and becomes the mount a name that never existed gets.
#[test]
fn protected_name_that_is_gone_before_bwrap_mounts_it_is_masked_instead() {
    let temp_dir = TempDir::new().expect("temp dir");
    let project = temp_dir.path().join("project");
    let agents = project.join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");
    std::fs::write(agents.join("instructions.md"), "instructions").expect("write instructions");

    let mut args = empty_bwrap_args();
    append_read_only_subpath_args(&mut args, &agents, &[project.clone()], &BTreeSet::new())
        .expect("read-only subpath args");
    assert_read_only_bind(&args.args, &agents);
    assert_eq!(args.reread_mount_sources.len(), 1);

    std::fs::remove_dir_all(&agents).expect("remove the .agents mount target");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(
        !is_read_only_bound(&args.args, &agents),
        "a source that is gone must not stay a bind: {:#?}",
        args.args
    );
    assert_empty_directory_mounted_read_only(&args.args, &agents);
    assert_eq!(synthetic_mount_target_paths(&args), vec![agents.clone()]);
    assert_no_missing_bind_source(&args.args);
}

/// The protection is the read-only mount, so a `.agents` that is still there keeps its bind - the
/// command inside the sandbox must keep reading it - and only gains a hold that stops another
/// sandbox's cleanup from removing the directory out from under the mount.
#[test]
fn protected_name_that_is_there_keeps_its_bind_and_is_held() {
    let temp_dir = TempDir::new().expect("temp dir");
    let project = temp_dir.path().join("project");
    let agents = project.join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");
    std::fs::write(agents.join("instructions.md"), "instructions").expect("write instructions");

    let mut args = empty_bwrap_args();
    append_read_only_subpath_args(&mut args, &agents, &[project.clone()], &BTreeSet::new())
        .expect("read-only subpath args");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert_read_only_bind(&args.args, &agents);
    let agents_path = path_to_string(&agents);
    assert!(
        !args
            .args
            .windows(4)
            .any(|window| window == ["--perms", "555", "--tmpfs", agents_path.as_str()]),
        "a .agents with content must not be hidden behind an empty directory: {:#?}",
        args.args
    );
    assert_eq!(args.synthetic_mount_targets.len(), 1);
    let target = &args.synthetic_mount_targets[0];
    assert_eq!(target.kind(), SyntheticMountTargetKind::ReadOnlyBind);
    assert!(
        !target.should_remove_after_bwrap(&std::fs::symlink_metadata(&agents).expect("metadata")),
        "the host directory belongs to somebody else, so cleanup must leave it alone",
    );
    assert_no_missing_bind_source(&args.args);
}

/// A root that never had the name is masked, which is what keeps a command from creating it, and
/// there is no source to lose.
#[test]
fn writable_root_without_the_protected_name_never_binds_it() {
    let temp_dir = TempDir::new().expect("temp dir");
    let extra = temp_dir.path().join("extra");
    std::fs::create_dir_all(&extra).expect("create extra");
    let agents = extra.join(".agents");

    let mut args = empty_bwrap_args();
    append_read_only_subpath_args(&mut args, &agents, &[extra.clone()], &BTreeSet::new())
        .expect("read-only subpath args");

    assert_empty_directory_mounted_read_only(&args.args, &agents);
    assert!(
        !is_read_only_bound(&args.args, &agents),
        "a missing name must never be bound: {:#?}",
        args.args
    );
    assert!(
        args.reread_mount_sources.is_empty(),
        "nothing was mounted from the host, so nothing has to be read again"
    );
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");
    assert_no_missing_bind_source(&args.args);
}

/// Several roots are decided on their own: the root that has a `.agents` keeps its read-only bind,
/// the root that has none is masked, and losing the first one still leaves both names unmountable
/// and unwritable for the command inside the sandbox.
#[test]
fn several_writable_roots_are_bound_or_masked_on_their_own() {
    let temp_dir = TempDir::new().expect("temp dir");
    let project = temp_dir.path().join("project");
    let extra = temp_dir.path().join("extra");
    let project_agents = project.join(".agents");
    let extra_agents = extra.join(".agents");
    std::fs::create_dir_all(&project_agents).expect("create project .agents");
    std::fs::write(project_agents.join("instructions.md"), "instructions").expect("write doc");
    std::fs::create_dir_all(&extra).expect("create extra");

    let allowed = vec![project.clone(), extra.clone()];
    let mut args = empty_bwrap_args();
    for root in &allowed {
        append_read_only_subpath_args(&mut args, &root.join(".agents"), &allowed, &BTreeSet::new())
            .expect("read-only subpath args");
    }
    assert_read_only_bind(&args.args, &project_agents);
    assert_empty_directory_mounted_read_only(&args.args, &extra_agents);
    assert_eq!(args.reread_mount_sources.len(), 1);
    assert_no_missing_bind_source(&args.args);

    std::fs::remove_dir_all(&project_agents).expect("remove the project .agents");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(!is_read_only_bound(&args.args, &project_agents));
    assert_empty_directory_mounted_read_only(&args.args, &project_agents);
    assert_empty_directory_mounted_read_only(&args.args, &extra_agents);
    assert_no_missing_bind_source(&args.args);
}

/// The whole argument list for a session like the one that failed: a workspace plus an added
/// directory, only one of which has an `.agents`.
#[test]
fn workspace_with_an_extra_root_without_agents_mounts_no_missing_source() {
    if codex_uds::prepare_shared_daemon_socket_directory().is_err() {
        // `create_filesystem_args` starts from the shared daemon socket directory, which needs
        // `/tmp`; a sandbox without one cannot build any whole argument list. Skip instead of
        // failing, so this reports the sandbox and still runs for real everywhere else.
        eprintln!("skipped: no shared daemon socket directory here (no /tmp in this sandbox)");
        return;
    }
    let temp_dir = TempDir::new().expect("temp dir");
    let project = temp_dir.path().join("project");
    let extra = temp_dir.path().join("extra");
    let project_agents = project.join(".agents");
    std::fs::create_dir_all(&project_agents).expect("create project .agents");
    std::fs::write(project_agents.join("instructions.md"), "instructions").expect("write doc");
    std::fs::create_dir_all(&extra).expect("create extra");

    let entry = |path: &Path, access: FileSystemAccessMode| FileSystemSandboxEntry {
        path: AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        access,
        missing_path_behavior: None,
    };
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        entry(&project, FileSystemAccessMode::Write),
        entry(&extra, FileSystemAccessMode::Write),
    ]);

    let mut args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    assert_read_only_bind(&args.args, &project_agents);
    assert_empty_directory_mounted_read_only(&args.args, &extra.join(".agents"));
    assert_no_missing_bind_source(&args.args);

    std::fs::remove_dir_all(&project_agents).expect("remove the project .agents");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(
        !is_read_only_bound(&args.args, &project_agents),
        "the gone `.agents` must not stay a bind: {:#?}",
        args.args
    );
    assert_empty_directory_mounted_read_only(&args.args, &project_agents);
    assert_empty_directory_mounted_read_only(&args.args, &extra.join(".agents"));
    assert_no_missing_bind_source(&args.args);
}

/// One policy can mount the same name twice: a read grant of `<root>/.agents` (the read-root list)
/// and the protected name of the writable root that holds it (`append_read_only_subpath_args`)
/// are decided apart, with the writable bind of the root in between. Rewriting only one of them
/// would leave the other pointing at the gone source, and the stand-in has to land where the last
/// mount was, after the writable bind, or the bind of the root would cover it again.
#[test]
fn every_mount_of_a_gone_protected_name_is_replaced_by_one_mask_after_the_root_bind() {
    let temp_dir = TempDir::new().expect("temp dir");
    let project = temp_dir.path().join("project");
    let agents = project.join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");
    std::fs::write(agents.join("instructions.md"), "instructions").expect("write instructions");

    let mut args = empty_bwrap_args();
    // The read grant of the name, as the read-root list of the builder mounts it.
    args.args.extend([
        "--ro-bind".to_string(),
        path_to_string(&agents),
        path_to_string(&agents),
    ]);
    push_reread_mount_source(
        &mut args.reread_mount_sources,
        reread_for_metadata_path(&agents, /*mask_when_missing*/ true).expect("protected name"),
    );
    // The writable root, then its protected name - in that order, as the builder emits them.
    args.args.extend([
        "--bind".to_string(),
        path_to_string(&project),
        path_to_string(&project),
    ]);
    append_read_only_subpath_args(&mut args, &agents, &[project.clone()], &BTreeSet::new())
        .expect("read-only subpath args");
    assert_eq!(read_only_bind_positions(&args.args, &agents).len(), 2);
    assert_eq!(args.reread_mount_sources.len(), 1);

    std::fs::remove_dir_all(&agents).expect("remove the .agents");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(
        read_only_bind_positions(&args.args, &agents).is_empty(),
        "no mount may keep the gone source: {:#?}",
        args.args
    );
    let agents_arg = path_to_string(&agents);
    assert_eq!(
        args.args
            .windows(4)
            .filter(|window| *window == ["--perms", "555", "--tmpfs", agents_arg.as_str()])
            .count(),
        1,
        "exactly one stand-in mask: {:#?}",
        args.args
    );
    let mask_at = args
        .args
        .iter()
        .rposition(|arg| arg == &agents_arg)
        .expect("the mask names the path");
    let root_bind_at = args
        .args
        .iter()
        .position(|arg| arg == &path_to_string(&project))
        .expect("the writable root bind");
    assert!(
        mask_at > root_bind_at,
        "the mask must come after the writable bind of the root, or that bind covers it: {:#?}",
        args.args
    );
    assert_no_missing_bind_source(&args.args);
}

/// The stand-in mask belongs to a name the writable root itself keeps out of the command's reach:
/// one level under the root, and only while no rule writes it. Anything else is a read grant that
/// may go away, and must not gain a mount the policy never asked for.
#[test]
fn only_a_protected_name_of_its_own_root_stands_in_for_a_lost_source() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().join("project");
    std::fs::create_dir_all(root.join(".agents")).expect("create .agents");
    let root_abs = AbsolutePathBuf::from_absolute_path(&root).expect("absolute root");
    let protects = |path: &Path, protected: Vec<String>| {
        writable_root_protects_metadata_name(
            Some(&WritableRoot {
                root: root_abs.clone(),
                read_only_subpaths: Vec::new(),
                protected_metadata_names: protected,
            }),
            path,
        )
    };

    assert!(protects(&root.join(".agents"), vec![".agents".to_string()]));
    assert!(
        !protects(&root.join(".agents"), Vec::new()),
        "a rule writes the name, so the command may write it",
    );
    assert!(
        !protects(
            &root.join("nested").join(".agents"),
            vec![".agents".to_string()],
        ),
        "only the name one level under the root is protected",
    );
    assert!(
        !protects(&root.join("docs"), vec!["docs".to_string()]),
        "an ordinary read grant is not a protected name",
    );
    assert!(
        !writable_root_protects_metadata_name(None, &root.join(".agents")),
        "outside every writable root there is nothing to mask",
    );
}

/// A read grant outside any writable root loses its mount and gains no mask: nothing inside the
/// sandbox can write there, and mounting an empty directory would show a `.agents` that the host
/// does not have.
#[test]
fn read_grant_of_a_gone_metadata_path_is_dropped_without_a_mask() {
    let temp_dir = TempDir::new().expect("temp dir");
    let private = temp_dir.path().join("private");
    let agents = private.join(".agents");
    std::fs::create_dir_all(&agents).expect("create .agents");

    let mut args = BwrapArgs {
        args: vec![
            "--ro-bind".to_string(),
            path_to_string(&agents),
            path_to_string(&agents),
        ],
        preserved_files: Vec::new(),
        synthetic_mount_targets: Vec::new(),
        reread_mount_sources: vec![RereadMountSource {
            path: agents.clone(),
            mask_when_missing: false,
        }],
    };
    std::fs::remove_dir_all(&agents).expect("remove the .agents");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(
        args.args.is_empty(),
        "a read grant that is gone is simply not mounted: {:#?}",
        args.args
    );
    assert!(args.synthetic_mount_targets.is_empty());
    assert_no_missing_bind_source(&args.args);
}

/// Only the protected names are watched, and only the ones that carry a write protection with
/// them: `.agents` inside a writable root must stay impossible to create, a plain read grant is
/// just a mount that may go away.
#[test]
fn only_protected_names_are_read_again_before_bwrap_starts() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().join("project");
    std::fs::create_dir_all(&root).expect("create project");

    let agents = reread_for_metadata_path(&root.join(".agents"), /*mask_when_missing*/ true)
        .expect("a protected name is read again");
    assert_eq!(agents.path, root.join(".agents"));
    assert!(agents.mask_when_missing);
    let read_only_agents =
        reread_for_metadata_path(&root.join(".agents"), /*mask_when_missing*/ false)
            .expect("a protected read grant is read again too");
    assert!(!read_only_agents.mask_when_missing);
    for name in [".git", ".codex", ".aws"] {
        assert!(
            reread_for_metadata_path(&root.join(name), false).is_some(),
            "{name}"
        );
    }
    assert!(reread_for_metadata_path(&root.join("src"), false).is_none());
    assert!(reread_for_metadata_path(&root.join("agents"), false).is_none());
}

fn empty_bwrap_args() -> BwrapArgs {
    BwrapArgs {
        args: Vec::new(),
        preserved_files: Vec::new(),
        synthetic_mount_targets: Vec::new(),
        reread_mount_sources: Vec::new(),
    }
}

fn is_read_only_bound(args: &[String], path: &Path) -> bool {
    let path = path_to_string(path);
    args.windows(3)
        .any(|window| window == ["--ro-bind", path.as_str(), path.as_str()])
}

fn assert_read_only_bind(args: &[String], path: &Path) {
    assert!(
        is_read_only_bound(args, path),
        "expected {} to be bound read-only: {args:#?}",
        path.display()
    );
}

/// Bubblewrap fails on a bind whose source is gone, so no source may be missing once the
/// arguments leave the builder. `--ro-bind-data` takes a descriptor and `--bind-try` is the
/// documented way to bind a path that may be absent, so both are left alone here.
fn assert_no_missing_bind_source(args: &[String]) {
    for window in args.windows(3) {
        if !matches!(window[0].as_str(), "--ro-bind" | "--bind" | "--dev-bind") {
            continue;
        }
        let source = Path::new(&window[1]);
        assert!(
            source.exists(),
            "bubblewrap would stop on the missing source {}: {args:#?}",
            source.display()
        );
    }
}

/// boa-codex: `.git/commondir` says which folder git reads its configuration and hooks from, so
/// a missing one is masked like any other protected name — but git stops with `failed to read`
/// on an empty or unreadable `commondir`, so its stand-in has to say "the git directory itself".
/// `gitdir` keeps the plain empty file.
#[test]
fn missing_git_commondir_is_masked_as_the_git_dir_itself() {
    let temp_dir = TempDir::new().expect("temp dir");
    let repo = temp_dir.path().join("repo");
    let git_dir = repo.join(".git");
    std::fs::create_dir_all(&git_dir).expect("create .git");
    let commondir = git_dir.join("commondir");
    let gitdir = git_dir.join("gitdir");

    let entry = |path: &Path, access: FileSystemAccessMode| FileSystemSandboxEntry {
        path: AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        access,
        missing_path_behavior: None,
    };
    let policy = FileSystemSandboxPolicy::restricted(vec![
        entry(&repo, FileSystemAccessMode::Write),
        entry(&git_dir, FileSystemAccessMode::Write),
        entry(&commondir, FileSystemAccessMode::Read),
        entry(&gitdir, FileSystemAccessMode::Read),
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert_empty_file_bound_without_perms(&args.args, &commondir);
    assert_empty_file_bound_without_perms(&args.args, &gitdir);
    let targets = synthetic_mount_target_paths(&args);
    assert!(targets.contains(&commondir), "{targets:#?}");
    assert!(targets.contains(&gitdir), "{targets:#?}");
    assert_eq!(bind_data_contents(&args, &commondir), Some(b".\n".to_vec()));
    let commondir_target = args
        .synthetic_mount_targets
        .iter()
        .find(|target| target.path() == commondir)
        .expect("commondir target");
    assert_eq!(
        commondir_target.kind(),
        crate::bwrap::SyntheticMountTargetKind::FileWithContents(b".\n"),
        "the host side of the mask is created as `.`, so git outside the sandbox keeps working",
    );
    assert_eq!(bind_data_contents(&args, &gitdir), Some(Vec::new()));
    assert_bind_data_uses_distinct_preserved_fds(&args);
    assert!(
        !commondir.exists() && !gitdir.exists(),
        "the mask must not materialize the names in the user's repository",
    );
}

/// boa-codex: masking a missing `commondir` puts the stand-in on the host for as long as that
/// sandbox's command runs and takes it away again when the command exits, so the name can be
/// there while a second sandbox builds its arguments and gone by the time bubblewrap mounts it.
/// The bind built for it then leaves bubblewrap with "Can't get type of source ...", which is how
/// `codex exec` in a repository stopped at `thread/start`. The name is one the policy keeps a
/// confined command from creating, so a source that is gone has to become the stand-in a
/// `commondir` that never existed gets - and the empty file is not one of them, because git
/// stops on it.
#[test]
fn git_commondir_that_is_gone_before_bwrap_mounts_it_keeps_the_git_stand_in() {
    let temp_dir = TempDir::new().expect("temp dir");
    let repo = temp_dir.path().join("repo");
    let git_dir = repo.join(".git");
    std::fs::create_dir_all(&git_dir).expect("create .git");
    let commondir = git_dir.join("commondir");
    std::fs::write(&commondir, ".\n").expect("write the stand-in another sandbox left behind");

    let mut args = empty_bwrap_args();
    append_read_only_subpath_args(&mut args, &commondir, &[git_dir.clone()], &BTreeSet::new())
        .expect("read-only subpath args");
    assert_read_only_bind(&args.args, &commondir);
    assert_eq!(
        args.reread_mount_sources.len(),
        1,
        "a name the policy keeps a command from creating is read again before the exec, \
         like the workspace metadata names: {:#?}",
        args.reread_mount_sources
    );

    // That other sandbox's command exits, and takes the file it created with it.
    std::fs::remove_file(&commondir).expect("remove the stand-in again");
    refresh_reread_mount_sources(&mut args).expect("refresh mount sources");

    assert!(
        !is_read_only_bound(&args.args, &commondir),
        "a source that is gone must not stay a bind: {:#?}",
        args.args
    );
    assert_eq!(
        bind_data_contents(&args, &commondir),
        Some(b".\n".to_vec()),
        "the mount has to say which folder git reads from, as the mask for a missing one does",
    );
    let targets = synthetic_mount_target_paths(&args);
    assert!(targets.contains(&commondir), "{targets:#?}");
    assert_bind_data_uses_distinct_preserved_fds(&args);
    assert_no_missing_bind_source(&args.args);
}

/// boa-codex: a folder's writability in the sandbox view is decided by the mount that last
/// touched it or a folder above it, which is a question about the order of the arguments rather
/// than about the policy that produced them.
#[test]
fn the_view_reports_which_folders_can_hold_a_new_name() {
    let plan = |mounts: &[&[&str]]| -> Vec<String> {
        mounts
            .concat()
            .iter()
            .map(|word| (*word).to_string())
            .collect()
    };
    let folder = Path::new("/project/sub");
    let can_hold_a_name = |mounts: &[&[&str]]| folder_can_hold_a_new_name(&plan(mounts), folder);

    assert!(
        can_hold_a_name(&[]),
        "with nothing mounted the base the view was built on decides"
    );
    assert!(
        !can_hold_a_name(&[&["--ro-bind", "/", "/"]]),
        "the whole file system mounted read-only holds nothing new"
    );
    assert!(
        can_hold_a_name(&[
            &["--ro-bind", "/", "/"],
            &["--bind", "/project", "/project"]
        ]),
        "a writable root inside the read-only view can hold a new name"
    );
    assert!(
        !can_hold_a_name(&[
            &["--ro-bind", "/", "/"],
            &["--bind", "/project", "/project"],
            &["--ro-bind", "/project/sub", "/project/sub"],
        ]),
        "a read grant of a folder inside that root takes it back: a mask planned there is the \
         `Can't mkdir ...: Read-only file system` that stopped the session"
    );
    assert!(
        can_hold_a_name(&[&["--tmpfs", "/"]]),
        "an empty root is writable until something remounts it"
    );
    assert!(
        !can_hold_a_name(&[&["--tmpfs", "/"], &["--remount-ro", "/"]]),
        "a remount is what makes a tmpfs mask read-only"
    );
    assert!(
        !can_hold_a_name(&[
            &["--bind", "/project", "/project"],
            &["--tmpfs", "/project/sub"],
            &["--remount-ro", "/project/sub"],
        ]),
        "a mask over the folder itself hides the writable bind under it"
    );
    assert!(
        !can_hold_a_name(&[&["--ro-bind", "/", "/"], &["--dir", "/project/sub"]]),
        "creating a folder needs the folder above it to be writable, so --dir changes nothing"
    );
    assert!(
        can_hold_a_name(&[
            &["--ro-bind", "/", "/"],
            &["--bind", "/project", "/project"],
            &["--"]
        ]),
        "after the separator comes the command, and its words are not mounts"
    );
}

/// boa-codex: masking a protected name that is not there yet is a mount whose destination
/// bubblewrap has to create, so the folder that holds it has to be writable in the view at that
/// point in the plan. A project folder that a read grant made read-only inside a writable root is
/// the case that came out of `codex exec`: bubblewrap stopped with
/// `Can't mkdir <project>/.agents: Read-only file system` while `AGENTS.md` was being read, and
/// the session never started. The folder is read-only for the command inside as well, so the
/// name cannot be created from either side and the mask protects nothing.
#[test]
fn a_missing_name_in_a_folder_the_view_made_read_only_gets_no_mount() {
    let temp_dir = TempDir::new().expect("temp dir");
    let outer = temp_dir.path().join("outer");
    let project = outer.join("project");
    std::fs::create_dir_all(&project).expect("create the project folder");
    let agents = project.join(".agents");

    let mut args = empty_bwrap_args();
    args.args.extend(self_mount("--bind", &outer));
    args.args.extend(self_mount("--ro-bind", &project));

    append_read_only_subpath_args(&mut args, &agents, &[outer], &BTreeSet::new())
        .expect("read-only subpath args");

    let agents = path_to_string(&agents);
    assert!(
        !args.args.iter().any(|arg| arg == &agents),
        "a mount bubblewrap cannot make is a session that never starts: {:#?}",
        args.args
    );
    assert!(
        args.synthetic_mount_targets.is_empty(),
        "nothing may be created on the host for a mount that is not placed: {:#?}",
        args.synthetic_mount_targets
    );
}

/// The other half: where the view does leave the folder writable, the mask is what keeps a
/// confined command from creating the protected name itself, and it stays.
#[test]
fn a_missing_name_in_a_writable_folder_keeps_its_mask() {
    let temp_dir = TempDir::new().expect("temp dir");
    let outer = temp_dir.path().join("outer");
    let project = outer.join("project");
    std::fs::create_dir_all(&project).expect("create the project folder");
    let agents = project.join(".agents");

    let mut args = empty_bwrap_args();
    args.args.extend(self_mount("--bind", &outer));

    append_read_only_subpath_args(&mut args, &agents, &[outer], &BTreeSet::new())
        .expect("read-only subpath args");

    assert!(
        args.args
            .windows(2)
            .any(|pair| pair[0] == "--tmpfs" && pair[1] == path_to_string(&agents)),
        "a writable folder keeps its read-only mask for a name that is not there: {:#?}",
        args.args
    );
    assert_eq!(synthetic_mount_target_paths(&args), vec![agents]);
}

/// A `commondir` that is missing has the same problem as any other name that is not there yet,
/// and its folder is the one the plan always mounts read-only before it: the stand-in goes in
/// only where bubblewrap can put it, which is what the second half of
/// `git_commondir_that_is_gone_before_bwrap_mounts_it_keeps_the_git_stand_in` is about.
#[test]
fn a_missing_git_commondir_under_a_read_only_git_folder_gets_no_mount() {
    let temp_dir = TempDir::new().expect("temp dir");
    let repo = temp_dir.path().join("repo");
    let git_dir = repo.join(".git");
    std::fs::create_dir_all(&git_dir).expect("create .git");
    let commondir = git_dir.join("commondir");

    let mut args = empty_bwrap_args();
    args.args.extend(self_mount("--bind", &repo));
    args.args.extend(self_mount("--ro-bind", &git_dir));

    append_read_only_subpath_args(&mut args, &commondir, &[repo], &BTreeSet::new())
        .expect("read-only subpath args");

    assert!(
        !args
            .args
            .iter()
            .any(|arg| arg == &path_to_string(&commondir)),
        "git reads the folder it is in when there is no `commondir`, exactly as outside: {:#?}",
        args.args
    );
    assert!(args.synthetic_mount_targets.is_empty());
}

/// A mount of `path` onto itself, the shape this builder emits for its own binds.
fn self_mount(flag: &str, path: &Path) -> Vec<String> {
    let path = path_to_string(path);
    vec![flag.to_string(), path.clone(), path]
}

/// The bytes a `--ro-bind-data` mount of `path` carries, read back from the descriptor kept for
/// the launch.
fn bind_data_contents(args: &BwrapArgs, path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let destination = path_to_string(path);
    let fd = args
        .args
        .windows(3)
        .find(|window| window[0] == "--ro-bind-data" && window[2] == destination)?[1]
        .parse::<i32>()
        .ok()?;
    let file = args
        .preserved_files
        .iter()
        .find(|file| file.as_raw_fd() == fd)?
        .try_clone()
        .ok()?;
    let mut contents = Vec::new();
    file.take(64).read_to_end(&mut contents).ok()?;
    Some(contents)
}

#[test]
fn transient_empty_preserved_file_uses_empty_file_bind_data() {
    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    let dot_git = workspace.join(".git");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    File::create(&dot_git).expect("create empty .git file");

    let workspace_root =
        AbsolutePathBuf::from_absolute_path(&workspace).expect("absolute workspace");
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: workspace_root.into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let dot_git_str = path_to_string(&dot_git);

    assert_empty_file_bound_without_perms(&args.args, &dot_git);
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".agents"));
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".codex"));
    assert_eq!(
        synthetic_mount_target_paths(&args),
        vec![
            dot_git.clone(),
            workspace.join(".agents"),
            workspace.join(".codex"),
            workspace.join(".aws"),
        ]
    );
    assert!(
        !args
            .args
            .windows(3)
            .any(|window| window == ["--ro-bind", dot_git_str.as_str(), dot_git_str.as_str()]),
        "transient empty preserved file should not be treated as a stable bind source",
    );
    let metadata = std::fs::symlink_metadata(&dot_git).expect("stat .git");
    assert!(
        !args.synthetic_mount_targets[0].should_remove_after_bwrap(&metadata),
        "pre-existing empty preserved files must not be cleaned up as synthetic targets",
    );
}

#[test]
fn missing_child_git_under_parent_repo_is_mounted_read_only() {
    let temp_dir = TempDir::new().expect("temp dir");
    let repo = temp_dir.path().join("repo");
    let workspace = repo.join("workspace");
    let dot_git = workspace.join(".git");
    std::fs::create_dir_all(repo.join(".git")).expect("create parent .git");
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let workspace_root =
        AbsolutePathBuf::from_absolute_path(&workspace).expect("absolute workspace");
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: workspace_root.into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, &workspace, BwrapOptions::default())
        .expect("filesystem args");
    assert_empty_directory_mounted_read_only(&args.args, &dot_git);
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".agents"));
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".codex"));
    assert_eq!(
        synthetic_mount_target_paths(&args),
        vec![
            workspace.join(".codex"),
            dot_git,
            workspace.join(".agents"),
            workspace.join(".aws"),
        ],
    );
}

#[cfg(unix)]
#[test]
fn symlinked_missing_child_git_under_parent_repo_mounts_effective_path_read_only() {
    let temp_dir = TempDir::new().expect("temp dir");
    let repo = temp_dir.path().join("repo");
    let workspace = repo.join("workspace");
    let link_repo = temp_dir.path().join("link-repo");
    let link_workspace = link_repo.join("workspace");
    let dot_git = workspace.join(".git");
    std::fs::create_dir_all(repo.join(".git")).expect("create parent .git");
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::os::unix::fs::symlink(&repo, &link_repo).expect("create symlinked repo");

    let link_workspace_root =
        AbsolutePathBuf::from_absolute_path(&link_workspace).expect("absolute symlinked workspace");
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: link_workspace_root.into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, &link_workspace, BwrapOptions::default())
        .expect("filesystem args");
    assert_empty_directory_mounted_read_only(&args.args, &dot_git);
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".agents"));
    assert_empty_directory_mounted_read_only(&args.args, &workspace.join(".codex"));
    assert_eq!(
        synthetic_mount_target_paths(&args),
        vec![
            workspace.join(".codex"),
            dot_git,
            workspace.join(".agents"),
            workspace.join(".aws"),
        ],
    );
}

#[test]
fn ignores_missing_writable_roots() {
    let temp_dir = TempDir::new().expect("temp dir");
    let existing_root = temp_dir.path().join("existing");
    let missing_root = temp_dir.path().join("missing");
    std::fs::create_dir(&existing_root).expect("create existing root");

    let policy = FileSystemSandboxPolicy::workspace_write(
        &[
            AbsolutePathBuf::try_from(existing_root.as_path()).expect("absolute existing root"),
            AbsolutePathBuf::try_from(missing_root.as_path()).expect("absolute missing root"),
        ],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let existing_root = path_to_string(&existing_root);
    let missing_root = path_to_string(&missing_root);

    assert!(
        args.args
            .windows(3)
            .any(|window| { window == ["--bind", existing_root.as_str(), existing_root.as_str()] }),
        "existing writable root should be rebound writable",
    );
    assert!(
        !args.args.iter().any(|arg| arg == &missing_root),
        "missing writable root should be skipped",
    );
}

#[test]
fn missing_project_root_metadata_carveouts_use_metadata_path_masks() {
    let temp_dir = TempDir::new().expect("temp dir");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some(".git".into())),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some(".agents".into())),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some(".codex".into())),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let dot_git = path_to_string(&temp_dir.path().join(".git"));
    let dot_agents = path_to_string(&temp_dir.path().join(".agents"));
    let dot_codex = path_to_string(&temp_dir.path().join(".codex"));

    assert_empty_directory_mounted_read_only(&args.args, Path::new(&dot_git));
    assert_empty_directory_mounted_read_only(&args.args, Path::new(&dot_agents));
    assert_empty_directory_mounted_read_only(&args.args, Path::new(&dot_codex));
    assert!(args.preserved_files.is_empty());
    let synthetic_targets = synthetic_mount_target_paths(&args);
    assert!(synthetic_targets.contains(&PathBuf::from(&dot_git)));
    assert!(synthetic_targets.contains(&PathBuf::from(&dot_agents)));
    assert!(synthetic_targets.contains(&PathBuf::from(&dot_codex)));
}

#[test]
fn missing_user_project_root_subpath_rules_are_still_enforced() {
    let temp_dir = TempDir::new().expect("temp dir");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(/*subpath*/ None),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some(".vscode".into())),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::project_roots(Some(".secrets".into())),
            },
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let dot_vscode = path_to_string(&temp_dir.path().join(".vscode"));
    let dot_secrets = path_to_string(&temp_dir.path().join(".secrets"));

    assert_empty_file_bound_without_perms(&args.args, Path::new(&dot_vscode));
    assert_empty_file_bound_without_perms(&args.args, Path::new(&dot_secrets));
}

#[test]
fn mounts_dev_before_writable_dev_binds() {
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[AbsolutePathBuf::try_from(Path::new("/dev")).expect("/dev path")],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    let args = create_filesystem_args(&sandbox_policy, Path::new("/"), BwrapOptions::default())
        .expect("bwrap fs args");
    assert!(args.preserved_files.is_empty());
    assert_eq!(
        synthetic_mount_target_paths(&args),
        vec![
            PathBuf::from("/.aws"),
            PathBuf::from("/.git"),
            PathBuf::from("/.agents"),
            PathBuf::from("/.codex"),
            PathBuf::from("/dev/.git"),
            PathBuf::from("/dev/.agents"),
            PathBuf::from("/dev/.codex"),
            PathBuf::from("/dev/.aws"),
        ]
    );
    let dev_mounts = args
        .args
        .windows(2)
        .enumerate()
        .filter_map(|(index, args)| (args == ["--dev", "/dev"]).then_some(index))
        .collect::<Vec<_>>();
    let [initial_dev_mount, restored_dev_mount] = dev_mounts.as_slice() else {
        panic!("expected exactly two /dev mounts, got {dev_mounts:?}");
    };
    let root_bind = args
        .args
        .windows(3)
        .position(|args| args == ["--bind", "/", "/"])
        .expect("root bind");
    let dev_bind = args
        .args
        .windows(3)
        .position(|args| args == ["--bind", "/dev", "/dev"])
        .expect("/dev bind");
    assert!(*initial_dev_mount < root_bind && root_bind < *restored_dev_mount);
    assert!(*restored_dev_mount < dev_bind);
}

#[test]
fn non_utf8_daemon_socket_mask_path_is_rejected() {
    let daemon_directory = PathBuf::from(OsString::from_vec(b"/tmp/codex-daemon-\xff".to_vec()));
    assert!(
        append_daemon_socket_masks(
            &mut Vec::new(),
            Path::new("/"),
            &BTreeSet::from([daemon_directory]),
        )
        .is_err()
    );
}

#[test]
fn read_only_tmp_carveout_keeps_daemon_sockets_masked() {
    let policy = FileSystemSandboxPolicy::restricted(
        [
            ("/", FileSystemAccessMode::Write),
            ("/tmp", FileSystemAccessMode::Read),
        ]
        .into_iter()
        .map(|(path, access)| {
            FileSystemSandboxEntry::new(
                AbsolutePathBuf::from_absolute_path(path).unwrap().into(),
                access,
            )
        })
        .collect(),
    );
    let args = create_filesystem_args(&policy, Path::new("/"), BwrapOptions::default())
        .expect("filesystem args");
    let tmp_bind = args
        .args
        .windows(3)
        .position(|window| window == ["--ro-bind", "/tmp", "/tmp"])
        .expect("read-only tmp bind");
    let daemon_directory = path_to_string(&codex_uds::shared_daemon_socket_directory().unwrap());
    assert_eq!(
        &args.args[tmp_bind + 3..tmp_bind + 9],
        [
            "--perms",
            "000",
            "--tmpfs",
            &daemon_directory,
            "--remount-ro",
            &daemon_directory
        ],
    );
}

#[test]
fn restricted_read_only_uses_scoped_read_roots_instead_of_erroring() {
    let temp_dir = TempDir::new().expect("temp dir");
    let readable_root = temp_dir.path().join("readable");
    std::fs::create_dir(&readable_root).expect("create readable root");

    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: AbsolutePathBuf::try_from(readable_root.as_path())
            .expect("absolute readable root")
            .into(),
        access: FileSystemAccessMode::Read,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert_eq!(args.args[0..4], ["--tmpfs", "/", "--dev", "/dev"]);

    let readable_root_str = path_to_string(&readable_root);
    assert!(args.args.windows(3).any(|window| {
        window
            == [
                "--ro-bind",
                readable_root_str.as_str(),
                readable_root_str.as_str(),
            ]
    }));
}

#[test]
fn restricted_read_only_with_platform_defaults_includes_usr_when_present() {
    let temp_dir = TempDir::new().expect("temp dir");
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: FileSystemPath::Special {
            value: FileSystemSpecialPath::Minimal,
        },
        access: FileSystemAccessMode::Read,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert!(
        args.args
            .starts_with(&["--tmpfs".to_string(), "/".to_string()])
    );

    if Path::new("/usr").exists() {
        assert!(
            args.args
                .windows(3)
                .any(|window| window == ["--ro-bind", "/usr", "/usr"])
        );
    }
}

/// The same rule read straight off the argv, so it can be checked without a host `/tmp`:
/// `create_filesystem_args` needs one for the daemon socket directory it hides in every sandbox.
#[test]
fn the_helper_executable_is_bound_read_only_only_where_nothing_else_reaches_it() {
    let temp_dir = TempDir::new().expect("temp dir");
    let covered = temp_dir.path().join("install");
    let uncovered = temp_dir.path().join("build").join("deps");
    std::fs::create_dir_all(&covered).expect("create install dir");
    std::fs::create_dir_all(&uncovered).expect("create deps dir");
    let in_covered = covered.join("codex");
    let in_uncovered = uncovered.join("codex");
    let gone = uncovered.join("codex-gone");
    for path in [&in_covered, &in_uncovered] {
        std::fs::write(path, b"#!/bin/sh\n").expect("write helper");
    }
    let writable = AbsolutePathBuf::from_absolute_path(temp_dir.path().join("workspace"))
        .expect("absolute writable root");
    let writable_roots = vec![WritableRoot {
        root: writable,
        read_only_subpaths: Vec::new(),
        protected_metadata_names: Vec::new(),
    }];

    // Nothing reaches it: the folders and the file are mounted, and the file read-only.
    let mut args = Vec::new();
    append_sandbox_helper_executable_args(
        &mut args,
        &in_uncovered,
        &[temp_dir.path().join("elsewhere").to_path_buf()],
        &writable_roots,
    );
    assert_read_only_bind(&args, &in_uncovered);
    assert!(
        args.windows(2)
            .any(|window| window[0] == "--dir" && window[1] == path_to_string(uncovered.as_path())),
        "{args:#?}"
    );
    assert_eq!(
        args.iter().filter(|arg| *arg == "--ro-bind").count(),
        1,
        "only the executable itself becomes visible: {args:#?}"
    );

    // A read root already brings it in, so nothing is added.
    let mut args = Vec::new();
    append_sandbox_helper_executable_args(&mut args, &in_covered, &[covered.clone()], &[]);
    assert!(args.is_empty(), "{args:#?}");

    // A writable root reaches it: re-binding it read-only would take access away.
    let mut args = Vec::new();
    append_sandbox_helper_executable_args(
        &mut args,
        &temp_dir.path().join("workspace").join("codex"),
        &[],
        &writable_roots,
    );
    assert!(args.is_empty(), "{args:#?}");

    // An executable that is not there cannot be mounted; bubblewrap would stop on the source.
    let mut args = Vec::new();
    append_sandbox_helper_executable_args(&mut args, &gone, &[], &writable_roots);
    assert!(args.is_empty(), "{args:#?}");
}

/// The Linux helper re-enters itself inside the sandbox to apply seccomp, so an executable
/// that no read root covers must still be visible there. Without the bind bubblewrap stops
/// with `execvp <exe>: No such file or directory` before the command runs.
#[test]
fn restricted_read_root_binds_the_helper_executable_itself_must_re_enter() {
    use std::os::unix::fs::PermissionsExt as _;

    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir(&workspace).expect("create workspace");
    let helper_dir = temp_dir.path().join("install").join("bin");
    std::fs::create_dir_all(&helper_dir).expect("create helper dir");
    let helper = helper_dir.join("codex");
    std::fs::write(&helper, b"#!/bin/sh\n").expect("write helper");
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755))
        .expect("make helper executable");

    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::try_from(workspace.as_path())
                .expect("absolute workspace")
                .into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(
        &policy,
        workspace.as_path(),
        BwrapOptions {
            helper_executable: Some(helper.clone()),
            ..BwrapOptions::default()
        },
    )
    .expect("filesystem args");

    assert_read_only_bind(&args.args, &helper);
    assert_no_missing_bind_source(&args.args);
    // Nothing about the helper may become writable: only the file itself is bound, and read-only.
    let helper_str = path_to_string(&helper);
    assert!(
        !args
            .args
            .windows(3)
            .any(|window| window == ["--bind", helper_str.as_str(), helper_str.as_str()]),
        "the helper must stay read-only: {:?}",
        args.args
    );
    // The bind target has to exist under `--tmpfs /`, so its folders are created for it.
    let bound_at = args
        .args
        .iter()
        .position(|arg| arg == &helper_str)
        .expect("helper bind");
    let helper_parent = path_to_string(helper.parent().expect("helper parent"));
    let dir_created_at = args
        .args
        .windows(2)
        .rposition(|window| window[0] == "--dir" && window[1] == helper_parent)
        .map(|position| position + 1)
        .expect("the helper's folder is created before it is bound");
    assert!(dir_created_at < bound_at, "{:?}", args.args);
}

/// The bind is only for an executable nothing else reaches: a read root that already covers
/// the helper brings it in, and must not be narrowed to the file alone.
#[test]
fn helper_executable_under_a_read_root_is_not_bound_again() {
    let temp_dir = TempDir::new().expect("temp dir");
    let install = temp_dir.path().join("install");
    std::fs::create_dir_all(&install).expect("create install dir");
    let helper = install.join("codex");
    std::fs::write(&helper, b"#!/bin/sh\n").expect("write helper");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir(&workspace).expect("create workspace");

    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::try_from(install.as_path())
                .expect("absolute install dir")
                .into(),
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::try_from(workspace.as_path())
                .expect("absolute workspace")
                .into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(
        &policy,
        workspace.as_path(),
        BwrapOptions {
            helper_executable: Some(helper.clone()),
            ..BwrapOptions::default()
        },
    )
    .expect("filesystem args");

    assert_read_only_bind(&args.args, install.as_path());
    assert!(
        !args.args.iter().any(|arg| arg == "--dir"),
        "a covered helper needs no folder created for it: {:?}",
        args.args
    );
    assert!(
        !is_read_only_bound(&args.args, &helper),
        "the whole folder is already read-only, the file alone must not replace it: {:?}",
        args.args
    );
}

/// A helper inside a writable root is visible through that root. Re-binding it read-only
/// would take write access away from a policy that has it, so the mount plan leaves it alone.
#[test]
fn helper_executable_under_a_writable_root_keeps_its_write_access() {
    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    let helper = workspace.join("codex");
    std::fs::write(&helper, b"#!/bin/sh\n").expect("write helper");

    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: AbsolutePathBuf::try_from(workspace.as_path())
            .expect("absolute workspace")
            .into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);

    let args = create_filesystem_args(
        &policy,
        workspace.as_path(),
        BwrapOptions {
            helper_executable: Some(helper.clone()),
            ..BwrapOptions::default()
        },
    )
    .expect("filesystem args");

    let workspace_str = path_to_string(&workspace);
    assert!(
        args.args
            .windows(3)
            .any(|window| window == ["--bind", workspace_str.as_str(), workspace_str.as_str()]),
        "the writable root must stay writable: {:?}",
        args.args
    );
    assert!(!is_read_only_bound(&args.args, &helper), "{:?}", args.args);
}

/// The rule that keeps a deny mask one bubblewrap can mount, read straight off the predicate, so
/// it can be checked without a host `/tmp`: `create_filesystem_args` needs one for the daemon
/// socket directory every sandbox hides.
#[test]
fn a_deny_mask_only_goes_where_the_view_has_a_destination_for_it() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().canonicalize().expect("canonical temp dir");
    let view_root = root.join("workspace");
    let outside = root.join("elsewhere");
    std::fs::create_dir_all(&view_root).expect("create view root");
    std::fs::create_dir_all(view_root.join("plain")).expect("create plain dir");
    std::fs::create_dir_all(outside.join("sessions")).expect("create outside sessions");
    // A mask on a directory mounts on the location its name opens, not on the name.
    std::os::unix::fs::symlink(outside.join("sessions"), view_root.join("link-out"))
        .expect("link out of the view");
    std::os::unix::fs::symlink(view_root.join("plain"), view_root.join("link-in"))
        .expect("link inside the view");

    let view = vec![view_root.clone()];

    // The name is inside the mounted root, so the mount has a destination.
    assert!(masked_path_reaches_the_sandbox_view(
        view_root.join("secret").as_path(),
        Some(&view)
    ));
    // A name outside every mounted root is not in the sandbox at all: there is nothing to
    // mount on and nothing to hide.
    assert!(
        !masked_path_reaches_the_sandbox_view(outside.join("sessions").as_path(), Some(&view)),
        "the empty root already hides this"
    );
    // A link into that folder has no destination either, because the mount follows the link.
    assert!(
        !masked_path_reaches_the_sandbox_view(view_root.join("link-out").as_path(), Some(&view)),
        "bubblewrap would stop on the location the link opens"
    );
    // A link that stays inside the view keeps its mask: the location it opens is mounted.
    assert!(masked_path_reaches_the_sandbox_view(
        view_root.join("link-in").as_path(),
        Some(&view)
    ));
    // The view that shows the whole file system has a destination for every name.
    assert!(masked_path_reaches_the_sandbox_view(
        outside.join("sessions").as_path(),
        None
    ));
}

/// A `sessions` folder symlinked out of the Codex home put two unreachable masks in every
/// confined command of the session: the confinement denies the name *and* the location the link
/// opens (`secret_denial_locations`), and bubblewrap can mount on neither when the location is
/// outside the sandbox, so it died with `Can't mount tmpfs on <path>: No such file or directory`
/// before the command ran. A denied name that *is* inside a mounted root must still be masked.
#[test]
fn a_denied_name_the_sandbox_view_cannot_reach_is_not_masked() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().canonicalize().expect("canonical temp dir");
    let workspace = root.join("workspace");
    let secret = workspace.join("secret");
    let codex_home = root.join("home");
    let external_sessions = root.join("external").join("sessions");
    std::fs::create_dir_all(&secret).expect("create secret dir");
    std::fs::create_dir_all(&codex_home).expect("create codex home");
    std::fs::create_dir_all(&external_sessions).expect("create external sessions");
    std::os::unix::fs::symlink(&external_sessions, codex_home.join("sessions"))
        .expect("link the sessions folder");

    let entry = |path: &std::path::Path, access| FileSystemSandboxEntry {
        path: AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        access,
        missing_path_behavior: None,
    };
    let policy = FileSystemSandboxPolicy::restricted(vec![
        entry(&workspace, FileSystemAccessMode::Write),
        entry(&secret, FileSystemAccessMode::Deny),
        entry(&codex_home.join("sessions"), FileSystemAccessMode::Deny),
        entry(&external_sessions, FileSystemAccessMode::Deny),
    ]);

    let args = create_filesystem_args(&policy, &workspace, BwrapOptions::default())
        .expect("filesystem args");

    let masked: Vec<&str> = args
        .args
        .windows(2)
        .filter(|window| window[0] == "--tmpfs")
        .map(|window| window[1].as_str())
        .collect();

    let secret_str = path_to_string(&secret);
    assert!(
        masked.contains(&secret_str.as_str()),
        "a denied name inside the mounted root keeps its mask: {:?}",
        args.args
    );
    let sessions_path = codex_home.join("sessions");
    let sessions_str = path_to_string(&sessions_path);
    let external_str = path_to_string(&external_sessions);
    assert!(
        !masked.contains(&sessions_str.as_str()),
        "the link has nothing behind it inside the sandbox: {:?}",
        args.args
    );
    assert!(
        !masked.contains(&external_str.as_str()),
        "the location the link opens is outside the sandbox: {:?}",
        args.args
    );
    let workspace_str = path_to_string(&workspace);
    assert!(
        args.args
            .windows(3)
            .any(|window| window == ["--bind", workspace_str.as_str(), workspace_str.as_str()]),
        "the command still gets its own root: {:?}",
        args.args
    );
}

#[test]
fn split_policy_reapplies_unreadable_carveouts_after_writable_binds() {
    let temp_dir = TempDir::new().expect("temp dir");
    let writable_root = temp_dir.path().join("workspace");
    let blocked = writable_root.join("blocked");
    std::fs::create_dir_all(&blocked).expect("create blocked dir");
    let writable_root =
        AbsolutePathBuf::from_absolute_path(&writable_root).expect("absolute writable root");
    let blocked = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked dir");
    let writable_root_str = path_to_string(writable_root.as_path());
    let blocked_str = path_to_string(blocked.as_path());
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: writable_root.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");

    assert!(args.args.windows(3).any(|window| {
        window
            == [
                "--bind",
                writable_root_str.as_str(),
                writable_root_str.as_str(),
            ]
    }));
    let blocked_mask_index = args
        .args
        .windows(6)
        .position(|window| {
            window
                == [
                    "--perms",
                    "000",
                    "--tmpfs",
                    blocked_str.as_str(),
                    "--remount-ro",
                    blocked_str.as_str(),
                ]
        })
        .expect("blocked directory should be remounted unreadable");

    let writable_root_bind_index = args
        .args
        .windows(3)
        .position(|window| {
            window
                == [
                    "--bind",
                    writable_root_str.as_str(),
                    writable_root_str.as_str(),
                ]
        })
        .expect("writable root should be rebound writable");

    assert!(
        writable_root_bind_index < blocked_mask_index,
        "expected unreadable carveout to be re-applied after writable bind: {:#?}",
        args.args
    );
}

#[test]
fn split_policy_reenables_nested_writable_subpaths_after_read_only_parent() {
    let temp_dir = TempDir::new().expect("temp dir");
    let writable_root = temp_dir.path().join("workspace");
    let docs = writable_root.join("docs");
    let docs_public = docs.join("public");
    std::fs::create_dir_all(&docs_public).expect("create docs/public");
    let writable_root =
        AbsolutePathBuf::from_absolute_path(&writable_root).expect("absolute writable root");
    let docs = AbsolutePathBuf::from_absolute_path(&docs).expect("absolute docs");
    let docs_public =
        AbsolutePathBuf::from_absolute_path(&docs_public).expect("absolute docs/public");
    let mut entries = vec![
        FileSystemSandboxEntry::new(writable_root.into(), FileSystemAccessMode::Write),
        FileSystemSandboxEntry::new(docs.clone().into(), FileSystemAccessMode::Read),
        FileSystemSandboxEntry::new(docs_public.clone().into(), FileSystemAccessMode::Write),
    ];
    for name in [".git", ".agents", ".codex", ".aws"] {
        entries.push(FileSystemSandboxEntry::skip_missing_path(
            docs_public.join(name).into(),
            FileSystemAccessMode::Read,
        ));
    }
    let policy = FileSystemSandboxPolicy::restricted(entries);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let docs_str = path_to_string(docs.as_path());
    let docs_public_str = path_to_string(docs_public.as_path());
    let docs_ro_index = args
        .args
        .windows(3)
        .position(|window| window == ["--ro-bind", docs_str.as_str(), docs_str.as_str()])
        .expect("docs should be remounted read-only");
    let docs_public_rw_index = args
        .args
        .windows(3)
        .position(|window| window == ["--bind", docs_public_str.as_str(), docs_public_str.as_str()])
        .expect("docs/public should be rebound writable");

    assert!(
        docs_ro_index < docs_public_rw_index,
        "expected read-only parent remount before nested writable bind: {:#?}",
        args.args
    );
    for name in [".git", ".agents", ".codex", ".aws"] {
        let metadata_path = path_to_string(docs_public.join(name).as_path());
        let mount_indices = args
            .args
            .windows(2)
            .enumerate()
            .filter_map(|(index, window)| {
                (window == ["--tmpfs", metadata_path.as_str()]).then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(mount_indices.len(), 1, "one mount for {metadata_path}");
        assert!(
            docs_public_rw_index < mount_indices[0],
            "metadata must be mounted after its writable root: {:#?}",
            args.args
        );
    }
}

#[test]
fn split_policy_reenables_writable_subpaths_after_unreadable_parent() {
    let temp_dir = TempDir::new().expect("temp dir");
    let blocked = temp_dir.path().join("blocked");
    let allowed = blocked.join("allowed");
    std::fs::create_dir_all(&allowed).expect("create blocked/allowed");
    let blocked = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked");
    let allowed = AbsolutePathBuf::from_absolute_path(&allowed).expect("absolute allowed");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.clone().into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: allowed.clone().into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let blocked_str = path_to_string(blocked.as_path());
    let allowed_str = path_to_string(allowed.as_path());
    let blocked_none_index = args
        .args
        .windows(4)
        .position(|window| window == ["--perms", "111", "--tmpfs", blocked_str.as_str()])
        .expect("blocked should be masked first");
    let allowed_dir_index = args
        .args
        .windows(2)
        .position(|window| window == ["--dir", allowed_str.as_str()])
        .expect("allowed mount target should be recreated");
    let blocked_remount_ro_index = args
        .args
        .windows(2)
        .position(|window| window == ["--remount-ro", blocked_str.as_str()])
        .expect("blocked directory should be remounted read-only");
    let allowed_bind_index = args
        .args
        .windows(3)
        .position(|window| window == ["--bind", allowed_str.as_str(), allowed_str.as_str()])
        .expect("allowed path should be rebound writable");

    assert!(
        blocked_none_index < allowed_dir_index
            && allowed_dir_index < blocked_remount_ro_index
            && blocked_remount_ro_index < allowed_bind_index,
        "expected writable child target recreation before remounting and rebinding under unreadable parent: {:#?}",
        args.args
    );
}

#[test]
fn split_policy_reenables_writable_files_after_unreadable_parent() {
    let temp_dir = TempDir::new().expect("temp dir");
    let blocked = temp_dir.path().join("blocked");
    let allowed_dir = blocked.join("allowed");
    let allowed_file = allowed_dir.join("note.txt");
    std::fs::create_dir_all(&allowed_dir).expect("create blocked/allowed");
    std::fs::write(&allowed_file, "ok").expect("create note");
    let blocked = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked");
    let allowed_dir =
        AbsolutePathBuf::from_absolute_path(&allowed_dir).expect("absolute allowed dir");
    let allowed_file =
        AbsolutePathBuf::from_absolute_path(&allowed_file).expect("absolute allowed file");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.clone().into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: allowed_file.clone().into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let blocked_str = path_to_string(blocked.as_path());
    let allowed_dir_str = path_to_string(allowed_dir.as_path());
    let allowed_file_str = path_to_string(allowed_file.as_path());

    assert!(
        args.args
            .windows(2)
            .any(|window| window == ["--dir", allowed_dir_str.as_str()]),
        "expected ancestor directory to be recreated: {:#?}",
        args.args
    );
    assert!(
        !args
            .args
            .windows(2)
            .any(|window| window == ["--dir", allowed_file_str.as_str()]),
        "writable file target should not be converted into a directory: {:#?}",
        args.args
    );
    let blocked_none_index = args
        .args
        .windows(4)
        .position(|window| window == ["--perms", "111", "--tmpfs", blocked_str.as_str()])
        .expect("blocked should be masked first");
    let allowed_bind_index = args
        .args
        .windows(3)
        .position(|window| {
            window
                == [
                    "--bind",
                    allowed_file_str.as_str(),
                    allowed_file_str.as_str(),
                ]
        })
        .expect("allowed file should be rebound writable");

    assert!(
        blocked_none_index < allowed_bind_index,
        "expected unreadable parent mask before rebinding writable file child: {:#?}",
        args.args
    );
}

#[test]
fn split_policy_reenables_nested_writable_roots_after_unreadable_parent() {
    let temp_dir = TempDir::new().expect("temp dir");
    let writable_root = temp_dir.path().join("workspace");
    let blocked = writable_root.join("blocked");
    let allowed = blocked.join("allowed");
    std::fs::create_dir_all(&allowed).expect("create blocked/allowed dir");
    let writable_root =
        AbsolutePathBuf::from_absolute_path(&writable_root).expect("absolute writable root");
    let blocked = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked dir");
    let allowed = AbsolutePathBuf::from_absolute_path(&allowed).expect("absolute allowed dir");
    let blocked_str = path_to_string(blocked.as_path());
    let allowed_str = path_to_string(allowed.as_path());
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: writable_root.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: allowed.into(),
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let blocked_none_index = args
        .args
        .windows(4)
        .position(|window| window == ["--perms", "111", "--tmpfs", blocked_str.as_str()])
        .expect("blocked should be masked first");
    let allowed_dir_index = args
        .args
        .windows(2)
        .position(|window| window == ["--dir", allowed_str.as_str()])
        .expect("allowed mount target should be recreated");
    let allowed_bind_index = args
        .args
        .windows(3)
        .position(|window| window == ["--bind", allowed_str.as_str(), allowed_str.as_str()])
        .expect("allowed path should be rebound writable");

    assert!(
        blocked_none_index < allowed_dir_index && allowed_dir_index < allowed_bind_index,
        "expected unreadable parent mask before recreating and rebinding writable child: {:#?}",
        args.args
    );
}

#[test]
fn split_policy_masks_root_read_directory_carveouts() {
    let temp_dir = TempDir::new().expect("temp dir");
    let blocked = temp_dir.path().join("blocked");
    std::fs::create_dir_all(&blocked).expect("create blocked dir");
    let blocked = AbsolutePathBuf::from_absolute_path(&blocked).expect("absolute blocked dir");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked.clone().into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    let blocked_str = path_to_string(blocked.as_path());

    assert!(
        args.args
            .windows(3)
            .any(|window| window == ["--ro-bind", "/", "/"])
    );
    assert!(
        args.args
            .windows(4)
            .any(|window| { window == ["--perms", "000", "--tmpfs", blocked_str.as_str()] })
    );
    assert!(
        args.args
            .windows(2)
            .any(|window| window == ["--remount-ro", blocked_str.as_str()])
    );
}

#[test]
fn split_policy_masks_root_read_file_carveouts() {
    let temp_dir = TempDir::new().expect("temp dir");
    let blocked_file = temp_dir.path().join("blocked.txt");
    let second_blocked_file = temp_dir.path().join("second-blocked.txt");
    std::fs::write(&blocked_file, "secret").expect("create blocked file");
    std::fs::write(&second_blocked_file, "dummy secret").expect("create second blocked file");
    let blocked_file =
        AbsolutePathBuf::from_absolute_path(&blocked_file).expect("absolute blocked file");
    let policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: blocked_file.clone().into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: AbsolutePathBuf::from_absolute_path(&second_blocked_file)
                .expect("absolute second blocked file")
                .into(),
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);

    let args = create_filesystem_args(&policy, temp_dir.path(), BwrapOptions::default())
        .expect("filesystem args");
    assert_eq!(args.preserved_files.len(), 2);
    assert_bind_data_uses_distinct_preserved_fds(&args);
    assert!(args.synthetic_mount_targets.is_empty());
    for blocked_file in [blocked_file.as_path(), second_blocked_file.as_path()] {
        assert!(args.args.windows(5).any(|window| {
            window[0] == "--perms"
                && window[1] == "000"
                && window[2] == "--ro-bind-data"
                && window[4] == path_to_string(blocked_file)
        }));
    }
}

fn assert_bind_data_uses_distinct_preserved_fds(args: &BwrapArgs) {
    let mount_fds = args
        .args
        .windows(3)
        .filter(|window| window[0] == "--ro-bind-data")
        .map(|window| window[1].parse::<i32>().expect("bind-data fd"))
        .collect::<Vec<_>>();
    let distinct_fds = mount_fds.iter().copied().collect::<HashSet<_>>();
    assert_eq!(mount_fds.len(), distinct_fds.len());
    assert_eq!(
        distinct_fds,
        args.preserved_files
            .iter()
            .map(AsRawFd::as_raw_fd)
            .collect()
    );
}

#[test]
fn unreadable_globs_expand_existing_matches_with_configured_depth() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root_env = temp_dir.path().join(".env");
    let nested_env = temp_dir.path().join("app").join(".env");
    let too_deep_env = temp_dir.path().join("app").join("deep").join(".env");
    let literal_env = temp_dir.path().join("[literal.env");
    std::fs::create_dir_all(too_deep_env.parent().expect("parent")).expect("create parent");
    std::fs::write(temp_dir.path().join(".gitignore"), ".env\n").expect("write gitignore");
    std::fs::write(&root_env, "secret").expect("write root env");
    std::fs::write(&nested_env, "secret").expect("write nested env");
    std::fs::write(&too_deep_env, "secret").expect("write deep env");
    std::fs::write(&literal_env, "secret").expect("write literal class env");
    let policy =
        default_policy_with_unreadable_glob(format!("{}/**/*.env", temp_dir.path().display()));

    let args = create_filesystem_args(
        &policy,
        temp_dir.path(),
        BwrapOptions {
            glob_scan_max_depth: Some(2),
            ..Default::default()
        },
    )
    .expect("filesystem args");

    assert_file_masked(&args.args, &root_env);
    assert_file_masked(&args.args, &nested_env);
    assert!(
        !args
            .args
            .iter()
            .any(|arg| arg == &path_to_string(&too_deep_env)),
        "max depth should keep deeper matches out of bwrap args: {:#?}",
        args.args
    );
    for (glob, expected) in [
        ("*.env", vec![root_env.clone(), literal_env.clone()]),
        (
            "**/*.env",
            vec![root_env, literal_env.clone(), nested_env.clone()],
        ),
        ("app*/.env", vec![nested_env]),
        ("[*.env", vec![literal_env.clone()]),
        (r"\[*.env", vec![literal_env]),
    ] {
        assert_eq!(
            expand_unreadable_globs(
                &[format!("{}/{glob}", temp_dir.path().display())],
                temp_dir.path(),
                /*max_depth*/ Some(2),
            )
            .expect("expand scanner glob"),
            expected
                .into_iter()
                .map(|path| AbsolutePathBuf::from_absolute_path_checked(path)
                    .expect("absolute path"))
                .collect::<Vec<_>>(),
        );
    }
}

#[cfg(unix)]
#[test]
fn unreadable_globs_add_canonical_targets_for_symlink_matches() {
    let temp_dir = TempDir::new().expect("temp dir");
    let real_root = temp_dir.path().join("real");
    let link_root = temp_dir.path().join("link");
    let real_secret = real_root.join("secret.env");
    std::fs::create_dir_all(&real_root).expect("create real root");
    std::fs::write(&real_secret, "secret").expect("write real secret");
    std::os::unix::fs::symlink(&real_root, &link_root).expect("create symlink");
    let policy = default_policy_with_unreadable_glob(format!("{}/**/*.env", link_root.display()));

    let args = create_filesystem_args(
        &policy,
        temp_dir.path(),
        BwrapOptions {
            glob_scan_max_depth: Some(2),
            ..Default::default()
        },
    )
    .expect("filesystem args");

    assert_file_masked(&args.args, &real_secret);
}

#[test]
fn unreadable_glob_root_metadata_errors_fail_before_scanning() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().join("loop");
    std::os::unix::fs::symlink(&root, &root).expect("create symlink loop");
    let error = expand_unreadable_globs(
        &[format!("{}/**/.env", root.display())],
        temp_dir.path(),
        /*max_depth*/ None,
    )
    .expect_err("metadata errors must reject deny-glob expansion")
    .to_string();

    assert!(error.contains(&root.display().to_string()));
    assert!(error.contains(&io::Error::from_raw_os_error(libc::ELOOP).to_string()));
}

#[test]
fn unreadable_glob_traversal_errors_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipping permission fixture as root");
        return;
    }
    let temp = TempDir::new().expect("temp dir");
    let denied = temp.path().join("denied");
    fs::create_dir(&denied).expect("create denied directory");
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o0)).expect("deny traversal");
    // Keep the denied directory within the scan depth: ignore versions differ
    // on whether parallel walks report errors at the depth boundary.
    let results = [None, Some(2)].map(|max_depth| {
        expand_unreadable_globs(
            &[format!("{}/**/*.env", temp.path().display())],
            temp.path(),
            max_depth,
        )
    });
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o700)).expect("restore traversal");
    for result in results {
        let error = result.expect_err("incomplete scans must fail").to_string();
        assert!(error.contains(&denied.display().to_string()));
        assert!(error.contains(&io::Error::from_raw_os_error(libc::EACCES).to_string()));
    }
}

#[test]
fn unreadable_globs_skip_absent_and_non_directory_roots() {
    let temp_dir = TempDir::new().expect("temp dir");
    let missing = temp_dir.path().join("missing");
    let file = temp_dir.path().join("file");
    fs::write(&file, "ordinary file").expect("write file");

    for root in [missing, file.join("child"), file] {
        let paths = expand_unreadable_globs(
            &[format!("{}/**/.env", root.display())],
            temp_dir.path(),
            /*max_depth*/ None,
        )
        .expect("roots without possible matches should be skipped");

        assert_eq!(paths, Vec::<AbsolutePathBuf>::new());
    }
}

#[test]
fn unreadable_globs_follow_symlink_roots() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().join("data");
    fs::create_dir(&root).expect("create directory");
    let secret = root.join(".env");
    fs::write(&secret, "secret").expect("write secret");
    let link = temp_dir.path().join("link");
    std::os::unix::fs::symlink(&root, &link).expect("create directory symlink");

    std::os::unix::fs::symlink(&root, root.join("cycle")).expect("child directory link");
    let outside = temp_dir.path().join("outside.txt");
    fs::write(&outside, "public").expect("outside file");
    std::os::unix::fs::symlink(outside, root.join("alias.env")).expect("matching child symlink");
    let paths = expand_unreadable_globs(
        &[format!("{}/**/*.env", link.display())],
        temp_dir.path(),
        /*max_depth*/ None,
    )
    .expect("expand deny glob");
    let expected = [secret, link.join(".env")]
        .into_iter()
        .map(|path| AbsolutePathBuf::from_absolute_path_checked(path).expect("absolute path"))
        .collect::<Vec<_>>();

    assert_eq!(paths, expected);
}

#[test]
fn root_prefix_unreadable_globs_fail_closed_on_linux() {
    let policy = default_policy_with_unreadable_glob("/**/*.env".to_string());
    let error = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &policy,
        Path::new("/tmp"),
        Path::new("/tmp"),
        BwrapOptions::default(),
    )
    .expect_err("root-prefix deny-read glob must reject sandbox construction");

    assert_eq!(
        error.to_string(),
        "Fatal error: unreadable glob `/**/*.env` cannot be safely expanded; use a pattern with a non-root directory prefix"
    );
}

/// Assert that `path` is masked due to a bwrap arg sequence like:
///
/// `bwrap ... --perms 000 --ro-bind-data FD PATH`
fn assert_file_masked(args: &[String], path: &Path) {
    let path = path_to_string(path);
    assert!(
        args.windows(5).any(|window| {
            window[0] == "--perms"
                && window[1] == "000"
                && window[2] == "--ro-bind-data"
                && window[4] == path
        }),
        "expected file mask for {path}: {args:#?}"
    );
}

/// Assert that `path` is backed by an fd-supplied empty file without
/// changing the next mount operation's permissions.
fn assert_empty_file_bound_without_perms(args: &[String], path: &Path) {
    let path = path_to_string(path);
    assert!(
        args.windows(3)
            .any(|window| { window[0] == "--ro-bind-data" && window[2] == path }),
        "expected empty file bind for {path}: {args:#?}"
    );
    assert!(
        !args.windows(5).any(|window| {
            window[0] == "--perms"
                && window[1] == "000"
                && window[2] == "--ro-bind-data"
                && window[4] == path
        }),
        "missing path bind should not set explicit file perms for {path}: {args:#?}"
    );
}

fn assert_empty_directory_mounted_read_only(args: &[String], path: &Path) {
    let path = path_to_string(path);
    assert!(
        args.windows(4)
            .any(|window| window == ["--perms", "555", "--tmpfs", path.as_str()]),
        "expected empty directory mount for {path}: {args:#?}"
    );
    assert!(
        args.windows(2)
            .any(|window| window == ["--remount-ro", path.as_str()]),
        "expected read-only remount for {path}: {args:#?}"
    );
}

fn synthetic_mount_target_paths(args: &BwrapArgs) -> Vec<PathBuf> {
    args.synthetic_mount_targets
        .iter()
        .map(|target| target.path().to_path_buf())
        .collect()
}

/// boa-codex: a granted socket (Docker's) or file has no children, so there is no missing
/// component to mask under it; bubblewrap failed every command trying to create one.
#[test]
fn nothing_is_masked_under_a_socket_or_a_file() {
    let dir = TempDir::new().expect("tempdir");
    let socket = dir.path().join("docker.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind socket");
    let file = dir.path().join("plain");
    std::fs::write(&file, "").expect("write file");

    assert_eq!(
        find_first_non_existent_component(&socket.join(".agents")),
        None
    );
    assert_eq!(
        find_first_non_existent_component(&file.join(".aws").join("x")),
        None
    );
    // Under a directory the first missing component is still masked.
    assert_eq!(
        find_first_non_existent_component(&dir.path().join(".agents").join("x")),
        Some(dir.path().join(".agents"))
    );
}

// ---------------------------------------------------------------------------
// boa-codex: GPU access for sandboxed commands (`sandbox_gpu`, `--sandbox-gpu`).
//
// The tests use a fake host tree under the temp dir, because the machine running
// the tests has no GPU and no say over what `/dev` holds.
// ---------------------------------------------------------------------------

/// Building a whole argv starts by taking the host's rendezvous root for daemon
/// sockets, `/tmp/codex-daemon-<uid>`. A machine without `/tmp` therefore builds
/// no argv at all, GPU or not, so the tests that need one stop here rather than
/// report a GPU failure. The GPU checks that need no argv run everywhere.
macro_rules! skip_without_rendezvous_root {
    () => {
        if codex_uds::shared_daemon_socket_directory().is_err() {
            eprintln!(
                "skipping: this machine has no /tmp, so bubblewrap argv cannot be built at all"
            );
            return;
        }
    };
}

/// A host `/dev` holding both GPU families plus decoys that must never reach the
/// sandbox argv, and the driver files a restricted-read policy has to hand over.
fn fake_gpu_host() -> TempDir {
    let host = TempDir::new().expect("temp dir");
    let dev = host.path().join("dev");
    std::fs::create_dir_all(dev.join("dri/by-path")).expect("dri tree");
    std::fs::create_dir_all(dev.join("nvidia-caps")).expect("nvidia caps dir");
    for name in [
        "nvidiactl",
        "nvidia-uvm",
        "nvidia-uvm-tools",
        "nvidia-modeset",
        "nvidia0",
        "nvidia1",
        // Decoys: not a GPU node, or a name only this family may match.
        "nvidiafoo",
        "sda",
        "nvme0n1",
        "kvm",
        "null",
        "shm",
    ] {
        std::fs::write(dev.join(name), "").expect("dev node");
    }
    for name in ["card0", "renderD128"] {
        std::fs::write(dev.join("dri").join(name), "").expect("dri node");
    }
    for dir in [
        "sys/bus/pci",
        "sys/devices",
        "sys/class/drm",
        "sys/dev/char",
        "sys/module/nvidia",
        "sys/module/nvidia-uvm",
        "sys/module/ext4",
        "proc/driver/nvidia",
        "proc/1",
    ] {
        std::fs::create_dir_all(host.path().join(dir)).expect("driver path");
    }
    host
}

fn gpu_options(host: &Path, families: &[SandboxGpu]) -> BwrapOptions {
    BwrapOptions {
        gpu_families: families.to_vec(),
        gpu_host_root: host.to_path_buf(),
        ..Default::default()
    }
}

/// The `--dev-bind-try` entries a family is expected to add, in argv order.
fn expected_dev_binds(host: &Path, nodes: &[&str]) -> Vec<String> {
    let mut args = Vec::new();
    for node in nodes {
        args.extend([
            "--dev-bind-try".to_string(),
            path_to_string(&host.join("dev").join(node)),
            format!("/dev/{node}"),
        ]);
    }
    args
}

/// The read-only driver binds expected for these sandbox paths, in argv order.
fn expected_ro_binds(host: &Path, paths: &[&str]) -> Vec<String> {
    let mut args = Vec::new();
    for path in paths {
        args.extend([
            "--ro-bind".to_string(),
            path_to_string(&host.join(path.trim_start_matches('/'))),
            (*path).to_string(),
        ]);
    }
    args
}

/// Drop the GPU mounts from an argv: what is left must be the base argv exactly,
/// so asking for a GPU cannot disturb any other mount.
fn without_gpu_args(args: &[String], gpu_ro_binds: &[String]) -> Vec<String> {
    let mut rest = Vec::new();
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--dev-bind-try" {
            index += 3;
            continue;
        }
        if args[index] == "--ro-bind"
            && gpu_ro_binds
                .windows(3)
                .any(|window| args[index..].starts_with(window))
        {
            index += 3;
            continue;
        }
        rest.push(args[index].clone());
        index += 1;
    }
    rest
}

fn dev_pair_positions(args: &[String]) -> Vec<usize> {
    args.windows(2)
        .enumerate()
        .filter(|(_, window)| window[0] == "--dev" && window[1] == "/dev")
        .map(|(index, _)| index)
        .collect()
}

fn first_position(args: &[String], flag: &str) -> Option<usize> {
    args.iter().position(|arg| arg == flag)
}

/// Nothing set, nothing changes: with no GPU family the argv is what it was
/// before the option existed, in all three mount layouts.
#[test]
fn no_gpu_family_changes_nothing_in_any_layout() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    let workspace = TempDir::new().expect("workspace");
    let workspace = AbsolutePathBuf::try_from(workspace.path().to_path_buf()).expect("abs");
    let cases: Vec<(&str, FileSystemSandboxPolicy, BwrapOptions)> = vec![
        (
            "full read",
            PermissionProfile::read_only().file_system_sandbox_policy(),
            BwrapOptions::default(),
        ),
        (
            "restricted read",
            FileSystemSandboxPolicy::workspace_write(
                &[workspace],
                /*exclude_tmpdir_env_var*/ true,
                /*exclude_slash_tmp*/ true,
            ),
            BwrapOptions::default(),
        ),
        (
            "full filesystem",
            FileSystemSandboxPolicy::unrestricted(),
            BwrapOptions {
                network_mode: BwrapNetworkMode::ProxyOnly,
                ..Default::default()
            },
        ),
    ];

    for (name, policy, options) in cases {
        let args = create_bwrap_command_args(
            vec!["/bin/true".to_string()],
            &policy,
            Path::new("/"),
            Path::new("/"),
            options.clone(),
        )
        .expect("bwrap args");
        assert!(
            !args.args.iter().any(|arg| arg == "--dev-bind-try"),
            "{name}: no GPU was asked for: {:?}",
            args.args
        );
        // An explicitly empty list is the same argv, so the option cannot leak a
        // device node when nobody asked for one.
        let empty = create_bwrap_command_args(
            vec!["/bin/true".to_string()],
            &policy,
            Path::new("/"),
            Path::new("/"),
            BwrapOptions {
                gpu_families: Vec::new(),
                gpu_host_root: host.path().to_path_buf(),
                ..options.clone()
            },
        )
        .expect("bwrap args");
        assert_eq!(args.args, empty.args, "{name}");
        assert!(
            !args
                .args
                .iter()
                .any(|arg| arg.starts_with("/sys/module/nvidia")),
            "{name}: {:?}",
            args.args
        );
    }
}

/// The full-filesystem argv, pinned string for string, so that any change here
/// that is not a GPU request is visible. This is the base argv: the same list
/// with no GPU asked for must stay identical.
#[test]
fn full_filesystem_argv_is_pinned_without_a_gpu() {
    let args = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        BwrapOptions {
            mount_proc: true,
            network_mode: BwrapNetworkMode::ProxyOnly,
            ..Default::default()
        },
    )
    .expect("bwrap args");

    assert_eq!(
        args.args,
        vec![
            "--new-session".to_string(),
            "--die-with-parent".to_string(),
            "--bind".to_string(),
            "/".to_string(),
            "/".to_string(),
            "--dev".to_string(),
            "/dev".to_string(),
            "--bind-try".to_string(),
            "/dev/shm".to_string(),
            "/dev/shm".to_string(),
            "--unshare-user".to_string(),
            "--unshare-ipc".to_string(),
            "--unshare-pid".to_string(),
            "--unshare-net".to_string(),
            "--proc".to_string(),
            "/proc".to_string(),
            "--cap-drop".to_string(),
            "ALL".to_string(),
            "--".to_string(),
            "/bin/true".to_string(),
        ]
    );
}

/// Both names in the full-filesystem layout: the whole argv is pinned, so the
/// listed nodes appear once each, in order, right after the minimal device tree
/// and before the shared-memory bind, and nothing else is added.
#[test]
fn full_filesystem_argv_passes_the_requested_nodes_after_dev() {
    let host = fake_gpu_host();
    let args = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        BwrapOptions {
            network_mode: BwrapNetworkMode::ProxyOnly,
            ..gpu_options(host.path(), &[SandboxGpu::Nvidia, SandboxGpu::Dri])
        },
    )
    .expect("bwrap args");

    let mut expected = vec![
        "--new-session".to_string(),
        "--die-with-parent".to_string(),
        "--bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
    ];
    expected.extend(expected_dev_binds(
        host.path(),
        &[
            "nvidiactl",
            "nvidia-uvm",
            "nvidia-uvm-tools",
            "nvidia-modeset",
            "nvidia0",
            "nvidia1",
            "nvidia-caps",
            "dri",
        ],
    ));
    expected.extend([
        "--bind-try".to_string(),
        "/dev/shm".to_string(),
        "/dev/shm".to_string(),
        "--unshare-user".to_string(),
        "--unshare-ipc".to_string(),
        "--unshare-pid".to_string(),
        "--unshare-net".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--cap-drop".to_string(),
        "ALL".to_string(),
        "--".to_string(),
        "/bin/true".to_string(),
    ]);
    assert_eq!(args.args, expected);
    assert_gpu_sees_no_other_dev_entry(&args.args);
}

/// `nvidia` passes its nodes and only its nodes, in a fixed order, and the host's
/// other `/dev` entries stay out.
#[test]
fn nvidia_gpu_passes_its_own_device_nodes_only() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    let nvidia_nodes = [
        "nvidiactl",
        "nvidia-uvm",
        "nvidia-uvm-tools",
        "nvidia-modeset",
        "nvidia0",
        "nvidia1",
        "nvidia-caps",
    ];
    let args = create_filesystem_args(
        &PermissionProfile::read_only().file_system_sandbox_policy(),
        Path::new("/"),
        gpu_options(host.path(), &[SandboxGpu::Nvidia]),
    )
    .expect("filesystem args");

    let expected = expected_dev_binds(host.path(), &nvidia_nodes);
    let start = first_position(&args.args, "--dev-bind-try").expect("a device bind");
    assert_eq!(
        args.args[start..start + expected.len()],
        expected[..],
        "nvidia nodes, in order"
    );
    // After the minimal device tree, which would otherwise hide them.
    assert!(dev_pair_positions(&args.args)[0] < start);
    assert_gpu_sees_no_other_dev_entry(&args.args);
    // A full read already has every file, so no driver binds are added.
    assert!(
        !args.args.iter().any(|arg| arg == "/sys/bus/pci"),
        "{:?}",
        args.args
    );
    assert_eq!(
        without_gpu_args(&args.args, &[]),
        create_filesystem_args(
            &PermissionProfile::read_only().file_system_sandbox_policy(),
            Path::new("/"),
            BwrapOptions::default(),
        )
        .expect("base args")
        .args
    );
}

/// `dri` passes the DRM directory, and a restricted-read policy also gets the
/// read-only driver files it needs, and only for the family that was asked for.
#[test]
fn dri_gpu_passes_drm_and_read_only_driver_paths() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    // Restricted read: an empty root plus the host tree, so the driver files have to be
    // handed over explicitly. A full-read policy (`--ro-bind / /`) needs none of them.
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: AbsolutePathBuf::try_from(host.path().to_path_buf())
            .expect("abs")
            .into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);
    let args = create_filesystem_args(
        &policy,
        host.path(),
        gpu_options(host.path(), &[SandboxGpu::Dri]),
    )
    .expect("filesystem args");

    let reads = expected_ro_binds(
        host.path(),
        &[
            "/sys/bus/pci",
            "/sys/class/drm",
            "/sys/dev/char",
            "/sys/devices",
        ],
    );
    assert!(
        args.args
            .windows(reads.len())
            .any(|window| window == reads.as_slice()),
        "expected the dri driver reads in {:?}",
        args.args
    );
    let binds = expected_dev_binds(host.path(), &["dri"]);
    assert!(
        args.args
            .windows(binds.len())
            .any(|window| window == binds.as_slice()),
        "expected /dev/dri in {:?}",
        args.args
    );
    // The NVIDIA nodes belong to the other name and stay out.
    assert!(
        !args.args.iter().any(|arg| arg.ends_with("/nvidiactl")),
        "{:?}",
        args.args
    );
    assert!(!args.args.iter().any(|arg| arg == "/sys/module/nvidia"));
    assert_gpu_sees_no_other_dev_entry(&args.args);
    assert_eq!(
        without_gpu_args(&args.args, &reads),
        create_filesystem_args(&policy, host.path(), BwrapOptions::default())
            .expect("base args")
            .args
    );
}

/// Both names together pass both families' nodes and share the `/sys` reads, and
/// the NVIDIA module directories come with the NVIDIA family.
#[test]
fn both_gpu_families_pass_both_families_of_devices() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    let policy = PermissionProfile::read_only().file_system_sandbox_policy();
    let args = create_filesystem_args(
        &policy,
        Path::new("/"),
        gpu_options(host.path(), &[SandboxGpu::Nvidia, SandboxGpu::Dri]),
    )
    .expect("filesystem args");

    let start = first_position(&args.args, "--dev-bind-try").expect("a device bind");
    let nodes: Vec<String> = args.args[start..]
        .iter()
        .enumerate()
        .filter_map(|(index, arg)| {
            (arg == "--dev-bind-try").then(|| {
                args.args[start + index + 2]
                    .trim_start_matches("/dev/")
                    .to_string()
            })
        })
        .collect();
    assert_eq!(
        nodes,
        vec![
            "nvidiactl",
            "nvidia-uvm",
            "nvidia-uvm-tools",
            "nvidia-modeset",
            "nvidia0",
            "nvidia1",
            "nvidia-caps",
            "dri"
        ]
    );
    assert_gpu_sees_no_other_dev_entry(&args.args);
}

/// The restricted-read layout must keep the GPU mounts after `/dev` and before
/// any writable bind, or a later bind would hide them.
#[test]
fn gpu_mounts_follow_dev_and_precede_writable_binds() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    let workspace = TempDir::new().expect("workspace");
    let policy = FileSystemSandboxPolicy::workspace_write(
        &[AbsolutePathBuf::try_from(workspace.path().to_path_buf()).expect("abs")],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let args = create_filesystem_args(
        &policy,
        workspace.path(),
        gpu_options(host.path(), &[SandboxGpu::Nvidia]),
    )
    .expect("filesystem args");

    let dev = dev_pair_positions(&args.args)[0];
    let first_gpu = first_position(&args.args, "--dev-bind-try").expect("a device bind");
    let first_write = first_position(&args.args, "--bind").expect("a writable bind");
    assert!(dev < first_gpu, "{dev} < {first_gpu}");
    assert!(first_gpu < first_write, "{:?}", args.args);
}

/// A writable `/` rebinds the device tree, so the GPU nodes are put back after it.
#[test]
fn gpu_nodes_return_after_a_writable_root_bind() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    // As in the existing root-bind test: a workspace-write policy whose cwd is `/` binds `/`
    // writable inside the read-only root, which recreates the device tree.
    let policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let args = create_filesystem_args(
        &policy,
        Path::new("/"),
        gpu_options(host.path(), &[SandboxGpu::Nvidia]),
    )
    .expect("filesystem args");

    let dev_pairs = dev_pair_positions(&args.args);
    assert!(
        dev_pairs.len() >= 2,
        "the root bind remounts /dev: {:?}",
        args.args
    );
    // Every device tree is followed by the requested nodes.
    for dev in dev_pairs {
        assert_eq!(
            args.args[dev + 2..]
                .iter()
                .position(|arg| arg == "--dev-bind-try"),
            Some(0),
            "nodes must follow the device tree at {dev}: {:?}",
            args.args
        );
    }
    assert_gpu_sees_no_other_dev_entry(&args.args);
}

/// `/proc/driver/nvidia` comes with a fresh procfs, so it is bound only when the
/// caller keeps the host's procfs, which is when it would otherwise be missing.
#[test]
fn proc_driver_bind_only_without_a_fresh_procfs() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    // Restricted read: an empty root plus the host tree, so the driver files have to be
    // handed over explicitly. A full-read policy (`--ro-bind / /`) needs none of them.
    let policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: AbsolutePathBuf::try_from(host.path().to_path_buf())
            .expect("abs")
            .into(),
        access: FileSystemAccessMode::Write,
        missing_path_behavior: None,
    }]);
    let families = [SandboxGpu::Nvidia];

    let with_proc =
        create_filesystem_args(&policy, host.path(), gpu_options(host.path(), &families))
            .expect("filesystem args");
    assert!(
        !with_proc
            .args
            .iter()
            .any(|arg| arg == "/proc/driver/nvidia"),
        "{:?}",
        with_proc.args
    );

    let without_proc = create_filesystem_args(
        &policy,
        host.path(),
        BwrapOptions {
            mount_proc: false,
            ..gpu_options(host.path(), &families)
        },
    )
    .expect("filesystem args");
    let expected = expected_ro_binds(host.path(), &["/proc/driver/nvidia"]);
    assert!(
        without_proc
            .args
            .windows(3)
            .any(|window| window == expected.as_slice()),
        "{:?}",
        without_proc.args
    );
    // The module directories the NVIDIA driver reads come with the family.
    for path in ["/sys/module/nvidia", "/sys/module/nvidia-uvm"] {
        assert!(
            without_proc.args.iter().any(|arg| arg == path),
            "{path} missing from {:?}",
            without_proc.args
        );
    }
    assert!(
        !without_proc
            .args
            .iter()
            .any(|arg| arg == "/sys/module/ext4"),
        "only nvidia modules: {:?}",
        without_proc.args
    );
}

/// A name the platform does not use, and a host with nothing to pass, both add
/// no mounts: the option never invents a device.
#[test]
fn metal_and_an_empty_host_add_nothing() {
    skip_without_rendezvous_root!();
    let empty_host = TempDir::new().expect("temp dir");
    let policy = PermissionProfile::read_only().file_system_sandbox_policy();
    for families in [
        vec![SandboxGpu::Metal],
        vec![SandboxGpu::Nvidia, SandboxGpu::Dri],
    ] {
        let args = create_filesystem_args(
            &policy,
            Path::new("/"),
            gpu_options(empty_host.path(), &families),
        )
        .expect("filesystem args");
        assert!(
            !args.args.iter().any(|arg| arg == "--dev-bind-try"),
            "{families:?}: {:?}",
            args.args
        );
    }
}

/// Decoys in the host's `/dev` never reach the argv, whatever was requested.
#[test]
fn gpu_host_decoys_never_appear() {
    skip_without_rendezvous_root!();
    let host = fake_gpu_host();
    for families in [
        vec![SandboxGpu::Nvidia],
        vec![SandboxGpu::Dri],
        vec![SandboxGpu::Nvidia, SandboxGpu::Dri],
    ] {
        let args = create_filesystem_args(
            &PermissionProfile::read_only().file_system_sandbox_policy(),
            Path::new("/"),
            gpu_options(host.path(), &families),
        )
        .expect("filesystem args");
        assert_gpu_sees_no_other_dev_entry(&args.args);
    }
}

/// Every device the GPU option passes is one of the names it owns, so the host's
/// other `/dev` entries (the fake host's `sda`, `nvme0n1`, `nvidiafoo`, `kvm`)
/// stay out whatever was asked for. `/dev/shm` and the nodes `--dev /dev` makes
/// are not GPU mounts, so they are not part of this check.
fn assert_gpu_sees_no_other_dev_entry(args: &[String]) {
    const PASSED: &[&str] = &[
        "/dev/nvidiactl",
        "/dev/nvidia-uvm",
        "/dev/nvidia-uvm-tools",
        "/dev/nvidia-modeset",
        "/dev/nvidia0",
        "/dev/nvidia1",
        "/dev/nvidia-caps",
        "/dev/dri",
    ];
    let mut passed: Vec<&str> = Vec::new();
    for (index, arg) in args.iter().enumerate() {
        if arg == "--dev-bind-try" {
            let target = args.get(index + 2).expect("a device bind names a target");
            passed.push(target.as_str());
        }
    }
    assert!(!passed.is_empty(), "expected a GPU device bind in {args:?}");
    for target in passed {
        assert!(
            PASSED.contains(&target),
            "{target} is not a node any GPU family owns: {args:?}"
        );
    }
}

/// The decoy check again where no argv is needed: the device list is chosen from
/// the family and the host's `/dev` before any argv exists, so this runs even on
/// a machine that cannot build an argv at all (`skip_without_rendezvous_root!`).
#[test]
fn gpu_device_args_never_name_a_decoy() {
    let host = fake_gpu_host();
    for families in [
        vec![SandboxGpu::Nvidia],
        vec![SandboxGpu::Dri],
        vec![SandboxGpu::Nvidia, SandboxGpu::Dri],
    ] {
        let options = gpu_options(host.path(), &families);
        assert_gpu_sees_no_other_dev_entry(&gpu_device_args(&options));
    }
}

/// The sandbox paths of the read-only binds in these flags, in argv order.
fn ro_bind_targets(args: &[String]) -> Vec<&str> {
    args.windows(3)
        .filter(|window| window[0] == "--ro-bind")
        .map(|window| window[2].as_str())
        .collect()
}

/// The device list is chosen from the family plus the host's own `/dev`, before
/// any argv exists. The names are Codex's pattern, never a path from anywhere
/// else, and only the nodes this host actually has are named.
#[test]
fn nvidia_family_names_its_own_nodes_in_order() {
    let host = fake_gpu_host();
    let options = gpu_options(host.path(), &[SandboxGpu::Nvidia]);
    let nodes = gpu_dev_nodes(&options);
    assert_eq!(
        nodes
            .iter()
            .map(|(_, node)| node.as_str())
            .collect::<Vec<_>>(),
        vec![
            "/dev/nvidiactl",
            "/dev/nvidia-uvm",
            "/dev/nvidia-uvm-tools",
            "/dev/nvidia-modeset",
            "/dev/nvidia0",
            "/dev/nvidia1",
            "/dev/nvidia-caps",
        ],
        "the fixed names first, then the per-GPU nodes in number order, then the directory"
    );
    // A fake host stands in for the real one in the argv source, while the
    // sandbox path stays the real device path.
    for (host_path, node) in &nodes {
        let name = Path::new(host_path)
            .file_name()
            .expect("a device name")
            .to_string_lossy()
            .into_owned();
        assert!(
            host_path.starts_with(host.path().to_str().expect("utf-8 path")),
            "{host_path} is not on the fake host"
        );
        assert_eq!(node.as_str(), format!("/dev/{name}"));
    }
    assert_eq!(
        gpu_device_args(&options),
        expected_dev_binds(
            host.path(),
            &[
                "nvidiactl",
                "nvidia-uvm",
                "nvidia-uvm-tools",
                "nvidia-modeset",
                "nvidia0",
                "nvidia1",
                "nvidia-caps"
            ]
        )
    );
}

/// `dri` stands for the DRM directory and nothing else, so the card and render
/// nodes inside it come along with it.
#[test]
fn dri_family_names_the_drm_directory() {
    let host = fake_gpu_host();
    let options = gpu_options(host.path(), &[SandboxGpu::Dri]);
    assert_eq!(
        gpu_device_args(&options),
        expected_dev_binds(host.path(), &["dri"])
    );
}

/// Nothing asked for, nothing named: an empty family list, a name this platform
/// does not use, and a host with no GPU all name no device.
#[test]
fn nothing_asked_for_or_available_names_no_device() {
    assert!(
        gpu_dev_nodes(&BwrapOptions::default()).is_empty(),
        "the default asks for no GPU"
    );
    let host = fake_gpu_host();
    assert!(
        gpu_dev_nodes(&gpu_options(host.path(), &[SandboxGpu::Metal])).is_empty(),
        "metal is macOS Seatbelt's and names no Linux node"
    );
    let bare_host = TempDir::new().expect("temp dir");
    let bare = gpu_options(bare_host.path(), &[SandboxGpu::Nvidia, SandboxGpu::Dri]);
    assert!(
        gpu_dev_nodes(&bare).is_empty(),
        "a host with nothing to pass gets nothing"
    );
    assert!(gpu_device_args(&bare).is_empty());
    assert!(gpu_read_only_args(&bare).is_empty());
}

/// A restricted-read root also hides the files the userspace drivers read before
/// they open a node. Only the requested family's files are bound, read-only, and
/// each one once.
#[test]
fn read_only_driver_files_follow_the_family() {
    let host = fake_gpu_host();

    let nvidia = gpu_read_only_args(&gpu_options(host.path(), &[SandboxGpu::Nvidia]));
    assert_eq!(
        ro_bind_targets(&nvidia),
        vec![
            "/sys/bus/pci",
            "/sys/devices",
            "/sys/module/nvidia",
            "/sys/module/nvidia-uvm",
        ],
        "the NVIDIA driver's own files, and only nvidia* module directories"
    );

    let dri = gpu_read_only_args(&gpu_options(host.path(), &[SandboxGpu::Dri]));
    assert_eq!(
        ro_bind_targets(&dri),
        vec![
            "/sys/bus/pci",
            "/sys/class/drm",
            "/sys/dev/char",
            "/sys/devices"
        ],
        "the DRM driver's own files"
    );
    assert!(
        dri.iter().all(|arg| !arg.contains("nvidia")),
        "no NVIDIA file for the dri family: {dri:?}"
    );

    let both = gpu_read_only_args(&gpu_options(
        host.path(),
        &[SandboxGpu::Nvidia, SandboxGpu::Dri],
    ));
    let shared = ro_bind_targets(&both)
        .into_iter()
        .filter(|path| *path == "/sys/bus/pci" || *path == "/sys/devices")
        .count();
    assert_eq!(
        shared, 2,
        "a path both families need is bound once: {both:?}"
    );

    // Nothing asked for, nothing bound.
    assert!(gpu_read_only_args(&BwrapOptions::default()).is_empty());
    assert!(gpu_read_only_args(&gpu_options(host.path(), &[SandboxGpu::Metal])).is_empty());
}

/// `/proc/driver/nvidia` comes with a fresh procfs, so it is bound only when the
/// command keeps the host's procfs, which is the only case where it is missing.
#[test]
fn proc_driver_files_are_bound_only_without_a_fresh_procfs() {
    let host = fake_gpu_host();
    let families = [SandboxGpu::Nvidia];

    let with_proc = gpu_read_only_args(&gpu_options(host.path(), &families));
    assert!(
        ro_bind_targets(&with_proc)
            .iter()
            .all(|path| !path.starts_with("/proc/")),
        "--proc /proc brings /proc/driver/nvidia: {with_proc:?}"
    );

    let without_proc = gpu_read_only_args(&BwrapOptions {
        mount_proc: false,
        ..gpu_options(host.path(), &families)
    });
    assert_eq!(
        ro_bind_targets(&without_proc),
        vec![
            "/proc/driver/nvidia",
            "/sys/bus/pci",
            "/sys/devices",
            "/sys/module/nvidia",
            "/sys/module/nvidia-uvm",
        ]
    );
    // Every bind names the host path first, so it is the fake host that is read.
    for window in without_proc.windows(3).filter(|w| w[0] == "--ro-bind") {
        assert!(
            window[1].starts_with(host.path().to_str().expect("utf-8 path")),
            "{window:?}"
        );
    }
}

/// boa-codex: `cd; codex` exited before the session opened with
/// `bwrap: Can't create file at ~/.codex/.env: Read-only file system`. Started from the home
/// folder, the home folder is the project and `~/.codex` is the project's `.codex`, which the
/// plan holds read-only. The confinement denies Codex's private files there (`.env`,
/// `.credentials.json`, ...), and a denied name that is missing used to get an empty-file mask
/// whose destination bubblewrap has to create inside that read-only folder. Nothing can create
/// the name there from inside either, and there is nothing to read, so the mask is dropped.
#[test]
fn a_missing_denied_file_in_a_read_only_folder_gets_no_mask() {
    let temp_dir = TempDir::new().expect("temp dir");
    let home = temp_dir.path().join("home");
    let dot_codex = home.join(".codex");
    std::fs::create_dir_all(&dot_codex).expect("create .codex");
    let env_file = dot_codex.join(".env");

    let mut args = empty_bwrap_args();
    args.args.extend(self_mount("--bind", &home));
    args.args.extend(self_mount("--ro-bind", &dot_codex));

    append_unreadable_root_args(&mut args, &env_file, &[home]).expect("unreadable root args");

    let env_file = path_to_string(&env_file);
    assert!(
        !args.args.iter().any(|arg| arg == &env_file),
        "a mask bubblewrap cannot place is a session that never starts: {:#?}",
        args.args
    );
    assert!(
        args.synthetic_mount_targets.is_empty(),
        "nothing may be created on the host for a mask that is not placed: {:#?}",
        args.synthetic_mount_targets
    );
}

/// The other half: in a folder the command can write to, the mask is what keeps it from
/// creating the denied name, and it stays.
#[test]
fn a_missing_denied_file_in_a_writable_folder_keeps_its_mask() {
    let temp_dir = TempDir::new().expect("temp dir");
    let home = temp_dir.path().join("home");
    let dot_codex = home.join(".codex");
    std::fs::create_dir_all(&dot_codex).expect("create .codex");
    let env_file = dot_codex.join(".env");

    let mut args = empty_bwrap_args();
    args.args.extend(self_mount("--bind", &home));

    append_unreadable_root_args(&mut args, &env_file, &[home]).expect("unreadable root args");

    let env_file = path_to_string(&env_file);
    assert!(
        args.args
            .windows(3)
            .any(|window| window[0] == "--ro-bind-data" && window[2] == env_file),
        "a writable folder keeps the empty-file mask for a denied name that is not there: {:#?}",
        args.args
    );
}

/// The whole plan for the reported case: the project is the home folder, its `.codex` is the
/// read-only project `.codex`, and the private files there are denied, some present, some not.
/// Every mount has to be one bubblewrap can make, and a private file that is there stays hidden.
#[test]
fn a_session_started_in_the_home_folder_gets_a_plan_bubblewrap_can_make() {
    let temp_dir = TempDir::new().expect("temp dir");
    let home = temp_dir.path().canonicalize().expect("canonical temp dir");
    let dot_codex = home.join(".codex");
    std::fs::create_dir_all(&dot_codex).expect("create .codex");
    let auth = dot_codex.join("auth.json");
    std::fs::write(&auth, "{}").expect("write auth.json");
    let env_file = dot_codex.join(".env");
    let credentials = dot_codex.join(".credentials.json");

    let special = |value, access| FileSystemSandboxEntry {
        path: FileSystemPath::Special { value },
        access,
        missing_path_behavior: None,
    };
    let deny = |path: &Path| FileSystemSandboxEntry {
        path: AbsolutePathBuf::from_absolute_path(path)
            .expect("absolute path")
            .into(),
        access: FileSystemAccessMode::Deny,
        missing_path_behavior: None,
    };
    let policy = FileSystemSandboxPolicy::restricted(vec![
        special(FileSystemSpecialPath::Root, FileSystemAccessMode::Read),
        special(
            FileSystemSpecialPath::project_roots(/*subpath*/ None),
            FileSystemAccessMode::Write,
        ),
        special(
            FileSystemSpecialPath::project_roots(Some(".codex".into())),
            FileSystemAccessMode::Read,
        ),
        deny(&auth),
        deny(&env_file),
        deny(&credentials),
    ]);

    let args =
        create_filesystem_args(&policy, &home, BwrapOptions::default()).expect("filesystem args");

    for missing in [&env_file, &credentials] {
        let missing = path_to_string(missing);
        assert!(
            !args.args.iter().any(|arg| arg == &missing),
            "a missing private file in the read-only .codex gets no mount: {:#?}",
            args.args
        );
    }
    let auth = path_to_string(&auth);
    assert!(
        args.args
            .windows(3)
            .any(|window| window[0] == "--ro-bind-data" && window[2] == auth),
        "a private file that is there stays hidden: {:#?}",
        args.args
    );
    assert_no_missing_bind_source(&args.args);
}

/// boa-codex: each `*.conf` in the drop-in folder is mounted over itself as a copy of the same
/// bytes, and nothing else in the folder is touched. See `append_ssh_config_dropin_copies`.
#[test]
fn ssh_config_dropins_are_mounted_as_copies_of_themselves() {
    let temp_dir = TempDir::new().expect("temp dir");
    let dropins = temp_dir.path().canonicalize().expect("canonical temp dir");
    let proxy = dropins.join("20-proxy.conf");
    std::fs::write(&proxy, "Host vsock/*\n    ProxyCommand none\n").expect("write drop-in");
    let target = dropins.join("real-target.txt");
    std::fs::write(&target, "SendEnv LANG\n").expect("write link target");
    let linked = dropins.join("30-linked.conf");
    std::os::unix::fs::symlink(&target, &linked).expect("link a drop-in");
    std::fs::create_dir(dropins.join("40-folder.conf")).expect("a folder named like a drop-in");
    let notes = dropins.join("README");
    std::fs::write(&notes, "not a drop-in\n").expect("write other file");

    let mut args = empty_bwrap_args();
    append_ssh_config_dropin_copies(
        &mut args,
        &dropins,
        /*mounted_view_roots*/ None,
        /*unreadable_roots*/ &[],
    );

    assert_eq!(
        bind_data_contents(&args, &proxy),
        Some(b"Host vsock/*\n    ProxyCommand none\n".to_vec()),
    );
    assert_eq!(
        bind_data_contents(&args, &target),
        Some(b"SendEnv LANG\n".to_vec()),
        "a symlinked drop-in is copied from what it opens, and mounted there"
    );
    let destinations: Vec<&str> = args
        .args
        .windows(3)
        .filter(|window| window[0] == "--ro-bind-data")
        .map(|window| window[2].as_str())
        .collect();
    assert_eq!(
        destinations,
        vec![path_to_string(&proxy), path_to_string(&target)],
        "only regular `*.conf` files, in name order: {:#?}",
        args.args
    );
    assert_eq!(
        args.args
            .windows(2)
            .filter(|window| window == &["--perms", "644"])
            .count(),
        2,
        "each copy is not writable by group or others, which ssh checks: {:#?}",
        args.args
    );
    assert_bind_data_uses_distinct_preserved_fds(&args);
    assert!(args.synthetic_mount_targets.is_empty());
}

/// The drop-in folder comes from `BwrapOptions`: the default mounts no copies (so the argv the
/// other tests pin does not depend on the ssh configuration of the machine running them), and a
/// folder that is set is copied in both the full-filesystem and the restricted layout.
#[test]
fn ssh_config_dropin_copies_follow_the_option_in_every_layout() {
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().canonicalize().expect("canonical temp dir");
    let dropins = root.join("ssh_config.d");
    std::fs::create_dir(&dropins).expect("drop-in folder");
    let dropin = dropins.join("10-a.conf");
    std::fs::write(&dropin, "SendEnv LANG\n").expect("write drop-in");
    let restricted = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry {
        path: AbsolutePathBuf::try_from(root.as_path())
            .expect("absolute root")
            .into(),
        access: FileSystemAccessMode::Read,
        missing_path_behavior: None,
    }]);
    // An unrestricted policy with full network runs without bubblewrap at all; an isolated
    // network is what gives it the full-filesystem layout.
    let isolated = BwrapOptions {
        network_mode: BwrapNetworkMode::Isolated,
        ..Default::default()
    };
    let with_dropins = BwrapOptions {
        ssh_config_dropin_dir: Some(dropins.clone()),
        ..isolated.clone()
    };

    let full = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        with_dropins.clone(),
    )
    .expect("full-filesystem args");
    assert_eq!(
        bind_data_contents(&full, &dropin),
        Some(b"SendEnv LANG\n".to_vec())
    );
    let scoped = create_filesystem_args(&restricted, &root, with_dropins).expect("restricted args");
    assert_eq!(
        bind_data_contents(&scoped, &dropin),
        Some(b"SendEnv LANG\n".to_vec())
    );

    let full_default = create_bwrap_command_args(
        vec!["/bin/true".to_string()],
        &FileSystemSandboxPolicy::unrestricted(),
        Path::new("/"),
        Path::new("/"),
        isolated,
    )
    .expect("full-filesystem args");
    let scoped_default = create_filesystem_args(&restricted, &root, BwrapOptions::default())
        .expect("restricted args");
    for args in [&full_default, &scoped_default] {
        assert!(
            !args.args.iter().any(|arg| arg.contains("ssh_config.d")),
            "{:#?}",
            args.args
        );
    }
}

/// A drop-in the policy denies stays hidden, and one the sandbox view cannot hold gets no mount.
#[test]
fn ssh_config_dropins_that_are_denied_or_out_of_view_are_not_copied() {
    let temp_dir = TempDir::new().expect("temp dir");
    let dropins = temp_dir.path().canonicalize().expect("canonical temp dir");
    std::fs::write(dropins.join("10-a.conf"), "SendEnv LANG\n").expect("write drop-in");

    let mut denied = empty_bwrap_args();
    append_ssh_config_dropin_copies(
        &mut denied,
        &dropins,
        /*mounted_view_roots*/ None,
        std::slice::from_ref(&dropins),
    );
    assert!(denied.args.is_empty(), "{:#?}", denied.args);

    let mut out_of_view = empty_bwrap_args();
    append_ssh_config_dropin_copies(
        &mut out_of_view,
        &dropins,
        Some(&[PathBuf::from("/usr")]),
        /*unreadable_roots*/ &[],
    );
    assert!(out_of_view.args.is_empty(), "{:#?}", out_of_view.args);
}

/// The reported failure, with the real `bwrap` and the real `ssh`: a sandbox that maps only the
/// caller shows a root-owned file as owned by `nobody`, and ssh refuses to run on an included
/// file like that. `/etc/host.conf` is the root-owned `*.conf` this test can count on; the
/// folder it sits in stands in for `/etc/ssh/ssh_config.d`. With the copies mounted, ssh gets
/// past the ownership check and reads the file (it then rejects what `host.conf` says, which is
/// not ssh configuration - that error is the proof that it read it).
#[test]
fn ssh_accepts_an_included_root_owned_file_once_it_is_copied() {
    use std::os::unix::fs::MetadataExt as _;
    use std::process::Command;
    let included = Path::new("/etc/host.conf");
    let tool = |name: &str| {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        })
    };
    let (Some(bwrap), Some(ssh)) = (tool("bwrap"), tool("ssh")) else {
        eprintln!("skipping: bwrap or ssh is not installed");
        return;
    };
    if included.metadata().map(|metadata| metadata.uid()).ok() != Some(0) {
        eprintln!("skipping: no root-owned {}", included.display());
        return;
    }
    let temp_dir = TempDir::new().expect("temp dir");
    let config = temp_dir.path().join("ssh_config");
    std::fs::write(&config, format!("Include {}\n", included.display())).expect("write config");

    let run = |copies: bool| {
        let mut args = empty_bwrap_args();
        args.args
            .extend(["--ro-bind", "/", "/", "--dev", "/dev", "--unshare-user"].map(str::to_string));
        if copies {
            append_ssh_config_dropin_copies(
                &mut args,
                included.parent().expect("folder"),
                /*mounted_view_roots*/ None,
                /*unreadable_roots*/ &[],
            );
        }
        args.args.push("--".to_string());
        args.args.push(path_to_string(&ssh));
        args.args.extend(["-G", "-F"].map(str::to_string));
        args.args.push(path_to_string(&config));
        args.args.push("example.invalid".to_string());
        crate::exec_util::make_files_inheritable(&args.preserved_files);
        let output = Command::new(&bwrap)
            .args(&args.args)
            .output()
            .expect("run bwrap");
        drop(args.preserved_files);
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    let without = run(false);
    if without.contains("No permissions to")
        || without.contains("Operation not permitted")
        || without.contains("setting up uid map")
    {
        eprintln!("skipping: this host does not allow an unprivileged user namespace: {without}");
        return;
    }
    let bad_owner = format!("Bad owner or permissions on {}", included.display());
    assert!(
        without.contains(&bad_owner),
        "inside the sandbox the root-owned file is refused: {without}"
    );
    let with = run(true);
    assert!(
        !with.contains("Bad owner or permissions"),
        "the copy passes ssh's ownership check: {with}"
    );
    assert!(
        with.contains(&included.display().to_string()),
        "ssh went on to read the copy: {with}"
    );
}

/// v35 regression: Ubuntu's `20-systemd-ssh-proxy.conf` is an absolute symlink into
/// `/usr/lib/systemd`. A copy mounted on the link's own name made bubblewrap stop before the
/// command ran (`Can't create file at ...: No such file or directory`), which broke every
/// sandboxed launch, the AGENTS.md read at session start included. With the real `bwrap` and
/// `ssh`, in a view built from `--tmpfs /` like the file-system helper's: the launch succeeds and
/// ssh gets past the ownership check on the linked file.
#[test]
fn a_symlinked_ssh_dropin_does_not_stop_bubblewrap() {
    use std::os::unix::fs::MetadataExt as _;
    use std::process::Command;
    let included = Path::new("/etc/host.conf");
    let tool = |name: &str| {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        })
    };
    let (Some(bwrap), Some(ssh)) = (tool("bwrap"), tool("ssh")) else {
        eprintln!("skipping: bwrap or ssh is not installed");
        return;
    };
    if included.metadata().map(|metadata| metadata.uid()).ok() != Some(0) {
        eprintln!("skipping: no root-owned {}", included.display());
        return;
    }
    let temp_dir = TempDir::new().expect("temp dir");
    let root = temp_dir.path().canonicalize().expect("canonical temp dir");
    let dropins = root.join("ssh_config.d");
    std::fs::create_dir(&dropins).expect("drop-in folder");
    let link = dropins.join("20-link.conf");
    std::os::unix::fs::symlink(included, &link).expect("absolute symlink drop-in");
    let config = root.join("ssh_config");
    std::fs::write(&config, format!("Include {}\n", link.display())).expect("write config");

    let mut args = empty_bwrap_args();
    args.args
        .extend(["--tmpfs", "/", "--dev", "/dev"].map(str::to_string));
    for read_root in ["/bin", "/sbin", "/usr", "/etc", "/lib", "/lib64"] {
        if Path::new(read_root).exists() {
            args.args
                .extend(["--ro-bind", read_root, read_root].map(str::to_string));
        }
    }
    args.args.extend([
        "--ro-bind".to_string(),
        path_to_string(&root),
        path_to_string(&root),
    ]);
    args.args.push("--unshare-user".to_string());
    append_ssh_config_dropin_copies(
        &mut args,
        &dropins,
        Some(&[PathBuf::from("/usr"), PathBuf::from("/etc"), root.clone()]),
        /*unreadable_roots*/ &[],
    );
    args.args.push("--".to_string());
    args.args.push(path_to_string(&ssh));
    args.args.extend(["-G", "-F"].map(str::to_string));
    args.args.push(path_to_string(&config));
    args.args.push("example.invalid".to_string());
    crate::exec_util::make_files_inheritable(&args.preserved_files);
    let output = Command::new(&bwrap)
        .args(&args.args)
        .output()
        .expect("run bwrap");
    drop(args.preserved_files);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if stderr.contains("No permissions to")
        || stderr.contains("Operation not permitted")
        || stderr.contains("setting up uid map")
    {
        eprintln!("skipping: this host does not allow an unprivileged user namespace: {stderr}");
        return;
    }
    assert!(
        !stderr.starts_with("bwrap:"),
        "bubblewrap set up the sandbox: {stderr}"
    );
    assert!(
        !stderr.contains("Bad owner or permissions"),
        "the copy behind the link passes ssh's ownership check: {stderr}"
    );
}
