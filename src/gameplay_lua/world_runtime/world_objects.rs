//! `world.*` callbacks about Objects and containers
//! (`WorldLuaBindings` WorldEntityCallbacks / ServerWorldCallbacks).
//!
//! The Object and Container services are shared (`Arc` + internal lock), so
//! reads are answered synchronously like Vanilla. Breaking an Object is
//! queued and applied by the World owner after the script call; container
//! changes are replicated after it.

use super::*;
use crate::item::{ContainerService, ObjectService};
use crate::game::TilePos;

#[derive(Default)]
pub(super) struct WorldObjectServices {
    pub(super) objects: Option<Arc<ObjectService>>,
    pub(super) containers: Option<Arc<ContainerService>>,
    /// `world.breakObject` requests: (entity id, smash).
    pub(super) object_breaks: Vec<(i32, bool)>,
    /// Containers whose contents scripts changed this tick.
    pub(super) dirty_containers: BTreeSet<u64>,
    /// Tile damage / modifications requested by scripts, applied by the
    /// World owner after the script call (WorldServer damageTiles /
    /// modifyTiles).
    pub(super) tile_effects: Vec<ScriptTileEffect>,
    /// Objects placed by `world.placeObject` and not yet created by the
    /// World owner (cleared with `take_tile_effects`), by entity id.
    pub(super) pending_objects: BTreeMap<i32, PendingObject>,
    container_facts: BTreeMap<u64, ContainerFacts>,
    pub(super) item_drops: Option<Arc<crate::item::ItemDropService>>,
    /// entity id -> ItemDrop id (shared copy of the World's index).
    pub(super) item_drop_entities: Arc<BTreeMap<i32, u64>>,
}

/// What scripts may ask about an Object or ContainerObject.
pub(super) struct ObjectFacts {
    /// `Object::configValue` source.
    pub(super) config: Arc<JsonValue>,
    pub(super) spaces: Vec<[i32; 2]>,
}

pub(super) struct PendingObject {
    pub(super) name: Arc<str>,
    pub(super) position: [i32; 2],
    config: Arc<JsonValue>,
    spaces: Vec<[i32; 2]>,
}

impl PendingObject {
    pub(super) fn meta_bound_box(&self) -> [f32; 4] { crate::item::object::object_meta_bound_box(&self.config, &self.spaces) }
    fn covers(&self, x: i32, y: i32, width: i32) -> bool {
        self.spaces.iter().any(|space| self.position[1] + space[1] == y
            && if width > 0 { (self.position[0] + space[0] - x).rem_euclid(width) == 0 } else { self.position[0] + space[0] == x })
    }
}

/// A ContainerObject's facts and the parameters they were made from.
struct ContainerFacts { parameters: JsonValue, config: Arc<JsonValue>, spaces: Vec<[i32; 2]> }

impl WorldObjectServices {
    pub(super) fn pending_object_at(&self, x: i32, y: i32, width: i32) -> Option<i32> {
        self.pending_objects.iter().find(|(_, object)| object.covers(x, y, width)).map(|(id, _)| *id)
    }
}

impl HostState {
    /// None when `entity` is not an Object.
    fn object_facts(&mut self, entity: i32) -> Result<Option<ObjectFacts>> {
        if let Some(pending) = self.world_objects.pending_objects.get(&entity) {
            return Ok(Some(ObjectFacts { config: pending.config.clone(), spaces: pending.spaces.clone() }));
        }
        if let Some(service) = self.world_objects.objects.as_ref() {
            if let Some(id) = service.object_for_entity(entity) {
                return Ok(Some(ObjectFacts {
                    config: service.merged_config_shared(id)?,
                    spaces: service.with_entity(entity, |state| state.orientation.spaces.clone()).unwrap_or_default(),
                }));
            }
        }
        let Some(service) = self.world_objects.containers.clone() else { return Ok(None) };
        let Some(id) = service.container_for_entity(entity) else { return Ok(None) };
        let source = service.script_source(id)?;
        if self.world_objects.container_facts.get(&id).is_none_or(|facts| facts.parameters != source.parameters) {
            let root = self.root.clone().context("Object configuration requires assets")?;
            let resolved = root.object_database().resolve_config(source.object_name.as_ref(), source.parameters.clone())?;
            let index = crate::item::ObjectInitialHeader::decode(&source.wire_first_net_state).ok().and_then(|header| header.orientation_index);
            let orientations = crate::item::object::compile_object_placement_orientations(&resolved, root.gameplay().as_ref(), root.assets().as_ref())?;
            let spaces = index.and_then(|index| orientations.get(index)).or_else(|| orientations.first())
                .map(|selected| selected.orientation.spaces.clone()).unwrap_or_default();
            let config = Arc::new(crate::item::object::merged_object_config(&resolved, index));
            if self.world_objects.container_facts.len() > 4096 { self.world_objects.container_facts.clear(); }
            self.world_objects.container_facts.insert(id, ContainerFacts { parameters: source.parameters, config, spaces });
        }
        Ok(self.world_objects.container_facts.get(&id).map(|facts| ObjectFacts { config: facts.config.clone(), spaces: facts.spaces.clone() }))
    }

    /// `Entity::getTeam`. None: no such entity, or one Flux has no team for.
    fn entity_team(&mut self, entity: i32) -> Result<Option<crate::combat::EntityDamageTeam>> {
        let Some(frame) = self.current.as_ref() else { return Ok(None) };
        let Some(known) = frame.world.entity(entity) else { return Ok(None) };
        if known.entity_type != "object" { return Ok(known.damage_team); }
        self.object_facts(entity)?.map(|facts| crate::item::object::object_damage_team(&facts.config)).transpose()
    }
}

#[derive(Debug, Clone)]
pub enum ScriptTileEffect {
    Damage(crate::world::tile_protocol::DamageTileGroup),
    Modify(crate::world::tile_modification::ModifyTileList),
    /// world.placeDungeon / tryPlaceDungeon (WorldServer::placeDungeon).
    PlaceDungeon { name: String, position: TilePos, dungeon_id: Option<u16>, force: bool },
    SetTileProtection { dungeon_id: u16, protected: bool },
    SetDungeonGravity { dungeon_id: u16, gravity: Option<f32> },
    SetDungeonBreathable { dungeon_id: u16, breathable: Option<bool> },
    /// [xMin, yMin, xMax, yMax) like Vanilla's RectI loop.
    SetDungeonId { rect: [i32; 4], dungeon_id: u16 },
    SetPlayerStart { position: [f32; 2], respawn_in_world: bool },
    SetSkyTime(f64),
    /// world.takeItemDrop already changed the drop; replicate it.
    ItemDropTaken(u64),
    /// world.placeObject (ObjectDatabase::createForPlacement + addEntity).
    PlaceObject { id: crate::game::EntityId, name: String, position: [i32; 2], direction: u8, parameters: JsonValue },
    ForceDestroyLiquid(TilePos),
    /// world.enqueuePlacement: distribution configs, optional DungeonId and
    /// the promise token the World owner resolves with the position.
    EnqueuePlacement { token: u64, distributions: Vec<JsonValue>, dungeon_id: Option<u16> },
    /// world.addBiomeRegion / expandBiomeRegion / setLayerEnvironmentBiome.
    Terraform(crate::worldgen::TerraformEdit),
    /// world.setPlanetType(planetType, primaryBiomeName).
    SetPlanetType { planet_type: String, primary_biome: String },
}

