use crate::{
    game::{EntityId, Vec2, WorldGeometry, WorldStep},
    starbound_lua::gameplay::types::ScriptContextKind,
};
use serde_json::Value as JsonValue;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Clone)]
pub struct EntityScriptSpec {
    pub context: ScriptContextKind,
    pub scripts: Arc<[String]>,
    /// Config queried through config.getParameter in this script context.
    pub config: Arc<JsonValue>,
    /// Entity-creation parameters kept distinct from merged config so Vanilla
    /// monster.uniqueParameters never leaks inherited type defaults.
    pub parameters: Arc<JsonValue>,
    pub initial_update_delta: u32,
}

impl EntityScriptSpec {
    pub fn scripted(&self) -> bool {
        !self.scripts.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameplayLuaLane {
    Entity,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackOwner {
    Rust,
    ExternalProvider,
    Deferred037Combat,
    Future,
}

#[derive(Debug, Clone)]
pub struct GameplayEntitySnapshot {
    pub id: EntityId,
    pub entity_type: &'static str,
    pub archetype: Option<Arc<str>>,
    /// None means the entity is authoritative/known but its World-space
    /// position is not represented by the Rust subsystem yet. Never fabricate.
    pub position: Option<Vec2<f32>>,
    pub velocity: Option<Vec2<f32>>,
    /// Collision area relative to `position` ([xMin, yMin, xMax, yMax]),
    /// used by entity queries' default `CollisionArea` bound mode.
    pub collision_bounds: Option<[f32; 4]>,
    /// Vanilla `Entity::metaBoundBox` relative to `position`, when it
    /// differs from `collision_bounds` (Monster variant, Npc). Spatial
    /// queries' broad phase (and so `callScript`) test this box.
    pub meta_bound_box: Option<[f32; 4]>,
    pub persistent: bool,
    /// Vanilla `Entity::getTeam`; None when Flux does not know it (never
    /// fabricated: such entities cannot be damage-checked).
    pub damage_team: Option<crate::combat::EntityDamageTeam>,
    /// Vanilla `Monster::aggressive` / `Npc::aggressive`.
    pub aggressive: bool,
    /// `Entity::name` (NPC identity name, Monster custom name).
    pub name: Option<Arc<str>>,
    /// NPC species / gender (`world.entitySpecies` / `entityGender`).
    pub species: Option<Arc<str>>,
    pub gender: Option<Arc<str>>,
    /// `Entity::description` when it is per-instance state (Player).
    pub description: Option<Arc<str>>,
    /// Actor data for world.entityHealth / entityMouthPosition /
    /// entityHandItem(Descriptor) / getNpcScriptParameter.
    pub extra: Option<Arc<GameplayEntityExtra>>,
}

/// The state of a server entity that its own running script may have changed.
#[derive(Clone, Copy)]
pub struct LiveState<'a> {
    pub transform: &'a crate::entity::model::EntityTransform,
    pub status: &'a crate::entity::status::StatusControllerState,
    pub creature: Option<&'a crate::entity::creature::CreatureState>,
}

impl GameplayEntitySnapshot {
    /// What scripts see of an entity the World simulates.
    pub fn of_server_entity(entity: &crate::entity::model::ServerEntity) -> anyhow::Result<Self> {
        let mut snapshot = Self {
            id: entity.handle.id,
            entity_type: entity.entity_type().name(),
            archetype: Some(entity.archetype.clone()),
            position: None,
            velocity: None,
            // Stagehand::metaBoundBox (broadcastArea).
            collision_bounds: Some(entity.stagehand.as_ref().map_or(entity.movement.collision_bounds, |s| s.bound_box)),
            meta_bound_box: entity.meta_bound_box(),
            persistent: entity.persistent,
            damage_team: None,
            aggressive: false,
            name: None,
            species: None,
            gender: None,
            description: None,
            extra: None,
        };
        let live = LiveState { transform: &entity.transform, status: &entity.status, creature: entity.creature.as_deref() };
        snapshot.refresh(live, entity.script.as_ref().map(|script| &script.config))?;
        Ok(snapshot)
    }

    /// Takes over the state a script can change while it runs.
    pub fn refresh(&mut self, live: LiveState<'_>, config: Option<&Arc<JsonValue>>) -> anyhow::Result<()> {
        let position = live.transform.position;
        self.position = Some(position);
        self.velocity = Some(live.transform.velocity);
        let Some(creature) = live.creature else { return Ok(()) };
        let npc = creature.npc.as_ref();
        self.damage_team = Some(crate::combat::EntityDamageTeam::from_wire(creature.team_type, creature.team)?);
        self.aggressive = creature.aggressive;
        self.name = creature.name.as_deref().or(creature.type_label.as_deref()).map(Arc::from);
        self.species = npc.map(|npc| Arc::from(npc.species.as_str()));
        self.gender = npc.and_then(|npc| npc.identity.get("gender")?.as_str().map(Arc::from));
        // Npc::mouthOffset: x mirrored with the facing.
        let mirror = if npc.is_some() && live.transform.facing < 0 { -1.0 } else { 1.0 };
        self.extra = Some(Arc::new(GameplayEntityExtra {
            health: Some([live.status.stats.resource("health"),
                live.status.stats.resource_max("health").ok().flatten().unwrap_or(0.0)]),
            mouth_position: Some(Vec2::new(position.x + creature.mouth_offset.x * mirror, position.y + creature.mouth_offset.y)),
            hand_items: npc.map(|npc| [0, 1].map(|hand| match &npc.active_items[hand] {
                Some(item) => item.descriptor().to_json(),
                None => npc.hands[hand].to_json(),
            })),
            npc_script_config: npc.and(config.cloned()),
            player: None,
        }));
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct GameplayEntityExtra {
    /// (health, maxHealth) for DamageBarEntity actors.
    pub health: Option<[f32; 2]>,
    pub mouth_position: Option<Vec2<f32>>,
    /// Hand item descriptors (primary, alt) as JSON (null = empty).
    pub hand_items: Option<[JsonValue; 2]>,
    /// NPC `scriptConfig` (Npc::scriptConfigParameter).
    pub npc_script_config: Option<Arc<JsonValue>>,
    /// Player UUID and `HumanoidIdentity` (inventory and portrait lookups).
    pub player: Option<(Arc<str>, Arc<JsonValue>)>,
}

#[derive(Debug, Clone)]
pub struct GameplayWorldSnapshot {
    pub world_id: String,
    pub step: WorldStep,
    pub geometry: WorldGeometry,
    pub world_gravity: f32,
    pub world_breathable: bool,
    pub epoch_time: f64,
    /// Sky day length; `None` for worlds without a day cycle (Vanilla then
    /// reports day 0 and time of day 0 with the 1000 s default length).
    pub day_length: Option<f32>,
    /// WorldTemplate::undergroundLevel().
    pub underground_level: f32,
    pub threat_level: f32,
    pub world_seed: u64,
    pub properties: Arc<BTreeMap<String, JsonValue>>,
    /// Type-only entries for every registered entity. Shared between ticks
    /// and rebuilt only when entity membership changes.
    pub static_entities: Arc<BTreeMap<i32, GameplayEntitySnapshot>>,
    /// Per-tick overlay with live positions (server entities, players).
    pub entities: BTreeMap<i32, GameplayEntitySnapshot>,
    /// Lounge anchors, Object status areas, environment/weather effects.
    pub environment: Arc<crate::entity::environment::WorldEnvironment>,
    /// WorldTemplate facts scripts query (surface level, layout layers).
    pub template: Arc<WorldTemplateInfo>,
    /// `Sky::flyingType` / `Sky::warpPhase` names (FlyingTypeNames /
    /// WarpPhaseNames); "none" / "maintain" off ship Worlds.
    pub flying_type: &'static str,
    pub warp_phase: &'static str,
    /// Vanilla's loaded area (world.regionActive, entity existence).
    pub loaded_area: Arc<crate::world::loaded_area::LoadedAreaView>,
}

/// Entity creation requested by a script (`world.spawnItem`,
/// `world.spawnMonster`). The id was reserved and returned to the script
/// synchronously, as in Vanilla; the World owner creates the entity with that
/// id after the entity tick.
#[derive(Debug, Clone)]
pub enum ScriptedSpawn {
    /// A Monster whose main Lua context already initialized synchronously.
    /// Preserve that exact state when the World owner publishes it.
    PreparedMonster { entity: Box<crate::entity::model::ServerEntity> },
    /// A Stagehand prepared the same way (`world.spawnStagehand`; Vanilla's
    /// addEntity runs its init before the call returns, and group scripts
    /// call the new coordinator at once).
    PreparedStagehand { entity: Box<crate::entity::model::ServerEntity> },
    Item {
        id: EntityId,
        descriptor: crate::root::ItemDescriptor,
        position: Vec2<f32>,
        velocity: Option<Vec2<f32>>,
        intangible_time: Option<f32>,
    },
    Monster {
        id: EntityId,
        archetype: String,
        position: Vec2<f32>,
        parameters: JsonValue,
        level: f32,
        seed: u64,
    },
    /// `world.spawnVehicle` (VehicleDatabase::create + setPosition).
    Vehicle {
        id: EntityId,
        name: String,
        position: Vec2<f32>,
        dynamic_config: JsonValue,
    },
    /// `world.spawnStagehand` (merged stagehand config).
    Stagehand {
        id: EntityId,
        config: JsonValue,
        position: Vec2<f32>,
    },
    /// `world.spawnNpc` (entity parameters in the NPC spawn shape).
    Npc {
        id: EntityId,
        type_name: String,
        position: Vec2<f32>,
        parameters: JsonValue,
        seed: u64,
    },
    /// `world.spawnProjectile`.
    Projectile {
        id: EntityId,
        kind: String,
        position: Vec2<f32>,
        source: Option<i32>,
        direction: Option<Vec2<f32>>,
        track_source: bool,
        parameters: JsonValue,
    },
}

/// Live, read-only tile access lent to gameplay Lua for the duration of one
/// synchronous script call on the World owner thread (see `TileViewGuard`).
/// Positions are raw tile coordinates; implementations apply x wrapping and
/// return `None` outside the World's finite range (Vanilla's default tile).
/// A `LightSource` reduced to what `WorldImpl::lightLevel` uses.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TileLightSource {
    pub position: [f32; 2],
    /// `Color::v3bToFloat(color).sum() / 3`.
    pub level: f32,
    pub point_light: bool,
    pub point_beam: f32,
    pub beam_angle: f32,
    pub beam_ambience: f32,
}

#[derive(Debug, Clone, Copy)]
pub enum DungeonChange {
    Gravity(Option<f32>),
    Breathable(Option<bool>),
    Protected(bool),
    /// [x0, y0, x1, y1) now has this dungeon id.
    Tiles([i32; 4]),
}

pub trait GameplayTileView {
    fn view_tile(
        &mut self,
        position: crate::game::TilePos,
    ) -> anyhow::Result<Option<(crate::world::w2::sector::DenseTile, Option<crate::world::w2::sector::LiquidState>)>>;
    fn dungeon_gravity(&self, dungeon_id: u16) -> Option<f32>;
    fn dungeon_breathable(&self, dungeon_id: u16) -> Option<bool>;
    fn dungeon_protected(&self, dungeon_id: u16) -> bool;
    /// A script changed a dungeon id's settings or tiles: later reads of this
    /// view answer with them.
    fn set_dungeon(&mut self, _dungeon_id: u16, _change: DungeonChange) {}
    /// `World::modifyTile`: whether the edit applies; later reads of this
    /// view show it. The caller queues the edit for the World owner.
    /// `creature`: one stands there and may not be overlapped. `force`
    /// ignores protection (`WorldServer::forceModifyTile`).
    fn modify_tile(
        &mut self,
        _gameplay: &crate::root::GameplayDatabases,
        _position: crate::game::TilePos,
        _modification: crate::world::tile_modification::TileModification,
        _creature: bool,
        _force: bool,
    ) -> anyhow::Result<bool> { Ok(true) }
    /// Vanilla: EntityMap::tileIsOccupied(pos, includeEphemeral) — a
    /// TileEntity (Object, Container, Plant) has a space on this tile.
    fn tile_entity_occupied(&mut self, _position: crate::game::TilePos, _include_ephemeral: bool) -> bool { false }
    /// Entity id of the Object or Container with a space on this tile.
    /// Outer `None`: this view has no TileEntity index.
    fn tile_object_entity(&mut self, _position: crate::game::TilePos) -> Option<Option<i32>> { None }
    /// `Entity::lightSources` of entities in a tile rect [x0, y0, x1, y1).
    fn light_sources(&mut self, _region: [i32; 4]) -> Vec<TileLightSource> { Vec::new() }
}

/// One WorldLayout layer: `yStart`, cell boundaries, ocean level per cell.
#[derive(Debug, Clone, Default)]
pub struct TemplateLayer { pub y_start: i32, pub boundaries: Vec<i32>, pub ocean_levels: Vec<i32> }

#[derive(Debug, Clone, Default)]
pub struct WorldTemplateInfo {
    pub terrestrial: bool,
    /// `worldParameters()->typeName` (`world.type()`); None without parameters.
    pub type_name: Option<String>,
    /// Terrestrial surface layer base height; None = height / 2.
    pub surface_level: Option<f32>,
    pub layers: Vec<TemplateLayer>,
    /// `Biome::mainBlock` then `subBlocks`, by biome index (from 1).
    pub biome_blocks: Vec<Vec<u16>>,
    /// WorldLayout::m_regionBlending.
    pub region_blending: f32,
    /// `Sky::environmentLight` of this World.
    pub sky_light: crate::world::cellular_light::SkyLight,
}

impl WorldTemplateInfo {
    /// From the generation manifest (`client_world_parameters`, `layers`,
    /// `region_data.layers`).
    pub fn from_manifest(parameters: &JsonValue, surface_base: Option<i32>, region_data: &JsonValue) -> Self {
        let terrestrial = parameters.get("type").and_then(JsonValue::as_str) == Some("TerrestrialWorldParameters");
        let layers = region_data.get("layers").and_then(JsonValue::as_array).map(|layers| layers.iter().map(|layer| TemplateLayer {
            y_start: layer.get("yStart").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
            boundaries: layer.get("boundaries").and_then(JsonValue::as_array).map(|b| b.iter().filter_map(JsonValue::as_i64).map(|v| v as i32).collect()).unwrap_or_default(),
            ocean_levels: layer.get("cells").and_then(JsonValue::as_array).map(|c| c.iter()
                .map(|cell| cell.get("oceanLiquidLevel").and_then(JsonValue::as_i64).unwrap_or(0) as i32).collect()).unwrap_or_default(),
        }).collect()).unwrap_or_default();
        let region_blending = region_data.get("regionBlending").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        let type_name = parameters.get("typeName").and_then(JsonValue::as_str).map(str::to_owned);
        let biome_blocks = region_data.get("biomes").and_then(JsonValue::as_array).into_iter().flatten().map(|biome|
            biome.get("mainBlock").into_iter().chain(biome.get("subBlocks").and_then(JsonValue::as_array).into_iter().flatten())
                .filter_map(JsonValue::as_u64).map(|id| id as u16).collect()).collect();
        Self { biome_blocks, terrestrial, type_name, surface_level: if terrestrial { surface_base.map(|v| v as f32) } else { None }, layers, region_blending, sky_light: Default::default() }
    }
    /// WorldLayout::findLayerAndCell (last layer with yStart < y; lower_bound cell).
    fn layer_and_cell(&self, x: i32, y: i32, width: u32) -> Option<(usize, usize)> {
        let mut layer = 0;
        for (i, l) in self.layers.iter().enumerate() { if l.y_start < y { layer = i } else { break } }
        let l = self.layers.get(layer)?;
        let x = x.rem_euclid(width.max(1) as i32);
        Some((layer, l.boundaries.partition_point(|b| *b < x)))
    }
    pub fn in_surface_layer(&self, x: i32, y: i32, width: u32) -> bool {
        let Some(surface) = self.surface_level.filter(|_| self.terrestrial) else { return false };
        match (self.layer_and_cell(x, y, width), self.layer_and_cell(x, surface as i32, width)) {
            (Some(a), Some(b)) => a.0 == b.0,
            _ => false,
        }
    }
    /// Vanilla: WorldTemplate::blockInfo(x, y).oceanLiquidLevel =
    /// `primaryFlatWeighting.region->regionLiquids.oceanLiquidLevel`, where
    /// the primary weighting is the heaviest entry of
    /// WorldLayout::getWeighting(x, y) (flat coordinates: neither blend noise
    /// nor block noise applies to region liquids).
    pub fn ocean_level(&self, x: i32, y: i32, width: u32) -> i32 {
        let width = width.max(1) as i32;
        // lower_bound(yStart < y), stepping back unless yStart == y.
        let mut yi = self.layers.partition_point(|layer| layer.y_start < y);
        if yi == self.layers.len() || self.layers[yi].y_start != y {
            if yi == 0 { return 0; }
            yi -= 1;
        }
        let blend = self.region_blending;
        let current = &self.layers[yi];
        if blend <= 0.0 {
            let cell = current.boundaries.partition_point(|b| *b < x.rem_euclid(width));
            return current.ocean_levels.get(cell).copied().unwrap_or(0);
        }
        // (weight, ocean level) in getWeighting's append order.
        let mut weighting: Vec<(f32, i32)> = Vec::with_capacity(6);
        let mut add_layer = |layer: &TemplateLayer, factor: f32| {
            let cells = layer.ocean_levels.len();
            if cells == 0 { return; }
            let cell_weighting = |cell: usize, x: i32| -> f32 {
                let x_min = if cell > 0 { layer.boundaries.get(cell - 1).copied().unwrap_or(0) } else { 0 };
                let x_max = layer.boundaries.get(cell).copied().unwrap_or(width);
                if x as f32 > (x_min + x_max) as f32 / 2.0 {
                    (0.5 - (x - x_max) as f32 / blend).clamp(0.0, 1.0)
                } else {
                    (0.5 - (x_min - x) as f32 / blend).clamp(0.0, 1.0)
                }
            };
            // findContainingCell / leftCell / rightCell.
            let inner_x = x.rem_euclid(width);
            let inner = layer.boundaries.partition_point(|b| *b < inner_x);
            let (left, left_x) = if inner == 0 { (cells - 1, inner_x + width) } else { (inner - 1, inner_x) };
            let (right, right_x) = if inner >= cells - 1 { (0, inner_x - width) } else { (inner + 1, inner_x) };
            let weights = [(inner, cell_weighting(inner, inner_x)), (left, cell_weighting(left, left_x)), (right, cell_weighting(right, right_x))];
            let total: f32 = weights.iter().map(|(_, weight)| weight).sum();
            if total <= 0.0 { return; }
            for (cell, weight) in weights {
                let weight = weight * (factor / total);
                if weight > 0.0 { weighting.push((weight, layer.ocean_levels.get(cell).copied().unwrap_or(0))); }
            }
        };
        if ((y - current.y_start) as f32) < blend / 2.0 {
            if yi == 0 {
                add_layer(current, 1.0);
            } else {
                let y_weight = 0.5 + (y - current.y_start) as f32 / blend;
                add_layer(current, y_weight);
                add_layer(&self.layers[yi - 1], 1.0 - y_weight);
            }
        } else {
            match self.layers.get(yi + 1) {
                None => add_layer(current, 1.0),
                Some(next) if y as f32 <= next.y_start as f32 - blend / 2.0 => add_layer(current, 1.0),
                Some(next) => {
                    let y_weight = 0.5 - (next.y_start - y) as f32 / blend;
                    add_layer(current, 1.0 - y_weight);
                    add_layer(next, y_weight);
                }
            }
        }
        // Sorted greatest to least; the first of equal weights stays first.
        let mut primary: Option<(f32, i32)> = None;
        for entry in weighting {
            if primary.is_none_or(|best| entry.0 > best.0) { primary = Some(entry); }
        }
        primary.map_or(0, |(_, level)| level)
    }
}

impl GameplayWorldSnapshot {
    pub fn entity(&self, id: i32) -> Option<&GameplayEntitySnapshot> {
        self.entities.get(&id).or_else(|| self.static_entities.get(&id))
    }

    /// Player::uniqueId: the player's UUID.
    pub fn player_unique_id(&self, id: i32) -> Option<&str> {
        self.entity(id)?.extra.as_ref()?.player.as_ref().map(|(uuid, _)| &**uuid)
    }

    pub fn player_by_unique_id(&self, unique: &str) -> Option<&GameplayEntitySnapshot> {
        self.entities.values().find(|entity| entity.entity_type == "player"
            && self.player_unique_id(entity.id.0) == Some(unique))
    }
}

#[derive(Debug, Clone, Default)]
pub struct HeldMovementControls {
    pub auto_clear: bool,
    pub move_direction: i8,
    pub run: bool,
    pub face_direction: Option<i8>,
    pub down: bool,
    pub crouch: bool,
    pub jump: bool,
    pub hold_jump: bool,
    pub fly: Option<Vec2<f32>>,
    pub force: Option<Vec2<f32>>,
    pub acceleration: Option<Vec2<f32>>,
    pub approach_velocity: Option<(Vec2<f32>, f32)>,
    /// X/Y share one along-angle command slot, as in Vanilla's Lua component.
    pub approach_axis_velocity: Option<(bool, f32, f32)>,
    pub parameters: Option<Arc<crate::entity::movement::ActorMovementProfile>>,
    /// LuaActorMovementComponent::m_controlPathMove (target, run).
    pub path_move: Option<(Vec2<f32>, bool)>,
    /// `m_controlRotation` (accumulated).
    pub rotation: f32,
    /// `m_controlJump` argument (jumpEvenIfUnable).
    pub jump_anyway: bool,
    /// `m_controlApproachVelocityAlongAngle` (angle, target, force, positiveOnly).
    pub approach_along_angle: Option<(f32, f32, f32, bool)>,
    /// `m_controlParameters`: merged Vanilla overlays of this component.
    pub vanilla_parameters: Option<crate::entity::physics::ActorMovementParameters>,
    /// `m_controlModifiers`: combined modifiers of this component.
    pub modifiers: Option<crate::entity::physics::ActorMovementModifiers>,
}

impl HeldMovementControls {
    pub fn vanilla_default() -> Self {
        Self {
            auto_clear: true,
            ..Self::default()
        }
    }

    pub fn clear(&mut self) {
        let auto_clear = self.auto_clear;
        *self = Self::default();
        self.auto_clear = auto_clear;
    }
}

/// Interest positions must update opaque arena entries already in the map.
/// `entry.or_insert` alone leaves those players invisible to Lua perception.
pub(crate) fn record_player_position(
    entities: &mut BTreeMap<i32, GameplayEntitySnapshot>,
    id: i32,
    position: Vec2<f32>,
) {
    entities
        .entry(id)
        .and_modify(|entity| entity.position = Some(position))
        .or_insert(GameplayEntitySnapshot {
            id: EntityId(id),
            entity_type: "player".into(),
            archetype: None,
            position: Some(position),
            collision_bounds: None,
            meta_bound_box: None,
            velocity: None,
            persistent: true,
            damage_team: None,
            aggressive: false,
            name: None,
            species: None,
            gender: None,
            description: None,
            extra: None,
        });
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    #[test]
    fn known_player_receives_authoritative_interest_position() {
        let mut entities = BTreeMap::new();
        entities.insert(
            -1,
            GameplayEntitySnapshot {
                id: EntityId(-1),
                entity_type: "player".into(),
                archetype: None,
                position: None,
                velocity: None,
                collision_bounds: None,
                meta_bound_box: None,
                persistent: true,
                damage_team: None,
                aggressive: false,
                name: None,
                species: None,
                gender: None,
                description: None,
            extra: None,
            },
        );
        let position = Vec2::new(10.0, 20.0);
        record_player_position(&mut entities, -1, position);
        assert_eq!(entities[&-1].position, Some(position));
        assert_eq!(entities[&-1].velocity, None);
        record_player_position(&mut entities, -2, position);
        assert_eq!(entities[&-2].entity_type, "player");
    }
}

#[cfg(test)]
mod template_tests {
    use super::*;
    #[test]
    fn layout_layer_cell_and_ocean_level() {
        let region = serde_json::json!({"layers": [
            {"yStart": 0, "boundaries": [], "cells": [{"oceanLiquidLevel": 0}]},
            {"yStart": 500, "boundaries": [100], "cells": [{"oceanLiquidLevel": 520}, {"oceanLiquidLevel": 0}]}]});
        let t = WorldTemplateInfo::from_manifest(&serde_json::json!({"type": "TerrestrialWorldParameters"}), Some(600), &region);
        assert_eq!(t.ocean_level(50, 510, 1000), 520);
        assert_eq!(t.ocean_level(150, 510, 1000), 0);
        assert!(t.in_surface_layer(10, 700, 1000));
        assert!(!t.in_surface_layer(10, 400, 1000));
        // getWeighting picks the layer with yStart == y (lower_bound), not
        // the one below it.
        assert_eq!(t.ocean_level(50, 500, 1000), 520);
        // With region blending the primary weighting is the heaviest region:
        // at a cell boundary just above a layer start the upper layer's two
        // cells (0.3 each) lose to the lower layer's single cell (0.4).
        let blended = serde_json::json!({"regionBlending": 20.0, "layers": [
            {"yStart": 0, "boundaries": [], "cells": [{"oceanLiquidLevel": 100}]},
            {"yStart": 500, "boundaries": [100], "cells": [{"oceanLiquidLevel": 520}, {"oceanLiquidLevel": 0}]}]});
        let t = WorldTemplateInfo::from_manifest(&serde_json::json!({"type": "TerrestrialWorldParameters"}), Some(600), &blended);
        assert_eq!(t.ocean_level(100, 502, 1000), 100);
        assert_eq!(t.ocean_level(50, 500, 1000), 520);
        assert_eq!(t.ocean_level(50, 530, 1000), 520);
    }
}
