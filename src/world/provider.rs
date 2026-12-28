//! Leftover interface of the place for another gameplay engine; none is included, so it never loads.

use crate::config::ProviderConfig;
use crate::{entity::{EntityCreate, EntityType}, world::runtime::RustWorldRuntime};
use anyhow::{bail, Result};
use std::sync::Arc;


// Uniform façade used by WorldActor/W2Services.  The zero-feature build keeps
// the type but cannot accidentally enable native gameplay at runtime.
pub(crate) enum NativeRequest {
    Spawn { kind: String, seed: u64, position: crate::game::Vec2<f32>, parameters: serde_json::Value, level: f32 },
    Remove(i32),
    Bounds { key: (String, u64, String), parameters: serde_json::Value },
}

pub struct RuntimeFacade {
}

pub struct WorldFacade {
}

impl RuntimeFacade {
    pub fn load_if_enabled(config: &ProviderConfig) -> Result<Option<Arc<Self>>> {
        if !config.enabled { return Ok(None); }
        {
            bail!("Flux has no external gameplay provider");
        }
    }

    pub fn set_lifecycle(&self, service: Arc<crate::world::player_lifecycle::LifecycleStore>) -> Result<()> {
        let _ = service;
        Ok(())
    }
    pub fn set_sessions(&self, sessions: crate::session::SessionHub) -> Result<()> {
        let _ = sessions;
        Ok(())
    }
    pub fn create_world(self: &Arc<Self>, world: &mut RustWorldRuntime) -> Result<WorldFacade> {
        {
            let _ = world;
            bail!("provider support is not compiled into this binary");
        }
    }
}

impl WorldFacade {
        pub fn combat(&mut self, world: &mut RustWorldRuntime, operation: u32, request: &serde_json::Value,
        lua: Option<&mut crate::gameplay_lua::WorldGameplayLuaRuntime>) -> Result<bool> {
        { let _ = (world, operation, request, lua); bail!("CPS-0901: no native combat"); }
    }

    pub fn spawn_monster(&mut self, world: &mut RustWorldRuntime, kind: &str, seed: u64, position: crate::game::Vec2<f32>) -> Result<crate::entity::EntityHandle> {
        { let _ = (world, kind, seed, position); bail!("CPS-0901: provider support not compiled"); }
    }
    pub fn persist(&mut self, world: &mut RustWorldRuntime) -> Result<()> {
        { let _ = world; bail!("CPS-0901: provider support not compiled"); }
    }

    pub fn tick(&mut self, world: &mut RustWorldRuntime, steps: u32, lua: Option<&mut crate::gameplay_lua::WorldGameplayLuaRuntime>) -> Result<()> {
        { let _ = (world, steps, lua); bail!("provider support is not compiled into this binary"); }
    }

    pub fn attach_client(&mut self,id:u64)->Result<()> {
        {let _=id;Ok(())}
    }
    pub fn forget_client(&mut self,id:u64) {
        let _=id;
    }
    pub fn validate_player_destroy(&self,id:i32,death:bool)->Result<()> {
        {let _=(id,death);Ok(())}
    }
    pub fn commit_player(&mut self, world: &mut RustWorldRuntime, id: i32) -> Result<()> {
        {let _=(world,id);bail!("provider support not compiled")}
    }
    pub fn load_player_slave(&mut self, world: &mut RustWorldRuntime, create: &EntityCreate, owner:u64) -> Result<()> {
        { let _ = (world, create); bail!("provider support is not compiled into this binary"); }
    }

    pub fn apply_entity_delta(&mut self, world: &mut RustWorldRuntime, entity_id: i32, state: &[u8]) -> Result<()> {
        { let _ = (world, entity_id, state); bail!("provider support is not compiled into this binary"); }
    }

    pub fn remove_entity(&mut self, world: &mut RustWorldRuntime, entity_id: i32, call_destroy: bool) -> Result<()> {
        { let _ = (world, entity_id, call_destroy); bail!("provider support is not compiled into this binary"); }
    }

    pub fn entity_exists(&mut self, world: &mut RustWorldRuntime, entity_id: i32) -> Result<bool> {
        { let _ = (world, entity_id); bail!("provider support is not compiled into this binary"); }
    }
}

pub type ProviderRuntimeHandle = RuntimeFacade;
pub type ProviderWorldHandle = WorldFacade;

