use crate::scripting::engine::{
    LuaChunk, LuaCompatibilityTier, LuaEngine, LuaEngineDescriptor,
};
use anyhow::{Context, Result};
use mlua::{Compiler, Lua};

/// In-process Luau backend.
///
/// This intentionally does not use a helper process: gameplay callbacks are
/// latency-sensitive and cross-process JSON IPC would defeat most of the VM
/// performance benefit. A state is created and used on its authoritative
/// context/world thread.
pub struct SuperfastLuaEngine {
    lua: Lua,
}

pub const fn descriptor() -> LuaEngineDescriptor {
    LuaEngineDescriptor {
        id: "superfast-lua",
        implementation: "in-process Luau via mlua",
        language: "Luau (Lua 5.1-derived; Starbound 5.3 compatibility layer required)",
        pure_rust: false,
        jit: cfg!(any(target_arch = "x86_64", target_arch = "aarch64")),
        tier: LuaCompatibilityTier::Experimental,
    }
}

impl SuperfastLuaEngine {
    pub fn new() -> Result<Self> {
        let lua = Lua::new();
        lua.set_compiler(
            Compiler::new()
                .set_optimization_level(2)
                .set_debug_level(1)
                .set_type_info_level(1),
        );
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        lua.enable_jit(true);
        Ok(Self { lua })
    }
}

impl LuaEngine for SuperfastLuaEngine {
    fn descriptor(&self) -> LuaEngineDescriptor {
        descriptor()
    }

    fn execute(&mut self, chunk: LuaChunk<'_>) -> Result<()> {
        self.lua
            .load(chunk.source)
            .exec()
            .with_context(|| format!("Luau error in {}", chunk.name))
    }

    fn evaluate_integer(&mut self, chunk: LuaChunk<'_>) -> Result<i64> {
        self.lua
            .load(chunk.source)
            .eval::<i64>()
            .with_context(|| format!("Luau error in {}", chunk.name))
    }

    fn collect_garbage(&mut self) -> Result<()> {
        self.lua.gc_collect().context("Luau garbage collection failed")
    }
}
