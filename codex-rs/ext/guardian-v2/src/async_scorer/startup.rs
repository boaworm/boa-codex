//! Resolves the classifier's own model budget and transport configuration.
//! Parent-model context overrides do not change the classifier allowance.

use std::sync::Arc;

use codex_core::GuardianInferenceContext;
use codex_core::SharedModelsManager;
use codex_core::config::Config;
use codex_extension_api::ThreadOriginator;
use codex_extension_api::ThreadStartInput;
use codex_features::Feature;
use codex_login::AgentIdentityAuthPolicy;
use codex_model_provider::ProviderAuthContext;

use super::sampler::LunaSamplerConfig;
use super::sampler::MODEL;

pub(super) async fn sampler_config(
    input: &ThreadStartInput<'_, Config>,
) -> anyhow::Result<LunaSamplerConfig> {
    let inference = GuardianInferenceContext::for_config(input.config, input.thread_store)?;
    let (provider, http_client_factory, service_tier, guardian_catalog) =
        if let Some(inference) = inference {
            (
                Arc::clone(&inference.provider),
                inference.http_client_factory.clone(),
                inference.service_tier.clone(),
                Some(Arc::clone(&inference.models_manager)),
            )
        } else {
            #[expect(clippy::expect_used, reason = "Required thread startup invariant")]
            let auth = input
                .thread_store
                .get::<ProviderAuthContext>()
                .expect("Core installs provider auth before starting Guardian");
            (
                auth.model_provider(input.config.model_provider.clone()),
                input.config.http_client_factory(),
                input.config.service_tier.clone(),
                None,
            )
        };
    let luna_model = if guardian_catalog.is_none()
        && let Some(catalog) = input.thread_store.get::<SharedModelsManager>()
    {
        let mut model_config = input.config.to_models_manager_config();
        model_config.model_context_window = None;
        Some(catalog.get_model_info(MODEL, &model_config).await)
    } else {
        None
    };
    let max_input_tokens =
        luna_model
            .as_ref()
            .map_or(codex_guardian_context::DEFAULT_MAX_INPUT_TOKENS, |model| {
                codex_guardian_context::effective_input_token_limit(
                    model, /*configured_window*/ None,
                )
            });
    let luna_compaction_hash = luna_model.and_then(|model| model.comp_hash.clone());
    Ok(LunaSamplerConfig {
        workspace_routing: input
            .thread_store
            .get_or_init(|| input.config.workspace_routing_context())
            .as_ref()
            .clone(),
        provider,
        http_client_factory,
        agent_identity_policy: if input.config.features.enabled(Feature::UseAgentIdentity) {
            AgentIdentityAuthPolicy::ChatGptAuth
        } else {
            AgentIdentityAuthPolicy::JwtOnly
        },
        session_source: input.session_source.clone(),
        session_id: input.session_store.level_id().to_string(),
        thread_id: input.thread_store.level_id().to_string(),
        originator: input
            .thread_store
            .get::<ThreadOriginator>()
            .map(|originator| originator.0.clone()),
        service_tier,
        guardian_catalog,
        luna_compaction_hash,
        max_input_tokens,
        metrics: input.extension_metrics.clone(),
    })
}
