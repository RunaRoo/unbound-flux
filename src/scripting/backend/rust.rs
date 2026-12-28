use crate::{
    scripting::engine::{LuaChunk, LuaCompatibilityTier, LuaEngine, LuaEngineDescriptor},
    starbound_lua::base::StarboundLuaApi,
};
use anyhow::{anyhow, Context, Result};
use luars::{Lua, LuaApi, SafeOption, Stdlib};

pub struct LuarsEngine {
    lua: Lua,
}

pub const fn descriptor() -> LuaEngineDescriptor {
    LuaEngineDescriptor {
        id: "rustlua",
        implementation: "luars",
        language: "Lua 5.5 with Flux Starbound compatibility layer",
        pure_rust: true,
        jit: false,
        tier: LuaCompatibilityTier::Experimental,
    }
}

impl LuarsEngine {
    pub fn new() -> Result<Self> {
        let mut lua = Lua::new(SafeOption::default());
        lua.open_stdlib(Stdlib::All)
            .map_err(|error| anyhow!("open luars standard libraries: {error:?}"))?;
        Ok(Self { lua })
    }

    pub fn new_starbound(api: &StarboundLuaApi) -> Result<Self> {
        let mut engine = Self::new()?;
        crate::starbound_lua::luars::install_gameplay_base(
            &mut engine.lua,
            api.root_host(),
        )
        .context("install canonical Starbound base API into RustLua")?;
        Ok(engine)
    }
}

impl LuaEngine for LuarsEngine {
    fn descriptor(&self) -> LuaEngineDescriptor {
        descriptor()
    }

    fn execute(&mut self, chunk: LuaChunk<'_>) -> Result<()> {
        self.lua
            .load(chunk.source)
            .exec()
            .map_err(|error| anyhow!("luars error in {}: {error:?}", chunk.name))
    }

    fn evaluate_integer(&mut self, chunk: LuaChunk<'_>) -> Result<i64> {
        self.lua
            .load(chunk.source)
            .eval::<i64>()
            .map_err(|error| anyhow!("luars error in {}: {error:?}", chunk.name))
            .with_context(|| format!("evaluate integer chunk {}", chunk.name))
    }

    fn collect_garbage(&mut self) -> Result<()> {
        self.lua
            .collect_garbage()
            .map_err(|error| anyhow!("luars garbage collection failed: {error:?}"))
    }
}
