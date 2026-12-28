use super::{
    ai::EntityBrain,
    movement::{ActorMovementProfile, MovementRuntimeState},
    status::StatusControllerState,
    EntityType, SERVER_CONNECTION_ID,
};
use crate::{game::{EntityId, Vec2, WorldStep}, gameplay_lua::EntityScriptSpec};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntityAuthority {
    ServerMaster,
    ClientMasterValidated,
    ServerOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntityActivity {
    Active,
    Background,
    Dormant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerEntityClass {
    Monster,
    Critter,
    Npc,
    Object,
    Plant,
    ItemDrop,
    Projectile,
    Stagehand,
    Vehicle,
    Player,
}

impl ServerEntityClass {
    pub const fn entity_type(self) -> EntityType {
        match self {
            Self::Monster | Self::Critter => EntityType::Monster,
            Self::Npc => EntityType::Npc,
            Self::Object => EntityType::Object,
            Self::Plant => EntityType::Plant,
            Self::ItemDrop => EntityType::ItemDrop,
            Self::Projectile => EntityType::Projectile,
            Self::Stagehand => EntityType::Stagehand,
            Self::Vehicle => EntityType::Vehicle,
            Self::Player => EntityType::Player,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityTransform {
    pub position: Vec2<f32>,
    pub velocity: Vec2<f32>,
    pub facing: i8,
}

impl EntityTransform {
    pub fn validate(self) -> Result<()> {
        if !self.position.x.is_finite()
            || !self.position.y.is_finite()
            || !self.velocity.x.is_finite()
            || !self.velocity.y.is_finite()
        {
            bail!("entity transform contains non-finite coordinates");
        }
        if !matches!(self.facing, -1 | 1) {
            bail!("entity facing must be -1 or 1");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityBody {
    pub half_width: f32,
    pub height: f32,
    pub mass: f32,
    pub gravity_multiplier: f32,
    pub walk_speed: f32,
    pub run_speed: f32,
    pub jump_speed: f32,
}

impl EntityBody {
    pub fn validate(self) -> Result<()> {
        for (name, value) in [
            ("halfWidth", self.half_width),
            ("height", self.height),
            ("mass", self.mass),
            ("gravityMultiplier", self.gravity_multiplier),
            ("walkSpeed", self.walk_speed),
            ("runSpeed", self.run_speed),
            ("jumpSpeed", self.jump_speed),
        ] {
            if !value.is_finite() || value < 0.0 {
                bail!("entity body {name} must be finite and non-negative");
            }
        }
        if self.half_width == 0.0 || self.height == 0.0 || self.mass == 0.0 {
            bail!("entity body dimensions and mass must be positive");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityVitals {
    pub health: f32,
    pub maximum_health: f32,
    pub invulnerable: bool,
}

impl EntityVitals {
    pub fn validate(self) -> Result<()> {
        if !self.health.is_finite()
            || !self.maximum_health.is_finite()
            || self.maximum_health < 0.0
            || self.health < 0.0
            || self.health > self.maximum_health
        {
            bail!("entity health must be finite and within 0..=maximumHealth");
        }
        Ok(())
    }

    pub fn alive(self) -> bool { self.health > 0.0 }

    /// Apply authoritative damage without ever exposing negative health.
    /// Returns `true` only for the transition from alive to dead.
    pub fn apply_damage(&mut self, amount: f32) -> Result<bool> {
        if !amount.is_finite() || amount < 0.0 {
            bail!("entity damage must be finite and non-negative");
        }
        self.validate()?;
        if self.invulnerable || amount == 0.0 || !self.alive() {
            return Ok(false);
        }
        let was_alive = self.alive();
        self.health = if amount >= self.health {
            0.0
        } else {
            self.health - amount
        };
        Ok(was_alive && !self.alive())
    }

    /// Apply authoritative healing and clamp to the current maximum.
    pub fn heal(&mut self, amount: f32) -> Result<f32> {
        if !amount.is_finite() || amount < 0.0 {
            bail!("entity healing must be finite and non-negative");
        }
        self.validate()?;
        let applied = amount.min(self.maximum_health - self.health);
        self.health += applied;
        Ok(applied)
    }

    /// Change maximum health while preserving the current percentage, matching
    /// Vanilla's resource-max recalculation. Dead entities remain at zero.
    pub fn set_maximum_health_preserving_ratio(&mut self, maximum: f32) -> Result<()> {
        if !maximum.is_finite() || maximum <= 0.0 {
            bail!("maximum entity health must be finite and positive");
        }
        self.validate()?;
        let ratio = if self.maximum_health > 0.0 {
            self.health / self.maximum_health
        } else {
            0.0
        };
        self.maximum_health = maximum;
        self.health = (ratio * maximum).clamp(0.0, maximum);
        Ok(())
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityDamageResult {
    pub entity_id: i32,
    pub position: Vec2<f32>,
    pub previous_health: f32,
    pub health: f32,
    pub maximum_health: f32,
    pub health_lost: f32,
    pub died: bool,
}

#[derive(Debug, Clone)]
pub struct ServerEntitySpec {
    pub class: ServerEntityClass,
    pub archetype: Arc<str>,
    pub parameters: Arc<JsonValue>,
    pub seed: u64,
    pub unique_id: Option<String>,
    pub transform: EntityTransform,
    pub body: EntityBody,
    pub movement: ActorMovementProfile,
    pub status: StatusControllerState,
    pub script: Option<EntityScriptSpec>,
    pub vitals: EntityVitals,
    pub persistent: bool,
    pub keep_alive: bool,
    pub activation_radius: f32,
    pub background_tick_interval: u32,
    pub brain: EntityBrain,
}

impl ServerEntitySpec {
    pub fn validate(&self) -> Result<()> {
        if self.archetype.trim().is_empty() {
            bail!("server entity archetype cannot be empty");
        }
        if !self.parameters.is_object() {
            bail!("server entity parameters must be a JSON object");
        }
        self.transform.validate()?;
        self.body.validate()?;
        if self.movement.movement.mass < 0.0 || !self.movement.movement.mass.is_finite() {
            bail!("entity actor movement mass must be finite and not negative");
        }
        if !self.movement.collision_bounds.iter().all(|value| value.is_finite()) {
            bail!("entity actor movement collision bounds must be finite");
        }
        self.vitals.validate()?;
        if !self.activation_radius.is_finite() || self.activation_radius < 0.0 {
            bail!("entity activation radius must be finite and non-negative");
        }
        if self.background_tick_interval == 0 {
            bail!("entity background tick interval must be positive");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityHandle {
    pub id: EntityId,
    pub generation: u32,
}

#[derive(Debug, Clone)]
pub struct ServerEntity {
    pub creature: Option<Box<super::creature::CreatureState>>,
    /// Stagehand-only state (`Some` iff class is Stagehand).
    pub stagehand: Option<Box<super::stagehand::StagehandState>>,
    pub vehicle: Option<Box<super::vehicle::VehicleState>>,
    pub handle: EntityHandle,
    pub class: ServerEntityClass,
    pub archetype: Arc<str>,
    pub parameters: Arc<JsonValue>,
    pub seed: u64,
    pub unique_id: Option<String>,
    pub transform: EntityTransform,
    pub body: EntityBody,
    pub movement: ActorMovementProfile,
    pub movement_runtime: MovementRuntimeState,
    pub status: StatusControllerState,
    pub script: Option<EntityScriptSpec>,
    pub vitals: EntityVitals,
    pub persistent: bool,
    pub keep_alive: bool,
    /// Has been inside Vanilla's loaded area. Generation places entities
    /// everywhere at once, where Vanilla creates them only when their
    /// sector first loads, so leaving the area only unloads loaded ones.
    pub loaded: bool,
    /// Resident although its sector has not loaded yet: for Vanilla it is
    /// still stored, so it neither updates nor keeps the sector alive.
    pub awaiting_sector: bool,
    pub activation_radius: f32,
    pub background_tick_interval: u32,
    pub authority: EntityAuthority,
    pub activity: EntityActivity,
    pub brain: EntityBrain,
    pub created_step: WorldStep,
    pub last_tick_step: WorldStep,
    pub net_version: u64,
    pub dirty: bool,
    pub death_event_emitted: bool,
    pub script_failed: bool,
    pub last_liquid_percentage: f32,
    /// Entity script `storage` (persisted with the entity, restored into
    /// the Lua context on creation).
    pub script_storage: JsonValue,
}

impl ServerEntity {
    /// `ActorMovementController::controlFace`, already applied.
    pub fn face(&mut self, direction: i8) {
        self.transform.facing = direction;
        if let Some(actor) = self.movement_runtime.actor.as_mut() { actor.facing_direction = direction; }
    }

    pub fn from_spec(handle: EntityHandle, spec: ServerEntitySpec, step: WorldStep) -> Result<Self> {
        spec.validate()?;
        Ok(Self {
            handle,
            creature: None,
            stagehand: None,
            vehicle: None,
            class: spec.class,
            archetype: spec.archetype,
            parameters: spec.parameters,
            seed: spec.seed,
            unique_id: spec.unique_id,
            transform: spec.transform,
            body: spec.body,
            movement_runtime: MovementRuntimeState {
                mass: spec.movement.movement.mass,
                collision_bounds: spec.movement.collision_bounds,
                ..MovementRuntimeState::default()
            },
            movement: spec.movement,
            status: spec.status,
            script: spec.script,
            vitals: spec.vitals,
            persistent: spec.persistent,
            keep_alive: spec.keep_alive,
            loaded: false,
            awaiting_sector: false,
            activation_radius: spec.activation_radius,
            background_tick_interval: spec.background_tick_interval,
            authority: EntityAuthority::ServerMaster,
            activity: EntityActivity::Dormant,
            brain: spec.brain,
            created_step: step,
            last_tick_step: step,
            net_version: 1,
            dirty: true,
            death_event_emitted: false,
            script_failed: false,
            last_liquid_percentage: 0.0,
            script_storage: JsonValue::Null,
        })
    }

    pub const fn owner_connection(&self) -> u16 { SERVER_CONNECTION_ID }
    pub const fn entity_type(&self) -> EntityType { self.class.entity_type() }

    /// Vanilla `Entity::metaBoundBox` where it is not the collision box:
    /// `Npc::metaBoundBox` is a fixed (-4, -4, 4, 4); a Monster's comes from
    /// its variant parameters (`metaBoundBox`).
    pub fn meta_bound_box(&self) -> Option<[f32; 4]> {
        match self.entity_type() {
            EntityType::Npc => Some([-4.0, -4.0, 4.0, 4.0]),
            // Stagehand::metaBoundBox: `broadcastArea`, else (-5, -5, 5, 5).
            EntityType::Stagehand => {
                let area = self.script.as_ref().and_then(|script| script.config.get("broadcastArea")?.as_array().cloned());
                let mut rect = [-5.0f32, -5.0, 5.0, 5.0];
                if let Some(values) = area.filter(|values| values.len() == 4) {
                    for (slot, value) in rect.iter_mut().zip(&values) { if let Some(v) = value.as_f64() { *slot = v as f32; } }
                }
                Some(rect)
            }
            EntityType::Monster => {
                let values = self.script.as_ref()?.config.get("metaBoundBox")?.as_array()?;
                if values.len() != 4 { return None; }
                let mut rect = [0.0f32; 4];
                for (slot, value) in rect.iter_mut().zip(values) { *slot = value.as_f64()? as f32; }
                rect.iter().all(|v| v.is_finite()).then_some(rect)
            }
            _ => None,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.net_version = self.net_version.saturating_add(1);
        self.dirty = true;
    }
}

// Vanilla delays death removal on the client for interpolation. A recycled
// numeric ID can collide with that pending removal even over ordered TCP.
// Allocate monotonically for the lifetime of this World; retain only live IDs.
#[derive(Debug, Default)]
pub struct EntityIdAllocator {
    live: std::collections::BTreeSet<i32>,
    /// An id handed out earlier by `reserve_server_entity_id` (e.g. returned
    /// synchronously to a script by `world.spawnItem`) and consumed by the next
    /// `allocate`, so the spawned entity gets exactly that id.
    reserved: Option<i32>,
}

/// Reserve a fresh id from the process-wide server entity sequence without
/// creating an entity yet.
pub fn reserve_server_entity_id() -> Result<EntityId> {
    NEXT_SERVER_ENTITY_ID.fetch_update(
        std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed,
        |next| if next > 0 && next < i32::MAX { Some(next + 1) } else { None },
    )
    .map(EntityId)
    .map_err(|_| anyhow::anyhow!("server entity id space exhausted"))
}

// WorldClient retains delayed death actions across clearWorld(). Reserve IDs
// process-wide so an action from the previous planet cannot remove a new one.
static NEXT_SERVER_ENTITY_ID: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(EntityId::MIN_SERVER.0);

impl EntityIdAllocator {
    /// Make the next `allocate` return `id` (from `reserve_server_entity_id`).
    pub fn use_reserved(&mut self, id: EntityId) { self.reserved = Some(id.0); }
    pub fn clear_reserved(&mut self) { self.reserved = None; }

    pub fn allocate(&mut self) -> Result<EntityHandle> {
        if let Some(id) = self.reserved.take() {
            if !self.live.insert(id) {
                bail!("reserved server entity id {id} is already live");
            }
            return Ok(EntityHandle { id: EntityId(id), generation: 0 });
        }
        let id = NEXT_SERVER_ENTITY_ID.fetch_update(
            std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed,
            |next| if next > 0 && next < i32::MAX { Some(next + 1) } else { None },
        ).map_err(|_| anyhow::anyhow!("server entity id space exhausted"))?;
        self.live.insert(id);
        Ok(EntityHandle { id: EntityId(id), generation: 0 })
    }
    pub fn release(&mut self, handle: EntityHandle) {
        if handle.generation == 0 { self.live.remove(&handle.id.0); }
    }
    pub fn is_current(&self, handle: EntityHandle) -> bool {
        handle.generation == 0 && self.live.contains(&handle.id.0)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_ids_never_collide_with_delayed_client_death() {
        let mut allocator = EntityIdAllocator::default();
        let dying = allocator.allocate().unwrap();
        allocator.release(dying);
        assert!(!allocator.is_current(dying));
        for _ in 0..10000 {
            let replacement = allocator.allocate().unwrap();
            assert!(replacement.id.0 > dying.id.0);
            assert!(allocator.is_current(replacement));
            allocator.release(replacement);
        }
        assert!(allocator.live.is_empty(), "retired history must not grow RAM");
    }

    #[test]
    fn planet_change_cannot_reuse_a_pending_client_death_id() {
        let mut old_world = EntityIdAllocator::default();
        let dying = old_world.allocate().unwrap();
        old_world.release(dying);
        drop(old_world);
        let mut destination = EntityIdAllocator::default();
        let replacement = destination.allocate().unwrap();
        assert!(replacement.id.0 > dying.id.0);
        assert!(!destination.is_current(dying));
        assert!(destination.is_current(replacement));
    }

    #[test]
    fn damage_clamps_to_zero_and_death_is_single_transition() {
        let mut vitals = EntityVitals {
            health: 20.0,
            maximum_health: 20.0,
            invulnerable: false,
        };
        assert!(vitals.apply_damage(30.0).unwrap());
        assert_eq!(vitals.health, 0.0);
        assert!(!vitals.apply_damage(30.0).unwrap());
    }

    #[test]
    fn healing_never_exceeds_maximum() {
        let mut vitals = EntityVitals {
            health: 50.0,
            maximum_health: 200.0,
            invulnerable: false,
        };
        assert_eq!(vitals.heal(220.0).unwrap(), 150.0);
        assert_eq!(vitals.health, 200.0);
    }

    #[test]
    fn maximum_change_preserves_resource_percentage() {
        let mut vitals = EntityVitals {
            health: 50.0,
            maximum_health: 100.0,
            invulnerable: false,
        };
        vitals.set_maximum_health_preserving_ratio(200.0).unwrap();
        assert_eq!(vitals.health, 100.0);
        assert_eq!(vitals.maximum_health, 200.0);
    }
}
