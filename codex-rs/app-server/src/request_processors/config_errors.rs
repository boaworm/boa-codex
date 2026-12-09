use super::*;

pub(super) fn model_provider_error(provider: &ModelProviderError) -> JSONRPCErrorError {
    let mut error = invalid_request(provider.to_string());
    error.data = serde_json::to_value(provider).ok();
    error
}

pub(crate) fn config_load_error(err: &std::io::Error) -> JSONRPCErrorError {
    let mut current = err
        .get_ref()
        .map(|error| error as &(dyn std::error::Error + 'static));
    while let Some(source) = current {
        if let Some(provider_error) = source.downcast_ref::<ModelProviderError>() {
            return model_provider_error(provider_error);
        }
        current = source.source();
    }
    invalid_request(format!("failed to load configuration: {err}"))
}
