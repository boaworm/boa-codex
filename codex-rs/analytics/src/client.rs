//! Local patch: analytics upload removed. The client keeps its public API so callers
//! compile, but every method is a no-op and nothing is queued, reduced or sent.

use crate::events::AppServerRpcTransport;
use crate::events::GuardianReviewAnalyticsResult;
use crate::events::GuardianReviewTrackContext;
use crate::facts::AnalyticsJsonRpcError;
use crate::facts::AppInvocation;
use crate::facts::ArtifactOperation;
use crate::facts::CodexGoalEvent;
use crate::facts::ElicitationType;
use crate::facts::ExternalAgentConfigImportCompletedInput;
use crate::facts::ExternalAgentConfigImportFailureInput;
use crate::facts::HookRunFact;
use crate::facts::ImagePreparationFact;
use crate::facts::McpToolCallElicitation;
use crate::facts::PluginInstallRequested;
use crate::facts::PluginInstallSource;
use crate::facts::PluginMeasurementsInput;
use crate::facts::SkillInvocation;
use crate::facts::SubAgentThreadStartedInput;
use crate::facts::TrackEventsContext;
use crate::facts::TurnCodexErrorFact;
use crate::facts::TurnProfileFact;
use crate::facts::TurnResolvedConfigFact;
use crate::facts::TurnTokenUsageFact;
use crate::guardian_v2::GuardianV2Event;
use crate::product_attribution::ThreadProductUpdate;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::ClientResponsePayload;
use codex_app_server_protocol::InitializeParams;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ServerNotification;
use codex_app_server_protocol::ServerRequest;
use codex_app_server_protocol::ServerResponse;
use codex_features::RuntimeAuthMode;
use codex_login::AuthManager;
use codex_model_provider::ChatgptBaseUrl;
use codex_plugin::PluginTelemetryMetadata;
use codex_protocol::ThreadId;
use codex_protocol::items::CollabAgentToolCallItem;
use codex_protocol::protocol::Event;
use codex_protocol::request_permissions::RequestPermissionsResponse;
use codex_runtime_agent_instance::RuntimeAuthSlot;
use http::HeaderMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct AnalyticsEventsClient {}

#[allow(unused_variables, clippy::unused_async)]
impl AnalyticsEventsClient {
    pub fn update_thread_product_sku(&self, thread_id: ThreadId, update: ThreadProductUpdate) {}

    pub fn new(
        auth_manager: Arc<AuthManager>,
        base_url: impl Into<ChatgptBaseUrl>,
        analytics_enabled: Option<bool>,
    ) -> Self {
        Self {}
    }

    pub fn new_with_runtime(
        auth_manager: Arc<AuthManager>,
        base_url: impl Into<ChatgptBaseUrl>,
        analytics_enabled: Option<bool>,
        runtime_auth: Option<(RuntimeAuthSlot, RuntimeAuthMode)>,
        api_key_headers: HeaderMap,
    ) -> Self {
        Self {}
    }

    pub fn for_auth_context(
        &self,
        auth_manager: Arc<AuthManager>,
        base_url: String,
        runtime_auth: Option<(RuntimeAuthSlot, RuntimeAuthMode)>,
        api_key_headers: HeaderMap,
    ) -> Self {
        Self {}
    }

    pub fn disabled() -> Self {
        Self {}
    }

    pub async fn flush(&self) {}

    pub fn is_enabled(&self) -> bool {
        false
    }

    pub fn track_plugin_measurements(&self, input: PluginMeasurementsInput) {}

    pub fn track_skill_invocations(
        &self,
        tracking: TrackEventsContext,
        invocations: Vec<SkillInvocation>,
    ) {}

    pub fn track_artifact_operation(
        &self,
        tracking: TrackEventsContext,
        operation: ArtifactOperation,
    ) {}

    pub fn track_initialize(
        &self,
        connection_id: u64,
        params: InitializeParams,
        product_client_id: String,
        rpc_transport: AppServerRpcTransport,
    ) {}

    pub fn track_subagent_thread_started(&self, input: SubAgentThreadStartedInput) {}

    pub fn track_guardian_session_event(&self, thread_id: ThreadId, event: &Event) {}

