use crate::metrics::MetricsClient;
use crate::targets::is_log_export_target;
use crate::targets::is_trace_safe_target;
use opentelemetry::Context;
use opentelemetry::global;
use opentelemetry::trace::SpanBuilder;
use opentelemetry::trace::noop::NoopTracerProvider;
use opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::trace::SdkTracerProvider;
use opentelemetry_sdk::trace::Tracer;
use std::collections::BTreeMap;
use std::error::Error;
use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tracing::debug;
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

/// Handle to installed telemetry providers.
///
/// boa-codex has no telemetry exporters, so nothing constructs this type; it remains
/// because startup and shutdown paths in other crates are written against it.
pub struct OtelProvider {
    pub logger: Option<SdkLoggerProvider>,
    pub tracer_provider: Option<SdkTracerProvider>,
    pub tracer: Option<Tracer>,
    pub metrics: Option<MetricsClient>,
    shutdown_started: AtomicBool,
}

/// Clears the process-global telemetry state that an exporting provider would own.
///
/// Tracestate propagation, buffered global metrics and the global tracer provider are
/// process-global, so they are reset here instead of being left as an earlier
/// installation set them.
pub fn disable_export() -> Result<(), Box<dyn Error>> {
    crate::trace_context::set_tracestate_entries(BTreeMap::new())?;
    crate::metrics::buffered::GLOBAL.disable();
    global::set_tracer_provider(NoopTracerProvider::new());
    debug!("No OTEL exporter is available in this build.");
    Ok(())
}

#[derive(Debug)]
struct GlobalTracer {
    service_name: &'static str,
}

impl opentelemetry::trace::Tracer for GlobalTracer {
    type Span = global::BoxedSpan;

    fn build_with_context(&self, builder: SpanBuilder, parent: &Context) -> Self::Span {
        global::tracer(self.service_name).build_with_context(builder, parent)
    }
}

impl OtelProvider {
    /// Shuts down the installed providers at most once.
    pub fn shutdown(&self) {
        if self.shutdown_started.swap(/*val*/ true, Ordering::AcqRel) {
            return;
        }

        if let Some(tracer_provider) = &self.tracer_provider {
            let _ = tracer_provider.shutdown();
        }
        if let Some(metrics) = &self.metrics {
            let _ = metrics.shutdown();
        }
        if let Some(logger) = &self.logger {
            let _ = logger.shutdown();
        }
    }

    /// Shuts down the installed providers. Without exporters there is nothing to flush,
    /// so the time budget is never needed.
    pub async fn shutdown_with_timeout(self, _timeout: Duration) -> io::Result<()> {
        self.shutdown();
        Ok(())
    }

    pub fn logger_layer<S>(&self) -> Option<impl Layer<S> + Send + Sync>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        self.logger_export_layer().map(|layer| {
            layer.with_filter(tracing_subscriber::filter::filter_fn(
                OtelProvider::log_export_filter,
            ))
        })
    }

    /// Returns a log-export bridge that must be installed beneath the log export filter.
    pub fn logger_export_layer<S>(&self) -> Option<impl Layer<S> + Send + Sync>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        self.logger.as_ref().map(OpenTelemetryTracingBridge::new)
    }

    pub fn tracing_layer<S>(&self) -> Option<impl Layer<S> + Send + Sync>
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        self.tracer.as_ref().map(|tracer| {
            tracing_opentelemetry::layer()
                .with_tracer(tracer.clone())
                .with_filter(tracing_subscriber::filter::filter_fn(
                    OtelProvider::trace_export_filter,
                ))
        })
    }

    /// Returns a permanent trace layer that follows the process-global tracer provider.
    pub fn reloadable_tracing_layer<S>(service_name: &'static str) -> impl Layer<S> + Send + Sync
    where
        S: tracing::Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
    {
        tracing_opentelemetry::layer()
            .with_tracer(GlobalTracer { service_name })
            .with_filter(tracing_subscriber::filter::filter_fn(
                Self::trace_export_filter,
            ))
    }

    pub fn codex_export_filter(meta: &tracing::Metadata<'_>) -> bool {
        Self::log_export_filter(meta)
    }

    pub fn log_export_filter(meta: &tracing::Metadata<'_>) -> bool {
        is_log_export_target(meta.target())
    }

    pub fn trace_export_filter(meta: &tracing::Metadata<'_>) -> bool {
        let target = meta.target();
        if meta.is_span() {
            // The exporter uses h2 and Tokio. Their root spans escape the
            // SDK's suppression and would generate further OTLP exports.
            !matches!(target.split("::").next(), Some("h2" | "tokio" | "runtime"))
        } else {
            is_trace_safe_target(target)
        }
    }

    pub fn metrics(&self) -> Option<&MetricsClient> {
        self.metrics.as_ref()
    }
}

impl Drop for OtelProvider {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::MetricsConfig;
    use opentelemetry::trace::Span as _;
    use opentelemetry::trace::Tracer as _;
    use opentelemetry_sdk::metrics::InMemoryMetricExporter;
    use pretty_assertions::assert_eq;

    #[test]
    fn log_export_target_excludes_trace_safe_events() {
        assert!(is_log_export_target("codex_otel.log_only"));
        assert!(is_log_export_target("codex_otel.network_proxy"));
        assert!(!is_log_export_target("codex_otel.trace_safe"));
        assert!(!is_log_export_target("codex_otel.trace_safe.debug"));
    }

    #[test]
    fn trace_export_target_only_includes_trace_safe_prefix() {
        assert!(is_trace_safe_target("codex_otel.trace_safe"));
        assert!(is_trace_safe_target("codex_otel.trace_safe.summary"));
        assert!(!is_trace_safe_target("codex_otel.log_only"));
        assert!(!is_trace_safe_target("codex_otel.network_proxy"));
    }

    #[test]
    fn disabled_export_replaces_global_tracer_with_noop() -> Result<(), Box<dyn Error>> {
        global::set_tracer_provider(SdkTracerProvider::builder().build());
        let before = global::tracer("codex-otel-test").start("before-disable");
        assert!(
            before.is_recording(),
            "the test provider should record before tracing is disabled"
        );

        disable_export()?;

        let after = global::tracer("codex-otel-test").start("after-disable");
        assert!(
            !after.is_recording(),
            "new spans should not record after tracing is disabled"
        );
        Ok(())
    }

    #[test]
    fn cached_global_metrics_follow_reinstalled_provider() -> Result<(), Box<dyn Error>> {
        let initial =
            crate::metrics::install_global(MetricsClient::new(MetricsConfig::in_memory(
                "test",
                "codex-test",
                env!("CARGO_PKG_VERSION"),
                InMemoryMetricExporter::default(),
            ))?);
        let cached = crate::metrics::global().expect("initial global metrics client");

        let exporter = InMemoryMetricExporter::default();
        let replacement =
            crate::metrics::install_global(MetricsClient::new(MetricsConfig::in_memory(
                "test",
                "codex-test",
                env!("CARGO_PKG_VERSION"),
                exporter.clone(),
            ))?);
        cached.counter("codex.after_transition", /*inc*/ 1, &[])?;
        initial.shutdown()?;
        replacement.shutdown()?;

        let exported_metrics = exporter.get_finished_metrics()?;
        let mut names: Vec<_> = exported_metrics
            .iter()
            .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
            .flat_map(opentelemetry_sdk::metrics::data::ScopeMetrics::metrics)
            .map(opentelemetry_sdk::metrics::data::Metric::name)
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names, vec!["codex.after_transition"]);

        Ok(())
    }
}
