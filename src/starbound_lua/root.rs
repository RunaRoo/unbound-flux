//! Canonical Vanilla `root` namespace adapter.
//!
//! Gameplay semantics live in `starbound_lua::host::StarboundRootHost`.
//! This file is only the PUC-Lua/mlua value adapter, so the RustLua and C-Lua
//! backends cannot maintain independent implementations of `root.generateName`
//! or other callbacks again.

use crate::starbound_lua::{
    host::StarboundRootHost,
    json::{json_to_lua, lua_to_json},
};
use mlua::{Lua, MultiValue};

pub fn install_root_api(lua: &Lua, host: StarboundRootHost) -> mlua::Result<()> {
    let root = lua.create_table()?;
    for &callback in host.callbacks() {
        let host = host.clone();
        root.set(
            callback,
            lua.create_function(move |lua, values: MultiValue| {
                let arguments = values
                    .into_iter()
                    .map(lua_to_json)
                    .collect::<mlua::Result<Vec<_>>>()?;
                let output = host
                    .call_root(callback, &arguments)
                    .map_err(mlua::Error::external)?;
                json_to_lua(lua, &output)
            })?,
        )?;
    }
    lua.globals().set("root", root)
}

#[cfg(test)]
mod tests {
    use crate::starbound_lua::{
        host::{BOOTSTRAP_ROOT_CALLBACKS, IMPLEMENTED_ROOT_CALLBACKS},
        manifest::VANILLA_ROOT_CALLBACKS,
    };

    #[test]
    fn every_implemented_root_callback_is_a_real_vanilla_callback() {
        for callback in IMPLEMENTED_ROOT_CALLBACKS {
            assert!(VANILLA_ROOT_CALLBACKS.contains(callback), "{callback}");
        }
    }

    #[test]
    fn bootstrap_root_is_a_strict_subset_of_gameplay_root() {
        assert!(BOOTSTRAP_ROOT_CALLBACKS.len() < IMPLEMENTED_ROOT_CALLBACKS.len());
        for callback in BOOTSTRAP_ROOT_CALLBACKS {
            assert!(IMPLEMENTED_ROOT_CALLBACKS.contains(callback), "{callback}");
        }
    }
}
