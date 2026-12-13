//! Tests cloud plugin cache reuse, auth recovery, tool calls, and plugin policy.

use super::*;
use crate::PluginProvider;
use crate::PluginProviderError;
use crate::PluginProviderFuture;
use crate::PluginProviders;
use crate::PluginsThreadState;
use crate::install_plugin_providers;
use crate::test_support::assert_test_codex_home;
use codex_core_plugins::ExecutorPluginProvider;
use codex_core_plugins::PluginCatalog;
use codex_core_plugins::PluginCatalogEntry;
use codex_core_plugins::PluginIdentity;
use codex_exec_server::EnvironmentManager;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::McpServerContributionContext;
use codex_extension_api::McpServerContributor;
use codex_features::Feature;
use codex_protocol::capabilities::CapabilityRootLocation;
use codex_protocol::capabilities::SelectedCapabilityRoot;
use codex_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Notify;

/// The host can suppress the first cloud refresh even when plugins are enabled.
#[tokio::test]
async fn cloud_source_policy_skips_startup_discovery() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .fallback_cwd(Some(home.path().to_path_buf()))
        .build()
        .await?;
    assert_test_codex_home(&config);
    config.features.enable(Feature::Plugins)?;
    config.features.disable(Feature::Apps)?;
    let provider = Arc::new(CloudProvider::default());
    let contributor = PluginContributor {
        providers: PluginProviders::new(Arc::new(ExecutorPluginProvider::new(Arc::new(
            EnvironmentManager::default_for_tests(),
        ))))
        .with_cloud_provider(provider.clone())
        .with_cloud_enabled(|config| config.features.enabled(Feature::Apps)),
    };
    let session_store = ExtensionData::new("session");
    let thread_store = ExtensionData::new("thread");
    contributor
        .on_thread_start(ThreadStartInput {
            config: &config,
            session_source: &codex_protocol::protocol::SessionSource::Exec,
            persistent_thread_state_available: false,
            environments: &[],
            mcp_resource_client: None,
            extension_metrics: None,
            session_store: &session_store,
            thread_store: &thread_store,
        })
        .await;
    contributor
        .refresh_cloud_catalog(CloudCatalogRefreshInput {
            session_store: &session_store,
            thread_store: &thread_store,
        })
        .await
        .expect("disabled discovery succeeds");
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn disabling_plugins_clears_cloud_catalog_and_skips_discovery() -> anyhow::Result<()> {
    let config_home = tempfile::tempdir()?;
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(config_home.path().to_path_buf())
        .fallback_cwd(Some(config_home.path().to_path_buf()))
        .build()
        .await?;
    assert_test_codex_home(&config);
    let provider = Arc::new(CloudProvider::default());
    let mut builder = ExtensionRegistryBuilder::new();
    let providers = PluginProviders::new(Arc::new(ExecutorPluginProvider::new(Arc::new(
        EnvironmentManager::default_for_tests(),
    ))))
    .with_cloud_provider(provider.clone());
    install_plugin_providers(&mut builder, providers);
    let registry = builder.build();
    let session = ExtensionData::new("session");
    let thread = ExtensionData::new("thread");
    let thread_init = codex_extension_api::ExtensionDataInit::default();
    for (turn_id, plugins_enabled, reply) in [
        ("off", false, Ok(cloud_catalog())),
        ("on", true, Ok(cloud_catalog())),
        ("plugins-off", false, Ok(cloud_catalog())),
        (
            "re-enabled-failed",
            true,
            Err("discovery unavailable".to_string()),
        ),
        ("failed-plugins-off", false, Ok(cloud_catalog())),
        ("re-enabled", true, Ok(cloud_catalog())),
    ] {
        let expected_catalog = if plugins_enabled {
            reply.clone().ok()
        } else {
            None
        };
        let previous_discoveries = provider.calls.load(Ordering::SeqCst);
        provider.set_reply(reply);
        let previous = config.clone();
        config
            .features
            .set_enabled(Feature::Plugins, plugins_enabled)?;
        for contributor in registry.config_contributors() {
            contributor.on_config_changed(&session, &thread, &previous, &config);
        }
        if !plugins_enabled && let Some(state) = thread.get::<PluginsThreadState>() {
            assert_eq!(state.cloud_catalog(), None);
        }
        for contributor in registry.turn_lifecycle_contributors() {
            contributor
                .refresh_catalog_for_step(StepCatalogRefreshInput {
                    turn_id,
                    session_store: &session,
                    thread_store: &thread,
                    turn_store: &ExtensionData::new(turn_id),
                })
                .await;
        }
        registry.mcp_server_contributors()[0]
            .contribute(codex_extension_api::McpServerContributionContext::for_step(
                &config,
                &thread_init,
                &thread,
                "test",
                &[],
                /*executor_capability_discovery*/ None,
                /*executor_capability_discovery_v2*/ None,
            ))
            .await;
        if let Some(state) = thread.get::<PluginsThreadState>() {
            assert_eq!(state.cloud_catalog(), expected_catalog, "turn {turn_id}");
        }
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            previous_discoveries + usize::from(plugins_enabled),
            "turn {turn_id}",
        );
    }
    Ok(())
}

