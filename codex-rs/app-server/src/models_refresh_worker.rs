use std::sync::Arc;
use std::time::Duration;

use codex_models_manager::manager::RefreshStrategy;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::model_catalog::ModelCatalog;

const MODELS_REFRESH_INTERVAL: Duration = Duration::from_secs(4 * 60 + 30);

#[derive(Debug)]
pub(crate) struct ModelsRefreshWorker {
    shutdown: CancellationToken,
    /// `None` when the selected provider has no catalog to fetch, so there is nothing to time.
    _task: Option<JoinHandle<()>>,
}

impl ModelsRefreshWorker {
    pub(crate) fn shutdown(&self) {
        self.shutdown.cancel();
    }
}

impl Drop for ModelsRefreshWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the periodic catalog refresh for a catalog that can change.
///
/// `has_remote_catalog` comes from the selected provider (task 16). A plain endpoint has
/// nothing to discover — no `model_catalog_url`, no command auth, no gateway session, no
/// first-party routes — and `RefreshStrategy::Online` asks it nothing; starting the timer for
/// that would wake the process every 4 min 30 s to rebuild the same list. Picker RPCs still
/// refresh on demand.
pub(crate) fn spawn(
    model_catalog: &Arc<ModelCatalog>,
    has_remote_catalog: bool,
) -> ModelsRefreshWorker {
    if !has_remote_catalog {
        return ModelsRefreshWorker {
            shutdown: CancellationToken::new(),
            _task: None,
        };
    }
    spawn_with_interval(model_catalog, MODELS_REFRESH_INTERVAL)
}

fn spawn_with_interval(
    model_catalog: &Arc<ModelCatalog>,
    refresh_interval: Duration,
) -> ModelsRefreshWorker {
    let model_catalog = Arc::downgrade(model_catalog);
    let shutdown = CancellationToken::new();
    let worker_shutdown = shutdown.clone();
    let task = tokio::spawn(async move {
        loop {
            if worker_shutdown.is_cancelled() {
                break;
            }
            let Some(model_catalog) = model_catalog.upgrade() else {
                break;
            };
            if let Err(err) = model_catalog.list_models(RefreshStrategy::Online).await {
                // Parser diagnostics can include provider credentials from the source TOML.
                tracing::warn!(error_kind = ?err.kind(), "model catalog refresh blocked by provider requirements");
            }
            drop(model_catalog);

            tokio::select! {
                _ = worker_shutdown.cancelled() => break,
                _ = tokio::time::sleep(refresh_interval) => {}
            }
        }
    });
    ModelsRefreshWorker {
        shutdown,
        _task: Some(task),
    }
}

#[cfg(test)]
#[path = "models_refresh_worker_tests.rs"]
mod tests;
