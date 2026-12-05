use super::*;
use crate::McpPluginAttribution;
use crate::McpServerKey;
use crate::McpServerPermissions;
use crate::McpServerRegistration;
use crate::connection_manager::tests::create_ready_async_managed_client;
use crate::mcp::auth::McpAuthStatusEntry;
use crate::rmcp_client::StartupOutcomeError;
use crate::server::McpCredentialPolicy;
use codex_config::Constrained;
use codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID;
use codex_config::types::AppToolApproval;
use codex_config::types::AuthKeyringBackendKind;
use codex_protocol::models::ManagedFileSystemPermissions;
use codex_protocol::models::PermissionProfile;
use codex_protocol::permissions::NetworkSandboxPolicy;
use codex_protocol::protocol::AskForApproval;
use codex_protocol::protocol::GranularApprovalConfig;
use codex_rmcp_client::McpAuthState;
use futures::FutureExt;
use pretty_assertions::assert_eq;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[tokio::test]
async fn status_snapshot_only_downgrades_oauth_and_ema_authentication_failures() {
    let auth_failure = StartupOutcomeError::Failed {
        error: "OAuth refresh token was rejected".to_string(),
        is_authentication_required: true,
        is_ema_authentication_required: false,
        shutdown: None,
    };
    let mut manager = McpConnectionSet::empty(/*prefix_mcp_tool_names*/ true);
    let mut auth_status_entries = HashMap::new();
    for (name, auth_state, startup_error) in [
        (
            "oauth-failed",
            McpAuthState::OAuth,
            Some(auth_failure.clone()),
        ),
        ("oauth-ready", McpAuthState::OAuth, None),
        (
            "oauth-provider-error",
            McpAuthState::OAuth,
            Some(StartupOutcomeError::Failed {
                error: "provider temporarily unavailable".to_string(),
                is_authentication_required: false,
                is_ema_authentication_required: false,
                shutdown: None,
            }),
        ),
        (
            "ema-failed",
            McpAuthState::BearerToken,
            Some(auth_failure.clone()),
        ),
        ("ema-ready", McpAuthState::BearerToken, None),
        (
            "ema-provider-error",
            McpAuthState::BearerToken,
            Some(anyhow::anyhow!("provider temporarily unavailable").into()),
        ),
        ("bearer", McpAuthState::BearerToken, Some(auth_failure)),
    ] {
        let mut client = create_ready_async_managed_client(Vec::new()).await;
        if let Some(error) = startup_error {
            client.client = futures::future::ready(Err(error)).boxed().shared();
        }
        manager.insert_test_client(name, client);
        auth_status_entries.insert(
            McpServerKey::unscoped(name),
            McpAuthStatusEntry {
                config: name.starts_with("ema-").then(|| {
                    serde_json::from_value(serde_json::json!({
                        "url": "https://example.com/mcp", "auth": "ema_auth",
                    }))
                    .expect("EMA config")
                }),
                auth_state,
            },
        );
    }

    let server_keys = auth_status_entries.keys().cloned().collect();
    let snapshot = collect_mcp_server_status_snapshot_from_manager(
        &manager,
        auth_status_entries,
        server_keys,
        McpSnapshotDetail::ToolsAndAuthOnly,
    )
    .await;

    assert_eq!(
        snapshot.auth_statuses,
        HashMap::from(
            [
                ("oauth-failed", McpAuthStatus::NotLoggedIn),
                ("oauth-ready", McpAuthStatus::OAuth),
                ("oauth-provider-error", McpAuthStatus::OAuth),
                ("ema-failed", McpAuthStatus::NotLoggedIn),
                ("ema-ready", McpAuthStatus::BearerToken),
                ("ema-provider-error", McpAuthStatus::BearerToken),
                ("bearer", McpAuthStatus::BearerToken),
            ]
            .map(|(name, status)| (McpServerKey::unscoped(name), status)),
        ),
    );
}