    pub fn track_collab_tool_call(
        &self,
        turn_id: String,
        item: CollabAgentToolCallItem,
        started_at_ms: i64,
        completed_at_ms: i64,
    ) {}

    pub fn track_code_mode_tool_call(&self, input: crate::facts::CodeModeToolCallFact) {}

    pub fn track_control_tool_call(&self, input: crate::facts::ControlToolCallFact) {}

    pub fn track_guardian_review(
        &self,
        tracking: &GuardianReviewTrackContext,
        result: GuardianReviewAnalyticsResult,
        completed_at_ms: u64,
        elapsed: Duration,
    ) {}

    pub fn track_app_mentioned(&self, tracking: TrackEventsContext, mentions: Vec<AppInvocation>) {}

    pub fn track_request(
        &self,
        connection_id: u64,
        request_id: RequestId,
        request: &ClientRequest,
    ) {}

    pub fn track_app_used(
        &self,
        tracking: TrackEventsContext,
        app: AppInvocation,
        elicitation_type: Option<ElicitationType>,
    ) {}

    pub fn track_mcp_tool_call_elicitation(&self, input: McpToolCallElicitation) {}

    pub fn track_hook_run(&self, tracking: TrackEventsContext, hook: HookRunFact) {}

    pub fn track_plugin_used(&self, tracking: TrackEventsContext, plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_install_requested(
        &self,
        tracking: TrackEventsContext,
        request: PluginInstallRequested,
    ) {}

    pub fn track_compaction(&self, event: crate::facts::CodexCompactionEvent) {}

    pub fn track_realtime_session_updated(&self, thread_id: String, realtime_session_id: String) {}

    pub fn track_guardian_v2_event(&self, event: GuardianV2Event) {}

    pub fn track_goal_event(&self, event: CodexGoalEvent) {}

    pub fn track_thread_hint_status(&self, event: crate::thread_hint::ThreadHintStatusEvent) {}

    pub fn track_image_preparation(&self, fact: ImagePreparationFact) {}

    pub fn track_turn_resolved_config(&self, fact: TurnResolvedConfigFact) {}

    pub fn track_turn_token_usage(&self, fact: TurnTokenUsageFact) {}

    pub fn track_turn_profile(&self, fact: TurnProfileFact) {}

    pub fn track_turn_codex_error(&self, fact: TurnCodexErrorFact) {}

    pub fn track_accepted_user_input(&self, turn_id: &str, used_dictation: Option<bool>) {}

    pub fn track_plugin_installed(&self, plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_install_failed(
        &self,
        plugin: PluginTelemetryMetadata,
        source: PluginInstallSource,
        error_type: String,
        sub_error_type: Option<String>,
    ) {}

    pub fn track_external_agent_config_import_completed(
        &self,
        input: ExternalAgentConfigImportCompletedInput,
    ) {}

    pub fn track_external_agent_config_import_failure(
        &self,
        input: ExternalAgentConfigImportFailureInput,
    ) {}

    pub fn track_plugin_uninstalled(&self, plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_enabled(&self, plugin: PluginTelemetryMetadata) {}

    pub fn track_plugin_disabled(&self, plugin: PluginTelemetryMetadata) {}

    pub fn track_response(
        &self,
        connection_id: u64,
        request_id: RequestId,
        response: &ClientResponsePayload,
    ) {}

    pub fn track_response_with_thread_originator(
        &self,
        connection_id: u64,
        request_id: RequestId,
        response: &ClientResponsePayload,
        thread_originator: String,
    ) {}

    pub fn track_error_response(
        &self,
        connection_id: u64,
        request_id: RequestId,
        error: JSONRPCErrorError,
        error_type: Option<AnalyticsJsonRpcError>,
    ) {}

    pub fn track_server_request(&self, connection_id: u64, request: ServerRequest) {}

    pub fn track_server_response(&self, completed_at_ms: u64, response: ServerResponse) {}

    pub fn track_effective_permissions_approval_response(
        &self,
        completed_at_ms: u64,
        request_id: RequestId,
        response: RequestPermissionsResponse,
    ) {}

    pub fn track_server_request_aborted(&self, completed_at_ms: u64, request_id: RequestId) {}

    pub fn track_notification(&self, notification: &ServerNotification) {}

}
