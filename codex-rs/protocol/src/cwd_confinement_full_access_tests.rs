//! Runtime check for `has_full_access` under the launch-directory confinement: the
//! question the review left open for effort 13. Full Access is what lets a command run
//! with no approval at all, so a confined session must never report it, not even with
//! `--yolo` (`AskForApproval::Never`) and `PermissionProfile::Disabled`.

use super::CwdConfinement;
use crate::environment::EnvironmentConfigState;
use crate::environment::has_full_access;
use crate::models::PermissionProfile;
use crate::protocol::AskForApproval;
use codex_utils_absolute_path::AbsolutePathBuf;

fn abs(path: &str) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

fn confinement() -> CwdConfinement {
    CwdConfinement::new(
        vec![abs("/work/project")],
        Vec::new(),
        /*allow_outside_reads*/ false,
        /*allow_outside_writes*/ false,
    )
    .expect("confined")
}

/// Full Access is the answer only when nothing narrows the run: no approvals and no
/// permission profile.
#[test]
fn full_access_needs_neither_approvals_nor_a_profile() {
    let no_environments: [EnvironmentConfigState; 0] = [];
    assert!(has_full_access(
        AskForApproval::Never,
        &PermissionProfile::Disabled,
        no_environments.iter()
    ));
    assert!(!has_full_access(
        AskForApproval::OnRequest,
        &PermissionProfile::Disabled,
        no_environments.iter()
    ));
    for profile in [
        PermissionProfile::workspace_write(),
        PermissionProfile::read_only(),
    ] {
        assert!(
            !has_full_access(AskForApproval::Never, &profile, no_environments.iter()),
            "{profile:?} is not full access"
        );
    }
}

/// The confinement turns "no profile" into a profile, so the same call that would be
/// Full Access before it is not full access after it. This is the case `--yolo` and a
/// switch to a wider permission profile both land in.
#[test]
fn a_confined_session_is_never_full_access() {
    let no_environments: [EnvironmentConfigState; 0] = [];
    let confined = confinement().apply(&PermissionProfile::Disabled, None);

    assert!(
        !matches!(confined, PermissionProfile::Disabled),
        "the confinement must leave a profile behind"
    );
    assert!(!has_full_access(
        AskForApproval::Never,
        &confined,
        no_environments.iter()
    ));

    // Lifting only the reads keeps that: writes are what make the confinement exist.
    let read_lifted = CwdConfinement::new(
        vec![abs("/work/project")],
        Vec::new(),
        /*allow_outside_reads*/ true,
        /*allow_outside_writes*/ false,
    )
    .expect("confined")
    .apply(&PermissionProfile::Disabled, None);
    assert!(!has_full_access(
        AskForApproval::Never,
        &read_lifted,
        no_environments.iter()
    ));

    // Only allowing outside writes lifts it, and then the confinement is gone.
    let lifted = CwdConfinement::new(vec![abs("/work/project")], Vec::new(), true, true)
        .map(|confinement| confinement.apply(&PermissionProfile::Disabled, None));
    assert_eq!(lifted, None);
}

/// An environment that has not resolved yet is never Full Access, even for a thread
/// whose own profile is Disabled.
#[test]
fn an_unresolved_environment_is_not_full_access() {
    for state in [
        EnvironmentConfigState::Pending,
        EnvironmentConfigState::Failed("no instance".to_string()),
    ] {
        assert!(
            !has_full_access(
                AskForApproval::Never,
                &PermissionProfile::Disabled,
                std::iter::once(&state)
            ),
            "{state:?} must not be Full Access"
        );
    }
    assert!(has_full_access(
        AskForApproval::Never,
        &PermissionProfile::Disabled,
        std::iter::once(&EnvironmentConfigState::FromThread)
    ));
}
