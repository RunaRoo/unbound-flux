//! Stable engine-observability and control surfaces.
//!
//! `api` is deliberately not an HTTP implementation.  It is the in-process
//! contract used by the CLI/TUI, diagnostics, plugins and future remote/LLM
//! adapters.  Transport layers may expose selected pieces later without
//! reaching into World/Network internals directly.

pub mod metrics;

use metrics::{MetricsApi, DEFAULT_WORLD_STALL_CAPACITY};
use std::path::Path;

#[derive(Clone)]
pub struct FluxApi {
    metrics: MetricsApi,
}

impl FluxApi {
    pub fn new(reports_directory: impl AsRef<Path>) -> Self {
        Self {
            metrics: MetricsApi::new(reports_directory, DEFAULT_WORLD_STALL_CAPACITY),
        }
    }

    pub fn metrics(&self) -> &MetricsApi {
        &self.metrics
    }
}
