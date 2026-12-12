use crate::mcp::RequestId;
use crate::models::AdditionalPermissionProfile;
use crate::models::PermissionProfile;
use crate::parse_command::ParsedCommand;
use crate::protocol::FileChange;
use crate::protocol::ReviewDecision;
use crate::request_permissions::RequestPermissionProfile;
use codex_utils_absolute_path::AbsolutePathBuf;
use codex_utils_path_uri::LegacyAppPathString;
use codex_utils_path_uri::PathUri;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::path::PathBuf;
use ts_rs::TS;

/// Fully resolved permissions for rerunning an intercepted child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPermissionProfile {
    pub permission_profile: PermissionProfile,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EscalationPermissions {
    /// Permissions to merge with the active turn permissions.
    AdditionalPermissionProfile(AdditionalPermissionProfile),
    /// Fully resolved permissions that should replace the active turn permissions.
    ResolvedPermissionProfile(ResolvedPermissionProfile),
}

/// Proposed execpolicy change to allow commands starting with this prefix.
///
/// The `command` tokens form the prefix that would be added as an execpolicy
/// `prefix_rule(..., decision="allow")`, letting the agent bypass approval for
/// commands that start with this token sequence.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(transparent)]
#[ts(type = "Array<string>")]
pub struct ExecPolicyAmendment {
    pub command: Vec<String>,
}

impl ExecPolicyAmendment {
    pub fn new(command: Vec<String>) -> Self {
        Self { command }
    }

    pub fn command(&self) -> &[String] {
        &self.command
    }
}

