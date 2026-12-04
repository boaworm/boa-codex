//! Local patch: OpenAI account features removed.
//!
//! This build has no ChatGPT / OpenAI account: no sign-in (browser, device code, API
//! key, access token), no logout, no account sessions or workspace routing, no plan
//! rate limits, credits or usage, no workspace messages, no OpenAI gateway login and no
//! Amazon Bedrock / Google Cloud setup. Account reads answer "no account, no OpenAI auth
//! required"; every other account RPC answers "not available in this build".
//! Kept: enterprise OAuth for MCP servers (`enterprise_login`), which talks only to the
//! identity provider configured for that MCP server.

use super::*;
use crate::model_catalog::ModelCatalog;
use codex_app_server_protocol::GetAccountRateLimitsParams;
use codex_app_server_protocol::AccountSessionsListParams;
use codex_app_server_protocol::AccountSessionsResponse;
use codex_app_server_protocol::AccountSessionsSwitchParams;
use codex_app_server_protocol::AccountSessionsSwitchResponse;
use codex_app_server_protocol::BedrockDiscoverParams;
use codex_app_server_protocol::BedrockSetupParams;
use codex_app_server_protocol::GatewayOAuthCancelResponse;
use codex_app_server_protocol::GatewayOAuthLoginResponse;
use codex_app_server_protocol::GatewayOAuthReadResponse;
use codex_app_server_protocol::GcpSetupParams;
use codex_app_server_protocol::GetAccountSecuritySetupResponse;

mod enterprise_login;
pub(crate) use enterprise_login::EnterpriseLoginCompletion;
pub(crate) use enterprise_login::EnterpriseLoginTarget;

fn removed(feature: &str) -> JSONRPCErrorError {
    invalid_request(format!("{feature} is not available in this build (OpenAI account features were removed)"))
}

pub(crate) struct AccountRequestProcessor {
    pub(super) enterprise_login: Arc<enterprise_login::EnterpriseLoginState>,
}

#[allow(clippy::unused_async)]
impl AccountRequestProcessor {
    pub(crate) fn new(
        auth_manager: Arc<AuthManager>,
        thread_manager: Arc<ThreadManager>,
        _outgoing: Arc<OutgoingMessageSender>,
        _config: Arc<Config>,
        config_manager: ConfigManager,
        _model_catalog: Arc<ModelCatalog>,
    ) -> Arc<Self> {
        Arc::new(Self {
            enterprise_login: Arc::new(enterprise_login::EnterpriseLoginState::new(
                auth_manager,
                thread_manager,
                config_manager,
            )),
        })
    }

    pub(crate) async fn login_account(
        &self,
        _request_id: ConnectionRequestId,
        _params: LoginAccountParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("account login"))
    }

    pub(crate) async fn logout_account(
        &self,
        _request_id: ConnectionRequestId,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("account logout"))
    }

    pub(crate) async fn cancel_login_account(
        &self,
        _params: CancelLoginAccountParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("account login"))
    }

    pub(crate) async fn get_account(
        &self,
        _params: GetAccountParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Ok(Some(
            GetAccountResponse {
                account: None,
                user_id: None,
                requires_openai_auth: false,
                workspace_routing: None,
            }
            .into(),
        ))
    }

    pub(crate) async fn get_auth_status(
        &self,
        _params: GetAuthStatusParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Ok(Some(
            GetAuthStatusResponse {
                auth_method: None,
                auth_token: None,
                requires_openai_auth: Some(false),
            }
            .into(),
        ))
    }

    pub(crate) async fn get_account_security_setup(&self) -> GetAccountSecuritySetupResponse {
        GetAccountSecuritySetupResponse { notice: None }
    }

    pub(crate) async fn get_account_rate_limits(
        &self,
        _params: Option<GetAccountRateLimitsParams>,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("account rate limits"))
    }

    pub(crate) async fn consume_account_rate_limit_reset_credit(
        &self,
        _params: ConsumeAccountRateLimitResetCreditParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("rate limit credits"))
    }

    pub(crate) async fn get_account_token_usage(
        &self,
        _params: Option<GetAccountTokenUsageParams>,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("account token usage"))
    }

    pub(crate) async fn get_workspace_messages(
        &self,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("workspace messages"))
    }

    pub(crate) async fn send_add_credits_nudge_email(
        &self,
        _params: SendAddCreditsNudgeEmailParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("credits"))
    }

    pub(crate) async fn bedrock_discover(
        &self,
        _params: BedrockDiscoverParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("Amazon Bedrock setup"))
    }

    pub(crate) async fn bedrock_setup(
        &self,
        _params: BedrockSetupParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("Amazon Bedrock setup"))
    }

    pub(crate) async fn bedrock_check_gov_cloud_requirements(
        &self,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Err(removed("Amazon Bedrock setup"))
    }

    pub(crate) async fn gateway_oauth_read(
        &self,
        _params: codex_app_server_protocol::GatewayOAuthReadParams,
    ) -> Result<GatewayOAuthReadResponse, JSONRPCErrorError> {
        Err(removed("gateway login"))
    }

    pub(crate) async fn gateway_oauth_login(
        &self,
        _params: codex_app_server_protocol::GatewayOAuthLoginParams,
        _owner: ConnectionId,
        _connection_gate: &crate::connection_rpc_gate::ConnectionRpcGate,
    ) -> Result<GatewayOAuthLoginResponse, JSONRPCErrorError> {
        Err(removed("gateway login"))
    }

    pub(crate) async fn gateway_oauth_cancel(
        &self,
        _owner: ConnectionId,
    ) -> Result<GatewayOAuthCancelResponse, JSONRPCErrorError> {
        Err(removed("gateway login"))
    }

    pub(crate) async fn list_account_sessions(
        &self,
        _params: AccountSessionsListParams,
    ) -> Result<AccountSessionsResponse, JSONRPCErrorError> {
        Err(removed("account sessions"))
    }

    pub(crate) async fn switch_account_session(
        &self,
        _params: AccountSessionsSwitchParams,
        _threads: &crate::request_processors::ThreadRequestProcessor,
        _admission: &crate::turn_admission::TurnAdmission,
    ) -> Result<AccountSessionsSwitchResponse, JSONRPCErrorError> {
        Err(removed("account sessions"))
    }

    pub(crate) async fn cancel_active_login(&self) {}

    pub(crate) fn clear_external_auth(&self) {}

    pub(crate) fn notify_workspace_routing_to_connection(&self, _connection_id: ConnectionId) {}

    pub(crate) fn gateway_connection_closed(&self, _owner: ConnectionId) {}
}

pub(crate) async fn handle_gcp_setup(
    _processor: &AccountRequestProcessor,
    _params: GcpSetupParams,
) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
    Err(removed("Google Cloud setup"))
}
