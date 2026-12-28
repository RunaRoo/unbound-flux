//! Headless TUI compatibility surface used by builds without `terminal-ui`.
//! Keeping the type boundary intact avoids leaking distribution cfgs into the
//! application lifecycle.

use crate::{core::metrics::MetricsRegistry, diagnostics::LogBuffer};
use anyhow::{bail, Result};
use async_channel::Sender;

pub struct TuiHandle;

impl TuiHandle {
    pub fn start(_metrics: MetricsRegistry, _logs: LogBuffer, _shutdown: Sender<()>) -> Result<Self> {
        bail!("terminal UI is unavailable in this build")
    }

    pub fn stop(self) {}
}
