use crate::{
    scripting::engine::{LuaChunk, LuaCompatibilityTier, LuaEngine, LuaEngineDescriptor},
    starbound_lua::base::StarboundLuaApi,
};
use anyhow::{Context, Result};
use mlua::Lua;

pub struct PucLuaEngine {
    lua: Lua,
}

pub const fn descriptor() -> LuaEngineDescriptor {
    LuaEngineDescriptor {
        id: "cpplua",
        implementation: "mlua + vendored PUC-Rio Lua 5.3",
        language: "Lua 5.3 (Vanilla language family)",
        pure_rust: false,
        jit: false,
        tier: LuaCompatibilityTier::Reference,
    }
}

impl PucLuaEngine {
    pub fn new() -> Result<Self> {
        Ok(Self { lua: Lua::new() })
    }

    pub fn new_starbound(api: &StarboundLuaApi) -> Result<Self> {
        let engine = Self::new()?;
        api.install_base(&engine.lua)
            .context("install canonical Starbound base API into PUC Lua")?;
        Ok(engine)
    }
}

impl LuaEngine for PucLuaEngine {
    fn descriptor(&self) -> LuaEngineDescriptor {
        descriptor()
    }

    fn execute(&mut self, chunk: LuaChunk<'_>) -> Result<()> {
        self.lua
            .load(chunk.source)
            .set_name(chunk.name)
            .exec()
            .with_context(|| format!("PUC-Rio Lua error in {}", chunk.name))
    }

    fn evaluate_integer(&mut self, chunk: LuaChunk<'_>) -> Result<i64> {
        self.lua
            .load(chunk.source)
            .set_name(chunk.name)
            .eval::<i64>()
            .with_context(|| format!("PUC-Rio Lua error in {}", chunk.name))
    }

    fn collect_garbage(&mut self) -> Result<()> {
        self.lua.gc_collect().context("PUC-Rio Lua garbage collection failed")
    }
}