pub(crate) fn test_mcp_config(codex_home: PathBuf) -> McpConfig {
    McpConfig {
        client: super::McpClientConfig {
            chatgpt_base_url: "https://chatgpt.com".to_string(),
            requires_read_only_mcp_tools: false,
            protocol_mode: McpProtocolMode::Legacy,
            discover_local_stdio: false,
            mcp_tool_list_changed: true,
            client_elicitation_capability: ElicitationCapability::default(),
        },
        apps_mcp_product_sku: None,
        codex_home,
        mcp_enterprise_managed_auth: None,
        ema_state: Default::default(),
        mcp_ema_cancellation: codex_config::McpEmaCancellation::default(),
        xaa_enabled: false,
        mcp_oauth_credentials_store_mode: OAuthCredentialsStoreMode::default(),
        oauth_refresh_mode: McpOAuthRefreshMode::Legacy,
        auth_keyring_backend_kind: AuthKeyringBackendKind::default(),
        mcp_oauth_callback_port: None,
        mcp_oauth_callback_url: None,
        optional_mcp_startup_grace: DEFAULT_OPTIONAL_MCP_STARTUP_GRACE,
        skill_mcp_dependency_install_enabled: true,
        approval_policy: Constrained::allow_any(AskForApproval::OnRequest),
        permission_profile: PermissionProfile::default(),
        host_cwd: AbsolutePathBuf::current_dir().expect("test working directory"),
        config_layer_stack: codex_config::ConfigLayerStack::default(),
        plugins: Default::default(),
        approvals_reviewer: codex_config::types::ApprovalsReviewer::default(),
        environment_cwds: HashMap::new(),
        environment_use_mxc: HashMap::new(),
        server_permissions: HashMap::new(),
        codex_self_exe: None,
        codex_linux_sandbox_exe: None,
        use_legacy_landlock: false,
        apps_enabled: false,
        apps_early_resource_discovery: false,
        prefix_mcp_tool_names: true,
        non_prefixed_mcp_tool_servers: Vec::new(),
        host_owned_apps_protocol_mode: McpProtocolMode::Legacy,
        mcp_server_catalog: ResolvedMcpCatalog::default(),
        connector_snapshot: codex_connectors::ConnectorSnapshot::default(),
        executor_discovery_v2: None,
    }
}

pub(crate) fn test_elicitation_config(
    server_name: &str,
    approval_policy: AskForApproval,
    permission_profile: PermissionProfile,
) -> Arc<McpConfig> {
    let mut config = test_mcp_config(PathBuf::new());
    config.approval_policy = Constrained::allow_any(approval_policy);
    config.permission_profile = permission_profile;
    config.server_permissions.insert(
        McpServerKey::unscoped(server_name),
        McpServerPermissions::Thread,
    );
    Arc::new(config)
}

#[test]
fn ema_catalog_allows_only_configured_servers_without_widening_policy() {
    let server: McpServerConfig = serde_json::from_value(serde_json::json!({
        "url": "https://resource.example/mcp", "auth": "ema_auth",
        "oauth": { "client_id": "resource-client", "authorization_server_issuer": "https://as.example" }
    })).unwrap();
    let plugin = McpPluginAttribution::agent_plugin("plugin@test".into(), "Plugin".into());
    let mut catalog = ResolvedMcpCatalog::builder();
    catalog.register(McpServerRegistration::from_config(
        "configured".into(),
        server.clone(),
    ));
    catalog.register(McpServerRegistration::from_plugin(
        "installed".into(),
        plugin.clone(),
        /*plugin_order*/ 0,
        server.clone(),
    ));
    catalog.register(McpServerRegistration::from_selected_plugin(
        "selected".into(),
        plugin,
        /*selection_order*/ 0,
        codex_config::DEFAULT_MCP_SERVER_ENVIRONMENT_ID,
        server,
    ));
    let mut config = test_mcp_config(PathBuf::new());
    let idp = codex_config::McpServerIdpOAuthConfig {
        issuer: "https://idp.example".into(),
        client_secret: None,
        token_endpoint_auth_method: None,
        client_id: "enterprise-client".into(),
    };
    let deny_all = codex_protocol::mcp_policy::EnvironmentMcpPolicy {
        servers: Some(Default::default()),
        plugins: None,
    };
    for (xaa_enabled, denied) in [(true, false), (true, true), (false, false)] {
        let mut catalog = catalog.clone();
        if xaa_enabled {
            catalog.enable_ema(idp.clone());
        }
        config.mcp_server_catalog = catalog.build_with_environment_authority(|_| {
            if denied {
                crate::McpEnvironmentAuthority::Restricted(&deny_all)
            } else {
                crate::McpEnvironmentAuthority::Unrestricted
            }
        });
        let servers = effective_mcp_servers(&config, /*auth*/ None);
        for name in ["configured", "installed", "selected"] {
            let eligible = name == "configured" && xaa_enabled;
            let key = if name == "configured" {
                McpServerKey::unscoped(name)
            } else {
                McpServerKey::in_environment(DEFAULT_MCP_SERVER_ENVIRONMENT_ID, name)
            };
            assert_eq!(servers[&key].enabled(), eligible && !denied, "{name}");
            assert_eq!(servers[&key].config().oauth_idp(), eligible.then_some(&idp));
            assert_eq!(servers[&key].config().auth, McpServerAuth::EmaAuth);
        }
    }
}

