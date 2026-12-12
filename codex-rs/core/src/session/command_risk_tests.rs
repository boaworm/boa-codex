//! boa-codex (classifier): the exec approval request carries the advisory verdict.
//!
//! The verdict is advice for the human reading the prompt: it must be there when there is a
//! command to judge, and its absence must never change what the prompt asks or how it answers.

use codex_protocol::approvals::ExecApprovalKind;
use codex_protocol::approvals::RiskAssessment;
use codex_protocol::approvals::RiskLevel;
use codex_protocol::protocol::ExecApprovalRequestEvent;
use codex_protocol::protocol::ReviewDecision;
use pretty_assertions::assert_eq;

use super::assessed_or_nothing;
use super::tests::make_session_and_context_with_rx;
use crate::state::ActiveTurn;

/// Put one command up for approval, take the event the session emitted and answer it.
async fn approval_event_for(
    kind: ExecApprovalKind,
    command: Vec<String>,
) -> ExecApprovalRequestEvent {
    let (session, turn_context, events) = make_session_and_context_with_rx().await;
    *session.active_turn.lock().await = Some(ActiveTurn::default());
    #[allow(deprecated)]
    let cwd = turn_context.cwd.clone();
    let call_id = "call-1".to_string();

    let request = tokio::spawn({
        let session = session.clone();
        let turn_context = turn_context.clone();
        let call_id = call_id.clone();
        async move {
            session
                .request_command_approval(
                    turn_context.as_ref(),
                    kind,
                    crate::guardian::GuardianReviewContext::from(turn_context.clone())
                        .model_context(),
                    call_id,
                    /*timing_call_id*/ Some("call-1"),
                    /*approval_id*/ None,
                    /*environment_id*/ None,
                    command,
                    cwd.into(),
                    /*reason*/ None,
                    /*network_approval*/ None,
                    /*proposed_execpolicy_amendment*/ None,
                    /*additional_permissions*/ None,
                    /*permission_origins*/ None,
                    /*available_decisions*/ None,
                    /*plugin_attribution_override*/ None,
                )
                .await
        }
    });

    let event = events.recv().await.expect("approval event");
    let codex_protocol::protocol::EventMsg::ExecApprovalRequest(approval) = event.msg else {
        panic!("expected command approval event");
    };
    session
        .notify_approval(&call_id, ReviewDecision::Approved)
        .await;
    let decision = request.await.expect("approval request task");
    assert_eq!(decision, ReviewDecision::Approved);
    approval
}

/// The verdict core computes reaches the approval event: a plain read-only fetch.
#[tokio::test]
async fn exec_approval_request_carries_the_verdict() {
    let approval = approval_event_for(
        ExecApprovalKind::Command,
        vec![
            "curl".to_string(),
            "-sS".to_string(),
            "https://example.com".to_string(),
        ],
    )
    .await;

    let risk = approval
        .risk
        .expect("an assessed command carries a verdict");
    assert_eq!(risk.level, RiskLevel::Green);
    assert_eq!(
        risk.classifier_line(),
        "classifier: [YES] read-only fetch from example.com, output to stdout"
    );
    assert!(risk.summary.is_some());
}

/// Input to a running terminal is not a command line: the argv on that event only carries the
/// text, so there is nothing here for the classifier to judge.
#[tokio::test]
async fn stdin_write_approval_carries_no_verdict() {
    let approval = approval_event_for(
        ExecApprovalKind::WriteStdin,
        vec![
            "write_stdin".to_string(),
            "--session-id".to_string(),
            "1".to_string(),
            "y".to_string(),
        ],
    )
    .await;

    assert_eq!(approval.risk, None);
}

/// The analyzers are new code reading an arbitrary command line, so the approval path runs them
/// through a guard: an analyzer that falls over costs the verdict and nothing else.
#[test]
fn a_panic_in_the_analyzers_costs_only_the_verdict() {
    let reached_the_caller = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_eq!(
            assessed_or_nothing(|| panic!("the analyzers fell over")),
            None,
            "a panicking analyzer leaves the prompt without a verdict"
        );
    }));
    assert!(
        reached_the_caller.is_ok(),
        "the guard must not let the panic reach the approval"
    );
}

/// The same guard passes an honest verdict through untouched.
#[test]
fn the_guard_passes_a_verdict_through() {
    let risk = RiskAssessment {
        level: RiskLevel::Green,
        reasons: vec!["clean".to_string()],
        summary: None,
    };
    assert_eq!(assessed_or_nothing(|| risk.clone()), Some(risk));
}
