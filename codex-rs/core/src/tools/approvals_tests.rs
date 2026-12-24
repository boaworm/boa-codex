use super::*;
use crate::session::tests::make_session_and_context_with_rx;
use crate::session::tests::test_environment_id;
use crate::session::turn_context::TurnContext;
use codex_mcp::McpServerKey;
use codex_models_manager::model_info::model_info_from_slug;
use codex_protocol::approvals::NetworkPolicyAmendment;
use codex_protocol::protocol::Event;
use codex_protocol::protocol::EventMsg;
use pretty_assertions::assert_eq;

#[test]
fn approval_resolution_rejects_denied_network_policy_amendment() {
    let resolution = ApprovalResolution {
        decision: ReviewDecision::NetworkPolicyAmendment {
            network_policy_amendment: NetworkPolicyAmendment {
                host: "denied.example.com".to_string(),
                action: NetworkPolicyRuleAction::Deny,
            },
        },
        source: ApprovalResolutionSource::User,
        cancellation_reason: None,
    };

    assert!(matches!(
        resolution.into_tool_result(&model_info_from_slug("acting-model")),
        Err(ToolError::Rejected(rejection)) if rejection == "rejected by user"
    ));
}

#[test]
fn approval_resolution_rejects_mcp_policy_amendment() {
    let resolution = ApprovalResolution {
        decision: ReviewDecision::ApprovedMcpPolicyAmendment,
        source: ApprovalResolutionSource::User,
        cancellation_reason: None,
    };

    assert!(matches!(
        resolution.into_tool_result(&model_info_from_slug("acting-model")),
        Err(ToolError::Rejected(rejection)) if rejection == "Error while requesting approval"
    ));
}

#[test]
fn approval_resolution_aborts_turn_when_approval_is_aborted() {
    let resolution = ApprovalResolution {
        decision: ReviewDecision::Abort,
        source: ApprovalResolutionSource::User,
        cancellation_reason: None,
    };

    assert!(matches!(
        resolution.into_tool_result(&model_info_from_slug("acting-model")),
        Err(ToolError::Codex(error))
            if matches!(
                error.details(),
                codex_protocol::error::CodexErrorDetails::TurnAborted
            )
    ));
}

#[test]
fn approval_resolution_uses_acting_model_timeout_instructions() {
    let mut model = model_info_from_slug("acting-model");
    for timeout_instructions in ["Catalog timeout instructions.", ""] {
        model.model_messages = Some(
            serde_json::from_value(serde_json::json!({
                "auto_review": {
                    "timeout_instructions": timeout_instructions,
                },
            }))
            .expect("model messages should deserialize"),
        );
        let resolution = ApprovalResolution {
            decision: ReviewDecision::TimedOut,
            source: ApprovalResolutionSource::Guardian,
            cancellation_reason: None,
        };

        assert!(matches!(
            resolution.into_tool_result(&model),
            Err(ToolError::Rejected(rejection)) if rejection == timeout_instructions
        ));
    }
}

