#![cfg(test)]
//! Collect the full label set so identifying attributes fail the same assertions as wrong counts.

use super::*;
use codex_otel::MetricsConfig;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::AggregatedMetrics;
use opentelemetry_sdk::metrics::data::MetricData;
use opentelemetry_sdk::metrics::data::ScopeMetrics;

pub(crate) struct Collector {
    client: MetricsClient,
}

impl Collector {
    pub(crate) fn new() -> Self {
        let config = MetricsConfig::in_memory(
            "test",
            "codex-tui",
            "test",
            InMemoryMetricExporter::default(),
        )
        .with_runtime_reader();
        Self {
            client: MetricsClient::new(config).unwrap(),
        }
    }

    pub(crate) fn metrics(&self, config: &mut Config) -> StatuslineMetrics {
        config.otel.metrics_exporter = OtelExporterKind::OtlpGrpc {
            endpoint: "http://localhost:4317".into(),
            headers: Default::default(),
            tls: None,
        };
        StatuslineMetrics::new(config, Some(self.client.clone()), "codex-tui")
    }

    pub(crate) fn snapshot(&self) -> Vec<String> {
        let batch = self.client.snapshot().unwrap();
        let mut result = Vec::new();
        for metric in batch.scope_metrics().flat_map(ScopeMetrics::metrics) {
            let Some(name) = metric.name().strip_prefix("codex.statusline.") else {
                continue;
            };
            let AggregatedMetrics::U64(MetricData::Sum(sum)) = metric.data() else {
                panic!("expected a counter for {name}");
            };
            for point in sum.data_points() {
                let labels: String = point
                    .attributes()
                    .map(|a| format!(" {}={}", a.key, a.value))
                    .collect();
                result.push(format!("{name}{labels} {}", point.value()));
            }
        }
        result.sort_unstable();
        result
    }
}
