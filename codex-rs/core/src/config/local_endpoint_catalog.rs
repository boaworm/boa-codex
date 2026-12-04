//! Local patch: model metadata for endpoints discovered from `boa-config.json`.
//!
//! Local providers have no model catalog, so every local model used to run on fallback
//! metadata (a warning every turn, 272k window clamp, byte-based truncation, not listed in
//! `/model`). A one-entry catalog built from the probed values fixes that; the model origin
//! becomes explicit config.

use codex_model_provider_info::local_endpoints;
use codex_models_manager::model_info::local_model_info;
use codex_protocol::openai_models::ModelsResponse;

/// One-entry catalog for the model served by the selected local endpoint.
///
/// `None` when the selected provider is not a `boa-config.json` endpoint or no model has been
/// selected yet; such providers keep their normal catalog.
pub(super) fn local_endpoint_model_catalog(
    model_provider_id: &str,
    model: Option<&str>,
    context_window: Option<i64>,
) -> Option<ModelsResponse> {
    if !local_endpoints()
        .iter()
        .any(|endpoint| endpoint.id == model_provider_id)
    {
        return None;
    }
    let model = model?;
    Some(ModelsResponse {
        models: vec![local_model_info(model, context_window)],
    })
}