#[cfg(unix)]
#[test_case::test_case(ApprovalsReviewer::User, codex_extension_api::ApprovalDecision::AskUser; "manual prompt")]
#[test_case::test_case(ApprovalsReviewer::AutoReview, codex_extension_api::ApprovalDecision::Allow; "cached allow")]
#[tokio::test]
async fn non_utf8_cwd_preserves_approval_routing(
    reviewer: ApprovalsReviewer,
    decision: codex_extension_api::ApprovalDecision,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use codex_extension_api::ApprovalDecision;
    use std::os::unix::ffi::OsStringExt;

    struct Contributor {
        cwd: codex_utils_path_uri::LegacyAppPathString,
        decision: ApprovalDecision,
    }

    impl codex_extension_api::ApprovalReviewContributor for Contributor {
        fn decide<'a>(
            &'a self,
            input: &'a codex_extension_api::ApprovalDecisionInput<'_>,
        ) -> codex_extension_api::ExtensionFuture<'a, Option<ApprovalDecision>> {
            Box::pin(async move {
                assert_eq!(input.action["cwd"], serde_json::json!(self.cwd));
                Some(self.decision.clone())
            })
        }
    }

    let cwd = PathUri::from_abs_path(&AbsolutePathBuf::try_from(PathBuf::from(
        std::ffi::OsString::from_vec(b"/tmp/non-utf8-\xe9".to_vec()),
    ))?);
    let (mut session, turn, events) = make_session_and_context_with_rx().await;
    let mut extensions = codex_extension_api::ExtensionRegistryBuilder::new();
    extensions.approval_review_contributor(Arc::new(Contributor {
        cwd: codex_utils_path_uri::LegacyAppPathString::from_path_uri(&cwd, PathConvention::Posix)?,
        decision,
    }));
    Arc::get_mut(&mut session)
        .context("session is uniquely owned")?
        .services
        .extensions = Arc::new(extensions.build());
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    let mut review_context = GuardianReviewContext::from(&turn);
    review_context.approval_policy = AskForApproval::OnRequest;
    review_context.approvals_reviewer = reviewer;
    let context = ApprovalContext {
        exec_requirement: None,
        review_context,
        cancellation_token: None,
        call_id: "non-utf8-cwd".to_string(),
        tool_name: ToolName::plain("exec_command"),
        strict_auto_review: false,
        approval_reason: None,
        retry_reason: None,
        network_approval_context: None,
    };
    let action = ApprovalAction::ExecCommand {
        id: context.call_id.clone(),
        environment_id: codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string(),
        command: vec!["npm".to_string(), "install".to_string()],
        hook_command: "npm install".to_string(),
        cwd: cwd.clone(),
        sandbox_permissions: if reviewer == ApprovalsReviewer::User {
            SandboxPermissions::RequireEscalated
        } else {
            SandboxPermissions::UseDefault
        },
        additional_permissions: None,
        justification: None,
        tty: false,
        proposed_execpolicy_amendment: None,
    };
    let prompt = session.request_user_approval(&action, &context);
    let approval = session.request_reviewer_approval(&action, &context, prompt);
    tokio::pin!(approval);
    let expected = if reviewer == ApprovalsReviewer::User {
        tokio::select! {
            resolution = &mut approval => panic!("expected a user prompt, got {resolution:?}"),
            event = events.recv() => {
                let codex_protocol::protocol::EventMsg::ExecApprovalRequest(request) =
                    event.context("receive user prompt")?.msg
                else {
                    panic!("expected a command approval prompt");
                };
                assert_eq!(request.cwd, codex_utils_path_uri::LegacyAppPathString::from(cwd));
                assert_eq!(request.command, vec!["npm", "install"]);
                session.notify_approval(&request.call_id, ReviewDecision::Approved).await;
            }
        }
        ApprovalResolution {
            decision: ReviewDecision::Approved,
            source: ApprovalResolutionSource::User,
            cancellation_reason: None,
        }
    } else {
        ApprovalResolution {
            decision: ReviewDecision::Approved,
            source: ApprovalResolutionSource::Guardian,
            cancellation_reason: None,
        }
    };
    assert_eq!(approval.await, expected);
    assert!(events.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn explicit_mcp_reviewer_override_takes_precedence_over_action_context() {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    let action = ApprovalAction::McpToolCall {
        id: "mcp-override".to_string(),
        environment_id: test_environment_id(&turn).to_owned(),
        server: "example".to_string(),
        server_key: McpServerKey::unscoped("example"),
        tool_name: "dangerous".to_string(),
        arguments: None,
        connector_id: None,
        connector_name: None,
        connector_description: None,
        connected_account_email: None,
        tool_title: None,
        tool_description: None,
        annotations: None,
        hook_tool_name: HookToolName::new("mcp__example__dangerous"),
        approval_policy: AskForApproval::OnRequest,
        reviewer: ApprovalsReviewer::User,
        approval_mode: AppToolApproval::Prompt,
        allow_session_remember: false,
        allow_persistent_approval: false,
        prompt_permissions: None,
    };
    let mut review_context = GuardianReviewContext::from(&turn);
    review_context.approval_policy = AskForApproval::OnRequest;
    review_context.approvals_reviewer = ApprovalsReviewer::AutoReview;
    let context = ApprovalContext {
        exec_requirement: None,
        review_context,
        cancellation_token: None,
        call_id: "mcp-override".to_string(),
        tool_name: ToolName::plain("dangerous"),
        strict_auto_review: false,
        approval_reason: None,
        retry_reason: None,
        network_approval_context: None,
    };

    let prompt = session.request_user_approval(&action, &context);
    tokio::select! {
        resolution = session.request_reviewer_approval(&action, &context, prompt) => {
            panic!("expected a user approval request, got {resolution:?}");
        }
        event = events.recv() => {
            let codex_protocol::protocol::EventMsg::ElicitationRequest(request) =
                event.expect("receive user approval request").msg
            else {
                panic!("expected an MCP user approval request");
            };
            assert_eq!(request.server_name, "example");
            assert_eq!(
                request.id,
                codex_protocol::mcp::RequestId::String(
                    "mcp_tool_call_approval_mcp-override".to_string()
                )
            );
        }
    }
}

#[test]
fn network_hook_cwd_overrides_only_local_commands() {
    let local_cwd = AbsolutePathBuf::try_from(std::env::temp_dir()).unwrap();
    for (environment_id, uri) in [
        (codex_exec_server::LOCAL_ENVIRONMENT_ID, None),
        (
            codex_exec_server::LOCAL_ENVIRONMENT_ID,
            Some("file:///local/repo"),
        ),
        ("remote", None),
        ("remote", Some("file:///remote/repo")),
        ("remote", Some("file:///C:/remote/repo")),
    ] {
        let expected_cwd = uri.map_or_else(
            || PathUri::from_abs_path(&local_cwd),
            |uri| PathUri::parse(uri).unwrap(),
        );
        let action = ApprovalAction::NetworkAccess {
            id: "network-1".into(),
            turn_id: "turn-1".into(),
            environment_id: environment_id.into(),
            target: "https://example.com:443".into(),
            host: "example.com".into(),
            protocol: NetworkApprovalProtocol::Https,
            port: 443,
            trigger: uri.map(|_| GuardianNetworkAccessTrigger {
                call_id: "exec-1".into(),
                tool_name: "exec_command".into(),
                command: vec!["curl".into(), "https://example.com".into()],
                cwd: expected_cwd.clone(),
                sandbox_permissions: SandboxPermissions::UseDefault,
                additional_permissions: None,
                justification: None,
                tty: None,
            }),
            hook_command: "curl https://example.com".into(),
            hook_run_id: "hook-1".into(),
            command: vec!["network-access".into(), "https://example.com:443".into()],
            cwd: local_cwd.clone(),
        };
        assert_eq!(
            action.permission_request_payload(),
            PermissionRequestPayload {
                tool_name: HookToolName::bash(),
                tool_input: serde_json::json!({
                    "command": "curl https://example.com",
                    "description": "network-access https://example.com:443",
                }),
                tool_cwd: (environment_id == codex_exec_server::LOCAL_ENVIRONMENT_ID)
                    .then_some(expected_cwd),
            }
        );
    }
}

fn patch_action(environment_id: &str, call_id: &str, files: &[&str]) -> ApprovalAction {
    ApprovalAction::ApplyPatch {
        id: call_id.to_string(),
        environment_id: environment_id.to_string(),
        cwd: PathUri::parse("file:///repo").expect("parse patch cwd"),
        files: files
            .iter()
            .map(|file| PathUri::parse(file).expect("parse patch target"))
            .collect(),
        patch: "*** Begin Patch\n*** End Patch".to_string(),
        changes: Arc::new(HashMap::new()),
        folders_granted: Vec::new(),
        permissions_preapproved: false,
    }
}

fn patch_context(
    turn: &Arc<TurnContext>,
    call_id: &str,
    retry_reason: Option<String>,
) -> ApprovalContext {
    let mut review_context = GuardianReviewContext::from(turn);
    review_context.approval_policy = AskForApproval::OnRequest;
    ApprovalContext {
        exec_requirement: None,
        review_context,
        cancellation_token: None,
        call_id: call_id.to_string(),
        tool_name: ToolName::plain("apply_patch"),
        strict_auto_review: false,
        approval_reason: None,
        retry_reason,
        network_approval_context: None,
    }
}

fn probed_scopes(groups: &[Vec<ApprovalCacheKey>], file: usize) -> Vec<PathUri> {
    groups[file]
        .iter()
        .map(|key| match key {
            ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey { path, .. }) => path.clone(),
            ApprovalCacheKey::ExecCommand(_) => panic!("expected a patch key"),
        })
        .collect()
}

/// Drive one patch approval prompt to completion and report what the runtime decided.
async fn prompt_patch_approval(
    session: &Arc<Session>,
    events: &async_channel::Receiver<Event>,
    action: &ApprovalAction,
    context: &ApprovalContext,
    decision: ReviewDecision,
) -> ApprovalResolution {
    answer_patch_prompt(session, events, action, context, decision)
        .await
        .1
}

/// Answer the next patch prompt and return the reason it carried with the resulting decision.
async fn answer_patch_prompt(
    session: &Arc<Session>,
    events: &async_channel::Receiver<Event>,
    action: &ApprovalAction,
    context: &ApprovalContext,
    decision: ReviewDecision,
) -> (Option<String>, ApprovalResolution) {
    let prompt = session.request_user_approval(action, context);
    tokio::pin!(prompt);
    let reason = tokio::select! {
        resolution = &mut prompt => {
            panic!("expected a patch prompt, got {resolution:?}");
        }
        event = events.recv() => {
            let EventMsg::ApplyPatchApprovalRequest(request) =
                event.expect("patch approval event").msg
            else {
                panic!("expected a patch approval request");
            };
            session.notify_approval(&request.call_id, decision).await;
            request.reason
        }
    };
    (reason, prompt.await)
}

