use crate::{
    plugin::host::PluginHostHandle,
    scripting::backend::LuaBackend,
    world::w2::W2Services,
};
use anyhow::{bail, Result};
use serde_json::Value as JsonValue;
use std::{path::Path, sync::Arc};

/// One server-plugin Lua state.
///
/// Plugins and Starbound gameplay/content scripts share the same selected VM
/// implementation. They deliberately do *not* share API namespaces or Lua
/// states: gameplay scripts receive Starbound callbacks, while plugins receive
/// only the Flux `flux.*` surface.
#[derive(Clone)]
pub enum LuaState {
    #[cfg(feature = "rustlua")]
    Rust(super::lua_runtime_luars::LuaState),
    #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
    Mlua {
        backend: LuaBackend,
        state: super::lua_runtime_mlua::LuaState,
    },
}

impl LuaState {
    #[allow(clippy::too_many_arguments)]
    pub fn load_plugin(
        backend: LuaBackend,
        name: impl Into<Arc<str>>,
        source_root: &Path,
        data_root: &Path,
        entry: &Path,
        host: PluginHostHandle,
        allow_network: bool,
        network_timeout_millis: u64,
        network_max_response_bytes: usize,
        world_w2: W2Services,
        permissions: Vec<String>,
    ) -> Result<Self> {
        match backend {
            LuaBackend::RustLua => {
                #[cfg(feature = "rustlua")]
                {
                    Ok(Self::Rust(super::lua_runtime_luars::LuaState::load_plugin(
                        name,
                        source_root,
                        data_root,
                        entry,
                        host,
                        allow_network,
                        network_timeout_millis,
                        network_max_response_bytes,
                        world_w2,
                        permissions,
                    )?))
                }
                #[cfg(not(feature = "rustlua"))]
                {
                    let _ = (name, source_root, data_root, entry, host, allow_network,
                        network_timeout_millis, network_max_response_bytes, world_w2, permissions);
                    bail!("PluginAPI selected rustlua, but Cargo feature 'rustlua' is not compiled")
                }
            }
            LuaBackend::PucLua | LuaBackend::SuperfastLua => {
                #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
                {
                    Ok(Self::Mlua {
                        backend,
                        state: super::lua_runtime_mlua::LuaState::load_plugin(
                            name,
                            source_root,
                            data_root,
                            entry,
                            host,
                            allow_network,
                            network_timeout_millis,
                            network_max_response_bytes,
                            world_w2,
                            permissions,
                        )?,
                    })
                }
                #[cfg(not(any(feature = "cpplua", feature = "superfast-lua")))]
                {
                    let _ = (name, source_root, data_root, entry, host, allow_network,
                        network_timeout_millis, network_max_response_bytes, world_w2, permissions);
                    bail!("PluginAPI selected {}, but its mlua VM feature is not compiled", backend.name())
                }
            }
            LuaBackend::Pluto => bail!(
                "PluginAPI must use the same Lua VM as gameplay, but the Pluto PluginAPI adapter is not implemented yet; select rustlua/cpplua/superfast-lua or disable plugin execution"
            ),
            LuaBackend::NativeBridge => bail!(
                "PluginAPI cannot execute inside the legacy native Starbound bridge; select a Flux-owned Lua backend or disable plugin execution"
            ),
        }
    }

    pub async fn call_json_hook(
        &self,
        function_name: &str,
        input: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        let result = match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(state) => state.call_json_hook(function_name, input).await,
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { state, .. } => state.call_json_hook(function_name, input).await,
        };
        self.record_error(function_name, &result);
        result
    }

    pub fn call_json_hook_sync(
        &self,
        function_name: &str,
        input: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        let result = match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(state) => state.call_json_hook_sync(function_name, input),
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { state, .. } => state.call_json_hook_sync(function_name, input),
        };
        self.record_error(function_name, &result);
        result
    }

    pub async fn notify_json_hook(
        &self,
        function_name: &str,
        input: &JsonValue,
    ) -> Result<bool> {
        let result = match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(state) => state.notify_json_hook(function_name, input).await,
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { state, .. } => state.notify_json_hook(function_name, input).await,
        };
        self.record_error(function_name, &result);
        result
    }

    pub async fn call_command(
        &self,
        function_name: &str,
        context: &JsonValue,
    ) -> Result<Option<JsonValue>> {
        let result = match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(state) => state.call_command(function_name, context).await,
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { state, .. } => state.call_command(function_name, context).await,
        };
        self.record_error(function_name, &result);
        result
    }

    fn record_error<T>(&self, operation: &str, result: &Result<T>) {
        if let Err(error) = result {
            let message = format!("{operation}: {error:#}");
            crate::starbound_lua::gameplay::report::record_error(
                crate::starbound_lua::gameplay::report::classify_error(&message),
                "Plugin",
                self.name(),
                &message,
            );
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(_) => "rustlua",
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { backend, .. } => backend.name(),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            #[cfg(feature = "rustlua")]
            Self::Rust(state) => state.name(),
            #[cfg(any(feature = "cpplua", feature = "superfast-lua"))]
            Self::Mlua { state, .. } => state.name(),
        }
    }
}
