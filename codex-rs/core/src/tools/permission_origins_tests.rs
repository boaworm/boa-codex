use super::*;
use codex_protocol::cwd_confinement::CwdConfinement;
use codex_protocol::cwd_confinement::git_read_only_entries;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::NetworkPermissions;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_sandboxing::policy_transforms::merge_permission_profiles;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;
use std::path::PathBuf;

fn abs(path: &Path) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

fn permissions(read: &[&Path], write: &[&Path], network: bool) -> AdditionalPermissionProfile {
    let roots = |paths: &[&Path]| {
        (!paths.is_empty()).then(|| paths.iter().map(|path| abs(path)).collect::<Vec<_>>())
    };
    AdditionalPermissionProfile {
        network: network.then_some(NetworkPermissions {
            enabled: Some(true),
        }),
        file_system: (!read.is_empty() || !write.is_empty())
            .then(|| FileSystemPermissions::from_read_write_roots(roots(read), roots(write))),
    }
}

fn origin(path: &Path, write: bool, origin: PermissionOrigin) -> FileSystemPermissionOrigin {
    FileSystemPermissionOrigin {
        path: LegacyAppPathString::from_abs_path(&abs(path)),
        write,
        origin,
    }
}

/// The folders of the session the user reported: started in `repo/docs_rag`, with the
/// repository's `.git` one folder up, and files in a stand-in for the home directory.
struct Layout {
    _dir: tempfile::TempDir,
    launch: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    baseline: PermissionProfile,
}

fn layout() -> Layout {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let repo = base.join("OSDU");
    let launch = repo.join("docs_rag");
    let home = base.join("home");
    for folder in [
        launch.join("tmp"),
        repo.join(".git/hooks"),
        repo.join(".git/objects"),
        home.join(".ssh"),
        home.join(".azure"),
    ] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").expect("HEAD");
    std::fs::write(repo.join(".git/config"), "").expect("config");
    std::fs::write(home.join(".ssh/config"), "").expect("ssh config");
    std::fs::write(home.join(".ssh/known_hosts"), "").expect("known hosts");
    let baseline = CwdConfinement::new(vec![abs(&launch)], Vec::new(), false, false)
        .expect("confined")
        .apply(&PermissionProfile::workspace_write(), None);
    Layout {
        _dir: dir,
        launch,
        repo,
        home,
        baseline,
    }
}

#[test]
fn the_reported_prompt_is_sorted_by_origin() {
    let l = layout();
    let ssh_config = l.home.join(".ssh/config");
    let known_hosts = l.home.join(".ssh/known_hosts");
    let azure = l.home.join(".azure");
    let git_dir = l.repo.join(".git");
    let tmp = l.launch.join("tmp");
    // Granted earlier in the session; the gate adds the ssh login files; the model asks
    // for `.azure` now.
    let granted = permissions(&[&l.repo], &[&git_dir], /*network*/ false);
    let this_command = permissions(&[&ssh_config, &known_hosts], &[], /*network*/ true);
    let requested = permissions(&[&azure], &[&tmp, &l.launch], /*network*/ false);
    let shown = merge_permission_profiles(
        merge_permission_profiles(Some(&requested), Some(&granted)).as_ref(),
        Some(&this_command),
    )
    .expect("permissions");

    let origins = classify(
        &l.baseline,
        &l.launch,
        Some(&granted),
        Some(&this_command),
        &shown,
    );

    assert_eq!(
        origins,
        PermissionOrigins {
            network: Some(PermissionOrigin::ThisCommandOnly),
            file_system: vec![
                origin(&azure, false, PermissionOrigin::New),
                origin(&tmp, true, PermissionOrigin::Default),
                origin(&l.launch, true, PermissionOrigin::Default),
                origin(&l.repo, false, PermissionOrigin::Session),
                origin(&git_dir, true, PermissionOrigin::Session),
                origin(&ssh_config, false, PermissionOrigin::ThisCommandOnly),
                origin(&known_hosts, false, PermissionOrigin::ThisCommandOnly),
            ],
        }
    );
}

#[test]
fn a_write_is_only_already_allowed_where_writing_is() {
    let l = layout();
    // Reading the repository was granted; writing it is asked for now.
    let granted = permissions(&[&l.repo], &[], /*network*/ false);
    let shown = permissions(&[&l.repo], &[&l.repo], /*network*/ false);

    let origins = classify(&l.baseline, &l.launch, Some(&granted), None, &shown);

    assert_eq!(
        origins.file_system,
        vec![
            origin(&l.repo, false, PermissionOrigin::Session),
            origin(&l.repo, true, PermissionOrigin::New),
        ]
    );
}

#[test]
fn a_path_covered_by_an_earlier_grant_is_not_new() {
    let l = layout();
    // All of `.ssh` was approved earlier: its config is no longer news, by policy and
    // not by comparing the entries.
    let ssh = l.home.join(".ssh");
    let ssh_config = ssh.join("config");
    let granted = permissions(&[&ssh], &[], /*network*/ false);
    let this_command = permissions(&[&ssh_config], &[], /*network*/ true);

    let origins = classify(
        &l.baseline,
        &l.launch,
        Some(&granted),
        Some(&this_command),
        &this_command,
    );

    assert_eq!(
        origins,
        PermissionOrigins {
            network: Some(PermissionOrigin::ThisCommandOnly),
            file_system: vec![origin(&ssh_config, false, PermissionOrigin::Session)],
        }
    );
}

