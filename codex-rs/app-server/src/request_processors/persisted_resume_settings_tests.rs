#![cfg(test)]

use super::PersistedResumeSettings;
use super::latest_persisted_resume_settings;
use codex_protocol::ThreadId;
use codex_protocol::config_types::ApprovalsReviewer;
use codex_protocol::config_types::CollaborationMode;
use codex_protocol::config_types::ModeKind;
use codex_protocol::config_types::Settings;
use codex_protocol::models::ActivePermissionProfile;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSpecialPath;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::EventMsg;
use codex_protocol::protocol::ThreadSettingsAppliedEvent;
use codex_protocol::protocol::ThreadSettingsSnapshot;
use codex_protocol::protocol::TurnContextItem;
use codex_rollout::RolloutItem;
use codex_utils_absolute_path::AbsolutePathBuf;
use pretty_assertions::assert_eq;

fn cwd() -> AbsolutePathBuf {
    AbsolutePathBuf::try_from(std::env::current_dir().expect("current directory"))
        .expect("absolute current directory")
}

fn settings_item(
    thread_id: Option<ThreadId>,
    approval_policy: AskForApproval,
    approvals_reviewer: ApprovalsReviewer,
    active_permission_profile: Option<ActivePermissionProfile>,
) -> RolloutItem {
    RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(
        ThreadSettingsAppliedEvent {
            thread_id,
            thread_settings: ThreadSettingsSnapshot {
                disabled_plugin_ids: Vec::new(),
                guardian_retention: None,
                model: "gpt-5".to_string(),
                model_provider_id: "openai".to_string(),
                service_tier: None,
                approval_policy,
                approvals_reviewer,
                requested_approvals_reviewer: None,
                permission_profile: PermissionProfile::read_only(),
                active_permission_profile,
                cwd: cwd(),
                runtime_workspace_roots: None,
                reasoning_effort: None,
                reasoning_summary: None,
                personality: None,
                collaboration_mode: CollaborationMode {
                    mode: ModeKind::Default,
                    settings: Settings {
                        model: "gpt-5".to_string(),
                        reasoning_effort: None,
                        developer_instructions: None,
                    },
                },
            },
        },
    ))
}

fn turn_context_item(
    turn_id: &str,
    approval_policy: AskForApproval,
    approvals_reviewer: Option<ApprovalsReviewer>,
    active_permission_profile: Option<ActivePermissionProfile>,
) -> RolloutItem {
    RolloutItem::TurnContext(TurnContextItem {
        turn_id: Some(turn_id.to_string()),
        root_turn_id: None,
        direct_only_tool_namespaces: None,
        disabled_plugin_ids: None,
        cwd: cwd(),
        approval_policy,
        approvals_reviewer,
        permission_profile: PermissionProfile::read_only(),
        active_permission_profile,
        model: "gpt-5".to_string(),
        comp_hash: None,
        collaboration_mode: None,
        multi_agent_version: None,
        realtime_active: None,
        effort: None,
        summary: Some(codex_protocol::config_types::ReasoningSummary::Auto),
    })
}

#[test]
fn latest_settings_snapshot_wins() {
    let expected = PersistedResumeSettings {
        approval_policy: AskForApproval::OnRequest,
        approvals_reviewer: Some(ApprovalsReviewer::AutoReview),
        active_permission_profile: Some(ActivePermissionProfile::new("dev")),
        unnamed_permission_profile: None,
    };
    let history = vec![
        settings_item(
            /*thread_id*/ None,
            AskForApproval::Never,
            ApprovalsReviewer::User,
            /*active_permission_profile*/ None,
        ),
        settings_item(
            /*thread_id*/ None,
            AskForApproval::OnRequest,
            ApprovalsReviewer::AutoReview,
            Some(ActivePermissionProfile::new("dev")),
        ),
    ];

    assert_eq!(latest_persisted_resume_settings(&history), Some(expected));
}