impl From<Vec<String>> for ExecPolicyAmendment {
    fn from(command: Vec<String>) -> Self {
        Self { command }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum NetworkApprovalProtocol {
    // TODO(viyatb): Add websocket protocol variants when managed proxy policy
    // decisions expose websocket traffic as a distinct approval context.
    Http,
    #[serde(alias = "https_connect", alias = "http-connect")]
    Https,
    Socks5Tcp,
    Socks5Udp,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
pub struct NetworkApprovalContext {
    pub host: String,
    pub protocol: NetworkApprovalProtocol,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicyRuleAction {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
pub enum GuardianRiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
pub enum GuardianUserAuthorization {
    Unknown,
    Low,
    Medium,
    High,
}

/// Final allow/deny outcome returned by the guardian reviewer.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
pub enum GuardianAssessmentOutcome {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum GuardianAssessmentStatus {
    InProgress,
    Approved,
    Denied,
    TimedOut,
    Aborted,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum GuardianAssessmentDecisionSource {
    Agent,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum GuardianCommandSource {
    Shell,
    UnifiedExec,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(tag = "type", rename_all = "snake_case")]
pub enum GuardianAssessmentAction {
    Command {
        source: GuardianCommandSource,
        command: String,
        cwd: LegacyAppPathString,
    },
    Execve {
        source: GuardianCommandSource,
        program: String,
        argv: Vec<String>,
        cwd: AbsolutePathBuf,
    },
    /// A child approval for input to an existing command execution item.
    WriteStdin {
        approval_id: String,
        process_id: String,
        stdin: String,
        /// Launch directory of the existing terminal, not its current working directory.
        cwd: PathUri,
    },
    ApplyPatch {
        cwd: LegacyAppPathString,
        files: Vec<LegacyAppPathString>,
    },
    NetworkAccess {
        target: String,
        host: String,
        protocol: NetworkApprovalProtocol,
        port: u16,
    },
    McpToolCall {
        server: String,
        tool_name: String,
        connector_id: Option<String>,
        connector_name: Option<String>,
        tool_title: Option<String>,
    },
    RequestPermissions {
        reason: Option<String>,
        permissions: RequestPermissionProfile,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
pub struct NetworkPolicyAmendment {
    pub host: String,
    pub action: NetworkPolicyRuleAction,
}

/// Why this approval needs a fresh Guardian assessment.
#[derive(
    Debug,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    PartialEq,
    Eq,
    JsonSchema,
    TS,
    strum_macros::IntoStaticStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum GuardianReviewReason {
    Policy,
    FreshRequired,
    MissingScore,
    StaleScore,
    InvalidScore,
    IncompatibleCompaction,
    ElevatedRisk,
    ScoringFailure,
    AuthorizationChanged,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema, TS)]
pub struct GuardianAssessmentEvent {
    /// Request-scoped trigger; absent in events recorded by older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub review_reason: Option<GuardianReviewReason>,
    #[serde(skip)]
    #[schemars(skip)]
    #[ts(skip)]
    pub model_context: Option<crate::items::ModelInvocationContext>,
    /// Stable identifier for this guardian review lifecycle.
    pub id: String,
    /// Thread item being reviewed, when the review maps to a concrete item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub target_item_id: Option<String>,
    /// Trusted plugin attribution for command items synthesized from this review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub plugin_id: Option<String>,
    /// Safe plugin-relative path for command items synthesized from this review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub script_path: Option<String>,
    /// Turn ID that this assessment belongs to.
    /// Uses `#[serde(default)]` for backwards compatibility.
    #[serde(default)]
    pub turn_id: String,
    #[serde(default)]
    #[ts(type = "number")]
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub completed_at_ms: Option<i64>,
    pub status: GuardianAssessmentStatus,
    /// Coarse risk label. Omitted while the assessment is in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub risk_level: Option<GuardianRiskLevel>,
    /// How directly the transcript authorizes the reviewed action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub user_authorization: Option<GuardianUserAuthorization>,
    /// Human-readable explanation of the final assessment. Omitted while in progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub rationale: Option<String>,
    /// Source that produced the terminal assessment decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub decision_source: Option<GuardianAssessmentDecisionSource>,
    /// Canonical action payload that was reviewed.
    pub action: GuardianAssessmentAction,
}

/// Distinguishes a command approval from input sent to an existing terminal.
#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExecApprovalKind {
    #[default]
    Command,
    /// Requires a fresh human decision; automated and reusable approvals are invalid.
    HumanCommand,
    WriteStdin,
}

/// boa-codex: where one permission in an approval prompt comes from. Display only:
/// what is granted, remembered or run does not depend on it.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOrigin {
    /// Asked for now, and not allowed yet.
    New,
    /// Goes with this one network command and is never remembered: the network itself,
    /// the ssh login files, cargo's download caches.
    ThisCommandOnly,
    /// Approved earlier in this session or turn.
    Session,
    /// Allowed without asking: the launch directory, the toolchain folders.
    Default,
}

/// boa-codex: the origin of one path in the permissions shown by an approval prompt.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
pub struct FileSystemPermissionOrigin {
    pub path: LegacyAppPathString,
    /// True for a write permission, false for a read.
    pub write: bool,
    pub origin: PermissionOrigin,
}

/// boa-codex: origins of the permissions an approval prompt shows, so that it can set
/// what is new apart from what is already allowed. Entries it does not name are shown
/// without a tag.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
pub struct PermissionOrigins {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub network: Option<PermissionOrigin>,
    #[serde(default)]
    pub file_system: Vec<FileSystemPermissionOrigin>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
pub struct ExecApprovalRequestEvent {
    #[serde(skip)]
    #[schemars(skip)]
    #[ts(skip)]
    pub model_context: Option<crate::items::ModelInvocationContext>,
    /// Missing on older events, which retain command approval semantics.
    #[serde(default)]
    pub kind: ExecApprovalKind,
    /// Identifier for the associated command execution item.
    pub call_id: String,
    /// Trusted plugin attribution for the command item, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub plugin_id: Option<String>,
    /// Safe plugin-relative path for the command item, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub script_path: Option<String>,
    /// Identifier for this specific approval callback.
    ///
    /// When absent, the approval is for the command item itself (`call_id`).
    /// This is present for subcommand approvals (via execve intercept) and stdin writes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub approval_id: Option<String>,
    /// Turn ID that this command belongs to.
    /// Uses `#[serde(default)]` for backwards compatibility.
    #[serde(default)]
    pub turn_id: String,
    /// Environment in which the command will run.
    #[serde(
        default,
        rename = "environmentId",
        alias = "environment_id",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(optional)]
    #[ts(rename = "environmentId")]
    pub environment_id: Option<String>,
    #[ts(type = "number")]
    pub started_at_ms: i64,
    /// The command to be executed.
    pub command: Vec<String>,
    /// The command's working directory, or the launch directory for terminal input.
    pub cwd: LegacyAppPathString,
    /// Optional human-readable reason for the approval (e.g. retry without sandbox).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional network context for a blocked request that can be approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub network_approval_context: Option<NetworkApprovalContext>,
    /// Proposed execpolicy amendment that can be applied to allow future runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub proposed_execpolicy_amendment: Option<ExecPolicyAmendment>,
    /// Proposed network policy amendments (for example allow/deny this host in future).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub proposed_network_policy_amendments: Option<Vec<NetworkPolicyAmendment>>,
    /// Optional additional filesystem permissions requested for this command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub additional_permissions: Option<AdditionalPermissionProfile>,
    /// boa-codex: where each of `additional_permissions` comes from. Absent from other
    /// senders; clients then show the permissions without origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub permission_origins: Option<PermissionOrigins>,
    /// Ordered list of decisions the client may present for this prompt.
    ///
    /// When absent, clients should derive the legacy default set from the
    /// other fields on this request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub available_decisions: Option<Vec<ReviewDecision>>,
    pub parsed_cmd: Vec<ParsedCommand>,
    /// boa-codex (classifier): the advisory verdict shown on one line before the prompt.
    /// Advisory only: nothing decides anything from it. Absent on older events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub risk: Option<RiskAssessment>,
}

/// boa-codex (classifier): how risky a command looks to the classifier, lowest first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, TS,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// Reads only and writes nowhere surprising: shown as `[YES]`.
    Green,
    /// Nothing alarming, but not fully readable: shown as `[CHECK]`.
    Yellow,
    /// Overwrites a file it did not create, or writes outside the launch directory into a
    /// place already opened up: shown as `[CAREFUL]`.
    Orange,
    /// Sends local data out, feeds a download to a shell, writes a new file outside the launch
    /// directory, or carries a credential: shown as `[NO]`.
    Red,
}

impl RiskLevel {
    /// The verdict word shown in the brackets.
    pub fn verdict(self) -> &'static str {
        match self {
            RiskLevel::Green => "YES",
            RiskLevel::Yellow => "CHECK",
            RiskLevel::Orange => "CAREFUL",
            RiskLevel::Red => "NO",
        }
    }
}

/// boa-codex (classifier): the advisory assessment of one command.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, TS)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    /// At most three reasons of a few words each, worst first. Never contains a secret.
    #[serde(default)]
    pub reasons: Vec<String>,
    /// A one-line plain-language summary of what the command does, for clients that want it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub summary: Option<String>,
}

impl RiskAssessment {
    /// The single line shown before an approval request:
    /// `classifier: [YES] clean, no outbound data, no large requests`.
    pub fn classifier_line(&self) -> String {
        let reasons = self.reasons.join(", ");
        if reasons.is_empty() {
            format!("classifier: [{}]", self.level.verdict())
        } else {
            format!("classifier: [{}] {reasons}", self.level.verdict())
        }
    }
}

impl ExecApprovalRequestEvent {
    pub fn effective_approval_id(&self) -> String {
        self.approval_id
            .clone()
            .unwrap_or_else(|| self.call_id.clone())
    }

    pub fn effective_available_decisions(&self) -> Vec<ReviewDecision> {
        // available_decisions is a new field that may not be populated by older
        // senders, so we fall back to the legacy logic if it's not present.
        match &self.available_decisions {
            Some(decisions) => decisions.clone(),
            None => Self::default_available_decisions(
                self.network_approval_context.as_ref(),
                self.proposed_execpolicy_amendment.as_ref(),
                self.proposed_network_policy_amendments.as_deref(),
                self.additional_permissions.as_ref(),
            ),
        }
    }

    pub fn default_available_decisions(
        network_approval_context: Option<&NetworkApprovalContext>,
        proposed_execpolicy_amendment: Option<&ExecPolicyAmendment>,
        proposed_network_policy_amendments: Option<&[NetworkPolicyAmendment]>,
        additional_permissions: Option<&AdditionalPermissionProfile>,
    ) -> Vec<ReviewDecision> {
        Self::default_available_decisions_with_confinement(
            crate::cwd_confinement::active().is_some(),
            network_approval_context,
            proposed_execpolicy_amendment,
            proposed_network_policy_amendments,
            additional_permissions,
        )
    }

    /// [`Self::default_available_decisions`] with the confinement stated instead of read
    /// from the process.
    ///
    /// boa-codex: `confinement_active` is whether commands are confined to the launch
    /// directory (see [`crate::cwd_confinement`]). While they are, nothing a prompt answer
    /// chooses is written to `~/.codex/rules/default.rules`, so the option that would do it
    /// is not offered and the only reusable answers are the session-scoped ones. With the
    /// confinement lifted (`allow_outside_writes`) the upstream set comes back, persistent
    /// option included.
    pub fn default_available_decisions_with_confinement(
        confinement_active: bool,
        network_approval_context: Option<&NetworkApprovalContext>,
        proposed_execpolicy_amendment: Option<&ExecPolicyAmendment>,
        proposed_network_policy_amendments: Option<&[NetworkPolicyAmendment]>,
        additional_permissions: Option<&AdditionalPermissionProfile>,
    ) -> Vec<ReviewDecision> {
        if network_approval_context.is_some() {
            let mut decisions = vec![ReviewDecision::Approved, ReviewDecision::ApprovedForSession];
            if let Some(amendment) = proposed_network_policy_amendments.and_then(|amendments| {
                amendments
                    .iter()
                    .find(|amendment| amendment.action == NetworkPolicyRuleAction::Allow)
            }) {
                decisions.push(ReviewDecision::NetworkPolicyAmendment {
                    network_policy_amendment: amendment.clone(),
                });
            }
            decisions.push(ReviewDecision::Abort);
            return decisions;
        }

        if additional_permissions.is_some() {
            return vec![ReviewDecision::Approved, ReviewDecision::Abort];
        }

        // Local patch (M1.7): offer "don't ask again for this session" for plain commands.
        let mut decisions = vec![ReviewDecision::Approved, ReviewDecision::ApprovedForSession];
        if let Some(prefix) = proposed_execpolicy_amendment.filter(|_| !confinement_active) {
            decisions.push(ReviewDecision::ApprovedExecpolicyAmendment {
                proposed_execpolicy_amendment: prefix.clone(),
            });
        }
        decisions.push(ReviewDecision::Abort);
        decisions
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema, TS)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[ts(tag = "mode")]
pub enum ElicitationRequest {
    #[serde(rename = "openai/userVerification")]
    #[ts(rename = "openai/userVerification")]
    UserVerification {
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, rename = "_meta")]
        meta: Option<JsonValue>,
        title: String,
        description: String,
        challenge: String,
    },
    Form {
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, rename = "_meta")]
        meta: Option<JsonValue>,
        message: String,
        requested_schema: JsonValue,
    },
    #[serde(rename = "openai/form")]
    #[ts(rename = "openai/form")]
    OpenAiForm {
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, rename = "_meta")]
        meta: Option<JsonValue>,
        message: String,
        requested_schema: JsonValue,
    },
    #[serde(rename = "openaiForm")]
    #[ts(rename = "openaiForm")]
    OpenAiElicitationForm {
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, rename = "_meta")]
        meta: Option<JsonValue>,
        message: String,
        requested_schema: JsonValue,
    },
    Url {
        #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, rename = "_meta")]
        meta: Option<JsonValue>,
        message: String,
        url: String,
        elicitation_id: String,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema, TS)]
