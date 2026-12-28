#[cfg(feature = "cpplua")]
mod cpplua;
#[cfg(feature = "rustlua")]
mod rust;
#[cfg(feature = "superfast-lua")]
mod superfast;

use crate::{
    config::LuaConfig,
    scripting::engine::{LuaCompatibilityTier, LuaEngine, LuaEngineDescriptor},
    starbound_lua::{base::StarboundLuaApi, dialect::LuaApiContract},
};
use anyhow::{bail, Context, Result};

/// Lua VM implementation. This is deliberately orthogonal to
/// `starbound_lua::dialect::LuaApiDialect`: Vanilla/OpenStarbound/xStarbound
/// choose the Starbound-visible API contract, while this enum chooses the VM
/// that executes that contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuaBackend {
    /// Existing native Vanilla gameplay bridge. No Flux-owned Lua VM is created.
    NativeBridge,
    /// Pure-Rust `luars` VM. This is the default Flux gameplay VM.
    RustLua,
    /// PUC-Rio Lua 5.3 through `mlua`. Optional Lua-5.3-compatible backend.
    PucLua,
    /// Luau optimized interpreter + optional native codegen/JIT.
    SuperfastLua,
    /// xStarbound's Lua 5.4-based Pluto language runtime.
    Pluto,
}

impl LuaBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::NativeBridge => "vanilla",
            Self::RustLua => "rustlua",
            Self::PucLua => "cpplua",
            Self::SuperfastLua => "superfast-lua",
            Self::Pluto => "pluto",
        }
    }

    pub fn descriptor(self) -> LuaEngineDescriptor {
        match self {
            Self::NativeBridge => LuaEngineDescriptor {
                id: "vanilla",
                implementation: "Vanilla native gameplay bridge",
                language: "Starbound Lua",
                pure_rust: false,
                jit: false,
                tier: LuaCompatibilityTier::NativeBridge,
            },
            Self::RustLua => {
                #[cfg(feature = "rustlua")]
                {
                    rust::descriptor()
                }
                #[cfg(not(feature = "rustlua"))]
                {
                    unavailable_descriptor("rustlua", "luars", "Lua", true, false)
                }
            }
            Self::PucLua => {
                #[cfg(feature = "cpplua")]
                {
                    cpplua::descriptor()
                }
                #[cfg(not(feature = "cpplua"))]
                {
                    unavailable_descriptor(
                        "cpplua",
                        "mlua + PUC-Rio Lua",
                        "Lua 5.3",
                        false,
                        false,
                    )
                }
            }
            Self::SuperfastLua => {
                #[cfg(feature = "superfast-lua")]
                {
                    superfast::descriptor()
                }
                #[cfg(not(feature = "superfast-lua"))]
                {
                    unavailable_descriptor(
                        "superfast-lua",
                        "Luau",
                        "Luau (Lua 5.1-derived)",
                        false,
                        true,
                    )
                }
            }
            Self::Pluto => {
                {
                    unavailable_descriptor(
                        "pluto",
                        "xStarbound Pluto",
                        "Lua 5.4 + Pluto",
                        false,
                        false,
                    )
                }
            }
        }
    }

    pub fn create_engine(self) -> Result<Option<Box<dyn LuaEngine>>> {
        match self {
            Self::NativeBridge => Ok(None),
            Self::RustLua => {
                #[cfg(feature = "rustlua")]
                {
                    Ok(Some(Box::new(rust::LuarsEngine::new()?)))
                }
                #[cfg(not(feature = "rustlua"))]
                {
                    bail!("Lua backend 'rustlua' was not compiled; enable Cargo feature 'rustlua'")
                }
            }
            Self::PucLua => {
                #[cfg(feature = "cpplua")]
                {
                    Ok(Some(Box::new(cpplua::PucLuaEngine::new()?)))
                }
                #[cfg(not(feature = "cpplua"))]
                {
                    bail!("Lua backend 'cpplua' was not compiled; enable Cargo feature 'cpplua'")
                }
            }
            Self::SuperfastLua => {
                #[cfg(feature = "superfast-lua")]
                {
                    Ok(Some(Box::new(superfast::SuperfastLuaEngine::new()?)))
                }
                #[cfg(not(feature = "superfast-lua"))]
                {
                    bail!("Lua backend 'superfast-lua' was not compiled; enable Cargo feature 'superfast-lua'")
                }
            }
            Self::Pluto => {
                {
                    bail!("Lua backend 'pluto' was not compiled; enable Cargo feature 'pluto'")
                }
            }
        }
    }


    /// Create a VM with the canonical Starbound base environment already
    /// installed. This is the only constructor gameplay contexts should use;
    /// a plain `create_engine` is reserved for backend probes/tooling.
    pub fn create_starbound_engine(
        self,
        api: &StarboundLuaApi,
    ) -> Result<Option<Box<dyn LuaEngine>>> {
        match self {
            Self::NativeBridge => Ok(None),
            Self::RustLua => {
                #[cfg(feature = "rustlua")]
                {
                    Ok(Some(Box::new(rust::LuarsEngine::new_starbound(api)?)))
                }
                #[cfg(not(feature = "rustlua"))]
                {
                    bail!("Lua backend 'rustlua' was not compiled; enable Cargo feature 'rustlua'")
                }
            }
            Self::PucLua => {
                #[cfg(feature = "cpplua")]
                {
                    Ok(Some(Box::new(cpplua::PucLuaEngine::new_starbound(api)?)))
                }
                #[cfg(not(feature = "cpplua"))]
                {
                    bail!("Lua backend 'cpplua' was not compiled; enable Cargo feature 'cpplua'")
                }
            }
            Self::SuperfastLua => bail!(
                "Starbound base host composition is not implemented for superfast-lua yet; use rustlua/cpplua or keep this backend experimental"
            ),
            Self::Pluto => bail!(
                "Starbound base host composition is not implemented for Pluto yet; xStarbound Pluto remains experimental until its host adapter is wired"
            ),
        }
    }

    pub fn probe(self) -> Result<()> {
        let Some(mut engine) = self.create_engine()? else {
            return Ok(());
        };
        engine
            .self_test()
            .with_context(|| format!("{} Lua backend self-test failed", self.name()))
    }
}

