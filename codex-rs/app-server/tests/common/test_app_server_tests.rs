#![allow(clippy::expect_used)]

//! Tests for the stream reader in [`TestAppServer`], and in particular for the boa-codex rule
//! that a wait for a notification the cwd confinement has already ruled out ends at the warning
//! instead of at the caller's deadline.
//!
//! These run against a stand-in for the app-server (`/bin/sh` printing a canned stream), because
//! the real confined session cannot be started without the sandbox helper and every session that
//! answers a model request needs a socket. What is under test is the reader, not the server.

use super::*;
use std::path::Path;
use std::time::Instant;
use tempfile::TempDir;
use tokio::time::timeout;

const TIMEOUT: Duration = Duration::from_secs(10);

/// The message a confined session really sends (`core/src/config/mod.rs`), verbatim.
const AUTO_REVIEW_IGNORED: &str = r#"{"jsonrpc":"2.0","method":"configWarning","params":{"summary":"approvals_reviewer = \"auto_review\" is ignored: while the cwd confinement is active, a model never answers an approval prompt for you, so every prompt reaches you. Set features.allow_outside_writes = true to lift the confinement.","details":null}}"#;

const AUTO_REVIEW_STARTED: &str = r#"{"jsonrpc":"2.0","method":"item/autoApprovalReview/started","params":{"threadId":"t","turnId":"u","itemId":"i"}}"#;

const THREAD_STARTED: &str =
    r#"{"jsonrpc":"2.0","method":"thread/started","params":{"thread":{"id":"t"}}}"#;

/// Starts a session whose whole reply is the `initialize` response followed by `messages`, and
/// then stays silent, which is the shape of the failing tests: the warning arrives, and the
/// notification the setting would have produced never does.
#[cfg(unix)]
async fn session_that_sends(messages: &[&str]) -> anyhow::Result<(TempDir, TestAppServer)> {
    let home = TempDir::new()?;
    // Without a provider of its own the harness appends its own `-c model_providers.…` arguments,
    // which would only reach the shell as noise.
    std::fs::write(
        home.path().join("config.toml"),
        "[model_providers.fake]\nname = \"fake\"\nbase_url = \"http://127.0.0.1:9/v1\"\n",
    )?;
    let script = format!(
        "printf '%s\\n' '{}'\ncat >/dev/null\n",
        // The harness numbers its first request 0, so this is the `initialize` response.
        std::iter::once(r#"{"jsonrpc":"2.0","id":0,"result":{}}"#)
            .chain(messages.iter().copied())
            .collect::<Vec<_>>()
            .join("' '"),
    );
    let server = TestAppServer::builder()
        .without_auto_env()
        .with_plugin_startup_tasks()
        .with_codex_home(home.path())
        .with_program(Path::new("/bin/sh"))
        .with_args(&["-c", script.as_str()])
        .build_initialized()
        .await?;
    Ok((home, server))
}

/// The wait the Guardian tests make, measured: it must fail at the warning, not at the deadline.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_notification_the_confinement_ignored_fails_at_once() -> anyhow::Result<()> {
    let (_home, mut server) = session_that_sends(&[AUTO_REVIEW_IGNORED]).await?;

    let started = Instant::now();
    let waited = timeout(
        TIMEOUT,
        server.read_notification::<serde_json::Value>("item/autoApprovalReview/started"),
    )
    .await;
    let elapsed = started.elapsed();

    let error = match waited {
        Err(_) => {
            panic!("the wait ran out its {TIMEOUT:?} deadline instead of failing at the warning")
        }
        Ok(result) => {
            result.expect_err("`auto_review` is ignored, so the notification cannot arrive")
        }
    };
    let message = error.to_string();
    assert!(
        message.contains("is ignored"),
        "the error must quote the warning it failed on: {message}"
    );
    assert!(
        message.contains("allow_outside_writes"),
        "the error must name the way out of the confinement: {message}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "failing at the warning took {elapsed:?}, which is not failing at once"
    );
    Ok(())
}

/// The same wait, when the notification really does come: the reader must hand it over rather
/// than listen to the warning. A test that lifts the confinement for one thread and not another
/// would otherwise be failed by the guard itself.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_notification_that_does_arrive_is_still_returned() -> anyhow::Result<()> {
    let (_home, mut server) = session_that_sends(&[AUTO_REVIEW_STARTED]).await?;

    let notification = timeout(
        TIMEOUT,
        server.read_stream_until_notification_message("item/autoApprovalReview/started"),
    )
    .await??;
    assert_eq!(notification.method, "item/autoApprovalReview/started");
    Ok(())
}

/// A method the ignored setting has nothing to do with is not short-circuited by the warning.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_warning_does_not_short_circuit_another_method() -> anyhow::Result<()> {
    let (_home, mut server) = session_that_sends(&[AUTO_REVIEW_IGNORED, THREAD_STARTED]).await?;

    let notification = timeout(
        TIMEOUT,
        server.read_stream_until_notification_message("thread/started"),
    )
    .await??;
    assert_eq!(notification.method, "thread/started");
    Ok(())
}

/// The predicate reader fails the same way once it is told which method it is waiting for.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_named_predicate_reader_fails_at_once_too() -> anyhow::Result<()> {
    let (_home, mut server) = session_that_sends(&[AUTO_REVIEW_IGNORED]).await?;

    let started = Instant::now();
    let waited = timeout(
        TIMEOUT,
        server.read_stream_until_matching_notification_named(
            "review of this turn",
            "item/autoApprovalReview/started",
            |notification| notification.method == "item/autoApprovalReview/started",
        ),
    )
    .await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(1),
        "the named predicate reader took {elapsed:?} instead of failing at the warning"
    );
    let error = match waited {
        Err(_) => {
            panic!("the wait ran out its {TIMEOUT:?} deadline instead of failing at the warning")
        }
        Ok(result) => {
            result.expect_err("`auto_review` is ignored, so the notification cannot arrive")
        }
    };
    assert!(
        error.to_string().contains("is ignored"),
        "the error must quote the warning: {error}"
    );
    Ok(())
}