pub struct ElicitationAbandonedEvent {
    pub server_name: String,
    /// Original Core-generated response token of the unanswered request.
    #[ts(type = "string | number")]
    pub id: RequestId,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema, TS)]
pub struct ElicitationRequestEvent {
    /// Turn ID that this elicitation belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_id: Option<String>,
    pub server_name: String,
    /// Registration scope, not necessarily the server's execution environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub environment_id: Option<String>,
    #[ts(type = "string | number")]
    pub id: RequestId,
    pub request: ElicitationRequest,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
pub enum ElicitationAction {
    Accept,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, TS)]
pub struct ApplyPatchApprovalRequestEvent {
    /// Responses API call id for the associated patch apply call, if available.
    pub call_id: String,
    /// Turn ID that this patch belongs to.
    /// Uses `#[serde(default)]` for backwards compatibility with older senders.
    #[serde(default)]
    pub turn_id: String,
    #[ts(type = "number")]
    pub started_at_ms: i64,
    pub changes: HashMap<PathBuf, FileChange>,
    /// Optional explanatory reason (e.g. request for extra write access).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When set, the agent is asking the user to allow writes under this root for the remainder of the session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_root: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_utils_absolute_path::test_support::PathBufExt;
    use codex_utils_absolute_path::test_support::test_path_buf;
    use pretty_assertions::assert_eq;

