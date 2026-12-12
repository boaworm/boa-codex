use super::*;
use codex_apply_patch::MaybeApplyPatchVerified;
use codex_exec_server::LOCAL_FS;
use codex_protocol::config_types::WindowsSandboxLevel;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::FileSystemSandboxPolicyContext;
use codex_protocol::protocol::FileChange;
use codex_utils_absolute_path::AbsolutePathBuf;
use core_test_support::PathBufExt;
use core_test_support::PathExt;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::sync::Mutex;

fn local_context(cwd: &PathUri) -> FileSystemSandboxPolicyContext<'_> {
    FileSystemSandboxPolicyContext {
        cwd,
        workspace_roots: std::slice::from_ref(cwd),
        user_home_dir: None,
        temporary_directories: None,
    }
}

use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::tools::context::ToolInvocation;
use crate::tools::hook_names::HookToolName;
use crate::tools::registry::PostToolUsePayload;
use crate::tools::registry::PreToolUsePayload;
use crate::turn_diff_tracker::TurnDiffTracker;

fn sample_patch() -> &'static str {
    r#"*** Begin Patch
*** Add File: hello.txt
+hello
*** End Patch"#
}

async fn invocation_for_payload(payload: ToolPayload) -> ToolInvocation {
    let (session, turn) = make_session_and_context().await;
    let turn = Arc::new(turn);
    ToolInvocation {
        session: session.into(),
        step_context: StepContext::for_test(Arc::clone(&turn)),
        turn,
        cancellation_token: tokio_util::sync::CancellationToken::new(),
        tracker: Arc::new(Mutex::new(TurnDiffTracker::new())),
        call_id: "call-apply-patch".to_string(),
        tool_name: codex_tools::ToolName::plain("apply_patch"),
        source: crate::tools::context::ToolCallSource::Direct,
        payload,
        native_call: None,
        environments: Default::default(),
    }
}

#[tokio::test]
async fn pre_tool_use_payload_uses_json_patch_input() {
    let patch = sample_patch();
    let payload = ToolPayload::Function {
        arguments: json!({ "input": patch }).to_string(),
    };
    let invocation = invocation_for_payload(payload).await;
    let handler = ApplyPatchHandler::default();

    assert_eq!(
        handler.pre_tool_use_payload(&invocation),
        Some(PreToolUsePayload {
            tool_name: HookToolName::apply_patch(),
            tool_input: json!({ "command": patch }),
        })
    );
}

#[tokio::test]
async fn pre_tool_use_payload_uses_freeform_patch_input() {
    let patch = sample_patch();
    let payload = ToolPayload::Custom {
        input: patch.to_string(),
    };
    let invocation = invocation_for_payload(payload).await;
    let handler = ApplyPatchHandler::default();

    assert_eq!(
        handler.pre_tool_use_payload(&invocation),
        Some(PreToolUsePayload {
            tool_name: HookToolName::apply_patch(),
            tool_input: json!({ "command": patch }),
        })
    );
}

#[tokio::test]
async fn post_tool_use_payload_uses_patch_input_and_tool_output() {
    let patch = sample_patch();
    let payload = ToolPayload::Custom {
        input: patch.to_string(),
    };
    let invocation = invocation_for_payload(payload).await;
    let output = ApplyPatchToolOutput::from_text("Success. Updated files.".to_string());
    let handler = ApplyPatchHandler::default();

    assert_eq!(
        handler.post_tool_use_payload(&invocation, &output),
        Some(PostToolUsePayload {
            tool_cwd: None,
            tool_name: HookToolName::apply_patch(),
            tool_use_id: "call-apply-patch".to_string(),
            tool_input: json!({ "command": patch }),
            tool_response: json!("Success. Updated files."),
        })
    );
}

