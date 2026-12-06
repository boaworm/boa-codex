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
    assert_eq!(access(&profile, "/work/project/.git/config"), (true, true));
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