#[test]
fn qualified_mcp_tool_name_prefix_sanitizes_server_names_without_lowercasing() {
    assert_eq!(
        qualified_mcp_tool_name_prefix("Some-Server"),
        "mcp__Some_Server__".to_string()
    );
}

#[test]
fn mcp_prompt_auto_approval_honors_unrestricted_managed_profiles() {
    assert!(mcp_permission_prompt_is_auto_approved(
        AskForApproval::Never,
        &PermissionProfile::Managed {
            file_system: ManagedFileSystemPermissions::Unrestricted,
            network: NetworkSandboxPolicy::Enabled,
        },
        McpPermissionPromptAutoApproveContext::default(),
    ));
    assert!(mcp_permission_prompt_is_auto_approved(
        AskForApproval::Never,
        &PermissionProfile::Managed {
            file_system: ManagedFileSystemPermissions::Unrestricted,
            network: NetworkSandboxPolicy::Restricted,
        },
        McpPermissionPromptAutoApproveContext::default(),
    ));
    assert!(!mcp_permission_prompt_is_auto_approved(
        AskForApproval::Never,
        &PermissionProfile::read_only(),
        McpPermissionPromptAutoApproveContext::default(),
    ));
    assert!(!mcp_permission_prompt_is_auto_approved(
        AskForApproval::OnRequest,
        &PermissionProfile::Managed {
            file_system: ManagedFileSystemPermissions::Unrestricted,
            network: NetworkSandboxPolicy::Enabled,
        },
        McpPermissionPromptAutoApproveContext::default(),
    ));
}

#[test]
fn mcp_prompt_auto_approval_honors_approved_tools_in_all_permission_modes() {
    for approval_policy in [
        AskForApproval::UnlessTrusted,
        AskForApproval::OnRequest,
        AskForApproval::Granular(GranularApprovalConfig {
            sandbox_approval: true,
            rules: true,
            skill_approval: true,
            request_permissions: true,
            mcp_elicitations: true,
        }),
        AskForApproval::Never,
    ] {
        assert!(mcp_permission_prompt_is_auto_approved(
            approval_policy,
            &PermissionProfile::read_only(),
            McpPermissionPromptAutoApproveContext {
                tool_approval_mode: Some(AppToolApproval::Approve),
            },
        ));
    }

    assert!(!mcp_permission_prompt_is_auto_approved(
        AskForApproval::OnRequest,
        &PermissionProfile::read_only(),
        McpPermissionPromptAutoApproveContext {
            tool_approval_mode: Some(AppToolApproval::Auto),
        },
    ));
}

#[test]
fn effective_mcp_servers_preserve_executor_credential_policy() {
    let mut config = test_mcp_config(PathBuf::new());
    let server: McpServerConfig = serde_json::from_value(serde_json::json!({
        "url": "https://executor.example/mcp",
        "environment_id": "remote",
        "bearer_token_env_var": "MCP_EXECUTOR_CREDENTIAL_CANARY",
    }))
    .expect("valid MCP server config");
    let mut catalog = ResolvedMcpCatalog::builder();
    catalog.register(McpServerRegistration::from_executor_config(
        "executor".to_string(),
        server.clone(),
    ));
    catalog.register(McpServerRegistration::from_config(
        "host".to_string(),
        server,
    ));
    config.mcp_server_catalog = catalog.build();
    let effective = effective_mcp_servers(&config, /*auth*/ None);

    assert_eq!(
        effective[&McpServerKey::in_environment("remote", "executor")].credential_policy(),
        McpCredentialPolicy::ExecutorOnly,
    );
    assert_eq!(
        effective[&McpServerKey::unscoped("host")].credential_policy(),
        McpCredentialPolicy::HostFallbackAllowed,
    );
}