fn optional<T: serde::Serialize>(value: Option<T>) -> JsonValue {
    value.map(|value| json!(value)).unwrap_or(JsonValue::Null)
}

/// `None` when `name` is not one of these callbacks.
pub(super) fn dispatch_world_objects(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Option<Result<JsonValue>> {
    let handled = matches!(name,
        "objectAt" | "objectSpaces" | "getObjectParameter" | "isEntityInteractive" | "damageTiles" | "damageTileArea" | "placeMaterial" | "placeMod"
        | "spawnLiquid" | "destroyLiquid" | "setMaterialColor" | "dungeonId" | "entityName" | "entitySpecies" | "entityGender"
        | "entityUniqueId" | "farmableStage" | "findUniqueEntity" | "breakObject"
        | "loadUniqueEntity" | "stagehandType" | "setUniverseFlag" | "universeFlags" | "universeFlagSet"
        | "placeDungeon" | "tryPlaceDungeon" | "enqueuePlacement"
        | "containerSize" | "containerItems" | "containerItemAt" | "containerTakeAll"
        | "containerConsume" | "containerConsumeAt" | "containerOpen" | "containerClose"
        | "containerAvailable" | "containerTakeAt" | "containerTakeNumItemsAt" | "containerItemsCanFit"
        | "containerAddItems" | "containerStackItems" | "containerPutItemsAt" | "containerSwapItems"
        | "containerSwapItemsNoCombine" | "itemDropItem" | "takeItemDrop" | "placeObject" | "containerItemApply"
        | "containerItemsFitWhere" | "entityDescription" | "entityCurrency" | "entityHasCountOfItem" | "entityPortrait"
        | "entityDamageTeam" | "entityCanDamage" | "biomeBlocksAt");
    handled.then(|| world_object_callback(host, id, name, args))
}

fn world_object_callback(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let world = host.frame(id)?.world.clone();
    let objects = host.world_objects.objects.clone();
    let containers = host.world_objects.containers.clone();
    let container_of = |entity: i32| containers.as_ref().and_then(|service| service.container_for_entity(entity));
    // size_t: a negative slot is one no container has.
    let slot_arg = |index: usize| -> Result<usize> {
        let slot = args.get(index).and_then(super::json_integer).with_context(|| format!("argument {} must be integer", index + 1))?;
        Ok(usize::try_from(slot).unwrap_or(usize::MAX))
    };
    match name {
        // WorldEntityCallbacks::entityDamageTeam / entityCanDamage.
        "entityDamageTeam" => Ok(host.entity_team(i32_arg(args, 0)?)?.map_or(JsonValue::Null, |team| team.to_json())),
        "entityCanDamage" => {
            let source = host.entity_team(i32_arg(args, 0)?)?;
            let target = host.entity_team(i32_arg(args, 1)?)?;
            Ok(json!(matches!((source, target), (Some(source), Some(target)) if source.can_damage(target, false))))
        }
        // The main block and sub blocks of WorldTemplate::blockInfo's biome.
        "biomeBlocksAt" => {
            let p = vec2_arg(args, 0)?;
            let tiles = super::live_tiles(host, name)?;
            let (tile, _) = super::view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            Ok(optional(usize::from(tile.block_biome).checked_sub(1).and_then(|index| world.template.biome_blocks.get(index))))
        }
        "objectAt" => {
            let tile = args.first().and_then(JsonValue::as_array).context("objectAt expects a tile position")?;
            let x = tile.first().and_then(JsonValue::as_f64).context("tile x")?.floor() as i32;
            let y = tile.get(1).and_then(JsonValue::as_f64).context("tile y")?.floor() as i32;
            let width = i32::try_from(world.geometry.width()).unwrap_or(0);
            if let Some(entity) = host.world_objects.pending_object_at(x, y, width) { return Ok(json!(entity)); }
            // The World's TileEntity space index when a tile view is lent
            // (Objects and Containers); the registry scan otherwise.
            if let Some(found) = super::live_tiles(host, "objectAt").ok().and_then(|tiles| tiles.tile_object_entity(TilePos::new(x, y))) {
                return Ok(optional(found));
            }
            Ok(optional(objects.and_then(|service| service.entity_at_tile([x, y], width))))
        }
        "objectSpaces" => {
            let entity = i32_arg(args, 0)?;
            Ok(json!(host.object_facts(entity)?.map(|facts| facts.spaces).unwrap_or_default()))
        }
        "getObjectParameter" => {
            let entity = i32_arg(args, 0)?;
            let key = &*string_arg(args, 1)?;
            let Some(facts) = host.object_facts(entity)? else { return Ok(JsonValue::Null); };
            Ok(crate::assets::star_json::find_star_json(&facts.config, key)?.filter(|value| !value.is_null()).cloned()
                .or_else(|| args.get(2).cloned()).unwrap_or(JsonValue::Null))
        }
        "isEntityInteractive" => {
            let entity = i32_arg(args, 0)?;
            Ok(optional(objects.and_then(|service| service.with_entity(entity, |state| state.interactive))))
        }
        // WorldCallbacks::damageTiles / damageTileArea (queued; Vanilla's
        // TileDamageResult is reported as "accepted").
        "damageTiles" | "damageTileArea" => {
            use crate::world::tile_protocol::{DamageTileGroup, TileDamage, TileDamageType, TileLayer};
            let (positions, rest) = if name == "damageTiles" {
                let positions: Vec<TilePos> = list_arg(args, 0)?.iter().filter_map(|p| {
                    let a = p.as_array()?;
                    Some(TilePos::new(a.first()?.as_f64()? as i32, a.get(1)?.as_f64()? as i32))
                }).collect();
                (positions, 1)
            } else {
                let center = vec2_arg(args, 0)?;
                let radius = f32_arg(args, 1)?;
                (crate::world::runtime::projectiles_tile_area_brush(radius, [center.x, center.y]), 2)
            };
            let layer = match string_arg(args, rest)?.to_ascii_lowercase().as_str() { "foreground" => TileLayer::Foreground, "background" => TileLayer::Background, other => bail!("Unsupported tile layer {other}") };
            let source_position = vec2_arg(args, rest + 1)?;
            let damage_type = TileDamageType::from_name(&*string_arg(args, rest + 2)?)?;
            let amount = f32_arg(args, rest + 3)?;
            let harvest_level = args.get(rest + 4).and_then(JsonValue::as_u64).unwrap_or(999) as u32;
            let source_entity = args.get(rest + 5).and_then(JsonValue::as_i64).map(|v| v as i32);
            if positions.is_empty() { return Ok(json!(false)); }
            // WorldServer::damageTiles result != None: some position holds a
            // material in the layer, or a tile entity in the foreground
            // (protected ones report Protected).
            let tiles = super::live_tiles(host, name)?;
            let foreground = layer == TileLayer::Foreground;
            let mut any = false;
            for p in &positions {
                let (tile, _) = super::view_tile(tiles, p.x, p.y)?;
                let material = if foreground { tile.foreground_material } else { tile.background_material };
                if is_real_material(material) || (foreground && tiles.tile_entity_occupied(*p, true)) { any = true; break; }
            }
            if !any { return Ok(json!(false)); }
            host.world_objects.tile_effects.push(ScriptTileEffect::Damage(DamageTileGroup {
                positions, layer, source_position, damage: TileDamage { damage_type, amount, harvest_level }, source_entity,
            }));
            Ok(json!(true))
        }
        // WorldServer::placeDungeon(name, position, dungeonId, force): the
        // generator runs here against the live tile view so the script gets
        // Vanilla's synchronous bool; the World owner then writes the same
        // plan after the script tick.
        "placeDungeon" | "tryPlaceDungeon" => {
            let root = host.root.clone().context("placeDungeon requires assets")?;
            let dungeon = string_arg(args, 0)?.into_owned();
            let p = args.get(1).and_then(JsonValue::as_array).context("placeDungeon expects a position")?;
            let position = TilePos::new(p.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as i32, p.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as i32);
            let dungeon_id = args.get(2).and_then(JsonValue::as_u64).map(|v| v as u16);
            let force = name == "placeDungeon";
            let seed = crate::worldgen::block_seed(world.world_seed, world.geometry.width(), position.x, position.y);
            let tiles = super::live_tiles(host, name)?;
            let placed = crate::worldgen::plan_runtime_dungeon(&root, world.geometry, &dungeon, position, seed, world.threat_level,
                dungeon_id.unwrap_or(crate::game::DungeonId::NONE.0), force, &Default::default(), None, |t| {
                    super::view_tile(tiles, t.x, t.y).map(|(tile, liquid)| (tile, liquid))
                })?.is_some();
            if placed {
                host.world_objects.tile_effects.push(ScriptTileEffect::PlaceDungeon { name: dungeon, position, dungeon_id, force });
            }
            Ok(json!(placed))
        }
        // WorldServer::enqueuePlacement (WorldGenerator::m_queuedPlacements).
        "enqueuePlacement" => {
            let distributions = match args.first() {
                Some(JsonValue::Array(list)) => list.clone(),
                None | Some(JsonValue::Null) => Vec::new(),
                Some(JsonValue::Object(o)) if o.is_empty() => Vec::new(),
                Some(_) => bail!("enqueuePlacement expects a list of distribution configs"),
            };
            let dungeon_id = match args.get(1) {
                None | Some(JsonValue::Null) => None,
                Some(v) => Some(v.as_u64().and_then(|v| u16::try_from(v).ok()).context("enqueuePlacement DungeonId must be 0-65535")?),
            };
            let token = host.new_waiting_promise();
            host.world_objects.tile_effects.push(ScriptTileEffect::EnqueuePlacement { token, distributions, dungeon_id });
            Ok(json!({"token": token}))
        }
        // world.dungeonId(position).
        "dungeonId" => {
            let p = vec2_arg(args, 0)?;
            let tiles = super::live_tiles(host, name)?;
            let (tile, _) = super::view_tile(tiles, p.x.floor() as i32, p.y.floor() as i32)?;
            Ok(json!(tile.dungeon_id))
        }
        // WorldCallbacks::placeMaterial / placeMod / setMaterialColor /
        // spawnLiquid / destroyLiquid -> modifyTiles.
        "placeMaterial" | "placeMod" | "setMaterialColor" | "spawnLiquid" | "destroyLiquid" => {
            use crate::world::tile_modification::{ModifyTileList, PositionedTileModification, TileModification};
            use crate::world::tile_protocol::TileLayer;
            let root = host.root.clone().context("tile modification requires assets")?;
            let p = vec2_arg(args, 0)?;
            let position = TilePos::new(p.x.floor() as i32, p.y.floor() as i32);
            let layer_of = |i: usize| -> Result<TileLayer> {
                match string_arg(args, i)?.to_ascii_lowercase().as_str() { "foreground" => Ok(TileLayer::Foreground), "background" => Ok(TileLayer::Background), other => bail!("Unsupported tile layer {other}") }
            };
            // MaterialHue is the byte itself.
            let hue = |i: usize| args.get(i).and_then(super::json_integer).map(|hue| hue as u8);
            // All but the two placements force their edit past creatures.
            let mut overlap = true;
            let modification = match name {
                "placeMaterial" => {
                    overlap = bool_arg_default(args, 4, false)?;
                    let layer = layer_of(1)?;
                    let material = &*string_arg(args, 2)?;
                    let material = root.gameplay().material_id(material).with_context(|| format!("Unknown material name {material}"))?;
                    TileModification::PlaceMaterial { layer, material, hue_shift: hue(3) }
                }
                "placeMod" => {
                    overlap = bool_arg_default(args, 4, false)?;
                    let layer = layer_of(1)?;
                    let tile_mod = &*string_arg(args, 2)?;
                    let tile_mod = root.gameplay().mod_id(tile_mod).with_context(|| format!("Unknown mod name {tile_mod}"))?;
                    TileModification::PlaceMod { layer, tile_mod, hue_shift: hue(3) }
                }
                "setMaterialColor" => {
                    let color = args.get(2).and_then(super::json_integer).context("setMaterialColor requires a color variant")? as u8;
                    TileModification::PlaceMaterialColor { layer: layer_of(1)?, color }
                }
                "spawnLiquid" => {
                    let liquid = args.get(1).and_then(super::json_integer).context("spawnLiquid requires a liquid id")? as u8;
                    TileModification::PlaceLiquid { liquid, level: f32_arg(args, 2)? }
                }
                // destroyLiquid: Vanilla removes the liquid and returns it.
                _ => TileModification::PlaceLiquid { liquid: 0, level: 0.0 },
            };
            let pending = host.world_objects.pending_object_at(position.x, position.y, world.geometry.width() as i32).is_some();
            let tiles = super::live_tiles(host, name)?;
            let removed = match super::view_tile(tiles, position.x, position.y)?.1.filter(|l| l.liquid_id != 0) {
                Some(liquid) => json!([liquid.liquid_id, liquid.level]),
                None if name == "destroyLiquid" => return Ok(JsonValue::Null),
                None => JsonValue::Null,
            };
            let blocked = pending || (!overlap && creature_at(&world, position));
            let applied = tiles.modify_tile(root.gameplay(), position, modification, blocked, false)?;
            if applied {
                host.world_objects.tile_effects.push(ScriptTileEffect::Modify(ModifyTileList {
                    modifications: vec![PositionedTileModification { position, modification }],
                    allow_entity_overlap: overlap,
                }));
            }
            Ok(match name {
                "destroyLiquid" if applied => removed,
                "destroyLiquid" | "setMaterialColor" => JsonValue::Null,
                _ => json!(applied),
            })
        }
        "entityName" => {
            let entity = i32_arg(args, 0)?;
            if let Some(name) = objects.as_ref().and_then(|service| service.with_entity(entity, |state| state.object_name.to_string())) {
                return Ok(json!(name));
            }
            if let Some(container) = container_of(entity) {
                let snapshot = containers.as_ref().context("container service")?.snapshot(container)?;
                return Ok(json!(snapshot.object_name));
            }
            // Item drops report their item name, Stagehands and Projectiles
            // their typeName; NPCs their identity name, Monsters their
            // custom name (WorldEntityCallbacks::entityName).
            Ok(match world.entity(entity) {
                Some(snapshot) if matches!(snapshot.entity_type, "itemDrop" | "stagehand" | "projectile") =>
                    optional(snapshot.archetype.as_deref()),
                Some(snapshot) => optional(snapshot.name.as_deref()),
                _ => JsonValue::Null,
            })
        }
        "entitySpecies" => {
            let entity = i32_arg(args, 0)?;
            Ok(optional(world.entity(entity).and_then(|s| s.species.as_deref())))
        }
        "entityGender" => {
            let entity = i32_arg(args, 0)?;
            Ok(optional(world.entity(entity).and_then(|s| s.gender.as_deref())))
        }
        "entityUniqueId" => {
            let entity = i32_arg(args, 0)?;
            if host.frame(id)?.entity_id == entity {
                return Ok(optional(host.frame(id)?.unique_id.clone()));
            }
            if let Some(unique) = objects.as_ref().and_then(|service| service.with_entity(entity, |state| state.unique_id.clone())) {
                return Ok(optional(unique.as_deref()));
            }
            let arena_unique = host.arena_unique_id(entity);
            Ok(optional(arena_unique.as_deref().or_else(|| world.player_unique_id(entity))))
        }
        "farmableStage" => {
            let entity = i32_arg(args, 0)?;
            Ok(optional(objects.and_then(|service| service.with_entity(entity, |state| state.farmable.as_ref().map(|f| f.stage))).flatten()))
        }
        // WorldServer::findUniqueEntity: a promise already finished with the
        // entity position, or failed with "Unknown entity".
        "findUniqueEntity" => {
            let unique = &*string_arg(args, 0)?;
            let object_position = objects.as_ref().and_then(|service| {
                let object_id = service.object_for_unique_id(unique)?;
                service.get(object_id).map(|state| [state.position[0] as f32, state.position[1] as f32])
            });
            let container_position = containers.as_ref().and_then(|service| {
                let container_id = service.container_for_unique_id(unique)?;
                service.snapshot(container_id).ok().map(|state| [state.position[0] as f32, state.position[1] as f32])
            });
            let position = object_position.or(container_position).or_else(|| host.arena_unique_position(unique))
                .or_else(|| world.player_by_unique_id(unique)?.position.map(|p| [p.x, p.y]));
            Ok(match position {
                Some(position) => json!({"ok": true, "value": position}),
                None => json!({"ok": false, "error": "Unknown entity"}),
            })
        }
        // WorldServer::loadUniqueEntity: sectors holding persisted entities
        // are resident with their World, so this resolves the entity id
        // (NullEntityId when no entity has that unique id).
        "loadUniqueEntity" => {
            let unique = &*string_arg(args, 0)?;
            let object = objects.as_ref().and_then(|service| {
                let object_id = service.object_for_unique_id(unique)?;
                service.get(object_id).and_then(|state| state.entity_id)
            });
            let container = containers.as_ref().and_then(|service| {
                let container_id = service.container_for_unique_id(unique)?;
                service.snapshot(container_id).ok().and_then(|state| state.entity_id)
            });
            let own = { let frame = host.frame(id)?; (frame.unique_id.as_deref() == Some(unique)).then_some(frame.entity_id) };
            let entity = object.or(container).or(own).or_else(|| host.arena_unique_entity(unique))
                .or_else(|| world.player_by_unique_id(unique).map(|player| player.id.0));
            Ok(json!(entity.unwrap_or(0)))
        }
        // WorldEntityCallbacks::stagehandType.
        "stagehandType" => {
            let entity = i32_arg(args, 0)?;
            Ok(optional(world.entity(entity).filter(|e| e.entity_type == "stagehand").and_then(|e| e.archetype.as_deref().map(str::to_owned))))
        }
        // WorldCallbacks universe flags (UniverseSettings).
        "setUniverseFlag" => {
            let flag = &*string_arg(args, 0)?;
            if let Some(settings) = crate::universe::settings::UniverseSettings::global() { settings.set_flag(flag)?; }
            Ok(JsonValue::Null)
        }
        "universeFlags" => Ok(json!(crate::universe::settings::UniverseSettings::global().map(|s| s.flags()).unwrap_or_default())),
        "universeFlagSet" => {
            let flag = &*string_arg(args, 0)?;
            Ok(json!(crate::universe::settings::UniverseSettings::global().is_some_and(|s| s.is_set(flag))))
        }
        "breakObject" => {
            let entity = i32_arg(args, 0)?;
            let smash = bool_arg_default(args, 1, false)?;
            let exists = objects.is_some_and(|service| service.object_for_entity(entity).is_some()) || container_of(entity).is_some();
            if exists { host.world_objects.object_breaks.push((entity, smash)); }
            Ok(json!(exists))
        }
        "containerSize" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let snapshot = containers.as_ref().context("container service")?.snapshot(container)?;
            Ok(json!(snapshot.slots.as_array().map_or(0, Vec::len)))
        }
        "containerItems" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            Ok(containers.as_ref().context("container service")?.snapshot(container)?.slots)
        }
        "containerItemAt" => {
            let entity = i32_arg(args, 0)?;
            let slot = slot_arg(1)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let slots = containers.as_ref().context("container service")?.snapshot(container)?.slots;
            Ok(slots.get(slot).cloned().unwrap_or(JsonValue::Null))
        }
        "containerTakeAll" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let items = containers.as_ref().context("container service")?.take_all(container)?;
            host.world_objects.dirty_containers.insert(container);
            Ok(JsonValue::Array(items.iter().map(|item| item.to_json()).collect()))
        }
        "containerConsume" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            let consumed = containers.as_ref().context("container service")?.consume_descriptor(container, &descriptor)?;
            if consumed { host.world_objects.dirty_containers.insert(container); }
            Ok(json!(consumed))
        }
        "containerConsumeAt" => {
            let entity = i32_arg(args, 0)?;
            let slot = slot_arg(1)?;
            let count = u32_arg(args, 2)? as u64;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let consumed = containers.as_ref().context("container service")?.consume_at(container, slot, count)?;
            if consumed { host.world_objects.dirty_containers.insert(container); }
            Ok(json!(consumed))
        }
        "containerAvailable" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            let available = containers.as_ref().context("container service")?
                .with_bag(container, |bag, _| Ok((bag.available(&descriptor, false), false)))?;
            Ok(json!(available))
        }
        "containerTakeAt" | "containerTakeNumItemsAt" => {
            let entity = i32_arg(args, 0)?;
            let slot = slot_arg(1)?;
            let count = if name == "containerTakeAt" { u64::MAX } else { u64::from(u32_arg(args, 2)?) };
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let taken = containers.as_ref().context("container service")?.with_bag(container, |bag, _| {
                if slot >= bag.size() { return Ok((None, false)); }
                let taken = bag.take_items(slot, count)?;
                let changed = taken.is_some();
                Ok((taken.map(|item| item.descriptor().to_json()), changed))
            })?;
            if taken.is_some() { host.world_objects.dirty_containers.insert(container); }
            Ok(taken.unwrap_or(JsonValue::Null))
        }
        "containerItemsCanFit" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null); };
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            let fit = containers.as_ref().context("container service")?.with_bag(container, |bag, items| {
                Ok((bag.items_can_fit(&items.create(&descriptor)?), false))
            })?;
            Ok(json!(fit))
        }
        // ContainerObject::addItems / putItems / swapItems: the leftover (or
        // swapped-out) item, null when nothing is left. Vanilla's
        // containerStackItems also calls addItems.
        "containerAddItems" | "containerStackItems" | "containerPutItemsAt" | "containerSwapItems" | "containerSwapItemsNoCombine" => {
            let entity = i32_arg(args, 0)?;
            let items_json = args.get(1).cloned().unwrap_or(JsonValue::Null);
            let Some(container) = container_of(entity) else { return Ok(items_json); };
            let descriptor = crate::root::ItemDescriptor::parse(&items_json)?;
            let slot = if matches!(name, "containerAddItems" | "containerStackItems") { None } else { Some(slot_arg(2)?) };
            let result = containers.as_ref().context("container service")?.with_bag(container, |bag, items| {
                if slot.is_some_and(|slot| slot >= bag.size()) { return Ok((None, false)); }
                let stack = if descriptor.is_empty() { None } else { Some(items.create(&descriptor)?) };
                let leftover = match (name, slot, stack) {
                    (_, None, Some(stack)) => bag.add_items(stack),
                    (_, None, None) => None,
                    ("containerPutItemsAt", Some(slot), Some(stack)) => bag.put_items(slot, stack)?,
                    ("containerPutItemsAt", Some(_), None) => None,
                    (_, Some(slot), stack) => {
                        // ItemBag::swapItems returns the item it was given,
                        // now empty, when all of it stacked.
                        let combining = name == "containerSwapItems" && stack.is_some() && bag.at(slot)?.is_some();
                        let left = bag.swap_items(slot, stack, name == "containerSwapItems")?;
                        if combining && left.is_none() {
                            let mut spent = descriptor.to_json();
                            spent["count"] = json!(0);
                            return Ok((Some(spent), true));
                        }
                        left
                    }
                };
                Ok((Some(leftover.map(|item| item.descriptor().to_json()).unwrap_or(JsonValue::Null)), true))
            })?;
            match result {
                Some(leftover) => {
                    host.world_objects.dirty_containers.insert(container);
                    Ok(leftover)
                }
                None => Ok(items_json),
            }
        }
        // Script-side open/close only changes the open counter used for the
        // open animation; Flux tracks openers per Player, so report whether
        // the target is a container.
        "containerOpen" | "containerClose" => Ok(json!(container_of(i32_arg(args, 0)?).is_some())),
        // WorldCallbacks itemDropItem: the drop's descriptor in any mode.
        "itemDropItem" => {
            let entity = i32_arg(args, 0)?;
            if let Some(crate::gameplay_lua::ScriptedSpawn::Item { descriptor, .. }) = pending_drop(&host.pending_spawns, entity).map(|i| &host.pending_spawns[i]) {
                return Ok(descriptor.to_json());
            }
            let drop = host.world_objects.item_drop_entities.get(&entity).copied();
            Ok(match (drop, host.world_objects.item_drops.as_ref()) {
                (Some(drop), Some(service)) => service.get(drop).map(|state| state.item.to_json()).unwrap_or(JsonValue::Null),
                _ => JsonValue::Null,
            })
        }
        // ServerWorldCallbacks::takeItemDrop(id, takenBy): ItemDrop::takeBy /
        // take, then the drop's descriptor; null when it cannot be taken.
        "takeItemDrop" => {
            let entity = i32_arg(args, 0)?;
            let taken_by = args.get(1).and_then(JsonValue::as_f64).map(|v| v as i32);
            if let Some(index) = pending_drop(&host.pending_spawns, entity) {
                let crate::gameplay_lua::ScriptedSpawn::Item { descriptor, .. } = host.pending_spawns.remove(index) else { unreachable!() };
                if let Some(frame) = host.current.as_mut() { Arc::make_mut(&mut frame.world).entities.remove(&entity); }
                return Ok(descriptor.to_json());
            }
            let drop = host.world_objects.item_drop_entities.get(&entity).copied();
            let (Some(drop), Some(service)) = (drop, host.world_objects.item_drops.clone()) else { return Ok(JsonValue::Null) };
            match service.script_take(drop, taken_by)? {
                Some(item) => {
                    host.world_objects.tile_effects.push(ScriptTileEffect::ItemDropTaken(drop));
                    Ok(item.to_json())
                }
                None => Ok(JsonValue::Null),
            }
        }
        // WorldCallbacks::placeObject(type, pos, direction (<0 = left), parameters)
        // -> ObjectDatabase::createForPlacement: false unless canPlaceObject
        // finds a valid orientation. The Object itself is added by the World
        // owner after the call; its spaces are reserved here so a second
        // placement in the same call sees them, as it would in Vanilla.
        "placeObject" => {
            let name = string_arg(args, 0)?.into_owned();
            let p = array_arg(args, 1)?;
            let position = [f32_arg(p, 0)?.floor() as i32, f32_arg(p, 1)?.floor() as i32];
            let direction = u8::from(!args.get(2).and_then(JsonValue::as_f64).is_some_and(|d| d < 0.0));
            let parameters = args.get(3).filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
            let root = host.root.clone().context("placeObject requires assets")?;
            let resolved = root.object_database().resolve_config(&name, parameters.clone())
                .and_then(|resolved| Ok((crate::item::object::compile_object_placement_orientations(&resolved, root.gameplay().as_ref(), root.assets())?, resolved)));
            let (orientations, resolved) = match resolved {
                Ok(resolved) => resolved,
                Err(error) => {
                    tracing::warn!(object = %name, error = %format!("{error:#}"), "Could not create placable object");
                    return Ok(json!(false));
                }
            };
            let tiles = super::live_tiles(host, "placeObject")?;
            let reserved = &host.world_objects.pending_objects.values()
                .flat_map(|object| object.spaces.iter().map(|space| [object.position[0] + space[0], object.position[1] + space[1]]))
                .collect::<BTreeSet<_>>();
            let Some(spaces) = find_valid_orientation(tiles, root.gameplay().as_ref(), position, direction, &orientations, reserved)? else {
                return Ok(json!(false));
            };
            let index = orientations.iter().find(|candidate| {
                let own = candidate.orientation.spaces.iter().map(|space| [position[0] + space[0], position[1] + space[1]]).collect::<BTreeSet<_>>();
                own == spaces.iter().copied().collect::<BTreeSet<_>>()
            });
            let id = crate::entity::model::reserve_server_entity_id()?;
            host.world_objects.pending_objects.insert(id.0, PendingObject {
                name: Arc::from(name.as_str()), position,
                config: Arc::new(crate::item::object::merged_object_config(&resolved, index.map(|selected| selected.index))),
                spaces: index.map(|selected| selected.orientation.spaces.clone()).unwrap_or_default(),
            });
            host.world_objects.tile_effects.push(ScriptTileEffect::PlaceObject { id, name, position, direction, parameters });
            Ok(json!(true))
        }
        // WorldEntityCallbacks::containerItemApply = swapItems(offset, items, false).
        "containerItemApply" => {
            let entity = i32_arg(args, 0)?;
            let items_json = args.get(1).cloned().unwrap_or(JsonValue::Null);
            let Some(container) = container_of(entity) else { return Ok(items_json) };
            let offset = u32_arg(args, 2)? as usize;
            let descriptor = crate::root::ItemDescriptor::parse(&items_json)?;
            let result = containers.as_ref().context("container service")?.with_bag(container, |bag, items| {
                if offset >= bag.size() { return Ok((None, false)); }
                let stack = if descriptor.is_empty() { None } else { Some(items.create(&descriptor)?) };
                let swapped = bag.swap_items(offset, stack, false)?;
                Ok((Some(swapped.map(|item| item.descriptor().to_json()).unwrap_or(JsonValue::Null)), true))
            })?;
            match result {
                Some(value) => { host.world_objects.dirty_containers.insert(container); Ok(value) }
                None => Ok(items_json),
            }
        }
        "containerItemsFitWhere" => {
            let entity = i32_arg(args, 0)?;
            let Some(container) = container_of(entity) else { return Ok(JsonValue::Null) };
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            let (leftover, slots) = containers.as_ref().context("container service")?.with_bag(container, |bag, items| {
                if descriptor.is_empty() { return Ok(((0, Vec::new()), false)); }
                Ok((bag.items_fit_where(&items.create(&descriptor)?), false))
            })?;
            Ok(json!({"leftover": leftover, "slots": slots}))
        }
        // WorldEntityCallbacks::entityDescription(id, species): an
        // InspectableEntity asked with a species answers
        // inspectionDescription(species) (Object: `inspectionDescription`,
        // else `<species>Description`, else description(); Plant / Player:
        // nothing); everything else answers Entity::description().
        "entityDescription" => {
            let entity = i32_arg(args, 0)?;
            let species = args.get(1).and_then(JsonValue::as_str);
            if let Some(ObjectFacts { config, .. }) = host.object_facts(entity)? {
                let text = |key: &str| config.get(key).and_then(JsonValue::as_str);
                // Object::description = configValue("description", shortDescription()).
                let description = text("description").or_else(|| text("shortdescription")).unwrap_or("");
                let inspection = species.and_then(|species| text("inspectionDescription")
                    .or_else(|| config.get(format!("{species}Description")).and_then(JsonValue::as_str)));
                return Ok(json!(inspection.unwrap_or(description)));
            }
            let Some(snapshot) = world.entity(entity) else { return Ok(JsonValue::Null) };
            Ok(match snapshot.entity_type {
                "plant" | "player" if species.is_some() => JsonValue::Null,
                // Monster::description / Npc::description.
                "monster" => {
                    let root = host.root.clone().context("entityDescription requires assets")?;
                    let described = snapshot.archetype.as_deref()
                        .and_then(|name| root.entities().monster(name)).and_then(|archetype| archetype.description.clone());
                    json!(described.as_deref().unwrap_or("Some indescribable horror"))
                }
                "npc" => json!("Some funny looking person"),
                _ => json!(snapshot.description.as_deref().unwrap_or("")),
            })
        }
        // WorldEntityCallbacks::entityCurrency / entityHasCountOfItem: Players
        // only, from the inventory the owning client replicates.
        "entityCurrency" | "entityHasCountOfItem" => {
            let entity = i32_arg(args, 0)?;
            let root = host.root.clone().context("Player inventory callbacks require assets")?;
            let Some(inventory) = world.entity(entity).and_then(|snapshot| snapshot.extra.as_ref()?.player.as_ref())
                .and_then(|(uuid, _)| root.items().live_player_inventories().get(uuid)) else { return Ok(JsonValue::Null) };
            if name == "entityCurrency" {
                return Ok(json!(inventory.currencies.get(&*string_arg(args, 1)?).copied().unwrap_or(0)));
            }
            let descriptor = crate::root::ItemDescriptor::parse(args.get(1).unwrap_or(&JsonValue::Null))?;
            let exact = args.get(2).and_then(JsonValue::as_bool).unwrap_or(false);
            Ok(json!(inventory.has_count_of_item(&descriptor, exact)))
        }
        // WorldEntityCallbacks::entityPortrait: PortraitEntity::portrait
        // (Npc, Player, Monster) as Drawable JSON.
        "entityPortrait" => {
            use crate::entity::portrait::{self, PortraitMode};
            let entity = i32_arg(args, 0)?;
            let root = host.root.clone().context("entityPortrait requires assets")?;
            let Some(snapshot) = world.entity(entity) else { return Ok(JsonValue::Null) };
            let mode = PortraitMode::parse(&*string_arg(args, 1)?)?;
            if let Some((uuid, identity)) = snapshot.extra.as_ref().and_then(|extra| extra.player.as_ref()) {
                let inventory = root.items().live_player_inventories().get(uuid);
                let equipment = inventory.as_ref().map(|inventory| inventory.equipment.as_slice()).unwrap_or(&[]);
                return Ok(JsonValue::Array(portrait::player_portrait(&root, identity, equipment, mode)?));
            }
            if !matches!(snapshot.entity_type, "npc" | "monster") { return Ok(JsonValue::Null); }
            // Master state: the executing entity's frame, else the lent arena.
            let own = host.frame(id).ok().filter(|frame| frame.entity_id == entity)
                .map(|frame| (frame.creature.as_deref().cloned(), frame.config.clone()));
            let (creature, config) = match own {
                Some(own) => own,
                None => match host.arena_mut().and_then(|arena| arena.get(&crate::game::EntityId(entity))) {
                    Some(other) => (other.creature.as_deref().cloned(), other.script.as_ref().map(|script| script.config.clone()).unwrap_or_default()),
                    None => return Ok(JsonValue::Null),
                },
            };
            let Some(creature) = creature else { return Ok(JsonValue::Null) };
            if let Some(npc) = creature.npc.as_deref() {
                return Ok(JsonValue::Array(portrait::npc_portrait(&root, npc, mode)?));
            }
            // Monster::portrait: `portraitIcon`, else the animator's parts.
            if let Some(icon) = config.get("portraitIcon").and_then(JsonValue::as_str) {
                let icon = crate::entity::animator::ImageDrawable::make(root.assets(), icon.to_owned(), 1.0, true, [0.0, 0.0])?;
                return Ok(json!([icon.to_json()]));
            }
            let mut animator = creature.animator.clone();
            animator.set_flipped(!creature.reversed);
            Ok(JsonValue::Array(animator.drawables(root.assets())?.into_iter().map(|mut drawable| {
                drawable.scale(8.0);
                drawable.to_json()
            }).collect()))
        }
        _ => bail!("unsupported world object callback {name}"),
    }
}