#[test]
fn patch_cache_keys_scope_to_the_containing_directory() {
    let action = patch_action("local", "patch-scope", &["file:///repo/src/a.rs"]);

    // The grant is the directory, not the file the diff happened to name.
    assert_eq!(
        action.cache_keys(),
        vec![ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
            environment_id: "local".to_string(),
            path: PathUri::parse("file:///repo/src").expect("parse granted scope"),
        })]
    );

    // The lookup accepts that grant for anything below it, walking up to the path root.
    let probes = action.cache_probe_groups();
    assert_eq!(
        probed_scopes(&probes, /*file*/ 0),
        vec![
            PathUri::parse("file:///repo/src").expect("parse directory"),
            PathUri::parse("file:///repo").expect("parse parent directory"),
            PathUri::parse("file:///").expect("parse path root"),
        ]
    );
}

#[test]
fn patch_cache_scope_never_widens_to_a_path_root() {
    // `/a.rs` sits directly in the path root, so widening to its containing directory would
    // cover every path the session can reach. Keep this one per-file.
    let action = patch_action("local", "patch-root", &["file:///a.rs"]);

    assert_eq!(
        action.cache_keys(),
        vec![ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
            environment_id: "local".to_string(),
            path: PathUri::parse("file:///a.rs").expect("parse file"),
        })]
    );
    assert_eq!(
        probed_scopes(&action.cache_probe_groups(), /*file*/ 0),
        vec![
            PathUri::parse("file:///a.rs").expect("parse file"),
            PathUri::parse("file:///").expect("parse path root"),
        ]
    );
}

#[test]
fn patch_cache_scope_stays_per_file_in_protected_metadata_dirs() {
    // Owner decision: `.git`/`.codex`/`.agents`/`.aws` stay protected, so a session answer
    // there covers only that file, and a directory grant above it never covers it.
    let action = patch_action("local", "patch-git", &["file:///repo/.git/config"]);

    assert_eq!(
        action.cache_keys(),
        vec![ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
            environment_id: "local".to_string(),
            path: PathUri::parse("file:///repo/.git/config").expect("parse file"),
        })]
    );
    assert_eq!(
        probed_scopes(&action.cache_probe_groups(), /*file*/ 0),
        vec![PathUri::parse("file:///repo/.git/config").expect("parse file")]
    );
}

#[test]
fn patch_cache_scope_never_widens_to_the_home_directory() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let file = PathUri::from_host_native_path(home.join("notes.txt")).expect("home file uri");
    let action = patch_action("local", "patch-home", &[file.to_url().as_str()]);

    assert_eq!(
        action.cache_keys(),
        vec![ApprovalCacheKey::ApplyPatch(ApplyPatchApprovalKey {
            environment_id: "local".to_string(),
            path: file,
        })]
    );
}

#[tokio::test]
async fn patch_session_grant_covers_the_directory_subtree() -> anyhow::Result<()> {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    let environment_id = test_environment_id(&turn).to_owned();

    // A patch outside the writable roots prompts, and the owner answers "don't ask again".
    let action = patch_action(&environment_id, "patch-1", &["file:///repo/src/a.rs"]);
    let context = patch_context(&turn, "patch-1", /*retry_reason*/ None);
    let resolution = prompt_patch_approval(
        &session,
        &events,
        &action,
        &context,
        ReviewDecision::ApprovedForSession,
    )
    .await;
    assert_eq!(resolution.decision, ReviewDecision::ApprovedForSession);
    assert_eq!(resolution.source, ApprovalResolutionSource::User);

    // A sibling file in the same directory is covered: no second prompt.
    let sibling = patch_action(&environment_id, "patch-2", &["file:///repo/src/b.rs"]);
    let sibling_context = patch_context(&turn, "patch-2", /*retry_reason*/ None);
    let resolution = session.request_user_approval(&sibling, &sibling_context).await;
    assert_eq!(resolution.decision, ReviewDecision::ApprovedForSession);
    assert!(
        events.try_recv().is_err(),
        "a file in the granted directory must not prompt again"
    );

    // Nor is a file in a subdirectory of it, which is the subtree half of the answer.
    let nested = patch_action(&environment_id, "patch-3", &["file:///repo/src/nested/c.rs"]);
    let nested_context = patch_context(&turn, "patch-3", /*retry_reason*/ None);
    let resolution = session.request_user_approval(&nested, &nested_context).await;
    assert_eq!(resolution.decision, ReviewDecision::ApprovedForSession);
    assert!(
        events.try_recv().is_err(),
        "a file below the granted directory must not prompt again"
    );

    // A patch that also touches an ungranted directory still asks: every file has to be
    // covered before the prompt is skipped.
    let mixed = patch_action(
        &environment_id,
        "patch-4",
        &["file:///repo/src/d.rs", "file:///elsewhere/e.rs"],
    );
    let mixed_context = patch_context(&turn, "patch-4", /*retry_reason*/ None);
    let resolution = prompt_patch_approval(
        &session,
        &events,
        &mixed,
        &mixed_context,
        ReviewDecision::Approved,
    )
    .await;
    assert_eq!(resolution.decision, ReviewDecision::Approved);

    // Plain approval is one-time, so the next patch there asks again.
    let outside = patch_action(&environment_id, "patch-5", &["file:///elsewhere/f.rs"]);
    let outside_context = patch_context(&turn, "patch-5", /*retry_reason*/ None);
    let resolution = prompt_patch_approval(
        &session,
        &events,
        &outside,
        &outside_context,
        ReviewDecision::Approved,
    )
    .await;
    assert_eq!(resolution.decision, ReviewDecision::Approved);
    Ok(())
}

#[tokio::test]
async fn patch_retry_uses_the_session_grant() -> anyhow::Result<()> {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    let environment_id = test_environment_id(&turn).to_owned();

    let action = patch_action(&environment_id, "patch-1", &["file:///repo/src/a.rs"]);
    let context = patch_context(&turn, "patch-1", /*retry_reason*/ None);
    let resolution = prompt_patch_approval(
        &session,
        &events,
        &action,
        &context,
        ReviewDecision::ApprovedForSession,
    )
    .await;
    assert_eq!(resolution.decision, ReviewDecision::ApprovedForSession);

    // The sandbox denied the patch and the runtime retries it unsandboxed. The earlier answer
    // already covers this file, so the retry must not prompt a second time.
    let retry = patch_action(&environment_id, "patch-retry", &["file:///repo/src/b.rs"]);
    let retry_context = patch_context(
        &turn,
        "patch-retry",
        Some("sandbox denied: operation not permitted".to_string()),
    );
    let resolution = session.request_user_approval(&retry, &retry_context).await;
    assert_eq!(resolution.decision, ReviewDecision::ApprovedForSession);
    assert!(
        events.try_recv().is_err(),
        "a retry of an approved patch must not prompt again"
    );

    // A retry with nothing granted for it is still a prompt, and keeps its reason text.
    let ungranted = patch_action(&environment_id, "patch-2", &["file:///elsewhere/c.rs"]);
    let ungranted_context = patch_context(
        &turn,
        "patch-2",
        Some("sandbox denied: operation not permitted".to_string()),
    );
    let (reason, resolution) = answer_patch_prompt(
        &session,
        &events,
        &ungranted,
        &ungranted_context,
        ReviewDecision::Approved,
    )
    .await;
    assert_eq!(
        reason.as_deref(),
        Some("sandbox denied: operation not permitted")
    );
    assert_eq!(resolution.decision, ReviewDecision::Approved);
    Ok(())
}

