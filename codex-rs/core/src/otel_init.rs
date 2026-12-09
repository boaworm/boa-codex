use crate::config::Config;
use codex_otel::OtelProvider;
use std::error::Error;

/// Reset process-global telemetry state for the app Config.
///
/// boa-codex has no telemetry exporters: the `[otel]` exporter keys and
/// `otel.headers_helper` are parsed and ignored, so no provider is ever built and the
/// result is always `None`.
pub fn build_provider(
    _config: &Config,
    _service_version: &str,
    _service_name_override: Option<&str>,
    _default_analytics_enabled: bool,
) -> Result<Option<OtelProvider>, Box<dyn Error>> {
    codex_otel::disable_export()?;
    Ok(None)
}

pub fn record_process_start(otel: Option<&OtelProvider>, originator: &str) {
    let Some(metrics) = otel.and_then(OtelProvider::metrics) else {
        return;
    };
    let _ = codex_otel::record_process_start_once(metrics, originator);
}

pub fn install_sqlite_telemetry(otel: Option<&OtelProvider>, originator: &str) {
    let Some(metrics) = otel.and_then(OtelProvider::metrics) else {
        return;
    };
    let telemetry = codex_rollout::sqlite_telemetry_recorder(metrics.clone(), originator);
    let _ = codex_state::install_process_db_telemetry(telemetry);
}
