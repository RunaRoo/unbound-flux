//! Server-master ActiveItem script lifecycle.
//!
//! This is intentionally narrower than the complete Starbound Lua API.  It
//! owns script loading, storage, update cadence and the item/config/script/
//! activeItem callback surfaces that Flux can currently implement honestly.
//! Missing world, status, movement and combat authority is not emulated.

use crate::{
    assets::AssetDatabase,
    item::{ItemDatabase, ItemType, ResolvedItemConfig},
    root::ItemDescriptor,
    scripting::backend::LuaBackend,
};

#[cfg(feature = "cpplua")]
use crate::{
    starbound_lua::{
        base::StarboundLuaApi,
        json::{json_to_lua, lua_to_json},
    },
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::sync::Arc;
#[cfg(feature = "cpplua")]
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

#[cfg(feature = "cpplua")]
const WORLD_TIMESTEP: f32 = 1.0 / 60.0;

/// Whether the currently selected server Lua backend has an admitted
/// ActiveItem adapter.  This is intentionally stricter than "was some Lua VM
/// compiled": gameplay/content scripts must never silently execute on a
/// different VM than the one selected by `[lua]`.
pub const fn active_item_backend_supported(backend: LuaBackend) -> bool {
    match backend {
        LuaBackend::PucLua => cfg!(feature = "cpplua"),
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActiveItemHand {
    Primary,
    Secondary,
}

impl ActiveItemHand {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Secondary => "alt",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveItemPresentation {
    pub holding_item: Option<bool>,
    pub two_handed_grip: Option<bool>,
    pub outside_of_hand: Option<bool>,
    pub arm_angle: Option<f32>,
    pub facing_direction: Option<i32>,
    pub front_arm_frame: Option<String>,
    pub back_arm_frame: Option<String>,
    pub scripted_animation_parameters: JsonMap<String, JsonValue>,
}

#[derive(Clone)]
pub struct ActiveItemRegistry {
    assets: Arc<AssetDatabase>,
    items: Arc<ItemDatabase>,
}

impl ActiveItemRegistry {
    pub fn new(assets: Arc<AssetDatabase>, items: Arc<ItemDatabase>) -> Self {
        Self { assets, items }
    }

    pub fn item_type(&self, descriptor: &ItemDescriptor) -> Result<ItemType> {
        self.items.item_type(descriptor.name())
    }

    fn resolve(&self, descriptor: &ItemDescriptor) -> Result<ResolvedItemConfig> {
        self.items.resolve_config(descriptor, None, None)
    }

    fn read_script(&self, path: &str) -> Result<Vec<u8>> {
        self.assets.read(path).with_context(|| format!("read ActiveItem script {path}"))
    }
}

#[cfg(feature = "cpplua")]
pub struct ActiveItemRuntime {
    descriptor: ItemDescriptor,
    hand: ActiveItemHand,
    lua: mlua::Lua,
    update_delta: Arc<AtomicU64>,
    update_ticks: u64,
    retain_script_storage: bool,
    last_retained_storage: Option<JsonValue>,
    presentation: Arc<Mutex<ActiveItemPresentation>>,
    disabled: bool,
}

#[cfg(feature = "cpplua")]
impl ActiveItemRuntime {
    pub fn load(
        registry: &ActiveItemRegistry,
        descriptor: ItemDescriptor,
        owner_entity_id: i32,
        hand: ActiveItemHand,
    ) -> Result<Option<Self>> {
        if descriptor.is_empty() || registry.item_type(&descriptor)? != ItemType::ActiveItem {
            return Ok(None);
        }
        let selected_backend = registry.items.lua_backend();
        if selected_backend != LuaBackend::PucLua {
            bail!(
                "ActiveItem missing service: selected Lua backend '{}' has no admitted world-thread ActiveItem adapter yet; Flux will not execute this gameplay script on the separately compiled cpplua VM",
                selected_backend.name(),
            );
        }
        let resolved = registry.resolve(&descriptor)?;
        let scripts = string_array(instance_value(&resolved, "scripts"), "ActiveItem scripts")?;
        if scripts.is_empty() {
            return Ok(None);
        }
        let update_delta = instance_value(&resolved, "scriptDelta")
            .and_then(JsonValue::as_u64)
            .unwrap_or(1)
            .max(1);
        let retain_script_storage = instance_value(&resolved, "retainScriptStorageInItem")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let storage = instance_value(&resolved, "scriptStorage")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
        if !storage.is_object() {
            bail!("ActiveItem '{}' scriptStorage must be an object", descriptor.name());
        }

        let lua = mlua::Lua::new();
        let update_delta = Arc::new(AtomicU64::new(update_delta));
        let presentation = Arc::new(Mutex::new(ActiveItemPresentation::default()));
        StarboundLuaApi::from_shared_items(Arc::clone(&registry.items)).install_base(&lua)?;
        install_core_api(
            &lua,
            &descriptor,
            &resolved,
            owner_entity_id,
            hand,
            Arc::clone(&update_delta),
            Arc::clone(&presentation),
            &storage,
        )?;

        for script in scripts {
            let path = relative_asset_path(resolved.directory.as_ref(), &script);
            let source = registry.read_script(&path)?;
            lua.load(source.as_slice())
                .set_name(path.as_str())
                .exec()
                .with_context(|| format!("execute ActiveItem script {path}"))?;
        }
        invoke_optional(&lua, "init", ())
            .with_context(|| format!("initialize ActiveItem '{}'", descriptor.name()))?;

        Ok(Some(Self {
            descriptor,
            hand,
            lua,
            update_delta,
            update_ticks: 0,
            retain_script_storage,
            last_retained_storage: retain_script_storage.then_some(storage),
            presentation,
            disabled: false,
        }))
    }

    pub fn descriptor(&self) -> &ItemDescriptor { &self.descriptor }
    pub fn hand(&self) -> ActiveItemHand { self.hand }
    pub fn disabled(&self) -> bool { self.disabled }

    pub fn presentation(&self) -> ActiveItemPresentation {
        self.presentation.lock().map(|value| value.clone()).unwrap_or_default()
    }

    pub fn tick(&mut self) -> Result<()> {
        if self.disabled { return Ok(()); }
        self.update_ticks = self.update_ticks.saturating_add(1);
        let update_delta = self.update_delta.load(Ordering::Relaxed).max(1);
        if self.update_ticks < update_delta { return Ok(()); }
        self.update_ticks = 0;
        let controls = self.lua.create_table()?;
        let dt = WORLD_TIMESTEP * update_delta as f32;
        if let Err(error) = invoke_optional(&self.lua, "update", (dt, "none", false, controls)) {
            self.disabled = true;
            return Err(error).with_context(|| format!(
                "update ActiveItem '{}' ({})",
                self.descriptor.name(), self.hand.name(),
            ));
        }
        Ok(())
    }

    pub fn take_retained_storage_if_changed(&mut self) -> Result<Option<JsonValue>> {
        if !self.retain_script_storage { return Ok(None); }
        let storage = self.lua.globals().get::<mlua::Value>("storage")?;
        let storage = lua_to_json(storage)?;
        if !storage.is_object() {
            bail!("ActiveItem '{}' retained storage is not an object", self.descriptor.name());
        }
        if self.last_retained_storage.as_ref() == Some(&storage) { return Ok(None); }
        self.last_retained_storage = Some(storage.clone());
        Ok(Some(storage))
    }

    pub fn shutdown(&mut self) -> Result<Option<JsonValue>> {
        // `uninit` is still useful after an update failure: many mods commit
        // final script storage there. Never let an `uninit` exception prevent
        // the authoritative slot checkpoint from running.
        if let Err(error) = invoke_optional(&self.lua, "uninit", ())
            .with_context(|| format!("uninitialize ActiveItem '{}'", self.descriptor.name()))
        {
            tracing::warn!(
                item = self.descriptor.name(),
                hand = self.hand.name(),
                error = %format!("{error:#}"),
                "ActiveItem uninit failed; retaining any valid script storage anyway"
            );
        }
        self.take_retained_storage_if_changed()
    }
}

#[cfg(feature = "cpplua")]
fn install_core_api(
    lua: &mlua::Lua,
    descriptor: &ItemDescriptor,
    resolved: &ResolvedItemConfig,
    owner_entity_id: i32,
    hand: ActiveItemHand,
    update_delta: Arc<AtomicU64>,
    presentation: Arc<Mutex<ActiveItemPresentation>>,
    storage: &JsonValue,
) -> Result<()> {
    use mlua::Value as LuaValue;

    lua.globals().set("storage", json_to_lua(lua, storage)?)?;

    let parameters = Arc::clone(&resolved.parameters);
    let config_value = Arc::clone(&resolved.config);
    let config = lua.create_table()?;
    config.set("getParameter", lua.create_function(move |lua, (key, default): (String, Option<LuaValue>)| {
        match parameters.get(&key).or_else(|| config_value.get(&key)) {
            Some(value) => json_to_lua(lua, value),
            None => Ok(default.unwrap_or(LuaValue::Nil)),
        }
    })?)?;
    lua.globals().set("config", config)?;

    let item_descriptor = descriptor.clone();
    let item_parameters = Arc::clone(descriptor.parameters());
    let item = lua.create_table()?;
    item.set("name", lua.create_function(move |_, ()| Ok(item_descriptor.name().to_owned()))?)?;
    let item_count = descriptor.count();
    item.set("count", lua.create_function(move |_, ()| Ok(item_count))?)?;
    item.set("parameters", lua.create_function(move |lua, ()| json_to_lua(lua, item_parameters.as_ref()))?)?;
    let instance_parameters = Arc::clone(&resolved.parameters);
    let instance_config = Arc::clone(&resolved.config);
    item.set("instanceValue", lua.create_function(move |lua, (key, default): (String, Option<LuaValue>)| {
        match instance_parameters.get(&key).or_else(|| instance_config.get(&key)) {
            Some(value) => json_to_lua(lua, value),
            None => Ok(default.unwrap_or(LuaValue::Nil)),
        }
    })?)?;
    lua.globals().set("item", item)?;

    let script = lua.create_table()?;
    let delta_for_setter = Arc::clone(&update_delta);
    script.set("setUpdateDelta", lua.create_function(move |_, value: u64| {
        delta_for_setter.store(value.max(1), Ordering::Relaxed);
        Ok(())
    })?)?;
    let delta_for_getter = Arc::clone(&update_delta);
    script.set("updateDt", lua.create_function(move |_, ()| {
        Ok(WORLD_TIMESTEP * delta_for_getter.load(Ordering::Relaxed).max(1) as f32)
    })?)?;
    lua.globals().set("script", script)?;

    let active_item = lua.create_table()?;
    active_item.set("ownerEntityId", lua.create_function(move |_, ()| Ok(owner_entity_id))?)?;
    active_item.set("hand", lua.create_function(move |_, ()| Ok(hand.name()))?)?;
    install_presentation_bool(lua, &active_item, "setHoldingItem", Arc::clone(&presentation), |state, value| state.holding_item = Some(value))?;
    install_presentation_bool(lua, &active_item, "setTwoHandedGrip", Arc::clone(&presentation), |state, value| state.two_handed_grip = Some(value))?;
    install_presentation_bool(lua, &active_item, "setOutsideOfHand", Arc::clone(&presentation), |state, value| state.outside_of_hand = Some(value))?;
    let target = Arc::clone(&presentation);
    active_item.set("setArmAngle", lua.create_function(move |_, value: f32| {
        target.lock().map_err(|_| mlua::Error::external("ActiveItem presentation lock poisoned"))?.arm_angle = Some(value);
        Ok(())
    })?)?;
    let target = Arc::clone(&presentation);
    active_item.set("setFacingDirection", lua.create_function(move |_, value: i32| {
        target.lock().map_err(|_| mlua::Error::external("ActiveItem presentation lock poisoned"))?.facing_direction = Some(value);
        Ok(())
    })?)?;
    install_presentation_string(lua, &active_item, "setFrontArmFrame", Arc::clone(&presentation), |state, value| state.front_arm_frame = value)?;
    install_presentation_string(lua, &active_item, "setBackArmFrame", Arc::clone(&presentation), |state, value| state.back_arm_frame = value)?;
    let target = Arc::clone(&presentation);
    active_item.set("setScriptedAnimationParameter", lua.create_function(move |_, (key, value): (String, LuaValue)| {
        let value = lua_to_json(value)?;
        target.lock().map_err(|_| mlua::Error::external("ActiveItem presentation lock poisoned"))?
            .scripted_animation_parameters.insert(key, value);
        Ok(())
    })?)?;
    lua.globals().set("activeItem", active_item)?;

    Ok(())
}

#[cfg(feature = "cpplua")]
fn install_presentation_bool(
    lua: &mlua::Lua,
    table: &mlua::Table,
    name: &str,
    target: Arc<Mutex<ActiveItemPresentation>>,
    assign: fn(&mut ActiveItemPresentation, bool),
) -> Result<()> {
    table.set(name, lua.create_function(move |_, value: bool| {
        let mut state = target.lock().map_err(|_| mlua::Error::external("ActiveItem presentation lock poisoned"))?;
        assign(&mut state, value);
        Ok(())
    })?)?;
    Ok(())
}

#[cfg(feature = "cpplua")]
fn install_presentation_string(
    lua: &mlua::Lua,
    table: &mlua::Table,
    name: &str,
    target: Arc<Mutex<ActiveItemPresentation>>,
    assign: fn(&mut ActiveItemPresentation, Option<String>),
) -> Result<()> {
    table.set(name, lua.create_function(move |_, value: Option<String>| {
        let mut state = target.lock().map_err(|_| mlua::Error::external("ActiveItem presentation lock poisoned"))?;
        assign(&mut state, value);
        Ok(())
    })?)?;
    Ok(())
}

#[cfg(feature = "cpplua")]
fn invoke_optional<A>(lua: &mlua::Lua, name: &str, arguments: A) -> mlua::Result<()>
where
    A: mlua::IntoLuaMulti,
{
    match lua.globals().get::<mlua::Value>(name)? {
        mlua::Value::Function(function) => function.call(arguments),
        mlua::Value::Nil => Ok(()),
        other => Err(mlua::Error::external(format!(
            "ActiveItem global '{name}' is {}, expected function or nil",
            other.type_name(),
        ))),
    }
}

#[cfg(not(feature = "cpplua"))]
pub struct ActiveItemRuntime;

#[cfg(not(feature = "cpplua"))]
impl ActiveItemRuntime {
    pub fn load(
        registry: &ActiveItemRegistry,
        descriptor: ItemDescriptor,
        _owner_entity_id: i32,
        _hand: ActiveItemHand,
    ) -> Result<Option<Self>> {
        if descriptor.is_empty() || registry.item_type(&descriptor)? != ItemType::ActiveItem {
            return Ok(None);
        }
        let selected_backend = registry.items.lua_backend();
        bail!(
            "ActiveItem missing service: selected Lua backend '{}' has no admitted world-thread ActiveItem adapter yet",
            selected_backend.name(),
        )
    }

    pub fn descriptor(&self) -> &ItemDescriptor { unreachable!("ActiveItemRuntime is unavailable without cpplua") }
    pub fn hand(&self) -> ActiveItemHand { unreachable!("ActiveItemRuntime is unavailable without cpplua") }
    pub fn disabled(&self) -> bool { true }
    pub fn presentation(&self) -> ActiveItemPresentation { ActiveItemPresentation::default() }
    pub fn tick(&mut self) -> Result<()> { Ok(()) }
    pub fn take_retained_storage_if_changed(&mut self) -> Result<Option<JsonValue>> { Ok(None) }
    pub fn shutdown(&mut self) -> Result<Option<JsonValue>> { Ok(None) }
}

fn instance_value<'a>(resolved: &'a ResolvedItemConfig, key: &str) -> Option<&'a JsonValue> {
    resolved.parameters.get(key).or_else(|| resolved.config.get(key))
}

fn string_array(value: Option<&JsonValue>, subject: &str) -> Result<Vec<String>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    value.as_array().with_context(|| format!("{subject} must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, value)| value.as_str().map(str::to_owned)
            .with_context(|| format!("{subject}[{index}] must be a string")))
        .collect()
}

fn relative_asset_path(directory: &str, path: &str) -> String {
    if path.starts_with('/') { return path.to_owned(); }
    let directory = directory.trim_end_matches('/');
    if directory.is_empty() { format!("/{path}") } else { format!("{directory}/{path}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_active_item_scripts() {
        assert_eq!(relative_asset_path("/items/active/test", "script.lua"), "/items/active/test/script.lua");
        assert_eq!(relative_asset_path("/items/active/test/", "/scripts/shared.lua"), "/scripts/shared.lua");
    }
}