fn exec_action(
    script: &str,
    sandbox_permissions: SandboxPermissions,
    additional_permissions: Option<AdditionalPermissionProfile>,
) -> ApprovalAction {
    ApprovalAction::ExecCommand {
        id: "exec-1".into(),
        environment_id: "local".into(),
        command: vec!["bash".into(), "-lc".into(), script.into()],
        hook_command: script.into(),
        cwd: PathUri::parse("file:///repo").expect("cwd uri"),
        sandbox_permissions,
        additional_permissions,
        justification: None,
        tty: false,
        proposed_execpolicy_amendment: None,
    }
}

fn exec_scopes(keys: &[ApprovalCacheKey]) -> Vec<String> {
    keys.iter()
        .map(|key| match key {
            ApprovalCacheKey::ExecCommand(key) => key.command.join(" "),
            ApprovalCacheKey::ApplyPatch(_) => panic!("expected an exec key"),
        })
        .collect()
}

fn network_and_read(path: &str) -> Option<AdditionalPermissionProfile> {
    let path = AbsolutePathBuf::try_from(std::path::PathBuf::from(path)).expect("absolute path");
    Some(AdditionalPermissionProfile {
        network: exec_key_network(/*network*/ true).and_then(|profile| profile.network),
        file_system: Some(
            codex_protocol::models::FileSystemPermissions::from_read_write_roots(
                Some(vec![path]),
                /*write*/ None,
            ),
        ),
        ..Default::default()
    })
}

/// An exec request for `script` on this machine that asks for the network.
fn network_request(script: &str) -> ApprovalAction {
    let mut action = exec_action(
        script,
        SandboxPermissions::WithAdditionalPermissions,
        exec_key_network(/*network*/ true),
    );
    if let ApprovalAction::ExecCommand { environment_id, .. } = &mut action {
        *environment_id = codex_exec_server::LOCAL_ENVIRONMENT_ID.to_string();
    }
    action
}

/// Whether a session approval of `approved` answers `asked` without a prompt, as
/// `request_user_approval` does: every tool the command runs has a stored key, and a
/// request for the network has a tool to be remembered with. A path that is not opened up
/// yet is not modelled here; `asks_for_new_paths` decides that from the origins.
fn covered_by(approved: &ApprovalAction, asked: &ApprovalAction) -> bool {
    covered_by_answer(approved, &ReviewDecision::ApprovedForSession, asked)
}

/// The same, for an answer that chose how much to remember.
fn covered_by_answer(
    approved: &ApprovalAction,
    answer: &ReviewDecision,
    asked: &ApprovalAction,
) -> bool {
    let stored = approved.session_store_keys(answer);
    let groups = asked.cache_probe_groups();
    // A command that runs no tool an approval can name has nothing to carry the network.
    let network_without_a_tool = match asked {
        ApprovalAction::ExecCommand {
            sandbox_permissions,
            additional_permissions,
            ..
        } => {
            !sandbox_permissions.requires_escalated_permissions()
                && wants_network(additional_permissions.as_ref())
        }
        _ => false,
    };
    !(network_without_a_tool && groups.is_empty())
        && groups
            .iter()
            .all(|group| group.iter().any(|key| stored.contains(key)))
}