impl HostState {
    fn arena_unique_id(&mut self, entity: i32) -> Option<String> {
        self.arena_mut()?.get(&crate::game::EntityId(entity)).and_then(|entity| entity.unique_id.clone())
    }

    fn arena_unique_entity(&mut self, unique: &str) -> Option<i32> {
        self.arena_mut()?.values().find(|entity| entity.unique_id.as_deref() == Some(unique)).map(|entity| entity.handle.id.0)
    }

    fn arena_unique_position(&mut self, unique: &str) -> Option<[f32; 2]> {
        self.arena_mut()?.values()
            .find(|entity| entity.unique_id.as_deref() == Some(unique))
            .map(|entity| [entity.transform.position.x, entity.transform.position.y])
    }
}

impl WorldGameplayLuaRuntime {
    /// Give scripts access to this World's Object and Container services.
    pub fn bind_world_services(&mut self, objects: Option<Arc<ObjectService>>, containers: Option<Arc<ContainerService>>) {
        if let Ok(mut host) = self.host.lock() {
            if host.world_objects.objects.is_none() && host.world_objects.containers.is_none() {
                host.world_objects.objects = objects;
                host.world_objects.containers = containers;
            }
        }
    }

    /// ItemDrop service and the World's entity -> drop index.
    pub fn bind_item_drops(&mut self, drops: Option<Arc<crate::item::ItemDropService>>, index: Arc<BTreeMap<i32, u64>>) {
        if let Ok(mut host) = self.host.lock() {
            if host.world_objects.item_drops.is_none() { host.world_objects.item_drops = drops; }
            host.world_objects.item_drop_entities = index;
        }
    }