#[test]
fn diff_consumer_does_not_stream_json_tool_call_arguments() {
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    assert!(
        consumer
            .push_delta("call-1".to_string(), r#"{"input":"*** Begin Patch\n"#)
            .is_none()
    );
    assert!(
        consumer
            .push_delta(
                "call-1".to_string(),
                r#"*** Add File: hello.txt\n+hello\n*** End Patch\n"}"#
            )
            .is_none()
    );
}

#[test]
fn spec_follows_apply_patch_tool_type() {
    let function_handler =
        ApplyPatchHandler::new(ApplyPatchToolType::Function, /*multi_environment*/ false);
    assert!(matches!(function_handler.spec(), ToolSpec::Function(_)));

    let freeform_handler = ApplyPatchHandler::default();
    assert!(matches!(freeform_handler.spec(), ToolSpec::Freeform(_)));
}

#[tokio::test]
async fn updated_hook_input_rewrites_json_tool_arguments_in_place() {
    let old_patch = r#"*** Begin Patch
*** Add File: old.txt
+old
*** End Patch"#;
    let new_patch = sample_patch();
    let payload = ToolPayload::Function {
        arguments: json!({ "input": old_patch }).to_string(),
    };
    let invocation = invocation_for_payload(payload).await;
    let handler = ApplyPatchHandler::default();

    let invocation = handler
        .with_updated_hook_input(invocation, json!({ "command": new_patch }))
        .expect("apply_patch accepts the rewritten patch");

    assert_eq!(
        invocation.payload,
        ToolPayload::Function {
            arguments: json!({ "input": new_patch }).to_string(),
        }
    );
}

#[test]
fn diff_consumer_streams_apply_patch_changes() {
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    assert!(
        consumer
            .push_delta("call-1".to_string(), "*** Begin Patch\n")
            .is_none()
    );

    let event = consumer
        .push_delta("call-1".to_string(), "*** Add File: hello.txt\n+hello")
        .expect("progress event");
    assert_eq!(
        (event.call_id, event.changes),
        (
            "call-1".to_string(),
            HashMap::from([(
                PathBuf::from("hello.txt"),
                FileChange::Add {
                    content: String::new(),
                },
            )]),
        )
    );

    assert!(
        consumer
            .push_delta("call-1".to_string(), "\n+world")
            .is_none()
    );
    assert!(
        consumer
            .push_delta("call-1".to_string(), "\n*** End Patch")
            .is_none()
    );

    let event = consumer
        .finish_update_on_complete()
        .expect("finish parser")
        .expect("progress event");
    assert_eq!(
        (event.call_id, event.changes),
        (
            "call-1".to_string(),
            HashMap::from([(
                PathBuf::from("hello.txt"),
                FileChange::Add {
                    content: "hello\nworld\n".to_string(),
                },
            )]),
        )
    );
}

#[test]
fn diff_consumer_streams_apply_patch_changes_with_environment_header() {
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    assert!(
        consumer
            .push_delta(
                "call-1".to_string(),
                "*** Begin Patch\n*** Environment ID: remote\n",
            )
            .is_none()
    );

    let event = consumer
        .push_delta("call-1".to_string(), "*** Add File: hello.txt\n+hello")
        .expect("progress event");
    assert_eq!(
        event.changes,
        HashMap::from([(
            PathBuf::from("hello.txt"),
            FileChange::Add {
                content: String::new(),
            },
        )])
    );
}

#[test]
fn diff_consumer_sends_next_update_after_buffer_interval() {
    let mut consumer = ApplyPatchArgumentDiffConsumer::default();
    consumer.push_delta("call-1".to_string(), "*** Begin Patch\n");
    let first = consumer
        .push_delta("call-1".to_string(), "*** Add File: hello.txt\n+hello")
        .expect("first progress event");
    assert_eq!(
        first.changes,
        HashMap::from([(
            PathBuf::from("hello.txt"),
            FileChange::Add {
                content: String::new(),
            },
        )])
    );

    consumer.last_sent_at =
        Some(std::time::Instant::now() - APPLY_PATCH_ARGUMENT_DIFF_BUFFER_INTERVAL);
    let second = consumer
        .push_delta("call-1".to_string(), "\n+world")
        .expect("second progress event");
    assert_eq!(
        second.changes,
        HashMap::from([(
            PathBuf::from("hello.txt"),
            FileChange::Add {
                content: "hello\n".to_string(),
            },
        )])
    );
}

#[test]
fn reconcile_environment_id_requires_selection_when_enabled() {
    assert_eq!(
        require_environment_id(Some("remote"), /*allow_environment_id*/ false),
        Err(FunctionCallError::RespondToModel(
            "apply_patch environment selection is unavailable for this turn".to_string(),
        ))
    );
    assert_eq!(
        require_environment_id(
            /*parsed_environment_id*/ None, /*allow_environment_id*/ true
        ),
        Ok(None)
    );
}

#[tokio::test]
async fn approval_keys_include_move_destination() {
    let tmp = TempDir::new().expect("tmp");
    let cwd_path = tmp.path();
    let cwd = cwd_path.abs();
    std::fs::create_dir_all(cwd_path.join("old")).expect("create old dir");
    std::fs::create_dir_all(cwd_path.join("renamed/dir")).expect("create dest dir");
    std::fs::write(cwd_path.join("old/name.txt"), "old content\n").expect("write old file");
    let patch = r#"*** Begin Patch
*** Update File: old/name.txt
*** Move to: renamed/dir/name.txt
@@
-old content
+new content
*** End Patch"#;
    let argv = vec!["apply_patch".to_string(), patch.to_string()];
    // TODO(anp): Keep apply_patch handler test cwd values as PathUri.
    let cwd = PathUri::from_abs_path(&cwd);
    let action = match codex_apply_patch::maybe_parse_apply_patch_verified(
        &argv,
        &cwd,
        LOCAL_FS.as_ref(),
        /*sandbox*/ None,
    )
    .await
    {
        MaybeApplyPatchVerified::Body(action) => action,
        other => panic!("expected patch body, got: {other:?}"),
    };

    let keys = file_paths_for_action(&action);
    assert_eq!(keys.len(), 2);
}

/// The matcher one patch is matched against, for the tests below. `context` borrows the
/// cwd it was made from, which the matcher keeps.
fn patch_matching<'a>(
    policy: &'a FileSystemSandboxPolicy,
    context: &'a FileSystemSandboxPolicyContext<'_>,
) -> PatchPolicyMatcher<'a> {
    PatchSandboxRoute::Platform(WindowsSandboxLevel::Disabled)
        .prepare_matching(policy, context)
        .expect("prepare patch matching")
}