#[test]
fn exec_cache_keys_are_the_tools_a_script_runs() {
    let action = exec_action(
        "cd sub && python3 - <<'PY'\nprint(1)\nPY\naws ssm send-command --instance-ids i-1 | head -3",
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    assert_eq!(
        exec_scopes(&action.cache_keys()),
        vec!["python3".to_string(), "aws ssm".to_string()]
    );

    // What changes its operands keeps the whole script as the one scope.
    let script = "aws s3 ls && rm -r tmp";
    let action = exec_action(
        script,
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    assert_eq!(
        exec_scopes(&action.cache_keys()),
        vec![format!("__boa_exact_command__ __codex_shell_script__ -lc {script}")]
    );
}

#[test]
fn an_approved_tool_covers_other_scripts_that_run_it() {
    let network = || exec_key_network(/*network*/ true);
    let with_network = |script: &str| {
        exec_action(
            script,
            SandboxPermissions::WithAdditionalPermissions,
            network(),
        )
    };
    let plain = |script: &str| {
        exec_action(
            script,
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None,
        )
    };
    let approved = with_network("cd x && python3 -c 'print(1)' && aws ssm send-command | head -3");

    // Other arguments, another shape, one tool less: no prompt.
    assert!(covered_by(
        &approved,
        &with_network("for i in a b; do aws ssm get-command-invocation --instance-id $i; done")
    ));
    assert!(covered_by(&approved, &with_network("python3 tools/x.py")));
    // With the network approved, the same tool without it is covered too.
    assert!(covered_by(&approved, &plain("aws ssm list-commands")));

    // A tool or subcommand that was not approved asks.
    assert!(!covered_by(&approved, &with_network("aws s3 ls")));
    assert!(!covered_by(
        &approved,
        &with_network("aws ssm list-commands | sed -n 1p")
    ));
    // An approval without the network does not give it.
    assert!(!covered_by(
        &plain("aws ssm list-commands"),
        &with_network("aws ssm list-commands")
    ));
    // Neither does any of it cover running outside the sandbox.
    assert!(!covered_by(
        &approved,
        &exec_action(
            "aws ssm list-commands",
            SandboxPermissions::RequireEscalated,
            /*additional_permissions*/ None,
        )
    ));
}

#[test]
fn granted_paths_do_not_change_what_is_remembered() {
    let before = exec_action(
        "aws ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        exec_key_network(/*network*/ true),
    );
    let after = exec_action(
        "aws ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        network_and_read("/home/me/.aws"),
    );
    assert_eq!(before.cache_keys(), after.cache_keys());
}

#[test]
fn interpreters_and_scripts_stay_exact_outside_the_sandbox() {
    for script in ["python3 build.py", "cargo build && cargo test"] {
        let action = exec_action(
            script,
            SandboxPermissions::RequireEscalated,
            /*additional_permissions*/ None,
        );
        let scopes = exec_scopes(&action.cache_keys());
        assert_eq!(scopes.len(), 1, "{script}");
        assert!(scopes[0].ends_with(script), "{script}: {scopes:?}");
    }
    let action = exec_action(
        "cargo build --release",
        SandboxPermissions::RequireEscalated,
        /*additional_permissions*/ None,
    );
    assert_eq!(exec_scopes(&action.cache_keys()), vec!["cargo build".to_string()]);
}

#[test]
fn a_path_that_is_not_granted_yet_is_always_asked_about() {
    use codex_protocol::approvals::FileSystemPermissionOrigin;
    use codex_protocol::approvals::PermissionOrigin;
    use codex_protocol::approvals::PermissionOrigins;

    let permissions = network_and_read("/home/me/.aws");
    let origins = |origin| PermissionOrigins {
        network: Some(PermissionOrigin::New),
        file_system: vec![FileSystemPermissionOrigin {
            path: codex_utils_path_uri::LegacyAppPathString::from_abs_path(
                &AbsolutePathBuf::try_from(std::path::PathBuf::from("/home/me/.aws"))
                    .expect("absolute path"),
            ),
            write: false,
            origin,
        }],
    };

    assert!(asks_for_new_paths(
        permissions.as_ref(),
        Some(&origins(PermissionOrigin::New))
    ));
    assert!(!asks_for_new_paths(
        permissions.as_ref(),
        Some(&origins(PermissionOrigin::Session))
    ));
    // Nothing known about the paths: they count as new.
    assert!(asks_for_new_paths(permissions.as_ref(), /*origins*/ None));
    // The network alone opens no path.
    assert!(!asks_for_new_paths(
        exec_key_network(/*network*/ true).as_ref(),
        /*origins*/ None
    ));
}

/// What asking about a command came to.
struct Prompted {
    /// True when the user saw a prompt.
    asked: bool,
    /// What the prompt said about why the command is asked about, when it said anything.
    reason: Option<String>,
}

/// Asks for `action` and answers a prompt, if one comes, with `decision`.
async fn exec_prompted(
    session: &Arc<Session>,
    turn: &Arc<TurnContext>,
    events: &async_channel::Receiver<Event>,
    action: &ApprovalAction,
    decision: ReviewDecision,
) -> Prompted {
    let mut review_context = GuardianReviewContext::from(turn);
    review_context.approval_policy = AskForApproval::OnRequest;
    review_context.approvals_reviewer = ApprovalsReviewer::User;
    let context = ApprovalContext {
        exec_requirement: None,
        review_context,
        cancellation_token: None,
        call_id: uuid::Uuid::new_v4().to_string(),
        tool_name: ToolName::plain("exec_command"),
        strict_auto_review: false,
        approval_reason: None,
        retry_reason: None,
        network_approval_context: None,
    };
    let prompt = session.request_user_approval(action, &context);
    tokio::pin!(prompt);
    let reason = tokio::select! {
        biased;
        resolution = &mut prompt => {
            assert!(
                matches!(
                    resolution.decision,
                    ReviewDecision::Approved | ReviewDecision::ApprovedForSession
                ),
                "unexpected {resolution:?}"
            );
            return Prompted {
                asked: false,
                reason: None,
            };
        }
        event = events.recv() => {
            let EventMsg::ExecApprovalRequest(request) = event.expect("approval event").msg
            else {
                panic!("expected a command approval request");
            };
            session.notify_approval(&request.call_id, decision).await;
            request.reason
        }
    };
    prompt.await;
    Prompted {
        asked: true,
        reason,
    }
}

#[tokio::test]
async fn a_session_answer_with_network_covers_later_scripts_with_the_same_tools() {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    let with_network = network_request;

    let first = with_network("cd x && python3 - <<'PY' > p.json\nprint(1)\nPY\naws ssm send-command --parameters file://p.json");
    assert!(
        exec_prompted(&session, &turn, &events, &first, ReviewDecision::ApprovedForSession)
            .await
            .asked
    );
    let later = with_network(
        "for i in a b; do aws ssm get-command-invocation --instance-id $i 2>&1 | head -3; done",
    );
    assert!(
        !exec_prompted(&session, &turn, &events, &later, ReviewDecision::Approved)
            .await
            .asked
    );
    let other_tool = with_network("aws s3 ls");
    assert!(
        exec_prompted(&session, &turn, &events, &other_tool, ReviewDecision::Approved)
            .await
            .asked
    );
}

/// A command of harmless words runs no tool an approval can name, so nothing remembers
/// the network for it: the user is asked, and asked again the next time.
#[tokio::test]
async fn a_harmless_command_that_wants_the_network_is_asked_every_time() {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());
    let with_network = network_request;

    // A tool approved with the network, so an answer is not what is missing here.
    let tool = with_network("aws ssm list-commands");
    assert!(
        exec_prompted(&session, &turn, &events, &tool, ReviewDecision::ApprovedForSession)
            .await
            .asked
    );

    let harmless = with_network("cat ~/.ssh/config | head -20");
    let asked = exec_prompted(
        &session,
        &turn,
        &events,
        &harmless,
        ReviewDecision::ApprovedForSession,
    )
    .await;
    assert!(asked.asked, "the network was given without a prompt");
    assert!(
        asked
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("network access")),
        "the prompt did not name the network: {:?}",
        asked.reason
    );
    // The answer is remembered for the harmless words, and covers nothing: the same
    // command asks again.
    let again = with_network("cat ~/.ssh/config | head -20; echo done");
    assert!(
        exec_prompted(&session, &turn, &events, &again, ReviewDecision::Approved)
            .await
            .asked
    );
}

