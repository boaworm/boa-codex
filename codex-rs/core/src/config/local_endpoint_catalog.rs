//! Local patch: model metadata for local endpoints.
//!
//! Local providers have no model catalog, so every local model used to run on fallback
//! metadata (a warning every turn, 272k window clamp, byte-based truncation, not listed in
//! `/model`). A one-entry catalog built from the probed values fixes that; the model origin
//! becomes explicit config.

use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::is_local_endpoint;
use codex_models_manager::model_info::local_model_info;
use codex_protocol::openai_models::ModelsResponse;

/// One-entry catalog for the model served by the selected local endpoint.
///
/// `None` when the selected provider is not a local endpoint or no model has been
/// selected yet; such providers keep their normal catalog.
pub(super) fn local_endpoint_model_catalog(
    model_provider_id: &str,
    provider: &ModelProviderInfo,
    model: Option<&str>,
    context_window: Option<i64>,
) -> Option<ModelsResponse> {
    if !is_local_endpoint(model_provider_id, provider) {
        return None;
    }
    let model = model?;
    Some(ModelsResponse {
        models: vec![local_model_info(model, context_window)],
    })
}
