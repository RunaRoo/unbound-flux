use anyhow::Result;

/// Source unit submitted to a Lua engine.
///
/// The engine layer deliberately knows nothing about Starbound worlds, entities,
/// plugins, or the Mod API. Those are installed by higher runtime layers.
#[derive(Debug, Clone, Copy)]
pub struct LuaChunk<'a> {
    pub name: &'a str,
    pub source: &'a str,
}

impl<'a> LuaChunk<'a> {
    pub const fn new(name: &'a str, source: &'a str) -> Self {
        Self { name, source }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuaCompatibilityTier {
    NativeBridge,
    Reference,
    Experimental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LuaEngineDescriptor {
    pub id: &'static str,
    pub implementation: &'static str,
    pub language: &'static str,
    pub pure_rust: bool,
    /// Whether this backend can execute generated native machine code.
    pub jit: bool,
    pub tier: LuaCompatibilityTier,
}

/// Backend-neutral execution contract used by the game-mod runtime.
///
/// This trait is intentionally small. Starbound API registration, lifecycle,
/// compatibility translation, and world ownership live above this boundary.
/// A backend may therefore be replaced without leaking `luars`, `mlua`, or
/// Luau-specific values into Mod API code.

/// Thread-affinity token for one Lua state/context. Starbound gameplay Lua is
/// intentionally local to the authority that owns the surrounding state. A
/// World-owned runtime therefore executes on the WorldActor thread instead of
/// hopping through a global Lua worker pool.
#[derive(Debug, Clone)]
pub struct LuaThreadAffinity {
    owner: std::thread::ThreadId,
    label: String,
}

impl LuaThreadAffinity {
    pub fn capture(label: impl Into<String>) -> Self {
        Self { owner: std::thread::current().id(), label: label.into() }
    }

    pub fn assert_current(&self) -> Result<()> {
        let current = std::thread::current().id();
        anyhow::ensure!(
            current == self.owner,
            "Lua context '{}' is thread-affine and was invoked from a non-owner thread",
            self.label
        );
        Ok(())
    }
}

pub trait LuaEngine {
    fn descriptor(&self) -> LuaEngineDescriptor;

    fn execute(&mut self, chunk: LuaChunk<'_>) -> Result<()>;

    fn evaluate_integer(&mut self, chunk: LuaChunk<'_>) -> Result<i64>;

    fn collect_garbage(&mut self) -> Result<()>;

    fn self_test(&mut self) -> Result<()> {
        let answer = self.evaluate_integer(LuaChunk::new(
            "@flux/backend-self-test.lua",
            "return 6 * 7",
        ))?;
        anyhow::ensure!(answer == 42, "Lua backend self-test returned {answer}, expected 42");
        self.collect_garbage()
    }
}