/// The paths a permission profile grants write on.
fn granted_writes(permissions: &Option<AdditionalPermissionProfile>) -> Vec<PathUri> {
    use codex_protocol::permissions::FileSystemPath;
    permissions
        .as_ref()
        .and_then(|profile| profile.file_system.as_ref())
        .map(|file_system| {
            file_system
                .entries
                .iter()
                .filter_map(|entry| match &entry.path {
                    FileSystemPath::Path { path } => Some(path.clone()),
                    FileSystemPath::GlobPattern { .. } | FileSystemPath::Special { .. } => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn write_permissions_skip_targets_that_are_already_writable() {
    let tmp = TempDir::new().expect("tmp");
    let cwd_path = tmp.path();
    let cwd = cwd_path.abs();
    let nested = cwd_path.join("nested");
    std::fs::create_dir_all(&nested).expect("create nested dir");
    let file_path = AbsolutePathBuf::try_from(nested.join("file.txt"))
        .expect("nested file path should be absolute");
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ false,
    );

    let permissions = write_permissions_for_paths(
        &[(file_path.into(), PatchWriteNeed::Contents)],
        &patch_matching(&sandbox_policy, &local_context(&PathUri::from_abs_path(&cwd))),
    )
    .expect("derive write permissions");

    assert_eq!(permissions.permissions, None);
    assert!(permissions.folders.is_empty());
}

#[test]
fn write_permissions_grant_the_file_and_not_the_folder_around_it() {
    let tmp = TempDir::new().expect("tmp");
    let cwd = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&cwd).expect("create cwd");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    let file_path = AbsolutePathBuf::try_from(outside.join("file.txt"))
        .expect("outside file path should be absolute");
    let cwd_abs = cwd.abs();
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    let permissions = write_permissions_for_paths(
        &[(file_path.clone().into(), PatchWriteNeed::Contents)],
        &patch_matching(
            &sandbox_policy,
            &local_context(&PathUri::from_abs_path(&cwd_abs)),
        ),
    )
    .expect("derive write permissions");

    // A patch that rewrites one file opens that file and nothing else: approving it must not
    // hand out the folder, or every other file in it is writable for the rest of the session.
    assert_eq!(
        granted_writes(&permissions.permissions),
        vec![PathUri::from_abs_path(&file_path)]
    );
    assert!(permissions.folders.is_empty());
}

#[test]
fn write_permissions_grant_the_file_rather_than_a_writable_parent() {
    let tmp = TempDir::new().expect("tmp");
    let cwd = tmp.path().abs();
    let file_path = cwd.join("protected.txt");
    let sandbox_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry::new(cwd.clone().into(), FileSystemAccessMode::Write),
        FileSystemSandboxEntry::new(file_path.clone().into(), FileSystemAccessMode::Read),
    ]);

    let permissions = write_permissions_for_paths(
        &[(file_path.clone().into(), PatchWriteNeed::Contents)],
        &patch_matching(&sandbox_policy, &local_context(&PathUri::from_abs_path(&cwd))),
    )
    .expect("derive write permissions");

    // The folder is already writable and is never granted again; only the file the patch
    // rewrites is asked for.
    assert_eq!(
        granted_writes(&permissions.permissions),
        vec![PathUri::from_abs_path(&file_path)]
    );
    assert!(permissions.folders.is_empty());
}

#[test]
fn write_permissions_grant_the_folder_only_when_a_name_is_created_or_removed() {
    let tmp = TempDir::new().expect("tmp");
    let cwd = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&cwd).expect("create cwd");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    let new_file = AbsolutePathBuf::try_from(outside.join("new.txt")).expect("absolute path");
    let cwd_abs = cwd.abs();
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    // Creating (or removing) a name happens in the folder, so the folder is the only grant
    // that can do it - and it is reported as a folder, so the prompt can name it.
    let permissions = write_permissions_for_paths(
        &[(new_file.into(), PatchWriteNeed::Folder)],
        &patch_matching(
            &sandbox_policy,
            &local_context(&PathUri::from_abs_path(&cwd_abs)),
        ),
    )
    .expect("derive write permissions");

    let folder = PathUri::from_abs_path(&outside.abs());
    assert_eq!(
        granted_writes(&permissions.permissions),
        vec![folder.clone()]
    );
    assert_eq!(permissions.folders, vec![folder]);
}

