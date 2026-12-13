// Local patch: registers a local endpoint for the unit-test binary, which builds a `Config`
// with no provider. See `test-provider-support`.
#[cfg(test)]
use codex_test_provider_support as _;

use codex_core::config::Config;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::McpServerContribution;
use codex_extension_api::McpServerContributionContext;
use codex_extension_api::McpServerContributor;
use codex_mcp::CODEX_APPS_MCP_SERVER_NAME;

mod catalog_observability;
mod cloud_plugin;
mod plugin;
mod plugin_contributor;
mod plugin_contributor_state;
mod plugin_providers;
mod stream_manager;

pub use codex_core_plugins::PluginListQuery;
pub use codex_core_plugins::PluginProvider;
pub use codex_core_plugins::PluginProviderError;
pub use codex_core_plugins::PluginProviderFuture;
pub use codex_core_plugins::PluginProviderResult;
pub use plugin_contributor::install_plugin_providers;
pub use plugin_contributor::install_plugins;
pub use plugin_contributor_state::PluginsThreadState;
pub use plugin_providers::PluginProviders;
pub use stream_manager::McpEventStreamManager;
pub use stream_manager::McpEventStreamUpdate;

struct HostedPluginRuntimeExtension;

impl McpServerContributor<Config> for HostedPluginRuntimeExtension {
    fn id(&self) -> &'static str {
        "hosted_plugin_runtime"
    }

    fn contribute<'a>(
        &'a self,
        context: McpServerContributionContext<'a, Config>,
    ) -> ExtensionFuture<'a, Vec<McpServerContribution>> {
        Box::pin(async move {
            // Local patch: never contribute the ChatGPT-hosted apps/plugin MCP server.
            let _ = context;
            vec![McpServerContribution::Remove {
                name: CODEX_APPS_MCP_SERVER_NAME.to_string(),
            }]
        })
    }
}

pub fn install(builder: &mut ExtensionRegistryBuilder<Config>) {
    builder.mcp_server_contributor(std::sync::Arc::new(HostedPluginRuntimeExtension));
}

#[cfg(test)]
#[path = "test_support.rs"]
mod test_support;
#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