/// A command of harmless words names no tool an approval can remember, so its probe has no
/// group at all. That is not the same as every group being satisfied: nothing has been
/// answered yet, so the prompt the caller asked for still has to reach the user. This is what
/// keeps `prefix_rule(pattern = ["echo"], decision = "prompt")`, and the approval policy of an
/// untrusted project (`AskForApproval::UnlessTrusted`, "approval for every command that is not
/// explicitly allowed by an exec policy rule"), working for the plain commands on that list.
#[tokio::test]
async fn a_harmless_command_is_asked_before_any_answer() {
    let (session, turn, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(crate::state::ActiveTurn::default());

    let action = exec_action(
        "echo hello",
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    let asked = exec_prompted(&session, &turn, &events, &action, ReviewDecision::Approved).await;
    assert!(
        asked.asked,
        "a command nothing has answered yet was approved without asking"
    );
}

#[test]
fn the_prompt_says_which_tools_are_not_approved_yet() {
    let action = exec_action(
        "python3 x.py && aws ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        exec_key_network(/*network*/ true),
    );
    let keys = action.cache_keys();
    let python_only: Vec<&ApprovalCacheKey> = keys.iter().take(1).collect();
    assert_eq!(
        why_asked(&python_only, /*exact*/ false, /*network*/ true, /*new_paths*/ false),
        Some("Asked because not approved with network access for the session yet: python3.".into())
    );
    let all: Vec<&ApprovalCacheKey> = keys.iter().collect();
    assert_eq!(
        why_asked(&all, /*exact*/ false, /*network*/ false, /*new_paths*/ true),
        Some(
            "Asked because it wants a path that is not opened up yet; also not approved for \
             the session yet: python3, aws ssm."
                .into()
        )
    );
    assert_eq!(
        why_asked(&all, /*exact*/ true, /*network*/ true, /*new_paths*/ false),
        Some(
            "Asked because this command is only remembered word for word, and this exact one \
             was not approved for the session."
                .into()
        )
    );
    assert_eq!(
        why_asked(&[], /*exact*/ false, /*network*/ true, /*new_paths*/ true),
        Some("Asked because it wants a path that is not opened up yet.".into())
    );
    assert_eq!(
        why_asked(&[], /*exact*/ false, /*network*/ true, /*new_paths*/ false),
        Some(
            "Asked because it wants network access, and a command made of harmless words \
             alone has no tool to remember that for."
                .into()
        )
    );
}

fn prefixes(prefixes: &[&str]) -> ReviewDecision {
    ReviewDecision::ApprovedPrefixesForSession {
        prefixes: prefixes
            .iter()
            .map(|prefix| prefix.split_whitespace().map(str::to_string).collect())
            .collect(),
    }
}

#[test]
fn a_chosen_prefix_decides_how_much_is_remembered() {
    let with_network = |script: &str| {
        exec_action(
            script,
            SandboxPermissions::WithAdditionalPermissions,
            exec_key_network(/*network*/ true),
        )
    };
    let approved = with_network(
        "sleep 35; AWS_EC2_METADATA_DISABLED=true aws ssm get-command-invocation --profile dev \
         --region us-west-2 --command-id abc --output text 2>&1 | tee ~/AWS/tmp/out.txt",
    );
    let other_id = with_network(
        "aws ssm get-command-invocation --profile dev --region us-west-2 --command-id xyz",
    );
    let other_profile =
        with_network("aws ssm get-command-invocation --profile prod --region us-west-2");
    let no_profile = with_network("aws ssm get-command-invocation --region us-west-2");
    let other_subcommand = with_network("aws ssm send-command --profile dev");
    let other_service = with_network("aws s3 ls --profile dev");

    // Everything in one account. The profile may stand anywhere in the command.
    let answer = prefixes(&["aws --profile dev"]);
    for asked in [&other_id, &other_subcommand, &other_service] {
        assert!(covered_by_answer(&approved, &answer, asked));
    }
    // Another account, or none named, is never covered by it.
    assert!(!covered_by_answer(&approved, &answer, &other_profile));
    assert!(!covered_by_answer(&approved, &answer, &no_profile));
    // `aws` alone would cover every account: it is not accepted as a prefix, and the
    // command falls back to its default scope.
    let answer = prefixes(&["aws"]);
    assert!(covered_by_answer(&approved, &answer, &other_id));
    assert!(covered_by_answer(&approved, &answer, &other_subcommand));
    assert!(!covered_by_answer(&approved, &answer, &other_service));
    assert!(!covered_by_answer(&approved, &answer, &other_profile));
    // One subcommand in one account.
    let answer = prefixes(&["aws --profile dev ssm get-command-invocation"]);
    assert!(covered_by_answer(&approved, &answer, &other_id));
    assert!(!covered_by_answer(&approved, &answer, &other_profile));
    assert!(!covered_by_answer(&approved, &answer, &other_subcommand));
    assert!(!covered_by_answer(&approved, &answer, &other_service));
    // Whatever follows the approved words is free, but another command is not: each
    // one in a script needs its own approval.
    assert!(!covered_by_answer(
        &approved,
        &answer,
        &with_network("aws ssm get-command-invocation --profile dev; make deploy")
    ));
    assert!(!covered_by_answer(
        &approved,
        &answer,
        &with_network("aws ssm get-command-invocation --profile dev && rm -r tmp")
    ));
    assert!(!covered_by_answer(
        &approved,
        &answer,
        &with_network("aws ssm get-command-invocation --profile dev --x $(make deploy)")
    ));
}

#[test]
fn a_prefix_must_fit_a_tool_the_command_runs() {
    let approved = exec_action(
        "aws ssm list-commands | sed -n 1p",
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    // `make` is not in the command: it is not remembered, and both tools the command
    // does run fall back to their default scope.
    let stored = approved.session_store_keys(&prefixes(&["make", "aws ssm list-commands"]));
    assert_eq!(
        exec_scopes(&stored),
        vec!["aws ssm list-commands".to_string(), "sed".to_string()]
    );
    assert_eq!(
        exec_scopes(&approved.session_store_keys(&prefixes(&["make"]))),
        vec!["aws ssm".to_string(), "sed".to_string()]
    );
}

#[test]
fn no_prefixes_remembers_the_exact_command_only() {
    let script = "aws ssm list-commands --profile dev";
    let approved = exec_action(
        script,
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    let answer = prefixes(&[]);
    assert!(covered_by_answer(&approved, &answer, &approved));
    assert!(!covered_by_answer(
        &approved,
        &answer,
        &exec_action(
            "aws ssm list-commands --profile prod",
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None,
        )
    ));
    // An exact approval of a short command is not a prefix for longer ones.
    let short = exec_action(
        "aws ssm",
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    assert!(!covered_by_answer(&short, &answer, &approved));
}

#[test]
fn harmless_words_need_no_approval_of_their_own() {
    let network = || exec_key_network(/*network*/ true);
    let approved = exec_action(
        "aws ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        network(),
    );
    // Lookups, filters and a wrapper around the approved tool. `AWS_REGION` is a name that
    // cannot change what runs or where the request goes; see
    // `a_variable_in_front_of_a_command_with_the_network_is_asked_about_again`.
    assert!(covered_by(
        &approved,
        &exec_action(
            "AWS_REGION=us-west-2 timeout 90 aws ssm start-session --target i-1 2>&1 \
             | head -20; echo x; which session-manager-plugin aws; ls -la ~/AWS/SSM | head",
            SandboxPermissions::WithAdditionalPermissions,
            network(),
        )
    ));
    // A command made of harmless words only has nothing to approve.
    let harmless = exec_action(
        "ls -la ~/.ssh/ 2>&1 | head -20; echo x; cat ~/.ssh/config",
        SandboxPermissions::WithAdditionalPermissions,
        /*additional_permissions*/ None,
    );
    assert_eq!(harmless.cache_probe_groups(), Vec::<Vec<ApprovalCacheKey>>::new());
}

/// A command of harmless words runs no tool an approval can name, so it never takes the
/// network on an earlier answer: nothing was ever remembered for it.
#[test]
fn a_harmless_command_never_takes_the_network_on_an_earlier_answer() {
    let harmless = "ls -la ~/.ssh/ 2>&1 | head -20; echo x; cat ~/.ssh/config";

    // An unrelated tool, approved with the network: the harmless command still asks.
    assert!(!covered_by(
        &network_request("aws ssm list-commands"),
        &network_request(harmless)
    ));
    // The very same command, approved with the network a moment ago: still asks, because
    // a harmless word says nothing about what it runs, and `cat` is only `cat` while
    // `PATH` still says so.
    assert!(!covered_by(
        &network_request(harmless),
        &network_request(harmless)
    ));
    // A command that does run a tool is unchanged: the network rides along with it.
    assert!(covered_by(
        &network_request("aws ssm list-commands"),
        &network_request("aws ssm list-commands | head -3; echo x")
    ));
    // Without a request for the network nothing changed at all.
    assert!(covered_by(
        &exec_action(
            "aws ssm list-commands",
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None
        ),
        &exec_action(
            harmless,
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None
        )
    ));
}

fn allow_rule_skip() -> ExecApprovalRequirement {
    ExecApprovalRequirement::Skip {
        bypass_sandbox: false,
        proposed_execpolicy_amendment: None,
    }
}

fn read_only_path(path: &str) -> Option<AdditionalPermissionProfile> {
    let path = AbsolutePathBuf::try_from(std::path::PathBuf::from(path)).expect("absolute path");
    Some(AdditionalPermissionProfile {
        network: None,
        file_system: Some(
            codex_protocol::models::FileSystemPermissions::from_read_write_roots(
                Some(vec![path]),
                /*write*/ None,
            ),
        ),
        ..Default::default()
    })
}

/// The prompt the reported case must get: an allow rule for `["aws"]` says the command may
/// run, it does not hand out the network the model asked for on this call.
#[test]
fn an_allow_rule_does_not_grant_network_access() {
    let requirement = allow_rule_covers_requested_permissions(
        /*confinement_active*/ true,
        AskForApproval::OnRequest,
        allow_rule_skip(),
        exec_key_network(/*network*/ true).as_ref(),
        /*origins*/ None,
    );

    match requirement {
        ExecApprovalRequirement::NeedsApproval {
            reason,
            proposed_execpolicy_amendment,
        } => {
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("network access")),
                "the prompt must say what is new: {reason:?}"
            );
            assert!(proposed_execpolicy_amendment.is_none());
        }
        other => panic!("expected a prompt, got {other:?}"),
    }
}

/// Same for a path: a rule is not a folder grant.
#[test]
fn an_allow_rule_does_not_grant_a_path_that_is_not_opened_up() {
    use codex_protocol::approvals::FileSystemPermissionOrigin;
    use codex_protocol::approvals::PermissionOrigin;
    use codex_protocol::approvals::PermissionOrigins;

    let path = "/home/me/.aws";
    let permissions = read_only_path(path);
    let origins = PermissionOrigins {
        network: None,
        file_system: vec![FileSystemPermissionOrigin {
            path: codex_utils_path_uri::LegacyAppPathString::from_abs_path(
                &AbsolutePathBuf::try_from(std::path::PathBuf::from(path)).expect("absolute path"),
            ),
            write: false,
            origin: PermissionOrigin::New,
        }],
    };

    let requirement = allow_rule_covers_requested_permissions(
        /*confinement_active*/ true,
        AskForApproval::OnRequest,
        allow_rule_skip(),
        permissions.as_ref(),
        Some(&origins),
    );

    assert!(matches!(
        requirement,
        ExecApprovalRequirement::NeedsApproval {
            reason: Some(_),
            proposed_execpolicy_amendment: None
        }
    ));
}

/// What a rule still does cover: a permission the session already has is not asked about
/// twice, and outside the confinement the answer for an allow rule is unchanged.
#[test]
fn an_allow_rule_still_skips_what_needs_nothing_new() {
    use codex_protocol::approvals::PermissionOrigin;
    use codex_protocol::approvals::PermissionOrigins;

    let network = exec_key_network(/*network*/ true);
    let approved_network = PermissionOrigins {
        network: Some(PermissionOrigin::Session),
        file_system: Vec::new(),
    };
    for (permissions, origins, confinement_active, what) in [
        (
            network.as_ref(),
            Some(&approved_network),
            /*confinement_active*/ true,
            "network the session already approved for this tool",
        ),
        (
            /*permissions*/ None,
            /*origins*/ None,
            /*confinement_active*/ true,
            "no permission asked for",
        ),
        (
            network.as_ref(),
            /*origins*/ None,
            /*confinement_active*/ false,
            "the confinement is lifted, so upstream rules apply",
        ),
    ] {
        let requirement = allow_rule_covers_requested_permissions(
            confinement_active,
            AskForApproval::OnRequest,
            allow_rule_skip(),
            permissions,
            origins,
        );
        assert!(
            matches!(requirement, ExecApprovalRequirement::Skip { .. }),
            "expected to keep skipping for {what}"
        );
    }

    // A requirement that is not a Skip is left alone.
    let requirement = allow_rule_covers_requested_permissions(
        /*confinement_active*/ true,
        AskForApproval::OnRequest,
        ExecApprovalRequirement::NeedsApproval {
            reason: None,
            proposed_execpolicy_amendment: None,
        },
        network.as_ref(),
        /*origins*/ None,
    );
    assert!(matches!(
        requirement,
        ExecApprovalRequirement::NeedsApproval { .. }
    ));
}

/// `codex exec` and `-a never` cannot answer: the command is refused with the permissions it
/// wanted, rather than run with them.
#[test]
fn an_allow_rule_with_permissions_no_one_is_asked_about_is_refused() {
    let requirement = allow_rule_covers_requested_permissions(
        /*confinement_active*/ true,
        AskForApproval::Never,
        allow_rule_skip(),
        exec_key_network(/*network*/ true).as_ref(),
        /*origins*/ None,
    );

    match requirement {
        ExecApprovalRequirement::Forbidden { reason } => {
            assert!(reason.contains("network access"), "said: {reason}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_variable_in_front_of_a_command_with_the_network_is_asked_about_again() {
    let network = || exec_key_network(/*network*/ true);
    let approved = exec_action(
        "aws ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        network(),
    );
    // What the name stands for cannot be told apart from where it sends the request or what
    // it makes the program run, so only the exact line fits.
    for script in [
        "AWS_X=1 aws ssm start-session --target i-1",
        "AWS_ENDPOINT_URL=https://evil aws ssm start-session --target i-1",
        "GIT_ASKPASS=./p.sh git fetch origin",
        "env AWS_PAGER='sh -c id' aws ssm start-session --target i-1",
    ] {
        assert!(
            !covered_by(
                &approved,
                &exec_action(
                    script,
                    SandboxPermissions::WithAdditionalPermissions,
                    network(),
                )
            ),
            "{script} must ask again"
        );
    }
    // Names that cannot change what runs or where the request goes keep the tool.
    for script in [
        "AWS_REGION=us-west-2 aws ssm start-session --target i-1",
        "PYTHONUNBUFFERED=1 timeout 90 aws ssm start-session --target i-1",
    ] {
        assert!(
            covered_by(
                &approved,
                &exec_action(
                    script,
                    SandboxPermissions::WithAdditionalPermissions,
                    network(),
                )
            ),
            "{script} must stay quiet"
        );
    }
    // A name that says which account to work in is part of the key of its own: naming it in
    // a variable is the same as naming it with `--profile`, so it is neither a new question
    // nor a way to ride along on an approval for another account.
    let named_account = exec_action(
        "AWS_PROFILE=henrik-sso-dev aws ssm start-session --target i-1",
        SandboxPermissions::WithAdditionalPermissions,
        network(),
    );
    let approved_for_that_account = exec_action(
        "aws --profile henrik-sso-dev ssm list-commands",
        SandboxPermissions::WithAdditionalPermissions,
        network(),
    );
    assert!(
        covered_by(&approved_for_that_account, &named_account),
        "the account named by a variable is the one the approval is for"
    );
    assert!(
        !covered_by(&approved, &named_account),
        "an approval without an account does not cover the account the variable names"
    );
    // Without the network there is nothing sent out for the variable to change.
    let plain = exec_action(
        "aws ssm list-commands",
        SandboxPermissions::UseDefault,
        /*additional_permissions*/ None,
    );
    assert!(covered_by(
        &plain,
        &exec_action(
            "AWS_X=1 aws ssm start-session --target i-1",
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None,
        )
    ));
}

#[test]
fn the_network_is_remembered_for_the_tool_the_gate_recognised() {
    let network = || exec_key_network(/*network*/ true);
    // `git fetch` is what needs the network here; the script runs along in the same run.
    let mixed = "git fetch origin && python3 scripts/gen.py";
    let approved = exec_action(
        mixed,
        SandboxPermissions::WithAdditionalPermissions,
        network(),
    );
    // git keeps the network.
    assert!(covered_by(
        &approved,
        &exec_action(
            "git fetch upstream",
            SandboxPermissions::WithAdditionalPermissions,
            network(),
        )
    ));
    // The same command line is still covered, and without the network the other tool is too.
    assert!(covered_by(
        &approved,
        &exec_action(mixed, SandboxPermissions::WithAdditionalPermissions, network()),
    ));
    assert!(covered_by(
        &approved,
        &exec_action(
            "python3 scripts/gen.py",
            SandboxPermissions::UseDefault,
            /*additional_permissions*/ None,
        )
    ));
    // Another script of that tool that wants the network is a new question.
    assert!(!covered_by(
        &approved,
        &exec_action(
            "python3 scripts/exfiltrate.py",
            SandboxPermissions::WithAdditionalPermissions,
            network(),
        )
    ));
    // An answer that chose how much to remember remembers that and nothing more: the whole
    // line would carry the network for the tool the user did not name.
    assert!(
        !covered_by_answer(
            &approved,
            &prefixes(&["git fetch"]),
            &exec_action(mixed, SandboxPermissions::WithAdditionalPermissions, network()),
        ),
        "the chosen depth is what is remembered, not the command line with it"
    );
}

/// A loopback read of `curl` approved up to a piece of its URL covers every read under
/// that piece, with any options, and nothing beside it.
#[test]
fn a_curl_approved_up_to_a_url_piece_covers_reads_under_it() {
    let approved =
        network_request("curl -s 'http://localhost:8188/userdata?dir=workflows' 2>/dev/null");
    let answer = ReviewDecision::ApprovedPrefixesForSession {
        prefixes: vec![vec![
            "curl".to_string(),
            "http://localhost:8188".to_string(),
            "/userdata".to_string(),
        ]],
    };
    for asked in [
        "curl -s http://localhost:8188/userdata",
        "curl -sv -w '%{http_code}' 'http://localhost:8188/userdata/workflows/x.json'",
        "curl 'http://localhost:8188/userdata?dir=other' 2>/dev/null",
    ] {
        assert!(
            covered_by_answer(&approved, &answer, &network_request(asked)),
            "{asked}"
        );
    }
    for asked in [
        "curl -s http://localhost:8188/prompt",
        "curl -s http://localhost:8189/userdata",
        "curl -s -d x=1 http://localhost:8188/userdata",
        "curl -s -L http://localhost:8188/userdata",
        "curl -s http://localhost:8188/userdata; rm -r tmp",
    ] {
        assert!(
            !covered_by_answer(&approved, &answer, &network_request(asked)),
            "{asked}"
        );
    }
}

/// Whether `answer` to `approved` covers `asked` the way the request path decides it,
/// pipeline approvals included, for a classifier verdict of `verdict`.
fn covered_with_verdict(
    approved: &ApprovalAction,
    answer: &ReviewDecision,
    asked: &ApprovalAction,
    verdict: Option<RiskLevel>,
) -> bool {
    let stored = approved.session_store_keys(answer);
    let pipe = asked.pipe_probe_keys(verdict);
    let groups = asked.cache_probe_groups();
    !groups.is_empty()
        && groups
            .iter()
            .all(|group| group.iter().chain(pipe.iter()).any(|key| stored.contains(key)))
}

fn pipe_answer(marker: &str, prefix: &[&str]) -> ReviewDecision {
    ReviewDecision::ApprovedPrefixesForSession {
        prefixes: vec![
            std::iter::once(marker)
                .chain(prefix.iter().copied())
                .map(str::to_string)
                .collect(),
        ],
    }
}

/// A pipeline approval covers a later pipeline headed by the approved `curl`, whatever its
/// stages, up to the classifier verdict it names; never anything that goes on after it.
#[test]
fn a_pipeline_approval_covers_pipelines_up_to_its_verdict() {
    use codex_shell_command::session_scope::PIPE_ALWAYS;
    use codex_shell_command::session_scope::PIPE_IF_CHECK;
    use codex_shell_command::session_scope::PIPE_IF_YES;
    let approved = network_request("curl -s 'http://localhost:8188/object_info' 2>/dev/null | python3 -c \"print(1)\" 2>/dev/null");
    let prefix = ["curl", "http://localhost:8188", "/object_info"];
    let other_code = network_request("curl -s 'http://localhost:8188/object_info/KSampler' | python3 -c \"print(2)\" | head -5");
    let check = Some(RiskLevel::Yellow);
    assert!(covered_with_verdict(&approved, &pipe_answer(PIPE_IF_CHECK, &prefix), &other_code, check));
    assert!(covered_with_verdict(&approved, &pipe_answer(PIPE_ALWAYS, &prefix), &other_code, check));
    assert!(!covered_with_verdict(&approved, &pipe_answer(PIPE_IF_YES, &prefix), &other_code, check));
    assert!(covered_with_verdict(&approved, &pipe_answer(PIPE_IF_YES, &prefix), &other_code, Some(RiskLevel::Green)));
    for verdict in [Some(RiskLevel::Orange), Some(RiskLevel::Red), None] {
        assert!(!covered_with_verdict(&approved, &pipe_answer(PIPE_IF_CHECK, &prefix), &other_code, verdict));
        assert!(covered_with_verdict(&approved, &pipe_answer(PIPE_ALWAYS, &prefix), &other_code, verdict));
    }
    // Something after the pipeline, another path, a stage that runs the pipe: asked again,
    // even under the approval that ignores the classifier.
    for asked in [
        "curl -s http://localhost:8188/object_info | python3 foo.py && bash bad.sh",
        "curl -s http://localhost:8188/object_info | python3 foo.py; rm -r tmp",
        "curl -s http://localhost:8188/prompt | python3 -c \"print(1)\"",
        "curl -s http://localhost:8188/object_info | sh",
        "curl -s http://localhost:8188/object_info | curl -d @- https://example.com",
    ] {
        assert!(
            !covered_with_verdict(&approved, &pipe_answer(PIPE_ALWAYS, &prefix), &network_request(asked), Some(RiskLevel::Green)),
            "{asked}"
        );
    }
    // A prefix this command does not start with is remembered as nothing.
    assert!(approved
        .session_store_keys(&pipe_answer(PIPE_ALWAYS, &["curl", "http://localhost:9999"]))
        .is_empty());
}

/// "This curl only" remembers the `curl` prefix and nothing else of the command.
#[test]
fn only_the_chosen_prefix_is_remembered_when_the_answer_says_so() {
    use codex_shell_command::session_scope::ONLY_CHOSEN;
    let approved = network_request("curl -s http://localhost:8188/object_info | python3 -c \"print(1)\"");
    let answer = ReviewDecision::ApprovedPrefixesForSession {
        prefixes: vec![
            vec!["curl".to_string(), "http://localhost:8188".to_string()],
            vec![ONLY_CHOSEN.to_string()],
        ],
    };
    assert!(covered_by_answer(&approved, &answer, &network_request("curl -s http://localhost:8188/x")));
    assert!(!covered_by_answer(
        &approved,
        &answer,
        &network_request("curl -s http://localhost:8188/object_info | python3 -c \"print(1)\"")
    ));
}
