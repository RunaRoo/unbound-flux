//! Shared Starbound gameplay Lua environment.
//!
//! Vanilla does not run one process-global Lua VM.  Instead, every gameplay
//! script component creates an isolated context from a LuaRoot and receives the
//! same base API (`root`, `sb`, Starbound JSON containers and asset `require`).
//! This module mirrors that composition rule: one implementation, many states.

use crate::{
    item::ItemDatabase,
    starbound_lua::{
        dialect::LuaApiContract,
        host::{StarboundBaseHost, StarboundGameplayHost, StarboundRootHost},
    },
};
use std::sync::Arc;

#[derive(Clone)]
pub struct StarboundLuaApi {
    contract: LuaApiContract,
    root: StarboundRootHost,
}

impl StarboundLuaApi {
    pub fn from_item_database(items: &ItemDatabase) -> Self {
        Self {
            contract: items.lua_api_contract(),
            root: StarboundRootHost::bootstrap(StarboundBaseHost::from_item_database(
                items,
            )),
        }
    }

    pub fn from_shared_items(items: Arc<ItemDatabase>) -> Self {
        Self {
            contract: items.lua_api_contract(),
            root: StarboundRootHost::bootstrap(StarboundBaseHost::from_shared_items(items)),
        }
    }

    /// Full base API for normal gameplay contexts after the process-wide
    /// `RustRoot` has compiled its immutable gameplay databases.
    pub fn from_rust_root(root: &crate::root::RustRoot) -> Self {
        let items = Arc::clone(root.items());
        Self {
            contract: items.lua_api_contract(),
            root: StarboundRootHost::gameplay(StarboundGameplayHost::new(root)),
        }
    }

    pub const fn contract(&self) -> LuaApiContract {
        self.contract
    }

    pub(crate) fn root_host(&self) -> StarboundRootHost {
        self.root.clone()
    }

    pub(crate) fn module_cache(&self) -> Arc<crate::starbound_lua::require::AssetLuaModuleCache> {
        let host = self.root_host();
        Arc::clone(host.modules())
    }

    /// Install the API common to every Starbound gameplay/content context.
    /// Context-specific namespaces (`world`, `object`, `player`, ... ) are
    /// composed afterwards by their authoritative owner.
    #[cfg(feature = "cpplua")]
    pub fn install_base(&self, lua: &mlua::Lua) -> anyhow::Result<()> {
        use crate::{
            starbound_lua::require::install_owned_asset_require,
            starbound_lua::{
                json::install_json_helpers,
                root::install_root_api,
                utility::install_utility_api,
            },
        };

        install_json_helpers(lua)?;
        install_utility_api(lua)?;
        install_root_api(lua, self.root.clone())?;
        install_owned_asset_require(lua, self.module_cache())?;

        // The public callback *contract* for Vanilla/OpenSB/xSB is checked
        // in dialect_manifest.rs.  Handler coverage is intentionally separate:
        // callbacks are exposed only when implemented rather than being faked with
        // nil-returning stubs.  Context overlays progressively install the fork
        // extensions allowed by this contract.
        tracing::debug!(
            dialect = self.contract.dialect_name(),
            source_version = self.contract.capabilities().implementation_version,
            audited_callbacks = self.contract.capabilities().callback_registrations,
            "installed canonical Starbound base Lua API"
        );
        Ok(())
    }
}