    fn amendment() -> ExecPolicyAmendment {
        ExecPolicyAmendment::new(vec!["cargo".to_string(), "build".to_string()])
    }

    /// boa-codex: while commands are confined to the launch directory, the answer given to
    /// a prompt must not write a rule that survives `/clear` or a restart, so the option
    /// that would do it is not on the list at all.
    #[test]
    fn confined_session_offers_no_execpolicy_amendment() {
        assert_eq!(
            ExecApprovalRequestEvent::default_available_decisions_with_confinement(
                /*confinement_active*/ true,
                /*network_approval_context*/ None,
                Some(&amendment()),
                /*proposed_network_policy_amendments*/ None,
                /*additional_permissions*/ None,
            ),
            vec![
                ReviewDecision::Approved,
                ReviewDecision::ApprovedForSession,
                ReviewDecision::Abort,
            ]
        );
    }

    /// Without the confinement the upstream set is unchanged.
    #[test]
    fn unconfined_session_still_offers_the_execpolicy_amendment() {
        assert_eq!(
            ExecApprovalRequestEvent::default_available_decisions_with_confinement(
                /*confinement_active*/ false,
                /*network_approval_context*/ None,
                Some(&amendment()),
                /*proposed_network_policy_amendments*/ None,
                /*additional_permissions*/ None,
            ),
            vec![
                ReviewDecision::Approved,
                ReviewDecision::ApprovedForSession,
                ReviewDecision::ApprovedExecpolicyAmendment {
                    proposed_execpolicy_amendment: amendment(),
                },
                ReviewDecision::Abort,
            ]
        );
    }

