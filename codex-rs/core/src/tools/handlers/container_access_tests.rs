use super::*;
use codex_protocol::protocol::GranularApprovalConfig;
use pretty_assertions::assert_eq;

#[test]
fn a_policy_that_cannot_ask_refuses_the_tool() {
    // The grant is the whole machine, and only the user can give it. Under `-a never`
    // there is nobody to ask, so the tool must say so instead of prompting or hanging.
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
fn the_grant_is_not_kept_for_a_new_conversation() {
    // `clear_apple_container_grant` is what `/clear` and `/new` call; the flag is
    // process-wide, so a process that starts another conversation must not carry it.
    container_runtime::grant_apple_container();
    assert!(container_runtime::apple_container_granted());
    container_runtime::clear_apple_container_grant();
    assert!(!container_runtime::apple_container_granted());
}
