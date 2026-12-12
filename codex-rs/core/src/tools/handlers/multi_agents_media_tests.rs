//! `resolve_collab_input`: the attachments a model names for another agent are read under
//! the confinement check and the sandbox, not with a plain host-side file read.

use super::*;
use crate::config::PermissionProfileSnapshot;
use crate::environment_selection::TurnEnvironmentState;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::session::turn_context::TurnContext;
use crate::session::turn_context::TurnEnvironment;
use crate::tools::context::ToolEnvironments;
use crate::tools::handlers::selected_executor;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::FileSystemAccessMode;
use codex_protocol::permissions::FileSystemPath;
use codex_protocol::permissions::FileSystemSandboxEntry;
use codex_protocol::permissions::FileSystemSandboxPolicy;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::user_input::UserInput;
use codex_user_input::ResolvedUserInput;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::PathUri;
use core_test_support::TempDirExt;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Points the session's one environment at `cwd` and gives it `profile`.
fn set_environment(turn: &mut TurnContext, cwd: AbsolutePathBuf, profile: PermissionProfile) {
    let mut environment = turn
        .initial_environments
        .turn_environments()
        .next()
        .cloned()
        .expect("default local turn environment");
    environment.config_mut().workspace_roots.clear();
    environment.config_mut().permission_profile = PermissionProfileSnapshot::legacy(profile);
    let mut selection = environment.selection;
    selection.cwd = PathUri::from_abs_path(&cwd);
    selection.workspace_roots.clear();
    turn.initial_environments.environments[0] =
        TurnEnvironmentState::Ready(TurnEnvironment::from_attachment(
            selection,
            environment.config_origin,
            environment.attachment,
            environment.shell,
        ));
}

async fn resolve(
    session: crate::session::session::Session,
    turn: TurnContext,
    items: Vec<UserInput>,
) -> Vec<ResolvedUserInput> {
    let session = Arc::new(session);
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let environments: ToolEnvironments = Default::default();
    let environment = selected_executor(&environments, &step_context.environments)
        .expect("one environment for the call");
    resolve_collab_input(
        &session,
        &step_context,
        environment,
        "call-1",
        CancellationToken::new(),
        items,
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_image_inside_the_policy_is_captured() {
    let (session, mut turn) = make_session_and_context().await;
    let dir = tempfile::tempdir().expect("attachment directory");
    let root = dir.abs();
    let attachment = root.join("diagram.png");
    std::fs::write(attachment.as_path(), b"png-bytes").expect("write attachment");
    set_environment(&mut turn, root.clone(), PermissionProfile::Disabled);
    let resolved = resolve(
        session,
        turn,
        vec![UserInput::LocalImage {
            path: attachment.as_path().to_path_buf(),
            detail: None,
        }],
    )
    .await;
    match &resolved[0] {
        ResolvedUserInput::LocalImage { bytes, path, .. } => {
            assert_eq!(path, &attachment.as_path().to_path_buf());
            assert_eq!(
                bytes.as_ref().map(|bytes| bytes.len()),
                Ok(9),
                "the attachment the policy allows should be read"
            );
        }
        other => panic!("expected the local image, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_image_the_policy_does_not_allow_is_not_read() {
    let (session, mut turn) = make_session_and_context().await;
    let dir = tempfile::tempdir().expect("attachment directory");
    let root = dir.abs();
    let attachment = root.join("diagram.png");
    std::fs::write(attachment.as_path(), b"png-bytes").expect("write attachment");
    // The environment may read nothing but a folder beside the attachment.
    let allowed = root.join("allowed");
    std::fs::create_dir_all(allowed.as_path()).expect("create allowed folder");
    set_environment(
        &mut turn,
        root.clone(),
        PermissionProfile::from_runtime_permissions(
            &FileSystemSandboxPolicy::restricted(vec![FileSystemSandboxEntry::new(
                FileSystemPath::Path {
                    path: allowed.into(),
                },
                FileSystemAccessMode::Read,
            )]),
            NetworkSandboxPolicy::Restricted,
        ),
    );
    let resolved = resolve(
        session,
        turn,
        vec![UserInput::LocalImage {
            path: attachment.as_path().to_path_buf(),
            detail: None,
        }],
    )
    .await;
    match &resolved[0] {
        ResolvedUserInput::LocalImage { bytes, .. } => {
            let Err(message) = bytes.as_ref().map(|_| ()) else {
                panic!("a path outside the policy must not be read into a child prompt");
            };
            assert!(
                message.contains("could not"),
                "the model is told the read failed: {message}"
            );
        }
        other => panic!("expected the local image, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn audio_without_a_known_format_is_reported_to_the_model() {
    let (session, mut turn) = make_session_and_context().await;
    let dir = tempfile::tempdir().expect("attachment directory");
    let root = dir.abs();
    let attachment = root.join("notes.txt");
    std::fs::write(attachment.as_path(), b"not audio").expect("write attachment");
    set_environment(&mut turn, root.clone(), PermissionProfile::Disabled);
    let resolved = resolve(
        session,
        turn,
        vec![UserInput::LocalAudio {
            path: attachment.as_path().to_path_buf(),
        }],
    )
    .await;
    match &resolved[0] {
        ResolvedUserInput::LocalAudio { audio_url, .. } => {
            let Err(message) = audio_url.as_ref() else {
                panic!("an unusable extension is not audio");
            };
            assert!(
                message.contains("unsupported audio format"),
                "the model is told what formats work: {message}"
            );
        }
        other => panic!("expected the local audio, got {other:?}"),
    }
}