    /// `world.breakObject` requests made by scripts since the last call.
    pub fn take_object_breaks(&mut self) -> Vec<(i32, bool)> {
        self.host.lock().map(|mut host| std::mem::take(&mut host.world_objects.object_breaks)).unwrap_or_default()
    }

    /// Tile effects scripts requested since the last call.
    pub fn take_tile_effects(&mut self) -> Vec<ScriptTileEffect> {
        self.host.lock().map(|mut host| {
            host.world_objects.pending_objects.clear();
            std::mem::take(&mut host.world_objects.tile_effects)
        }).unwrap_or_default()
    }

    /// Containers whose contents scripts changed since the last call.
    pub fn take_dirty_containers(&mut self) -> BTreeSet<u64> {
        self.host.lock().map(|mut host| std::mem::take(&mut host.world_objects.dirty_containers)).unwrap_or_default()
    }
}

const EMPTY_MATERIAL: u16 = 65_535;
/// isRealMaterial: below the meta material range.
fn is_real_material(material: u16) -> bool { material < 65_520 }
use crate::world::tile_rules::is_connectable_material;

/// Vanilla: ObjectOrientation::placementValid + anchorsValid over the live
/// tile view. `reserved` holds spaces of Objects placed earlier in the same
/// script call; `tilled` / `soil` are MaterialDatabase::isTilledMod / isSoil.
fn orientation_valid(
    tiles: &mut dyn crate::gameplay_lua::GameplayTileView,
    position: [i32; 2],
    orientation: &crate::item::object::ObjectOrientationAuthority,
    reserved: &BTreeSet<[i32; 2]>,
    tilled: &dyn Fn(u16) -> bool,
    soil: &dyn Fn(u16) -> bool,
) -> Result<bool> {
    use crate::world::tile_protocol::TileLayer;
    // placementValid: tileIsOccupied(space, Foreground) || isTileProtected(space).
    for space in &orientation.spaces {
        let (x, y) = (position[0] + space[0], position[1] + space[1]);
        let Some((tile, _)) = tiles.view_tile(TilePos::new(x, y))? else { return Ok(false) };
        if tile.foreground_material != EMPTY_MATERIAL
            || tiles.dungeon_protected(tile.dungeon_id)
            || tiles.tile_entity_occupied(TilePos::new(x, y), false)
            || reserved.contains(&[x, y])
        {
            return Ok(false);
        }
    }
    if orientation.anchors.is_empty() { return Ok(true); }
    let mut any_valid = false;
    for anchor in &orientation.anchors {
        let (x, y) = (position[0] + anchor.position[0], position[1] + anchor.position[1]);
        let anchor_valid = match tiles.view_tile(TilePos::new(x, y))? {
            None => false,
            Some((tile, _)) => {
                let foreground = matches!(anchor.layer, TileLayer::Foreground);
                let (material, tile_mod) = if foreground { (tile.foreground_material, tile.foreground_mod) }
                    else { (tile.background_material, tile.background_mod) };
                // WorldTile::isConnectable: connectable material, or
                // foreground Platform / Block collision.
                (is_connectable_material(material) || (foreground && matches!(tile.collision, 2 | 5)))
                    && (!anchor.require_tilled || tilled(tile_mod))
                    && (!anchor.require_soil || soil(material))
                    && anchor.material.is_none_or(|required| required == material)
            }
        };
        if anchor_valid { any_valid = true; } else if !orientation.anchor_any { return Ok(false); }
    }
    Ok(any_valid)
}

