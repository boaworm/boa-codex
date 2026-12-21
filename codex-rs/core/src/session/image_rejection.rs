//! boa-codex: learn at run time that a model takes no images.
//!
//! Local endpoints have no catalog that says whether the served model accepts images, so
//! `local_model_info` keeps the fallback default of text and image. When the model is text
//! only, the first request that carries an image (a `view_image` result, a pasted
//! screenshot) is refused with a 400, and because the image stays in history every later
//! request, "continue" included, is refused the same way. The session is stuck.
//!
//! The refusal itself is the answer. Once a model refuses images, the session treats it as
//! text only: history normalization replaces every image with a placeholder, `view_image`
//! is no longer offered, and the refused request is sent once more without the images.

use std::sync::Arc;

use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::openai_models::CatalogModel;
use codex_protocol::openai_models::InputModality;

use super::session::Session;
use super::step_settings::ResolvedStepSettings;

/// What vLLM answers when a request carries an image and the served model takes none:
/// `{"error":{"message":"At most 0 image(s) may be provided in one prompt. ..."}}`.
/// Seen on gh200-1 serving qwen. Other servers word the refusal differently; their texts
/// are not listed here until one has been seen, so an unrelated 400 is never retried.
const REFUSALS: &[&str] = &["At most 0 image(s) may be provided in one prompt"];

/// True when the provider refused the request because it contains an image.
pub(crate) fn is_image_input_refusal(err: &CodexErr) -> bool {
    match err.details() {
        CodexErrorDetails::InvalidRequest(body) => {
            REFUSALS.iter().any(|refusal| body.contains(refusal))
        }
        _ => false,
    }
}

/// The same model metadata without image input.
pub(crate) fn without_image_input(model: &CatalogModel) -> CatalogModel {
    let mut info = (*model.model).clone();
    info.input_modalities
        .retain(|modality| *modality != InputModality::Image);
    CatalogModel {
        model: Arc::new(info),
        origin: model.origin,
    }
}

impl Session {
    /// Remember for the rest of the session that `slug` refuses images.
    pub(crate) fn mark_model_refuses_images(&self, slug: &str) {
        self.services
            .image_refusing_models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(slug.to_string());
    }

    fn model_refuses_images(&self, slug: &str) -> bool {
        self.services
            .image_refusing_models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(slug)
    }

    /// `model` as this session knows it: without image input once the model has refused one.
    pub(crate) fn apply_known_image_refusal(&self, model: CatalogModel) -> CatalogModel {
        if model.input_modalities.contains(&InputModality::Image)
            && self.model_refuses_images(&model.slug)
        {
            without_image_input(&model)
        } else {
            model
        }
    }

    /// Step settings as this session knows them: see `apply_known_image_refusal`.
    pub(crate) fn apply_known_image_refusal_to_settings(
        &self,
        settings: Arc<ResolvedStepSettings>,
    ) -> Arc<ResolvedStepSettings> {
        if settings
            .model_info
            .input_modalities
            .contains(&InputModality::Image)
            && self.model_refuses_images(&settings.model_info.slug)
        {
            let mut stripped = (*settings).clone();
            stripped.model_info = Arc::new(without_image_input(&settings.model_info));
            Arc::new(stripped)
        } else {
            settings
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn only_the_seen_refusal_counts() {
        let refusal = CodexErr::InvalidRequest(
            r#"{"error":{"message":"At most 0 image(s) may be provided in one prompt. (parameter=image)","type":"BadRequestError","param":"image","code":400}}"#
                .to_string(),
        );
        assert!(is_image_input_refusal(&refusal));
        let other = CodexErr::InvalidRequest("max_tokens is too large".to_string());
        assert!(!is_image_input_refusal(&other));
        assert!(!is_image_input_refusal(&CodexErr::InvalidImageRequest()));
    }

    #[test]
    fn stripping_keeps_everything_but_images() {
        let model = codex_models_manager::model_info::local_model_info(
            "qwen",
            /*context_window*/ Some(249_000),
        );
        let catalog = CatalogModel {
            model: Arc::new(model.clone()),
            origin: codex_protocol::openai_models::ModelOrigin::ExplicitConfig,
        };
        let stripped = without_image_input(&catalog);
        assert_eq!(stripped.input_modalities, vec![InputModality::Text]);
        assert_eq!(stripped.slug, model.slug);
        assert_eq!(stripped.context_window, model.context_window);
    }
}