#[tokio::test]
async fn account_change_clears_hosted_plugins_before_waiting_for_executor() -> anyhow::Result<()> {
    struct UnreadyExecutor;
    impl codex_exec_server::NoiseRendezvousConnectProvider for UnreadyExecutor {
        fn connect_bundle(
            &self,
            _: codex_exec_server::NoiseChannelPublicKey,
        ) -> futures::future::BoxFuture<
            '_,
            Result<
                codex_exec_server::NoiseRendezvousConnectBundle,
                codex_exec_server::ExecServerError,
            >,
        > {
            Box::pin(futures::future::pending())
        }
    }

    let home = tempfile::tempdir()?;
    let mut config = codex_core::config::ConfigBuilder::default()
        .codex_home(home.path().to_path_buf())
        .fallback_cwd(Some(home.path().to_path_buf()))
        .build()
        .await?;
    assert_test_codex_home(&config);
    config.features.enable(Feature::Plugins)?;
    let manager = Arc::new(EnvironmentManager::default_for_tests());
    manager
        .materialize_pending_noise_environment("unready".to_string(), Arc::new(UnreadyExecutor))?;
    let contributor = PluginContributor {
        providers: PluginProviders::new(Arc::new(ExecutorPluginProvider::new(manager)))
            .with_cloud_provider(Arc::new(CloudProvider::default())),
    };
    let thread = ExtensionData::new("thread");
    let state = thread.get_or_init(PluginsThreadState::default);
    let old_auth = state
        .contributor_state()
        .prepare_cloud_generation(/*mcp_resources*/ None);
    assert!(state.contributor_state().publish_cloud_catalog(
        old_auth.as_ref(),
        /*resource_cache_key*/ None,
        cloud_catalog()
    ));
    let roots = [SelectedCapabilityRoot {
        id: "plugin".to_string(),
        location: CapabilityRootLocation::Environment {
            environment_id: "unready".to_string(),
            path: PathUri::parse("file:///plugins/demo")?,
        },
    }];
    let init = codex_extension_api::ExtensionDataInit::default();
    let context = McpServerContributionContext::for_step(
        &config, &init, &thread, "test", &roots, /*executor_capability_discovery*/ None,
        /*executor_capability_discovery_v2*/ None,
    )
    .with_auth_changed(/*auth_changed*/ true);
    let mut loading = std::pin::pin!(contributor.selected_plugins(context, &config.plugins));
    assert!(futures::poll!(&mut loading).is_pending());
    assert_eq!(state.cloud_catalog(), None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn partial_or_warning_cloud_catalogs_retry_with_backoff_and_recover() {
    for (is_partial, warnings) in [
        (true, Vec::new()),
        (false, vec!["catalog diagnostic".to_string()]),
        (true, vec!["catalog diagnostic".to_string()]),
    ] {
        for initial_client in [
            None,
            Some(McpResourceClient::new(Arc::new(
                codex_mcp::McpRuntime::empty(/*prefix_mcp_tool_names*/ false),
            ))),
        ] {
            let provider = Arc::new(CloudProvider::default());
            let retryable = PluginCatalog {
                is_partial,
                warnings: warnings.clone(),
                ..cloud_catalog()
            };
            provider.set_reply(Ok(retryable.clone()));
            let contributor = PluginContributor {
                providers: PluginProviders::new(Arc::new(ExecutorPluginProvider::new(Arc::new(
                    EnvironmentManager::default_for_tests(),
                ))))
                .with_cloud_provider(provider.clone()),
            };
            let session = ExtensionData::new("session");
            if let Some(client) = initial_client {
                session.insert(client);
            }
            let thread = ExtensionData::new("thread");
            let turn = ExtensionData::new("turn");
            let input = StepCatalogRefreshInput {
                turn_id: "turn",
                session_store: &session,
                thread_store: &thread,
                turn_store: &turn,
            };
            let next_turn = ExtensionData::new("next turn");
            let next_input = StepCatalogRefreshInput {
                turn_id: "next turn",
                turn_store: &next_turn,
                ..input
            };
            let state = thread.get_or_init(PluginsThreadState::default);
            state.contributor_state().plugins_enabled = true;
            for (index, delay) in [5, 10, 20, 40, 80, 160, 300, 300].into_iter().enumerate() {
                assert!(contributor.refresh_catalog_for_step(input).await);
                assert_eq!(state.cloud_catalog(), Some(retryable.clone()));
                assert_eq!(provider.calls.load(Ordering::SeqCst), index + 1);
                tokio::time::advance(Duration::from_secs(delay - 1)).await;
                assert!(!contributor.refresh_catalog_for_step(next_input).await);
                assert_eq!(provider.calls.load(Ordering::SeqCst), index + 1);
                tokio::time::advance(Duration::from_secs(1)).await;
            }
            let complete = PluginCatalog {
                warnings: Vec::new(),
                ..cloud_catalog()
            };
            provider.set_reply(Ok(complete.clone()));
            assert!(contributor.refresh_catalog_for_step(input).await);
            assert_eq!(state.cloud_catalog(), Some(complete.clone()));
            assert!(state.contributor_state().cloud_retry.is_none());
            tokio::time::advance(Duration::from_secs(600)).await;
            assert!(!contributor.refresh_catalog_for_step(input).await);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 9);

            // A new auth scope bypasses a retry cooldown immediately.
            provider.set_reply(Ok(retryable));
            session.insert(McpResourceClient::new(Arc::new(
                codex_mcp::McpRuntime::empty(/*prefix_mcp_tool_names*/ false),
            )));
            assert!(contributor.refresh_catalog_for_step(input).await);
            assert!(!contributor.refresh_catalog_for_step(input).await);
            session.insert(McpResourceClient::new(Arc::new(
                codex_mcp::McpRuntime::empty(/*prefix_mcp_tool_names*/ false),
            )));
            provider.set_reply(Ok(complete.clone()));
            assert!(contributor.refresh_catalog_for_step(input).await);
            assert_eq!(state.cloud_catalog(), Some(complete));
            assert_eq!(provider.calls.load(Ordering::SeqCst), 11);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cloud_refresh_reuses_catalogs_and_retries() {
    let new_catalog = PluginCatalog::default();
    for (reply, cancelled) in [
        (Ok(cloud_catalog()), false),
        (Err("discovery failed".to_string()), false),
        (Ok(cloud_catalog()), true),
    ] {
        let succeeded = reply.is_ok() && !cancelled;
        let expected_catalog = if succeeded {
            cloud_catalog()
        } else {
            new_catalog.clone()
        };
        let provider = Arc::new(CloudProvider::default());
        provider.set_reply(reply);
        let contributor = PluginContributor {
            providers: PluginProviders::new(Arc::new(ExecutorPluginProvider::new(Arc::new(
                EnvironmentManager::default_for_tests(),
            ))))
            .with_cloud_provider(provider.clone()),
        };
        let session = ExtensionData::new("session");
        let thread = ExtensionData::new("thread");
        let turn = ExtensionData::new("turn");
        let next_turn = ExtensionData::new("next turn");
        let input = StepCatalogRefreshInput {
            turn_id: "turn",
            session_store: &session,
            thread_store: &thread,
            turn_store: &turn,
        };
        let state = thread.get_or_init(PluginsThreadState::default);
        state.contributor_state().plugins_enabled = true;

        // Core serializes callers; exercise the next preparation after completion or cancellation.
        provider.pause_discovery.store(true, Ordering::SeqCst);
        let mut turn_start = contributor.refresh_catalog_for_step(input);
        assert!(futures::poll!(&mut turn_start).is_pending());
        let next_input = StepCatalogRefreshInput {
            turn_id: "next turn",
            turn_store: &next_turn,
            ..input
        };
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        provider.set_reply(Ok(new_catalog.clone()));
        if cancelled {
            drop(turn_start);
        } else {
            provider.resume_discovery.notify_one();
            assert_eq!(turn_start.await, succeeded);
        }
        // Later turns share failure cooldowns; cancellation still allows immediate retry.
        assert_eq!(
            contributor.refresh_catalog_for_step(next_input).await,
            cancelled
        );
        if !succeeded && !cancelled {
            assert_eq!(state.cloud_catalog(), None);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            tokio::time::advance(Duration::from_secs(5)).await;
            assert!(contributor.refresh_catalog_for_step(next_input).await);
        }
        assert_eq!(state.cloud_catalog(), Some(expected_catalog.clone()));
        assert!(!contributor.refresh_catalog_for_step(next_input).await);
        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            1 + usize::from(!succeeded),
        );

        provider.set_reply(Err("discovery failed".to_string()));

        // Clearing an old auth scope still requires rebuilding, even on failure.
        session.insert(McpResourceClient::new(Arc::new(
            codex_mcp::McpRuntime::empty(/*prefix_mcp_tool_names*/ false),
        )));
        assert!(contributor.refresh_catalog_for_step(next_input).await);
        assert_eq!(state.cloud_catalog(), None);
        assert!(!contributor.refresh_catalog_for_step(next_input).await);
        provider.set_reply(Ok(new_catalog.clone()));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(contributor.refresh_catalog_for_step(next_input).await);
    }
}

#[tokio::test(start_paused = true)]
async fn explicit_cloud_refresh_replaces_cached_catalog() {
    let provider = Arc::new(CloudProvider::default());
    provider.set_reply(Ok(cloud_catalog()));
    let contributor = PluginContributor {
        providers: PluginProviders::new(Arc::new(ExecutorPluginProvider::new(Arc::new(
            EnvironmentManager::default_for_tests(),
        ))))
        .with_cloud_provider(provider.clone()),
    };
    let session = ExtensionData::new("session");
    let thread = ExtensionData::new("thread");
    let turn = ExtensionData::new("turn");
    let state = thread.get_or_init(PluginsThreadState::default);
    state.contributor_state().plugins_enabled = true;
    let input = StepCatalogRefreshInput {
        turn_id: "turn",
        session_store: &session,
        thread_store: &thread,
        turn_store: &turn,
    };
    assert!(contributor.refresh_catalog_for_step(input).await);
    let refreshed_catalog = PluginCatalog {
        is_partial: true,
        ..Default::default()
    };
    provider.set_reply(Ok(refreshed_catalog.clone()));
    assert!(!contributor.refresh_catalog_for_step(input).await);
    contributor
        .refresh_cloud_catalog(input.into())
        .await
        .unwrap();
    assert_eq!(state.cloud_catalog(), Some(refreshed_catalog));
    assert!(!contributor.refresh_catalog_for_step(input).await);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

struct CloudProvider {
    reply: Mutex<Result<PluginCatalog, String>>,
    calls: AtomicUsize,
    resources: Mutex<Option<Arc<McpResourceClient>>>,
    pause_discovery: AtomicBool,
    discovery_started: Notify,
    resume_discovery: Notify,
}

impl Default for CloudProvider {
    fn default() -> Self {
        Self {
            reply: Mutex::new(Ok(PluginCatalog::default())),
            calls: AtomicUsize::new(0),
            resources: Mutex::new(None),
            pause_discovery: AtomicBool::new(false),
            discovery_started: Notify::new(),
            resume_discovery: Notify::new(),
        }
    }
}

impl CloudProvider {
    fn set_reply(&self, reply: Result<PluginCatalog, String>) {
        *self
            .reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = reply;
    }
}

impl PluginProvider for CloudProvider {
    fn list(&self, query: PluginListQuery) -> PluginProviderFuture<'_, PluginCatalog> {
        *self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = query.mcp_resources;
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .reply
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let pause = self.pause_discovery.swap(false, Ordering::SeqCst);
        Box::pin(async move {
            if pause {
                self.discovery_started.notify_one();
                self.resume_discovery.notified().await;
            }
            reply.map_err(PluginProviderError::Message)
        })
    }
}

fn cloud_catalog() -> PluginCatalog {
    PluginCatalog {
        entries: vec![PluginCatalogEntry {
            enabled: true,
            id: PluginIdentity::Remote {
                remote_plugin_id: "plugin_remote".to_string(),
            },
            display_name: "Cloud Demo".to_string(),
            version: "1.0.0".to_string(),
            mcp_servers: Default::default(),
            connector_ids: vec!["calendar".to_string()],
            locations: vec![codex_core_plugins::PluginSourceLocation::Cloud {
                resource_uri: "plugin://plugin_remote".to_string(),
                bundle_uri: None,
                release_id: None,
            }],
        }],
        ..Default::default()
    }
}
