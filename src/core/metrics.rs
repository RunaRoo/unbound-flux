//! Compatibility re-export for older command/TUI code.
//!
//! New engine code should depend on `crate::api::metrics` directly.  Keeping
//! this alias during the 0.36 cutover avoids an unrelated command/UI rewrite.

pub use crate::api::metrics::{MetricsApi as MetricsRegistry, MetricsSnapshot};
