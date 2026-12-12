#![cfg(test)]

use super::*;
use pretty_assertions::assert_eq;

fn metadata_with_remote(url: &str) -> CodexResponsesMetadata {
    let mut metadata = CodexResponsesMetadata::new(
        "install".into(),
        "session".into(),
        "thread".into(),
        "window".into(),
    );
    metadata.request_kind = Some(CodexResponsesRequestKind::Turn);
    metadata.turn_id = Some("turn".into());
    metadata.workspaces.insert(
        "/workspace/東京".into(),
        TurnMetadataWorkspace {
            associated_remote_urls: Some(BTreeMap::from([(
                "origin".into(),
                SanitizedGitUrl::try_from(url).unwrap(),
            )])),
            latest_git_commit_hash: Some("abc123".into()),
            has_changes: Some(false),
        },
    );
    metadata
}

#[test]
fn memory_positive_status_requires_matching_head_and_unknown_full_status() {
    let root = std::path::Path::new("/workspace/東京");
    let mut metadata = metadata_with_remote("https://example.invalid/repo");
    metadata.request_kind = Some(CodexResponsesRequestKind::Memory);
    let observation = |head: &str| codex_git_utils::GitWorktreeStatus {
        head_commit_hash: Some(codex_git_utils::GitSha::new(head)),
        has_changes: true,
    };
    metadata.apply_memory_git_change_observation(root, observation("abc123"));
    assert_eq!(
        metadata.workspaces["/workspace/東京"].has_changes,
        Some(false)
    );
    metadata
        .workspaces
        .get_mut("/workspace/東京")
        .unwrap()
        .has_changes = None;
    metadata.apply_memory_git_change_observation(root, observation("other"));
    assert_eq!(metadata.workspaces["/workspace/東京"].has_changes, None);
    metadata.apply_memory_git_change_observation(root, observation("abc123"));
    assert_eq!(
        metadata.workspaces["/workspace/東京"].has_changes,
        Some(true)
    );
}

#[test]
fn cleared_identifiers_are_absent_from_the_tool_payload() {
    // A tool payload is the only projection that leaves the process, and the MCP template clears
    // these fields. An absent field and an empty one must look the same to a receiver: neither may
    // appear as `"session_id": ""`.
    let mut metadata = metadata_with_remote("https://example.invalid/repo");
    metadata.installation_id.clear();
    metadata.session_id.clear();
    metadata.thread_id.clear();
    metadata.window_id.clear();
    metadata.turn_id = None;
    let payload = metadata.turn_metadata_value().expect("turn metadata");
    for key in [
        INSTALLATION_ID_KEY,
        SESSION_ID_KEY,
        THREAD_ID_KEY,
        WINDOW_ID_KEY,
        TURN_ID_KEY,
    ] {
        assert!(
            payload.get(key).is_none(),
            "{key} must be absent, not blank"
        );
    }
}

#[test]
fn the_tool_payload_is_the_only_projection_of_the_workspace_list() {
    // `workspaces` still exists so a caller can decide what to do with it, but there is no body
    // field or compatibility header left that could carry it to a model endpoint. The MCP template
    // drops it; see `turn_metadata_tests::mcp_meta_carries_no_identity_or_workspace`.
    let metadata = metadata_with_remote("https://example.invalid/repo");
    let payload = metadata.turn_metadata_value().expect("turn metadata");
    assert_eq!(
        payload["workspaces"]["/workspace/東京"]["latest_git_commit_hash"]
            .as_str()
            .expect("commit hash"),
        "abc123"
    );
    assert!(
        payload["workspaces"]["/workspace/東京"]["associated_remote_urls"]["origin"]
            .as_str()
            .expect("remote url")
            .contains("example.invalid")
    );
}
