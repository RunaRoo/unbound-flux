use crate::{
    starbound_lua::gameplay::{host::ModHostServicesMut, types::ScriptIdentity},
    scripting::value::ScriptValue,
    starbound_lua::dialect::LuaApiContract,
};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;

pub const STARBOUND_WORLD_TIMESTEP: f64 = 1.0 / 60.0;

#[derive(Debug, Clone)]
pub struct ModScriptState {
    pub config: JsonValue,
    pub storage: ScriptValue,
    pub update_delta: u64,
    pub metadata: BTreeMap<String, ScriptValue>,
}

impl Default for ModScriptState {
    fn default() -> Self {
        Self {
            config: JsonValue::Object(Default::default()),
            storage: ScriptValue::Object(Default::default()),
            update_delta: 1,
            metadata: BTreeMap::new(),
        }
    }
}

pub struct ModCallContext<'a> {
    pub identity: &'a ScriptIdentity,
    pub api_contract: LuaApiContract,
    pub state: &'a mut ModScriptState,
    pub services: ModHostServicesMut<'a>,
}

impl<'a> ModCallContext<'a> {
    pub fn update_dt(&self) -> f64 {
        self.state.update_delta as f64 * STARBOUND_WORLD_TIMESTEP
    }
}
