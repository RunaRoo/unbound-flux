//! Vanilla-compatible Lua asset module loading and source caching.
//!
//! Starbound does not use Lua's filesystem package searchers for gameplay
//! scripts. Every context owns its own `_SBLOADED` table, while Flux shares the
//! immutable UTF-8 source cache across contexts backed by the same ItemDatabase.
//! `_SBLOADED[module]` is marked before execution exactly like Vanilla so
//! recursive imports terminate and failed modules are not re-entered.

use crate::assets::AssetDatabase;
use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

pub struct AssetLuaModuleCache {
    assets: Arc<AssetDatabase>,
    sources: Mutex<BTreeMap<String, Arc<str>>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl AssetLuaModuleCache {
    pub fn new(assets: Arc<AssetDatabase>) -> Self {
        Self {
            assets,
            sources: Mutex::new(BTreeMap::new()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub fn source(&self, module: &str) -> Result<Arc<str>> {
        let module = validate_module_path(module)?;
        if let Ok(cache) = self.sources.lock() {
            if let Some(source) = cache.get(module) {
                self.hits.fetch_add(1, Ordering::Relaxed);
                return Ok(Arc::clone(source));
            }
        }

        let bytes = self
            .assets
            .read(module)
            .with_context(|| format!("read Lua asset module {module}"))?;
        let source = String::from_utf8(bytes)
            .with_context(|| format!("Lua asset module {module} is not UTF-8"))?;
        let source: Arc<str> = Arc::from(super::compat::lua53_for_loop_compat(&source));
        if let Ok(mut cache) = self.sources.lock() {
            cache.entry(module.to_owned()).or_insert_with(|| Arc::clone(&source));
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        Ok(source)
    }

    pub fn cached_modules(&self) -> usize {
        self.sources.lock().map(|cache| cache.len()).unwrap_or(0)
    }

    pub fn hits(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    pub fn misses(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }
}

fn validate_module_path(module: &str) -> Result<&str> {
    let module = module.trim();
    if module.is_empty() || !module.starts_with('/') {
        bail!("Starbound require expects a non-empty absolute asset path, got '{module}'");
    }
    Ok(module)
}

/// Execute one absolute Starbound asset module in `lua` unless the context has
/// already loaded it. `require` returns no values, matching Vanilla LuaRoot.
#[cfg(feature = "cpplua")]
pub fn load_asset_module(
    lua: &mlua::Lua,
    modules: &AssetLuaModuleCache,
    module: &str,
) -> mlua::Result<()> {
    use mlua::Value as LuaValue;

    let module = validate_module_path(module).map_err(mlua::Error::external)?;
    let loaded = match lua.globals().get::<LuaValue>("_SBLOADED")? {
        LuaValue::Table(table) => table,
        _ => {
            let table = lua.create_table()?;
            lua.globals().set("_SBLOADED", table.clone())?;
            table
        }
    };
    let existing: LuaValue = loaded.get(module)?;
    if !matches!(existing, LuaValue::Nil) {
        return Ok(());
    }

    loaded.set(module, true)?;
    let source = modules.source(module).map_err(mlua::Error::external)?;
    lua.load(source.as_bytes()).set_name(module).exec()
}

#[cfg(feature = "cpplua")]
pub fn install_owned_asset_require(
    lua: &mlua::Lua,
    modules: Arc<AssetLuaModuleCache>,
) -> Result<()> {
    let require = lua.create_function(move |lua, module: String| {
        load_asset_module(lua, modules.as_ref(), &module)
    })?;
    lua.globals().set("require", require)?;
    Ok(())
}
