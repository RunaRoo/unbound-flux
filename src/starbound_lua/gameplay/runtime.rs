use crate::{
    config::LuaConfig,
    starbound_lua::gameplay::{
        context::{ModCallContext, ModScriptState},
        host::ModHostServicesMut,
        types::{ModApiError, ScriptIdentity},
    },
    scripting::{
        backend::{LuaBackend, LuaBackendSelector},
        engine::{LuaChunk, LuaEngine, LuaEngineDescriptor, LuaThreadAffinity},
        value::ScriptValue,
    },
    starbound_lua::{
        api::ContextApiRegistry,
        base::StarboundLuaApi,
        dialect::LuaApiContract,
    },
};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::sync::Arc;

/// Factory for per-world/per-context Starbound gameplay Lua runtimes.
///
/// The factory is cheap to clone and thread-safe: it owns immutable backend/API
/// policy plus Arc-backed Starbound base host services. Actual Lua states are
/// created on, and remain owned by, their authoritative world/script thread.
/// Plugin Lua states are not reachable from this type.
#[derive(Clone)]
pub struct StarboundLuaRuntimeFactory {
    backend: LuaBackend,
    api_contract: LuaApiContract,
    api: ContextApiRegistry,
    base_api: StarboundLuaApi,
}

impl StarboundLuaRuntimeFactory {
    pub fn initialize(config: &LuaConfig, root: Arc<crate::root::RustRoot>) -> Result<Self> {
        let api_contract = LuaApiContract::from_lua_config(config)
            .map_err(anyhow::Error::msg)
            .context("resolve Starbound Lua API dialect")?;
        let backend = LuaBackendSelector::select(config, api_contract)?;

        // Fail at startup if an explicitly selected backend cannot initialize.
        // The probe VM is immediately dropped; authoritative states are created
        // later by world/context owners through `create_runtime`.
        backend.probe()?;

        // xStarbound can mix ordinary Lua and Pluto assets. Keep the user's
        // selected/default Lua backend for `.lua`, but probe the optional
        // Pluto runtime up front so `.pluto` contexts can be routed without a
        // process-global VM switch.

        tracing::info!(
            dialect = api_contract.dialect_name(),
            source_version = api_contract.capabilities().implementation_version,
            callbacks = api_contract.capabilities().callback_registrations,
            language = api_contract.language().name(),
            backend = backend.name(),
            "initialized Starbound Lua contract"
        );

        let base_api = StarboundLuaApi::from_rust_root(root.as_ref());
        if let Some(mut engine) = backend.create_starbound_engine(&base_api)? {
            let qualification = engine
                .evaluate_integer(LuaChunk::new(
                    "@flux/starbound-base-qualification.lua",
                    "return type(root) == 'table' and type(sb) == 'table' and type(require) == 'function' and type(root.createTreasure) == 'function' and 42 or 0",
                ))
                .context("qualify canonical Starbound base Lua environment")?;
            anyhow::ensure!(
                qualification == 42,
                "Starbound base Lua environment qualification returned {qualification}, expected 42"
            );
        }
        Ok(Self {
            backend,
            api_contract,
            api: ContextApiRegistry::standard(),
            base_api,
        })
    }

    pub fn backend(&self) -> LuaBackend {
        self.backend
    }

    pub fn descriptor(&self) -> LuaEngineDescriptor {
        self.backend.descriptor()
    }

    pub fn api_contract(&self) -> LuaApiContract {
        self.api_contract
    }

    pub fn api(&self) -> &ContextApiRegistry {
        &self.api
    }

    /// True only when the selected runtime currently executes authoritative
    /// Starbound gameplay scripts. Alternative VMs remain qualification
    /// backends until the complete host API is installed into each VM and the
    /// corresponding callbacks pass stock-asset and gameplay regression gates.
    pub fn is_authoritative(&self) -> bool {
        matches!(self.backend, LuaBackend::NativeBridge)
    }

    pub fn create_engine(&self) -> Result<Option<Box<dyn LuaEngine>>> {
        self.backend.create_starbound_engine(&self.base_api)
    }

    /// Resolve the VM for one script asset. API dialect and VM remain
    /// orthogonal, but xStarbound `.pluto` source has a hard language/runtime
    /// requirement. This allows a Rust-Lua-default server to execute normal
    /// xSB `.lua` scripts in Rust while routing only Pluto assets to Pluto.
    pub fn backend_for_asset(&self, asset_path: &str) -> Result<LuaBackend> {
        if self.api_contract.requires_pluto(asset_path) {
            bail!(
                "Starbound Lua dialect {} accepts Pluto asset '{}', but this Flux build has no Pluto VM",
                self.api_contract.dialect_name(),
                asset_path
            );
        }
        Ok(self.backend)
    }

    pub fn create_runtime(
        &self,
        identity: ScriptIdentity,
        config: JsonValue,
        storage: ScriptValue,
    ) -> Result<StarboundScriptRuntime> {
        let mut state = ModScriptState::default();
        state.config = config;
        state.storage = storage;
        let backend = self.backend_for_asset(&identity.asset_path)?;
        Ok(StarboundScriptRuntime {
            engine: backend.create_starbound_engine(&self.base_api)?,
            backend,
            api: self.api.clone(),
            api_contract: self.api_contract,
            affinity: LuaThreadAffinity::capture(format!(
                "{}:{}", identity.context.name(), identity.asset_path
            )),
            identity,
            state,
        })
    }
}

/// One isolated Starbound script runtime owned by a world/context thread.
///
/// The concrete Lua backend is private. `ContextApiRegistry` describes only
/// context-specific host dispatch; canonical `root` / `sb` semantics live in
/// `StarboundLuaApi`. Host implementations see only typed service requests.
pub struct StarboundScriptRuntime {
    engine: Option<Box<dyn LuaEngine>>,
    backend: LuaBackend,
    api: ContextApiRegistry,
    api_contract: LuaApiContract,
    affinity: LuaThreadAffinity,
    identity: ScriptIdentity,
    state: ModScriptState,
}

impl StarboundScriptRuntime {
    pub fn backend(&self) -> LuaBackend {
        self.backend
    }

    pub fn identity(&self) -> &ScriptIdentity {
        &self.identity
    }

    pub fn state(&self) -> &ModScriptState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut ModScriptState {
        &mut self.state
    }

    pub fn engine_mut(&mut self) -> Result<Option<&mut (dyn LuaEngine + '_)>> {
        self.affinity.assert_current()?;
        Ok(match self.engine.as_mut() {
            Some(engine) => Some(engine.as_mut()),
            None => None,
        })
    }

    /// Invoke a backend-neutral Starbound context API function. VM adapters use this exact
    /// path when exposing Lua globals; tests and native migration adapters can
    /// use it directly without constructing backend-specific values.
    pub fn dispatch<'a>(
        &'a mut self,
        services: ModHostServicesMut<'a>,
        qualified_name: &str,
        arguments: &[ScriptValue],
    ) -> Result<ScriptValue, ModApiError> {
        self.affinity.assert_current().map_err(|error| {
            ModApiError::new(
                crate::starbound_lua::gameplay::types::ModApiErrorKind::InvalidContext,
                error.to_string(),
            )
        })?;
        let mut context = ModCallContext {
            identity: &self.identity,
            api_contract: self.api_contract,
            state: &mut self.state,
            services,
        };
        self.api.dispatch(qualified_name, &mut context, arguments)
    }
}