#[test]
fn latest_turn_context_wins_over_earlier_settings_update() {
    let expected = PersistedResumeSettings {
        approval_policy: AskForApproval::UnlessTrusted,
        approvals_reviewer: Some(ApprovalsReviewer::User),
        active_permission_profile: Some(ActivePermissionProfile::read_only()),
        unnamed_permission_profile: None,
    };
    let history = vec![
        settings_item(
            /*thread_id*/ None,
            AskForApproval::Never,
            ApprovalsReviewer::AutoReview,
            Some(ActivePermissionProfile::new("dev")),
        ),
        turn_context_item(
            "turn-2",
            AskForApproval::UnlessTrusted,
            Some(ApprovalsReviewer::User),
            Some(ActivePermissionProfile::read_only()),
        ),
    ];

    assert_eq!(latest_persisted_resume_settings(&history), Some(expected));
}

#[test]
fn newer_legacy_permissions_only_supersede_their_own_threads_checkpoint() {
    let thread_id = ThreadId::new();
    let other_thread_id = ThreadId::new();
    let workspace = ActivePermissionProfile::new(":workspace");
    let read_only = ActivePermissionProfile::read_only();
    let owned = settings_item(
        Some(thread_id),
        AskForApproval::Never,
        ApprovalsReviewer::AutoReview,
        Some(workspace.clone()),
    );
    let legacy = settings_item(
        /*thread_id*/ None,
        AskForApproval::OnRequest,
        ApprovalsReviewer::User,
        Some(read_only.clone()),
    );
    let stale_turn = turn_context_item(
        "turn",
        AskForApproval::Never,
        Some(ApprovalsReviewer::AutoReview),
        Some(workspace.clone()),
    );
    let foreign = settings_item(
        Some(other_thread_id),
        AskForApproval::Never,
        ApprovalsReviewer::AutoReview,
        Some(workspace.clone()),
    );
    let foreign_legacy = settings_item(
        /*thread_id*/ None,
        AskForApproval::Never,
        ApprovalsReviewer::AutoReview,
        Some(workspace.clone()),
    );
    let mut history = vec![owned.clone(), legacy.clone(), stale_turn.clone()];
    let expected = Some(PersistedResumeSettings {
        approval_policy: AskForApproval::OnRequest,
        approvals_reviewer: Some(ApprovalsReviewer::User),
        active_permission_profile: Some(read_only),
        unnamed_permission_profile: None,
    });
    assert_eq!(
        PersistedResumeSettings::from_history(&history, thread_id),
        expected
    );
    history.extend([foreign.clone(), foreign_legacy]);
    assert_eq!(
        PersistedResumeSettings::from_history(&history, thread_id),
        expected
    );
    assert_eq!(
        PersistedResumeSettings::from_history(&[owned, foreign, legacy, stale_turn], thread_id),
        Some(PersistedResumeSettings {
            approval_policy: AskForApproval::Never,
            approvals_reviewer: Some(ApprovalsReviewer::AutoReview),
            active_permission_profile: Some(workspace),
            unnamed_permission_profile: None,
        })
    );
}

#[test]
fn older_reviewer_is_used_when_latest_turn_context_omits_it() {
    let history = vec![
        turn_context_item(
            "turn-1",
            AskForApproval::Never,
            Some(ApprovalsReviewer::AutoReview),
            /*active_permission_profile*/ None,
        ),
        turn_context_item(
            "turn-2",
            AskForApproval::OnRequest,
            /*approvals_reviewer*/ None,
            /*active_permission_profile*/ None,
        ),
    ];

    assert_eq!(
        latest_persisted_resume_settings(&history),
        Some(PersistedResumeSettings {
            approval_policy: AskForApproval::OnRequest,
            approvals_reviewer: Some(ApprovalsReviewer::AutoReview),
            active_permission_profile: None,
            unnamed_permission_profile: Some(PermissionProfile::read_only()),
        })
    );
}