#[test]
fn write_permissions_refuse_a_folder_directly_below_the_root() {
    let cwd = PathUri::parse("file:///repo/project").expect("cwd");
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let new_file = PathUri::parse("file:///tmp/new.txt").expect("new file");

    // `/tmp` is one folder below the root: like the home directory it is never handed out,
    // so the patch is refused rather than opening everything below it.
    let error = write_permissions_for_paths(
        &[(new_file, PatchWriteNeed::Folder)],
        &patch_matching(&sandbox_policy, &local_context(&cwd)),
    )
    .expect_err("a folder below the root is never granted");
    assert!(
        error.to_string().contains("/tmp"),
        "the refusal names the folder: {error}"
    );
}

#[test]
fn write_permissions_refuse_the_folder_of_a_protected_metadata_path() {
    let cwd = PathUri::parse("file:///repo/project").expect("cwd");
    let sandbox_policy = FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
        cwd.clone().into(),
        FileSystemAccessMode::Write,
    )]);
    let hook = PathUri::parse("file:///elsewhere/.git/hooks/pre-commit").expect("hook");

    let error = write_permissions_for_paths(
        &[(hook, PatchWriteNeed::Folder)],
        &patch_matching(&sandbox_policy, &local_context(&cwd)),
    )
    .expect_err("the folder of a protected path is never granted");
    assert!(
        error.to_string().contains("protected"),
        "the refusal says why: {error}"
    );
}

#[test]
fn write_permissions_for_windows_paths_uses_executor_uris() {
    let cwd = PathUri::parse("file:///C:/workspace").expect("Windows cwd");
    let policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let outside = PathUri::parse("file:///C:/outside/out.txt").expect("outside");

    assert_eq!(
        write_permissions_for_paths(
            &[(outside, PatchWriteNeed::Contents)],
            &PatchSandboxRoute::ExecutorManaged
                .prepare_matching(&policy, &local_context(&cwd))
                .expect("prepare patch matching"),
        )
        .expect("derive write permissions")
        .permissions
        .and_then(|profile| profile.file_system)
        .map(|permissions| permissions.entries),
        Some(vec![FileSystemSandboxEntry::new(
            PathUri::parse("file:///C:/outside/out.txt")
                .expect("outside file")
                .into(),
            FileSystemAccessMode::Write,
        )]),
    );
}

#[test]
fn write_need_for_target_opens_an_existing_name_and_creates_a_missing_one() {
    let tmp = TempDir::new().expect("tmp");
    let existing = tmp.path().join("here.txt");
    std::fs::write(&existing, "here\n").expect("write file");

    assert_eq!(
        write_need_for_target(&PathUri::from_abs_path(&existing.abs())),
        PatchWriteNeed::Contents
    );
    assert_eq!(
        write_need_for_target(&PathUri::from_abs_path(
            &tmp.path().join("missing.txt").abs()
        )),
        PatchWriteNeed::Folder
    );
}