pub struct LuaBackendSelector;

impl LuaBackendSelector {
    pub fn select(config: &LuaConfig, contract: LuaApiContract) -> Result<LuaBackend> {
        let requested = config.backend.trim().to_ascii_lowercase();
        let backend = match requested.as_str() {
            "vanilla" | "native" | "native-bridge" | "native_bridge" => {
                bail!("Lua backend 'vanilla' (native bridge) was removed in 0.38; use auto, rustlua, superfast-lua, cpplua or pluto")
            }
            "auto" => {
                // xStarbound uses Pluto as its Lua engine, not only for files
                // ending in `.pluto`. Its explicit null sentinel also relies on
                // Pluto's VM-level falsy semantics, which cannot be reproduced
                // exactly by an ordinary Lua VM. Therefore exact xSB auto mode
                // is a hard Pluto requirement. Vanilla/OpenSB still prefer the
                // pure-Rust VM.
                if contract.requires_pluto_vm_for_exact_semantics() {
                    ensure_feature("pluto", false)?;
                    tracing::info!("auto selected Pluto for the xStarbound Lua dialect");
                    LuaBackend::Pluto
                } else if cfg!(feature = "rustlua") {
                    tracing::info!("auto selected the default pure-Rust Starbound gameplay Lua backend");
                    LuaBackend::RustLua
                } else if cfg!(feature = "cpplua") {
                    tracing::warn!("auto fell back to PUC-Rio Lua 5.3 because rustlua was not compiled");
                    LuaBackend::PucLua
                } else if cfg!(feature = "superfast-lua") {
                    tracing::warn!("auto selected Luau because it is the only compiled gameplay Lua backend; language parity must be qualified per mod set");
                    LuaBackend::SuperfastLua
                } else {
                    bail!("Starbound gameplay Lua auto selection requires rustlua, cpplua, superfast-lua or pluto (for xStarbound)")
                }
            }
            "rustlua" | "luars" | "rust" | "pure-rust" | "pure_rust" => {
                ensure_feature("rustlua", cfg!(feature = "rustlua"))?;
                LuaBackend::RustLua
            }
            "cpplua" | "puc-lua" | "puc_lua" | "clua" | "mlua" | "c-lua" | "c_lua"
            | "lua53" | "lua-5.3" => {
                ensure_feature("cpplua", cfg!(feature = "cpplua"))?;
                LuaBackend::PucLua
            }
            "superfast-lua" | "superfastlua" | "superfast" | "luau" | "jit" => {
                ensure_feature("superfast-lua", cfg!(feature = "superfast-lua"))?;
                LuaBackend::SuperfastLua
            }
            "pluto" | "xsb-pluto" | "xstarbound-pluto" => {
                ensure_feature("pluto", false)?;
                LuaBackend::Pluto
            }
            other => bail!(
                "unsupported Starbound Lua backend '{other}'; expected auto, vanilla, rustlua, cpplua, superfast-lua, or pluto"
            ),
        };

        if contract.requires_pluto_vm_for_exact_semantics()
            && backend != LuaBackend::Pluto
        {
            tracing::warn!(
                dialect = contract.dialect_name(),
                backend = backend.name(),
                "explicit non-Pluto backend selected for xStarbound; this is a compatibility experiment, not exact xStarbound VM semantics"
            );
        }
        Ok(backend)
    }
}

fn ensure_feature(feature: &str, compiled: bool) -> Result<()> {
    if compiled {
        Ok(())
    } else {
        bail!("requested Lua backend was not compiled; enable Cargo feature '{feature}'")
    }
}

#[allow(dead_code)]
const fn unavailable_descriptor(
    id: &'static str,
    implementation: &'static str,
    language: &'static str,
    pure_rust: bool,
    jit: bool,
) -> LuaEngineDescriptor {
    LuaEngineDescriptor {
        id,
        implementation,
        language,
        pure_rust,
        jit,
        tier: LuaCompatibilityTier::Experimental,
    }
}
