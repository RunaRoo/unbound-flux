//! Vanilla-compatible Lua item-builder execution.
//!
//! Item builders are isolated Lua contexts, but they no longer construct a
//! private approximation of Starbound's globals.  0.36 installs the same
//! canonical `root`, `sb`, JSON-container semantics and asset `require` path
//! used by the rest of the Starbound content Lua runtime.

use crate::{
    assets::{AssetDatabase, AssetReference},
    item::ItemDatabase,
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
use serde_json::Value as JsonValue;
use std::cell::RefCell;

thread_local! {
    static BUILDER_STACK: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct ItemBuilderRuntime;

impl ItemBuilderRuntime {
    pub fn execute(
        database: &ItemDatabase,
        assets: &AssetDatabase,
        builder: &str,
        directory: &str,
        config: JsonValue,
        parameters: JsonValue,
        level: Option<f64>,
        seed: Option<u64>,
        item_name: &str,
    ) -> Result<(JsonValue, JsonValue)> {
        let builder_path = AssetReference::relative_to(directory, builder)
            .with_context(|| format!("resolve builder '{builder}' for item '{item_name}'"))?
            .join();
        let guard_key = format!("{item_name}@{builder_path}");
        let recursive = BUILDER_STACK.with(|stack| stack.borrow().iter().any(|entry| entry == &guard_key));
        if recursive {
            bail!("recursive item builder invocation detected for {guard_key}");
        }
        BUILDER_STACK.with(|stack| stack.borrow_mut().push(guard_key.clone()));
        let result = Self::execute_selected(
            database,
            assets,
            &builder_path,
            directory,
            config,
            parameters,
            level,
            seed,
        );
        BUILDER_STACK.with(|stack| {
            let popped = stack.borrow_mut().pop();
            debug_assert_eq!(popped.as_deref(), Some(guard_key.as_str()));
        });
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_selected(
        database: &ItemDatabase,
        _assets: &AssetDatabase,
        builder_path: &str,
        directory: &str,
        config: JsonValue,
        parameters: JsonValue,
        level: Option<f64>,
        seed: Option<u64>,
    ) -> Result<(JsonValue, JsonValue)> {
        match database.lua_backend() {
            LuaBackend::RustLua => {
                #[cfg(feature = "rustlua")]
                {
                    let script = database
                        .lua_module_cache()
                        .source(builder_path)
                        .with_context(|| format!("load cached item builder {builder_path}"))?;
                    return crate::starbound_lua::luars::execute_item_builder(
                        database,
                        builder_path,
                        script.as_ref(),
                        directory,
                        config,
                        parameters,
                        level,
                        seed,
                    )
                    .with_context(|| format!("execute item builder {builder_path} with rustlua"));
                }
                #[cfg(not(feature = "rustlua"))]
                {
                    bail!("item builder '{builder_path}' selected rustlua but Cargo feature 'rustlua' is not compiled")
                }
            }
            LuaBackend::PucLua => {
                #[cfg(feature = "cpplua")]
                {
                    return Self::execute_cpplua(
                        database,
                        builder_path,
                        directory,
                        config,
                        parameters,
                        level,
                        seed,
                    );
                }
                #[cfg(not(feature = "cpplua"))]
                {
                    bail!("item builder '{builder_path}' selected cpplua but Cargo feature 'cpplua' is not compiled")
                }
            }
            LuaBackend::NativeBridge => bail!(
                "item builder '{builder_path}' cannot execute through the native bridge from the pure-Rust ItemDatabase"
            ),
            LuaBackend::SuperfastLua => bail!(
                "item builder '{builder_path}' selected superfast-lua, but the 0.36 backend-neutral ItemBuilder adapter is not qualified for Luau yet"
            ),
            LuaBackend::Pluto => bail!(
                "item builder '{builder_path}' selected Pluto, but the 0.36 backend-neutral ItemBuilder adapter is not qualified for Pluto yet"
            ),
        }
    }

    #[cfg(feature = "cpplua")]
    fn execute_cpplua(
        database: &ItemDatabase,
        builder_path: &str,
        directory: &str,
        config: JsonValue,
        parameters: JsonValue,
        level: Option<f64>,
        seed: Option<u64>,
    ) -> Result<(JsonValue, JsonValue)> {
        use mlua::{Function, Lua, Value as LuaValue};

        let script = database
            .lua_module_cache()
            .source(builder_path)
            .with_context(|| format!("load cached item builder {builder_path}"))?;
        let lua = Lua::new();
        StarboundLuaApi::from_item_database(database).install_base(&lua)?;

        (|| -> mlua::Result<(JsonValue, JsonValue)> {
            lua.load(script.as_bytes()).set_name(builder_path).exec()?;
            let build: Function = lua.globals().get("build")?;
            let config = json_to_lua(&lua, &config)?;
            let parameters = json_to_lua(&lua, &parameters)?;
            let (config, parameters): (LuaValue, LuaValue) =
                build.call((directory, config, parameters, level, seed))?;
            let config = lua_to_json(config)?;
            let parameters = lua_to_json(parameters)?;
            if !config.is_object() {
                return Err(mlua::Error::external(
                    "item builder build() return value 1 must be a JSON object",
                ));
            }
            if !parameters.is_object() {
                return Err(mlua::Error::external(
                    "item builder build() return value 2 must be a JSON object",
                ));
            }
            Ok((config, parameters))
        })()
        .map_err(anyhow::Error::from)
        .with_context(|| format!("execute item builder {builder_path}"))
    }


}

/// Vanilla `jsonMerge` semantics retained for Rust-side ItemDatabase config
/// assembly.  Lua scripts use the canonical implementation in
/// `starbound_lua::utility`.
pub(crate) fn json_merge(base: JsonValue, overlay: JsonValue) -> JsonValue {
    if overlay.is_null() {
        return base;
    }
    match (base, overlay) {
        (JsonValue::Object(mut base), JsonValue::Object(overlay)) => {
            for (key, value) in overlay {
                let merged = match base.remove(&key) {
                    Some(existing) => json_merge(existing, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            JsonValue::Object(base)
        }
        (_, overlay) => overlay,
    }
}
