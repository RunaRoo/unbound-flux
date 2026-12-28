//! Stable entity-behavior metadata for the Starbound Mod API boundary.
//!
//! These descriptors are intentionally VM-neutral.  The authoritative Rust
//! entity runtime owns when a lifecycle hook is meaningful; a future Lua
//! adapter can attach a `StarboundScriptRuntime` without changing Object/Farmable
//! network or persistence semantics.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntityModCallback {
    Init,
    Update,
    Uninit,
    OnInteraction,
    OnInputNodeChange,
    OnNodeConnectionChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityModApiDescriptor {
    pub scripts: Vec<Arc<str>>,
    pub update_delta: u64,
    pub callbacks: Vec<EntityModCallback>,
}

impl Default for EntityModApiDescriptor {
    fn default() -> Self {
        Self { scripts: Vec::new(), update_delta: 5, callbacks: Vec::new() }
    }
}

impl EntityModApiDescriptor {
    pub fn scripted(&self) -> bool { !self.scripts.is_empty() }

    pub fn exposes(&self, callback: EntityModCallback) -> bool {
        self.callbacks.contains(&callback)
    }
}
