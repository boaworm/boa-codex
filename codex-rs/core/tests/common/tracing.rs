use anyhow::Context;
use opentelemetry::global;
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::dispatcher::DefaultGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Receives named trace events on a test's current-thread runtime.
pub struct NamedTraceEvents {
    events: tokio::sync::mpsc::UnboundedReceiver<()>,
    observed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    _subscriber: DefaultGuard,
}

/// How many noteworthy events one test keeps for a failure message.
const MAX_OBSERVED_EVENTS: usize = 400;

/// Keeps the events a test would otherwise lose: everything at `WARN` or above, and every named
/// `codex.*` event or `codex_otel.*` audit event, which is where the managed network proxy and
/// the approval service record what they decided.
fn noteworthy(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.level() >= &tracing::Level::WARN
        || metadata.name().starts_with("codex.")
        || metadata.target().starts_with("codex_otel.")
}

#[derive(Default)]
struct ObservedFields(Vec<String>);

impl tracing::field::Visit for ObservedFields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push(format!("{}={value}", field.name()));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push(format!("{}={value:?}", field.name()));
    }
}

impl NamedTraceEvents {
    pub fn subscribe(name: &'static str) -> Self {
        struct EventLayer {
            name: &'static str,
            sender: tokio::sync::mpsc::UnboundedSender<()>,
            observed: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        }
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for EventLayer {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let metadata = event.metadata();
                if metadata.name() == self.name {
                    let _ = self.sender.send(());
                }
                if noteworthy(metadata) {
                    let mut fields = ObservedFields::default();
                    event.record(&mut fields);
                    let mut observed = self
                        .observed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if observed.len() < MAX_OBSERVED_EVENTS {
                        observed.push(format!(
                            "[{}] {} {} {}",
                            metadata.level(),
                            metadata.target(),
                            metadata.name(),
                            fields.0.join(" ")
                        ));
                    }
                }
            }
        }

        let (sender, events) = tokio::sync::mpsc::unbounded_channel();
        let observed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry()
            .with(EventLayer {
                name,
                sender,
                observed: std::sync::Arc::clone(&observed),
            })
            .set_default();
        Self {
            events,
            observed,
            _subscriber: subscriber,
        }
    }

    pub async fn next(&mut self) -> anyhow::Result<()> {
        tokio::time::timeout(std::time::Duration::from_secs(10), self.events.recv())
            .await
            .context("timed out waiting for trace event")?
            .context("trace collector closed")
    }

    /// What the product said while the test waited, oldest first. A test that gives up waiting
    /// asks for this, because the reason it gave up is usually a decision made somewhere else.
    pub fn observed(&self) -> Vec<String> {
        let observed = self
            .observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut lines = observed.clone();
        if lines.len() == MAX_OBSERVED_EVENTS {
            lines.push(format!("… after {MAX_OBSERVED_EVENTS} events"));
        }
        lines
    }
}

pub struct TestTracingContext {
    _provider: SdkTracerProvider,
    _guard: DefaultGuard,
}

pub fn install_test_tracing(tracer_name: &str) -> TestTracingContext {
    global::set_text_map_propagator(TraceContextPropagator::new());

    let provider = SdkTracerProvider::builder().build();
    let tracer = provider.tracer(tracer_name.to_string());
    let subscriber =
        tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));

    TestTracingContext {
        _provider: provider,
        _guard: subscriber.set_default(),
    }
}
