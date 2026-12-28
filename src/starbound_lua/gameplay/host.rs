//! Stable host-service contracts consumed by Starbound gameplay Lua.
//!
//! These traits intentionally avoid every Vanilla type. During migration,
//! adapters can forward requests to the native bridge. Rewritten Rust World and
//! Universe implementations can implement the same traits directly, leaving Lua
//! bindings, network sessions, and compatibility rules unchanged.

use crate::{
    starbound_lua::gameplay::types::{EntityTarget, ModApiError, ModLogLevel, PromiseId, Vec2F, WorldId},
    scripting::value::ScriptValue,
};
use serde_json::Value as JsonValue;

pub trait RootHost {
    fn asset_exists(&self, path: &str) -> Result<bool, ModApiError>;
    fn asset_json(&self, path: &str) -> Result<JsonValue, ModApiError>;
    fn item_config(
        &self,
        descriptor: &JsonValue,
        level: Option<f64>,
        seed: Option<u64>,
    ) -> Result<JsonValue, ModApiError>;
}

pub trait WorldHost {
    fn world_id(&self) -> &WorldId;
    fn entity_exists(&self, target: &EntityTarget) -> Result<bool, ModApiError>;
    fn entity_position(&self, target: &EntityTarget) -> Result<Option<Vec2F>, ModApiError>;
    fn entity_type(&self, target: &EntityTarget) -> Result<Option<String>, ModApiError>;
    fn get_property(&self, name: &str) -> Result<Option<JsonValue>, ModApiError>;
    fn set_property(&mut self, name: &str, value: Option<JsonValue>) -> Result<(), ModApiError>;
    fn send_entity_message(
        &mut self,
        target: EntityTarget,
        message: &str,
        arguments: Vec<ScriptValue>,
    ) -> Result<PromiseId, ModApiError>;
}

pub trait UniverseHost {
    fn server_uuid(&self) -> Result<String, ModApiError>;
    fn active_worlds(&self) -> Result<Vec<WorldId>, ModApiError>;
}

pub trait ModLogHost {
    fn log(&self, level: ModLogLevel, script: &str, message: &str);
}

#[derive(Clone, Copy)]
pub struct ModHostServices<'a> {
    pub root: &'a dyn RootHost,
    pub log: &'a dyn ModLogHost,
    pub world: Option<&'a dyn WorldHost>,
    pub universe: Option<&'a dyn UniverseHost>,
}

impl<'a> ModHostServices<'a> {
    pub const fn new(root: &'a dyn RootHost, log: &'a dyn ModLogHost) -> Self {
        Self {
            root,
            log,
            world: None,
            universe: None,
        }
    }

    pub fn with_world(mut self, world: &'a dyn WorldHost) -> Self {
        self.world = Some(world);
        self
    }

    pub fn with_universe(mut self, universe: &'a dyn UniverseHost) -> Self {
        self.universe = Some(universe);
        self
    }
}

/// Mutable host services used only while an authoritative owner thread is
/// executing a mutating callback. This prevents plugins or worker threads from
/// retaining `&mut World` and bypassing the ordered world command path.
pub struct ModHostServicesMut<'a> {
    pub root: &'a dyn RootHost,
    pub log: &'a dyn ModLogHost,
    pub world: Option<&'a mut dyn WorldHost>,
    pub universe: Option<&'a dyn UniverseHost>,
}

impl<'a> ModHostServicesMut<'a> {
    pub const fn new(root: &'a dyn RootHost, log: &'a dyn ModLogHost) -> Self {
        Self {
            root,
            log,
            world: None,
            universe: None,
        }
    }

    pub fn with_world(mut self, world: &'a mut dyn WorldHost) -> Self {
        self.world = Some(world);
        self
    }

    pub fn with_universe(mut self, universe: &'a dyn UniverseHost) -> Self {
        self.universe = Some(universe);
        self
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct TracingModLog;

impl ModLogHost for TracingModLog {
    fn log(&self, level: ModLogLevel, script: &str, message: &str) {
        match level {
            ModLogLevel::Debug => tracing::debug!(target: "flux_mod", script, "{message}"),
            ModLogLevel::Info => tracing::info!(target: "flux_mod", script, "{message}"),
            ModLogLevel::Warn => tracing::warn!(target: "flux_mod", script, "{message}"),
            ModLogLevel::Error => tracing::error!(target: "flux_mod", script, "{message}"),
        }
    }
}