#[test]
fn network_is_new_unless_the_gate_or_a_grant_gave_it() {
    let l = layout();
    let network = permissions(&[], &[], /*network*/ true);
    let network_origin = |granted: Option<&AdditionalPermissionProfile>,
                          this_command: Option<&AdditionalPermissionProfile>| {
        classify(&l.baseline, &l.launch, granted, this_command, &network).network
    };

    assert_eq!(network_origin(None, None), Some(PermissionOrigin::New));
    assert_eq!(
        network_origin(None, Some(&network)),
        Some(PermissionOrigin::ThisCommandOnly)
    );
    assert_eq!(
        network_origin(Some(&network), Some(&network)),
        Some(PermissionOrigin::Session)
    );
    // Nothing about the network when it is not asked for.
    let files = permissions(&[&l.repo], &[], /*network*/ false);
    assert_eq!(
        classify(&l.baseline, &l.launch, None, Some(&network), &files).network,
        None
    );
}

#[test]
fn git_config_in_a_granted_git_dir_is_new_when_asked_for() {
    let l = layout();
    let git_dir = l.repo.join(".git");
    let config = git_dir.join("config");
    let granted = permissions(&[], &[&git_dir], /*network*/ false);
    let shown = permissions(&[], &[&git_dir, &config], /*network*/ false);

    // The grants as the sandbox applies them under the confinement: `config` and `hooks`
    // of the granted git directory stay read-only.
    let mut granted_with_carveouts = granted.clone();
    let file_system = granted_with_carveouts
        .file_system
        .as_mut()
        .expect("file system");
    let carveouts = git_read_only_entries(&file_system.entries);
    file_system.entries.extend(carveouts);
    let origins = classify(
        &l.baseline,
        &l.launch,
        Some(&granted_with_carveouts),
        None,
        &shown,
    );

    assert_eq!(
        origins.file_system,
        vec![
            origin(&git_dir, true, PermissionOrigin::Session),
            origin(&config, true, PermissionOrigin::New),
        ]
    );
}

#[test]
fn denials_and_symbolic_entries_get_no_origin() {
    let l = layout();
    let secret = l.home.join(".azure");
    let shown = AdditionalPermissionProfile {
        network: None,
        file_system: Some(FileSystemPermissions {
            entries: vec![
                FileSystemSandboxEntry::new(abs(&secret).into(), FileSystemAccessMode::Deny),
                FileSystemSandboxEntry::new(
                    FileSystemPath::Special {
                        value: codex_protocol::permissions::FileSystemSpecialPath::Tmpdir,
                    },
                    FileSystemAccessMode::Write,
                ),
            ],
            glob_scan_max_depth: None,
        }),
    };

    assert_eq!(
        classify(&l.baseline, &l.launch, None, None, &shown),
        PermissionOrigins::default()
    );
}

/// The origins are for display: the profile an approved command runs with is the
/// baseline with the shown permissions, whether or not origins were computed, and the
/// permissions themselves are not touched.
#[test]
fn classifying_does_not_change_what_is_granted() {
    let l = layout();
    let azure = l.home.join(".azure");
    let git_dir = l.repo.join(".git");
    let granted = permissions(&[&l.repo], &[&git_dir], /*network*/ false);
    let this_command = permissions(&[&l.home.join(".ssh/config")], &[], /*network*/ true);
    let shown = merge_permission_profiles(
        merge_permission_profiles(
            Some(&permissions(&[&azure], &[], /*network*/ false)),
            Some(&granted),
        )
        .as_ref(),
        Some(&this_command),
    )
    .expect("permissions");
    let shown_before = shown.clone();
    let granted_before = granted.clone();
    let profile_before = effective_permission_profile(&l.baseline, Some(&shown));

    let origins = classify(
        &l.baseline,
        &l.launch,
        Some(&granted),
        Some(&this_command),
        &shown,
    );

    assert_eq!(shown, shown_before);
    assert_eq!(granted, granted_before);
    let profile_after = effective_permission_profile(&l.baseline, Some(&shown));
    assert_eq!(profile_after, profile_before);
    // And that profile is exactly the baseline plus the shown entries, in order: nothing
    // is added or dropped on account of an origin.
    let mut expected = l.baseline.file_system_sandbox_policy();
    expected.entries.extend(
        shown
            .file_system
            .as_ref()
            .expect("file system")
            .entries
            .iter()
            .cloned(),
    );
    assert_eq!(profile_after.file_system_sandbox_policy(), expected);
    assert!(profile_after.network_sandbox_policy().is_enabled());
    // Every shown path has an origin, so the prompt hides none of them.
    assert_eq!(
        origins.file_system.len(),
        shown.file_system.as_ref().expect("file system").entries.len()
    );
}

/// boa-codex: a link in the launch directory reads the folder it opens, which is not the
/// path the prompt named. The request is new even though its name sits in a folder that is
/// readable anyway, and stops being new once the location itself has been granted.
#[cfg(unix)]
#[test]
fn a_read_that_crosses_a_symlink_out_of_the_launch_directory_is_new() {
    let l = layout();
    let ssh = l.home.join(".ssh");
    let keys = l.launch.join("keys");
    std::os::unix::fs::symlink(&ssh, &keys).expect("symlinked keys");
    let requested = permissions(&[&keys], &[], /*network*/ false);

    assert_eq!(
        classify(&l.baseline, &l.launch, None, None, &requested),
        PermissionOrigins {
            network: None,
            file_system: vec![origin(&keys, false, PermissionOrigin::New)],
        },
        "the name is inside the launch directory, the read is not"
    );

    let granted = permissions(&[&ssh], &[], /*network*/ false);
    assert_eq!(
        classify(&l.baseline, &l.launch, Some(&granted), None, &requested),
        PermissionOrigins {
            network: None,
            file_system: vec![origin(&keys, false, PermissionOrigin::Session)],
        },
        "the location the link opens was granted earlier in the session"
    );
}
