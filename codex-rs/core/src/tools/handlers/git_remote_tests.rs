use super::*;
use codex_protocol::cwd_confinement::CwdConfinement;
use codex_protocol::models::AdditionalPermissionProfile;
use codex_protocol::models::FileSystemPermissions;
use codex_protocol::models::PermissionProfile;
use codex_protocol::protocol::GranularApprovalConfig;
use pretty_assertions::assert_eq;

fn abs(path: &Path) -> AbsolutePathBuf {
    AbsolutePathBuf::from_absolute_path(path).expect("absolute path")
}

#[test]
fn a_policy_that_cannot_ask_refuses_the_tool() {
    assert!(policy_refusal(AskForApproval::Never).is_some());
    assert!(
        policy_refusal(AskForApproval::Granular(GranularApprovalConfig {
            sandbox_approval: false,
            rules: true,
            skill_approval: true,
            request_permissions: true,
            mcp_elicitations: true,
        }))
        .is_some()
    );
    assert_eq!(policy_refusal(AskForApproval::OnRequest), None);
    assert_eq!(policy_refusal(AskForApproval::UnlessTrusted), None);
}

#[test]
fn git_dir_outside_the_launch_directory_needs_a_write_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    let launch = base.join("repo/sub");
    let outside = base.join("repo/.git");
    for folder in [&launch, &outside, &launch.join(".git")] {
        std::fs::create_dir_all(folder).expect("folder");
    }
    let baseline = CwdConfinement::new(vec![abs(&launch)], Vec::new(), false, false)
        .expect("confined")
        .apply(&PermissionProfile::workspace_write(), None);
    let roots = vec![launch.clone()];
    let approved = |dir: &Path, granted: Option<&AdditionalPermissionProfile>| {
        let policy = effective_permission_profile(&baseline, granted).file_system_sandbox_policy();
        git_dir_approved(dir, &roots, &policy, &launch)
    };

    // In the launch directory: approved without asking.
    assert!(approved(&launch.join(".git"), None));
    // Above it: refused, also when the user only allowed reading it.
    assert!(!approved(&outside, None));
    let read = AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            Some(vec![abs(&outside)]),
            /*write*/ None,
        )),
        ..Default::default()
    };
    assert!(!approved(&outside, Some(&read)));
    // Approved for writing, as the startup question does.
    let write = AdditionalPermissionProfile {
        file_system: Some(FileSystemPermissions::from_read_write_roots(
            /*read*/ None,
            Some(vec![abs(&outside)]),
        )),
        ..Default::default()
    };
    assert!(approved(&outside, Some(&write)));
    // Another repository stays refused.
    assert!(!approved(&base.join("other/.git"), Some(&write)));
}

#[test]
fn the_tool_takes_no_free_form_arguments() {
    let ToolSpec::Function(tool) = create_git_remote_tool() else {
        panic!("git_remote is a function tool");
    };
    assert_eq!(tool.name, "git_remote");
    for phrase in ["git push", "git fetch", "git pull", "git merge", "no extra permissions"] {
        assert!(tool.description.contains(phrase), "description lacks {phrase:?}");
    }
    let schema = serde_json::to_value(&tool.parameters).expect("schema");
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["operation", "remote"]));
    assert_eq!(schema["properties"]["operation"]["enum"], json!(["fetch", "push"]));

    // Unknown fields, such as an attempt at extra flags, are rejected when parsing.
    let parsed: Result<GitRemoteArgs, _> = serde_json::from_str(
        r#"{"operation":"push","remote":"origin","branch":"main","force":true}"#,
    );
    assert!(parsed.is_err());
    let parsed: Result<GitRemoteArgs, _> =
        serde_json::from_str(r#"{"operation":"clone","remote":"origin"}"#);
    assert!(parsed.is_err());
}