/// Vanilla: ObjectConfig::findValidOrientation(world, position, direction).
/// Returns the world spaces of the chosen orientation.
fn find_valid_orientation(
    tiles: &mut dyn crate::gameplay_lua::GameplayTileView,
    gameplay: &crate::root::GameplayDatabases,
    position: [i32; 2],
    direction: u8,
    orientations: &[crate::item::object::ObjectPlacementOrientation],
    reserved: &BTreeSet<[i32; 2]>,
) -> Result<Option<Vec<[i32; 2]>>> {
    let tilled = |tile_mod: u16| gameplay.tile_mod(tile_mod).is_some_and(|definition| definition.tilled);
    let soil = |material: u16| gameplay.material(material).is_some_and(|definition| definition.soil);
    let mut chosen = None;
    for candidate in orientations.iter().filter(|candidate| candidate.direction_affinity == Some(direction)) {
        if orientation_valid(tiles, position, &candidate.orientation, reserved, &tilled, &soil)? { chosen = Some(candidate); break; }
    }
    if chosen.is_none() {
        for candidate in orientations {
            if orientation_valid(tiles, position, &candidate.orientation, reserved, &tilled, &soil)? { chosen = Some(candidate); break; }
        }
    }
    Ok(chosen.map(|candidate| candidate.orientation.spaces.iter()
        .map(|space| [position[0] + space[0], position[1] + space[1]]).collect()))
}