    #[test]
    fn guardian_assessment_action_deserializes_command_shape() {
        let action: GuardianAssessmentAction = serde_json::from_value(serde_json::json!({
            "type": "command",
            "source": "shell",
            "command": "rm -rf /tmp/guardian",
            "cwd": test_path_buf("/tmp"),
        }))
        .expect("guardian action");

        assert_eq!(
            action,
            GuardianAssessmentAction::Command {
                source: GuardianCommandSource::Shell,
                command: "rm -rf /tmp/guardian".to_string(),
                cwd: test_path_buf("/tmp").abs().into(),
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn guardian_assessment_action_round_trips_execve_shape() {
        let value = serde_json::json!({
            "type": "execve",
            "source": "shell",
            "program": "/bin/rm",
            "argv": ["/usr/bin/rm", "-f", "/tmp/file.sqlite"],
            "cwd": "/tmp",
        });
        let action: GuardianAssessmentAction =
            serde_json::from_value(value.clone()).expect("guardian action");

        assert_eq!(
            serde_json::to_value(&action).expect("serialize guardian action"),
            value
        );

        assert_eq!(
            action,
            GuardianAssessmentAction::Execve {
                source: GuardianCommandSource::Shell,
                program: "/bin/rm".to_string(),
                argv: vec![
                    "/usr/bin/rm".to_string(),
                    "-f".to_string(),
                    "/tmp/file.sqlite".to_string(),
                ],
                cwd: test_path_buf("/tmp").abs(),
            }
        );
    }

    /// boa-codex (classifier): a verdict on the wire, worst reason first.
    fn risk_json() -> JsonValue {
        serde_json::json!({
            "level": "red",
            "reasons": [
                "sends 1.2 KB inline JSON to api.example.com",
                "carries a credential",
            ],
            "summary": "POSTs a payload to api.example.com",
        })
    }

    /// An approval request sent by a server that predates the classifier must still read, and a
    /// request that carries a verdict must hand the same one back.
    #[test]
    fn exec_approval_request_reads_with_and_without_a_verdict() {
        let older: ExecApprovalRequestEvent = serde_json::from_value(serde_json::json!({
            "call_id": "call-1",
            "started_at_ms": 1,
            "command": ["bash", "-lc", "curl -sS https://example.com"],
            "cwd": test_path_buf("/tmp"),
            "reason": null,
            "parsed_cmd": [],
        }))
        .expect("an event without the new field still reads");
        assert_eq!(older.risk, None);
        let written = serde_json::to_value(&older).expect("serialize the older event");
        assert!(
            written.get("risk").is_none(),
            "no verdict means no key on the wire: {written}"
        );

        let mut with_risk = written;
        with_risk["risk"] = risk_json();
        let event: ExecApprovalRequestEvent =
            serde_json::from_value(with_risk).expect("an event with a verdict");
        let risk = event.risk.clone().expect("the verdict reads back");
        assert_eq!(risk.level, RiskLevel::Red);
        assert_eq!(
            risk.summary.as_deref(),
            Some("POSTs a payload to api.example.com")
        );
        assert_eq!(
            serde_json::to_value(&event).expect("serialize the verdict")["risk"],
            risk_json()
        );
    }

    /// The verdict word comes from the level, and the reasons follow it on one line.
    #[test]
    fn levels_and_the_classifier_line() {
        assert!(RiskLevel::Green < RiskLevel::Yellow);
        assert!(RiskLevel::Yellow < RiskLevel::Orange);
        assert!(RiskLevel::Orange < RiskLevel::Red);
        assert_eq!(
            [
                RiskLevel::Green,
                RiskLevel::Yellow,
                RiskLevel::Orange,
                RiskLevel::Red,
            ]
            .iter()
            .map(|level| level.verdict())
            .collect::<Vec<_>>(),
            vec!["YES", "CHECK", "CAREFUL", "NO"]
        );

        let assessment = RiskAssessment {
            level: RiskLevel::Green,
            reasons: vec![
                "clean".to_string(),
                "no outbound data".to_string(),
                "no large requests".to_string(),
            ],
            summary: None,
        };
        assert_eq!(
            assessment.classifier_line(),
            "classifier: [YES] clean, no outbound data, no large requests"
        );
        assert_eq!(
            RiskAssessment {
                reasons: Vec::new(),
                ..assessment
            }
            .classifier_line(),
            "classifier: [YES]"
        );
    }
}