#[test]
fn write_permissions_never_grant_the_home_directory() {
    let Some(home) = std::env::var_os("HOME") else {
        return; // nothing is home for this process, so there is nothing to refuse
    };
    let target = Path::new(&home).join(".zlogin");
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let cwd = PathUri::parse("file:///repo/project").expect("cwd");

    // A patch to `~/x` never yields `~`: creating that file asks for the home directory,
    // and the home directory is never handed out on one answer.
    let error = write_permissions_for_paths(
        &[(
            PathUri::from_host_native_path(&target).expect("home path"),
            PatchWriteNeed::Folder,
        )],
        &patch_matching(&sandbox_policy, &local_context(&cwd)),
    )
    .expect_err("a patch never opens the home directory");
    assert!(
        error.to_string().contains("home directory"),
        "the refusal says why: {error}"
    );
}

#[test]
fn a_patch_grant_leaves_the_other_files_of_the_folder_to_ask() {
    let tmp = TempDir::new().expect("tmp");
    let cwd = tmp.path().join("workspace").abs();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    let patched = outside.join("patched.txt");
    let sibling = outside.join("sibling.txt");
    std::fs::write(&patched, "patched\n").expect("write patched");
    std::fs::write(&sibling, "sibling\n").expect("write sibling");
    let cwd_uri = PathUri::from_abs_path(&cwd);
    let sandbox_policy = FileSystemSandboxPolicy::workspace_write(
        &[],
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );

    let permissions = write_permissions_for_paths(
        &[(
            PathUri::from_abs_path(&patched.abs()),
            PatchWriteNeed::Contents,
        )],
        &patch_matching(&sandbox_policy, &local_context(&cwd_uri)),
    )
    .expect("derive write permissions")
    .permissions;

    // What the answer records: after it, the patched file is writable and nothing else in
    // that folder is. A command that writes the file next to it still has to ask.
    let effective = effective_file_system_sandbox_policy(&sandbox_policy, permissions.as_ref());
    let context = local_context(&cwd_uri);
    assert!(effective.can_write_path(&PathUri::from_abs_path(&patched.abs()), &context));
    assert!(!effective.can_write_path(&PathUri::from_abs_path(&sibling.abs()), &context));
    assert!(!effective.can_write_path(&PathUri::from_abs_path(&outside.abs()), &context));
}

#[tokio::test]
async fn patch_write_targets_follows_the_kind_of_each_change() {
    let tmp = TempDir::new().expect("tmp");
    let cwd_path = tmp.path();
    std::fs::create_dir_all(cwd_path.join("old")).expect("create old dir");
    std::fs::write(cwd_path.join("old/name.txt"), "old content\n").expect("write old file");
    std::fs::write(cwd_path.join("edit.txt"), "edit\n").expect("write edited file");
    let cwd = PathUri::from_abs_path(&cwd_path.abs());
    let patch = r#"*** Begin Patch
*** Update File: edit.txt
@@
-edit
+edited
*** Add File: new.txt
+new
*** Update File: old/name.txt
*** Move to: moved.txt
@@
-old content
+new content
*** End Patch"#;
    let argv = vec!["apply_patch".to_string(), patch.to_string()];
    let action = match codex_apply_patch::maybe_parse_apply_patch_verified(
        &argv,
        &cwd,
        LOCAL_FS.as_ref(),
        /*sandbox*/ None,
    )
    .await
    {
        MaybeApplyPatchVerified::Body(action) => action,
        other => panic!("expected patch body, got: {other:?}"),
    };

    let mut targets = patch_write_targets(&action);
    targets.sort_by(|left, right| left.0.to_string().cmp(&right.0.to_string()));

    assert_eq!(
        targets
            .into_iter()
            .map(|(path, need)| (
                path.relative_path_from(&cwd).expect("target is below the cwd"),
                need,
            ))
            .collect::<Vec<_>>(),
        vec![
            // A rewrite opens one file; a create, a removal and the source of a move are
            // operations in the folder that holds them.
            ("edit.txt".to_string(), PatchWriteNeed::Contents),
            ("moved.txt".to_string(), PatchWriteNeed::Folder),
            ("new.txt".to_string(), PatchWriteNeed::Folder),
            ("old/name.txt".to_string(), PatchWriteNeed::Folder),
        ]
    );
}