fn pending_drop(spawns: &[crate::gameplay_lua::ScriptedSpawn], entity: i32) -> Option<usize> {
    spawns.iter().position(|spawn| matches!(spawn, crate::gameplay_lua::ScriptedSpawn::Item { id, .. } if id.0 == entity))
}

/// A list argument; an empty Lua table may arrive as a JSON object.
fn list_arg(args: &[JsonValue], index: usize) -> Result<&[JsonValue]> {
    match args.get(index) {
        Some(JsonValue::Array(list)) => Ok(list),
        Some(JsonValue::Object(map)) if map.is_empty() => Ok(&[]),
        _ => bail!("argument {} must be a list", index + 1),
    }
}

/// `EntityMap::spaceIsOccupied`: the entities with a collision area that are
/// not ephemeral.
fn creature_at(world: &crate::gameplay_lua::GameplayWorldSnapshot, tile: TilePos) -> bool {
    world.entities.values().filter(|entity| matches!(entity.entity_type, "player" | "monster" | "npc" | "vehicle")).any(|entity| {
        let (Some(at), Some([x0, y0, x1, y1])) = (entity.position, entity.collision_bounds) else { return false };
        let x = world.geometry.diff_f32(at.x, tile.x as f32);
        let y = at.y - tile.y as f32;
        x + x0 < 1.0 && x + x1 > 0.0 && y + y0 < 1.0 && y + y1 > 0.0
    })
}

