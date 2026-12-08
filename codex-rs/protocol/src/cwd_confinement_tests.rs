use super::*;
use pretty_assertions::assert_eq;

fn abs(path: &str) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

fn confinement(allow_outside_reads: bool) -> CwdConfinement {
    CwdConfinement::new(
        vec![abs("/work/project")],
        Vec::new(),
        allow_outside_reads,
        /*allow_outside_writes*/ false,
    )
    .expect("confined")
}

/// (read, write) access that `profile` grants on `path`.
fn access(profile: &PermissionProfile, path: &str) -> (bool, bool) {
    let policy = profile.file_system_sandbox_policy();
    let cwd = abs("/work/project");
    (
        policy.can_read_local_path_with_cwd(abs(path).as_path(), cwd.as_path()),
        policy.can_write_local_path_with_cwd(abs(path).as_path(), cwd.as_path()),
    )
}

#[test]
fn allowing_outside_writes_lifts_the_confinement() {
    assert_eq!(
        CwdConfinement::new(Vec::new(), Vec::new(), false, true),
        None
    );
}

#[test]
fn unsandboxed_profile_is_held_to_the_roots() {
    let profile = confinement(false).apply(&PermissionProfile::Disabled, None);

    assert_eq!(access(&profile, "/work/project/src/a.rs"), (true, true));
    assert_eq!(access(&profile, "/work/other/a.rs"), (false, false));
    assert_eq!(access(&profile, "/Users/someone/.ssh/id"), (false, false));
}

#[test]
fn workspace_write_profile_loses_outside_reads_and_tmp() {
    let profile = confinement(false).apply(&PermissionProfile::workspace_write(), None);

    assert_eq!(access(&profile, "/work/project/a.rs"), (true, true));
    assert_eq!(access(&profile, "/work/project/.git/HEAD"), (true, true));
    assert_eq!(access(&profile, "/work/other"), (false, false));
    assert_eq!(access(&profile, "/private/tmp/x"), (false, false));
}

#[test]
fn read_only_profile_stays_read_only() {
    let profile = confinement(false).apply(&PermissionProfile::read_only(), None);

    assert_eq!(access(&profile, "/work/project/a.rs"), (true, false));
    assert_eq!(access(&profile, "/work/other"), (false, false));
}

#[test]
fn outside_reads_feature_keeps_outside_writes_blocked() {
    let profile = confinement(true).apply(&PermissionProfile::Disabled, None);

    assert_eq!(access(&profile, "/work/other"), (true, false));
    assert_eq!(access(&profile, "/work/project/a.rs"), (true, true));
}

#[test]
fn grants_for_other_workspaces_are_dropped() {
    let profile = confinement(false).apply(
        &PermissionProfile::workspace_write(),
        Some(&[abs("/work/other")]),
    );

    assert_eq!(access(&profile, "/work/other/a.rs"), (false, false));
}

#[test]
fn applying_twice_changes_nothing() {
    let once = confinement(false).apply(&PermissionProfile::workspace_write(), None);

    assert_eq!(confinement(false).apply(&once, None), once);
}

#[test]
fn network_is_off_whatever_the_profile_allowed() {
    for profile in [
        PermissionProfile::Disabled,
        PermissionProfile::workspace_write(),
    ] {
        let confined = confinement(false).apply(&profile, None);

        assert!(!confined.network_sandbox_policy().is_enabled());
    }
}

/// (read, write) access that `profile` grants on `path` for a session started in `root`.
fn access_in(profile: &PermissionProfile, root: &AbsolutePathBuf, path: &Path) -> (bool, bool) {
    let policy = profile.file_system_sandbox_policy();
    (
        policy.can_read_local_path_with_cwd(path, root.as_path()),
        policy.can_write_local_path_with_cwd(path, root.as_path()),
    )
}

#[test]
fn git_config_and_hooks_stay_read_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(root.join(".git/hooks")).expect("hooks");
    std::fs::create_dir_all(root.join(".git/objects")).expect("objects");
    std::fs::write(root.join(".git/config"), "").expect("config");
    let root = AbsolutePathBuf::from_absolute_path(root).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![root.clone()], Vec::new(), false, false).expect("confined");

    for profile in [
        PermissionProfile::Disabled,
        PermissionProfile::workspace_write(),
    ] {
        let profile = confinement.apply(&profile, None);
        let at = |path: &str| access_in(&profile, &root, root.join(path).as_path());
        assert_eq!(at(".git/objects/ab"), (true, true));
        assert_eq!(at(".git/HEAD"), (true, true));
        assert_eq!(at(".git/config"), (true, false));
        assert_eq!(at(".git/hooks/pre-push"), (true, false));
        assert_eq!(at("src/a.rs"), (true, true));
    }
}

#[test]
fn secrets_in_codex_home_are_hidden() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().canonicalize().expect("canonical");
    std::fs::create_dir_all(home.join("sessions")).expect("sessions");
    std::fs::create_dir_all(home.join("skills")).expect("skills");
    std::fs::write(home.join("auth.json"), "{}").expect("auth");
    std::fs::write(home.join(".env"), "").expect("env");
    let home = AbsolutePathBuf::from_absolute_path(home).expect("absolute path");
    let root = abs("/work/project");
    let confinement = CwdConfinement::new(vec![root.clone()], vec![home.clone()], false, false)
        .expect("confined");

    let profile = confinement.apply(&PermissionProfile::workspace_write(), None);
    let at = |path: &str| access_in(&profile, &root, home.join(path).as_path());
    assert_eq!(at("skills/x/SKILL.md"), (true, false));
    assert_eq!(at("auth.json"), (false, false));
    assert_eq!(at(".env"), (false, false));
    assert_eq!(at("sessions/2026/rollout.jsonl"), (false, false));
}

#[test]
fn rust_projects_get_a_cargo_home_of_their_own() {
    // Only meaningful when the test itself runs without CARGO_HOME, which is how the
    // user chooses another place; with it set there is nothing to assert.
    if std::env::var_os("CARGO_HOME").is_some() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    let abs_root = AbsolutePathBuf::from_absolute_path(root.clone()).expect("absolute path");
    let confinement =
        CwdConfinement::new(vec![abs_root], Vec::new(), false, false).expect("confined");

    assert_eq!(confinement.project_cargo_home(), None);

    std::fs::create_dir_all(root.join("codex-rs")).expect("workspace");
    std::fs::write(root.join("codex-rs/Cargo.toml"), "").expect("manifest");
    assert_eq!(
        confinement.project_cargo_home(),
        Some(root.join(".cargo-home"))
    );
}