#[test]
fn an_unattributed_snapshot_restores_only_portable_read_only_permissions() {
    let mut item = settings_item(
        /*thread_id*/ None,
        AskForApproval::OnRequest,
        ApprovalsReviewer::User,
        /*active_permission_profile*/ None,
    );
    let thread_id = ThreadId::new();
    let expected = PersistedResumeSettings {
        approval_policy: AskForApproval::OnRequest,
        approvals_reviewer: Some(ApprovalsReviewer::User),
        active_permission_profile: None,
        unnamed_permission_profile: Some(PermissionProfile::read_only()),
    };
    assert_eq!(
        PersistedResumeSettings::from_history(std::slice::from_ref(&item), thread_id),
        Some(expected)
    );
    let RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event)) = &mut item else {
        unreachable!("fixture must be a settings update");
    };
    event.thread_settings.permission_profile = PermissionProfile::Disabled;
    let settings =
        PersistedResumeSettings::from_history(&[item], thread_id).expect("legacy settings");
    assert_eq!(settings.unnamed_permission_profile, None);
}

/// A read-only profile as the cwd confinement leaves it in a saved session: concrete paths it may
/// read, no writes, no network (`protocol/src/cwd_confinement.rs`, `CwdConfinement::apply`). It
/// is not the canonical read-only profile, and a resume that cannot see past that restores the
/// host's configured profile over a session that ran read-only - which is what
/// `exec/tests/suite/resume.rs::exec_resume_restores_unnamed_read_only_from_legacy_history` ends
/// up running.
#[test]
fn a_confined_read_only_snapshot_restores_read_only() {
    let confined = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![
            FileSystemSandboxEntry::new(
                FileSystemPath::Special {
                    value: FileSystemSpecialPath::Minimal,
                },
                FileSystemAccessMode::Read,
            ),
            FileSystemSandboxEntry::new(
                FileSystemPath::Path { path: cwd().into() },
                FileSystemAccessMode::Read,
            ),
        ]),
        NetworkSandboxPolicy::Restricted,
    );
    assert_ne!(confined, PermissionProfile::read_only());

    let mut snapshot = settings_item(
        /*thread_id*/ None,
        AskForApproval::Never,
        ApprovalsReviewer::User,
        /*active_permission_profile*/ None,
    );
    let RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event)) = &mut snapshot else {
        unreachable!("fixture must be a settings update");
    };
    event.thread_settings.permission_profile = confined.clone();
    let settings = PersistedResumeSettings::from_history(&[snapshot], ThreadId::new())
        .expect("unattributed settings");
    assert_eq!(
        settings.unnamed_permission_profile,
        Some(PermissionProfile::read_only())
    );

    // A legacy rollout has nothing but the turn contexts of the turns it ran.
    let mut turn = turn_context_item(
        "turn-1",
        AskForApproval::Never,
        /*approvals_reviewer*/ None,
        /*active_permission_profile*/ None,
    );
    let RolloutItem::TurnContext(context) = &mut turn else {
        unreachable!("fixture must be a turn context");
    };
    context.permission_profile = confined;
    let settings = latest_persisted_resume_settings(std::slice::from_ref(&turn))
        .expect("turn context settings");
    assert_eq!(
        settings.unnamed_permission_profile,
        Some(PermissionProfile::read_only())
    );
}

/// The shape is read-only only while it writes nothing. A confined profile with one concrete
/// write stays out of the resume, as every other concrete profile does.
#[test]
fn a_confined_profile_that_writes_something_is_not_read_only() {
    let confined_workspace = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
            FileSystemPath::Path { path: cwd().into() },
            FileSystemAccessMode::Write,
        )]),
        NetworkSandboxPolicy::Restricted,
    );

    let mut snapshot = settings_item(
        /*thread_id*/ None,
        AskForApproval::Never,
        ApprovalsReviewer::User,
        /*active_permission_profile*/ None,
    );
    let RolloutItem::EventMsg(EventMsg::ThreadSettingsApplied(event)) = &mut snapshot else {
        unreachable!("fixture must be a settings update");
    };
    event.thread_settings.permission_profile = confined_workspace;
    let settings = PersistedResumeSettings::from_history(&[snapshot], ThreadId::new())
        .expect("unattributed settings");
    assert_eq!(settings.unnamed_permission_profile, None);
}