#[cfg(test)]
mod placement_tests {
    use super::*;
    use crate::{entity::ObjectAnchor, item::object::ObjectOrientationAuthority};
    use crate::world::{tile_protocol::TileLayer, w2::sector::{DenseTile, LiquidState}};

    /// Solid ground at y < 10, air above; a non-ephemeral plant at (5, 10)
    /// and an ephemeral one at (6, 10).
    struct Ground;
    impl crate::gameplay_lua::GameplayTileView for Ground {
        fn view_tile(&mut self, position: TilePos) -> Result<Option<(DenseTile, Option<LiquidState>)>> {
            let mut tile = super::super::null_view_tile().0;
            let material = if position.y < 10 { 1 } else { EMPTY_MATERIAL };
            tile.foreground_material = material;
            tile.background_material = material;
            tile.dungeon_id = 65_535;
            tile.collision = if position.y < 10 { 5 } else { 1 };
            Ok(Some((tile, None)))
        }
        fn dungeon_gravity(&self, _: u16) -> Option<f32> { None }
        fn dungeon_breathable(&self, _: u16) -> Option<bool> { None }
        fn dungeon_protected(&self, _: u16) -> bool { false }
        fn tile_entity_occupied(&mut self, position: TilePos, include_ephemeral: bool) -> bool {
            position == TilePos::new(5, 10) || (include_ephemeral && position == TilePos::new(6, 10))
        }
    }

    #[test]
    fn place_object_validity_follows_vanilla_orientation_checks() {
        let orientation = ObjectOrientationAuthority {
            spaces: vec![[0, 0], [1, 0]],
            anchors: vec![[0, -1], [1, -1]].into_iter().map(|position| ObjectAnchor {
                layer: TileLayer::Foreground, position, require_tilled: false, require_soil: false, material: None,
            }).collect(),
            anchor_any: false,
        };
        let no = |_: u16| false;
        let mut reserved = BTreeSet::new();
        let valid = |position, reserved: &BTreeSet<[i32; 2]>|
            orientation_valid(&mut Ground, position, &orientation, reserved, &no, &no).unwrap();
        assert!(valid([20, 10], &reserved));
        // Inside terrain, without support, and on a non-ephemeral Plant.
        assert!(!valid([20, 9], &reserved));
        assert!(!valid([20, 11], &reserved));
        assert!(!valid([4, 10], &reserved));
        // Ephemeral Plants do not block placement (includeEphemeral = false).
        assert!(valid([6, 10], &reserved));
        // A second placement in the same script call sees the first one.
        reserved.insert([21, 10]);
        assert!(!valid([20, 10], &reserved));
    }
}
