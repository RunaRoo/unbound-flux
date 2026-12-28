//! High-level external-agent contract.
//!
//! This module deliberately sits above World simulation.  It describes what
//! an authenticated AI client may observe and request; it does not expose tile
//! arrays, packet bodies, component storage, or mutable engine references.

pub mod contract;
