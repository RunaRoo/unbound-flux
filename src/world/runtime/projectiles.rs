//! Server-master Projectiles on the World owner thread: spawning
//! (`world.spawnProjectile`, projectile actions, weather), the master tick,
//! replication (EntityType::Projectile), destruction with reap actions and
//! the execution of projectile World effects.

use super::*;
use crate::combat::EntityDamageTeam;
use crate::entity::physics::{PhysicsWorld, V2};
use crate::entity::projectile::{
    Projectile, ProjectileDatabase, ProjectileEffect, ProjectileWorld, WeatherProjectileConfig,
};
use crate::entity::runtime::GridPhysics;

/// Live projectiles and deferred projectile work of one World.
#[derive(Default)]
pub(crate) struct ProjectileRuntime {
    pub(super) live: BTreeMap<i32, (crate::entity::EntityHandle, Projectile)>,
    /// `doWithDelay`: (due step, effect).
    delayed: Vec<(u64, ProjectileEffect)>,
    database: Option<Arc<ProjectileDatabase>>,
    /// Weather name -> projectile spawn configs.
    weather_configs: BTreeMap<String, Arc<Vec<WeatherProjectileConfig>>>,
}

/// Per-projectile constants for one tick.
struct ProjectileTickContext<'a> {
    id: i32,
    root: &'a Arc<RustRoot>,
    db: &'a Arc<ProjectileDatabase>,
    positions: &'a BTreeMap<i32, V2>,
    world_gravity: f32,
}

/// Projectile view of the World grid for one tick.
struct ProjectileGrid<'a, 'b> {
    physics: GridPhysics<'a, RuntimeEntityGrid<'b>>,
    positions: &'a BTreeMap<i32, V2>,
    root: &'a RustRoot,
    database: &'a ProjectileDatabase,
}

impl ProjectileWorld for ProjectileGrid<'_, '_> {
    fn physics(&mut self) -> &mut dyn PhysicsWorld { &mut self.physics }
    fn foreground_empty(&mut self, tile: [i32; 2]) -> Result<bool> {
        Ok(self.physics.0.tile(TilePos::new(tile[0], tile[1]))?
            .is_some_and(|tile| tile.foreground_material == EMPTY_MATERIAL_ID))
    }
    fn entity_position(&self, entity_id: i32) -> Option<V2> {
        if entity_id == 0 { return None; }
        self.positions.get(&entity_id).copied()
    }
    fn asset_json(&self, path: &str) -> Result<serde_json::Value> {
        Ok(self.root.assets().read_json(path)?.as_ref().clone())
    }
    fn database(&self) -> &ProjectileDatabase { self.database }
}

impl ProjectileRuntime {
    pub(super) fn live_iter(&self) -> impl Iterator<Item = (&i32, &(crate::entity::EntityHandle, Projectile))> { self.live.iter() }
    pub(super) fn contains_live(&self, entity_id: i32) -> bool { self.live.contains_key(&entity_id) }
}

impl RustWorldRuntime {
    pub(crate) fn projectile_database(&mut self) -> Result<Arc<ProjectileDatabase>> {
        if let Some(db) = self.projectiles.database.clone() { return Ok(db); }
        let root = self.root.clone().context("projectiles require RustRoot")?;
        let db = ProjectileDatabase::shared(root.assets().as_ref())?;
        self.projectiles.database = Some(db.clone());
        Ok(db)
    }

    /// Positions of every entity a projectile can track or inherit from.
    fn projectile_positions(&self) -> BTreeMap<i32, V2> {
        let mut positions: BTreeMap<i32, V2> = self.server_entities.entities()
            .map(|e| (e.handle.id.0, [e.transform.position.x, e.transform.position.y])).collect();
        for (id, p) in self.server_entities.player_positions() { positions.insert(id, [p.x, p.y]); }
        for (id, (_, projectile)) in &self.projectiles.live { positions.insert(*id, projectile.position()); }
        positions
    }

    /// Source entity position and team (`setSourceEntity` on init).
    fn projectile_source(&self, entity_id: i32) -> Option<(V2, EntityDamageTeam)> {
        if entity_id == 0 { return None; }
        if let Some(entity) = self.server_entities.entity(EntityId(entity_id)) {
            let team = crate::entity::creature::team(entity).unwrap_or_default();
            return Some(([entity.transform.position.x, entity.transform.position.y], team));
        }
        if let Some(p) = self.server_entities.player_positions().get(&entity_id) {
            return Some(([p.x, p.y], self.entities.player_damage_team(entity_id).unwrap_or_default()));
        }
        self.projectiles.live.get(&entity_id).map(|(_, p)| (p.position(), p.team))
    }

    /// `World::addEntity(projectile)`: init on the master and replicate.
    pub(crate) fn add_projectile(&mut self, mut projectile: Projectile) -> Result<i32> {
        let geometry = self.geometry();
        let source = self.projectile_source(projectile.source_entity);
        projectile.init(geometry, source);
        let position = projectile.position();
        let handle = self.server_entities.allocate_static_handle(Vec2::new(position[0], position[1]))?;
        self.server_entities.set_static_bounds(handle.id, projectile.bound_box());
        let state = projectile.net_state()?;
        let full = state.full();
        let create = crate::entity::EntityCreate {
            entity_type: crate::entity::EntityType::Projectile,
            store_data: projectile.net_store()?,
            first_net_state: full.clone(),
            entity_id: handle.id.0,
        };
        if let Err(error) = self.entities.register_server_entity_with_snapshot(create, Some(full)) {
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        projectile.last_wire = Some(state);
        let mut projectile = projectile;
        projectile.mc.ignore_physics_entity = Some(handle.id.0);
        self.projectiles.live.insert(handle.id.0, (handle, projectile));
        Ok(handle.id.0)
    }

    /// `WorldCallbacks::spawnProjectile`.
    pub(crate) fn spawn_projectile(
        &mut self,
        kind: &str,
        position: Vec2<f32>,
        source: Option<i32>,
        direction: Option<Vec2<f32>>,
        track_source: bool,
        parameters: &Value,
    ) -> Result<i32> {
        let db = self.projectile_database()?;
        let mut projectile = db.create(kind, parameters)?;
        projectile.set_initial_position([position.x, position.y]);
        let d = direction.unwrap_or(Vec2::new(0.0, 0.0));
        projectile.set_initial_direction([d.x, d.y]);
        projectile.set_source_entity(source.unwrap_or(0), track_source);
        self.add_projectile(projectile)
    }

    /// Projectile damage areas for the server DamageManager.
    pub(super) fn projectile_combatants(&self) -> Vec<crate::combat::Combatant> {
        let geometry = self.geometry();
        let mut list = Vec::new();
        for (id, (_, projectile)) in &self.projectiles.live {
            let damage_sources = match projectile.damage_sources(geometry) {
                Ok(sources) => sources,
                Err(error) => {
                    tracing::warn!(projectile = %projectile.type_name(), %error, "invalid projectile damage source skipped");
                    continue;
                }
            };
            let p = projectile.position();
            list.push(crate::combat::Combatant {
                id: *id,
                owner: crate::combat::manager::SERVER_CONNECTION,
                master_only: projectile.master_only(),
                position: Vec2::new(p[0], p[1]),
                team: projectile.team,
                meta_bound_box: projectile.bound_box(),
                hit_poly: None,
                shield_polys: Vec::new(),
                hittable: false,
                damage_sources,
            });
        }
        list
    }

    /// `Projectile::hitOther` for a server hit request.
    pub(super) fn projectile_hit_other(&mut self, causing: i32, target: i32) -> bool {
        if !self.projectiles.live.contains_key(&causing) { return false; }
        let geometry = self.geometry();
        let victim = self.server_entities.entity(EntityId(target)).map(|entity| {
            let team = crate::entity::creature::team(entity).map(|t| t.team_type).unwrap_or_default();
            let poly = crate::entity::creature::hit_poly(entity)
                .map(|p| crate::entity::physics::PolyF::new(p.vertexes.iter().map(|v| [v.x, v.y]).collect()));
            (team, poly)
        });
        if let Some((_, projectile)) = self.projectiles.live.get_mut(&causing) {
            projectile.hit_other(target, victim, geometry);
        }
        true
    }

    /// Master tick of every projectile, weather spawning, deferred actions,
    /// replication and destruction.
    pub(super) fn tick_projectiles(&mut self, step: u64, dt: f32, mut lua: Option<&mut WorldGameplayLuaRuntime>) -> Result<()> {
        self.spawn_weather_projectiles(dt)?;
        // Deferred actions that are due.
        let due: Vec<ProjectileEffect> = {
            let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.projectiles.delayed)
                .into_iter().partition(|(at, _)| *at <= step);
            self.projectiles.delayed = waiting;
            ready.into_iter().map(|(_, e)| e).collect()
        };
        for effect in due { self.apply_projectile_effect(effect, step, true)?; }
        if self.projectiles.live.is_empty() { return Ok(()); }

        let root = self.root.clone().context("projectiles require RustRoot")?;
        let db = self.projectile_database()?;
        let positions = self.projectile_positions();
        // Scripted projectiles see the World as it is before this pass.
        let scripted = lua.is_some() && self.projectiles.live.values().any(|(_, p)| p.scripted());
        let snapshot = if scripted { Some(self.gameplay_lua_snapshot(WorldStep(step))?) } else { None };
        let mut live = std::mem::take(&mut self.projectiles.live);
        let mut effects = Vec::new();
        let mut dead = Vec::new();
        let world_gravity = self.world_gravity;
        let mut scratch = crate::entity::physics::PhysicsScratch::default();
        // Recycled stand-in while a projectile is lent to its script.
        let mut spare: Option<Projectile> = None;
        for (id, (_, slot)) in live.iter_mut() {
            let script = match (lua.as_deref_mut(), snapshot.as_ref()) {
                (Some(lua), Some(snapshot)) if slot.scripted() => Some((lua, snapshot.clone())),
                _ => None,
            };
            let result = self.tick_one_projectile(*id, slot, script, &mut spare, step, dt, &root, &db, &positions, world_gravity, &mut scratch, &mut effects);
            match result {
                Ok(true) => dead.push(*id),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(projectile = %slot.type_name(), %error, "projectile tick failed; destroying it");
                    dead.push(*id);
                }
            }
        }
        // Replication.
        let mut changed = false;
        for (id, (handle, projectile)) in live.iter_mut() {
            let p = projectile.position();
            self.server_entities.update_static_handle(*handle, Vec2::new(p[0], p[1]))?;
            let next = projectile.net_state()?;
            let delta = projectile.last_wire.as_ref().and_then(|previous| next.top_delta(previous));
            if delta.is_some() {
                self.entities.set_server_replication(*id, next.full(), delta)?;
                projectile.last_wire = Some(next);
                changed = true;
            } else {
                self.entities.clear_server_delta(*id)?;
            }
        }
        for id in &dead {
            if let Some((handle, projectile)) = live.remove(id) {
                let final_state = projectile.last_wire.as_ref().map(|s| s.full()).unwrap_or_default();
                if self.entities.entity_exists(handle.id.0) {
                    let recipients = self.server_entities.clients_knowing(handle.id);
                    let broadcast = self.entities.destroy_server_entity_for(recipients, crate::entity::EntityDestroy {
                        entity_id: handle.id.0,
                        final_net_state: final_state,
                        death: true,
                    })?;
                    self.enqueue_entity_broadcast(broadcast);
                }
                self.server_entities.release_static_handle(handle);
                changed = true;
            }
        }
        // Actions may spawn more projectiles: merge back first.
        let added = std::mem::take(&mut self.projectiles.live);
        live.extend(added);
        self.projectiles.live = live;
        for effect in effects { self.apply_projectile_effect(effect, step, false)?; }
        // World side effects of projectile scripts (spawns, properties, tile
        // and other script effects), committed like the entity pass does.
        if let (Some(lua), true) = (lua.as_deref_mut(), snapshot.is_some()) {
            self.apply_script_world_effects(lua)?;
            for (key, value) in lua.take_property_writes() { self.set_property(key, value); }
            let spawns = lua.take_scripted_spawns();
            if !spawns.is_empty() { self.apply_scripted_spawns(spawns, WorldStep(step))?; }
        }
        if changed { self.refresh_all_entity_interests()?; }
        Ok(())
    }

    /// WorldStorage sector unload of Projectiles (never persistent):
    /// removeEntity + destructEntity, so uninit runs but no death actions
    /// and clients see the removal without death.
    pub(super) fn unload_projectiles(&mut self, ids: &[i32], mut lua: Option<&mut WorldGameplayLuaRuntime>, step: u64) -> Result<()> {
        let scripted = lua.is_some() && ids.iter().any(|id| self.projectiles.live.get(id).is_some_and(|(_, p)| p.scripted()));
        let snapshot = if scripted { Some(self.gameplay_lua_snapshot(WorldStep(step))?) } else { None };
        for id in ids {
            let Some((handle, projectile)) = self.projectiles.live.remove(id) else { continue; };
            let final_state = projectile.last_wire.as_ref().map(|s| s.full()).unwrap_or_default();
            if projectile.scripted() {
                if let (Some(lua), Some(snapshot)) = (lua.as_deref_mut(), snapshot.as_ref()) {
                    lua.remove_projectile(*id, projectile, snapshot.clone())?;
                }
            }
            if self.entities.entity_exists(handle.id.0) {
                let recipients = self.server_entities.clients_knowing(handle.id);
                let broadcast = self.entities.destroy_server_entity_for(recipients, crate::entity::EntityDestroy {
                    entity_id: handle.id.0,
                    final_net_state: final_state,
                    death: false,
                })?;
                self.enqueue_entity_broadcast(broadcast);
            }
            self.server_entities.release_static_handle(handle);
        }
        if let (Some(lua), true) = (lua, snapshot.is_some()) {
            self.apply_script_world_effects(lua)?;
            for (key, value) in lua.take_property_writes() { self.set_property(key, value); }
            let spawns = lua.take_scripted_spawns();
            if !spawns.is_empty() { self.apply_scripted_spawns(spawns, WorldStep(step))?; }
        }
        self.refresh_all_entity_interests()
    }

    /// `Projectile::update` + the World's shouldDestroy / destroy / uninit for
    /// one master projectile. Returns true when it was destroyed.
    #[allow(clippy::too_many_arguments)]
    fn tick_one_projectile(
        &mut self,
        id: i32,
        slot: &mut Projectile,
        mut script: Option<(&mut WorldGameplayLuaRuntime, Arc<GameplayWorldSnapshot>)>,
        spare: &mut Option<Projectile>,
        step: u64,
        dt: f32,
        root: &Arc<RustRoot>,
        db: &Arc<ProjectileDatabase>,
        positions: &BTreeMap<i32, V2>,
        world_gravity: f32,
        scratch: &mut crate::entity::physics::PhysicsScratch,
        effects: &mut Vec<ProjectileEffect>,
    ) -> Result<bool> {
        let ctx = ProjectileTickContext { id, root, db, positions, world_gravity };
        let mut call = |this: &mut Self, slot: &mut Projectile, op: crate::gameplay_lua::world_runtime::ProjectileScriptCall<'static>,
                        effects: &mut Vec<ProjectileEffect>| -> Result<Option<serde_json::Value>> {
            match script.as_mut() {
                Some((lua, snapshot)) => this.projectile_script_call(&ctx, slot, spare, &mut **lua, snapshot, op, effects),
                None => Ok(None),
            }
        };
        use crate::gameplay_lua::world_runtime::ProjectileScriptCall as Op;
        // Hits from the previous DamageManager pass (Projectile::hitOther).
        for target in std::mem::take(&mut slot.pending_hits) {
            call(self, slot, Op::Invoke { function: "hit", arguments: serde_json::json!([target]) }, effects)?;
        }
        slot.tick_before_script(dt);
        call(self, slot, Op::Update { step }, effects)?;
        {
            let storage = self.storage.as_mut().context("projectiles require World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut world = ProjectileGrid { physics: GridPhysics(&mut grid), positions, root: root.as_ref(), database: db.as_ref() };
            effects.extend(slot.tick_after_script(&mut world, scratch, dt)?);
        }
        if std::mem::take(&mut slot.pending_bounce) {
            call(self, slot, Op::Invoke { function: "bounce", arguments: serde_json::json!([]) }, effects)?;
        }
        // Projectile::shouldDestroy: the script's answer, else timeToLive <= 0.
        let destroy = match call(self, slot, Op::Invoke { function: "shouldDestroy", arguments: serde_json::json!([]) }, effects)? {
            Some(serde_json::Value::Bool(answer)) => answer,
            _ => slot.should_destroy(),
        };
        if !destroy { return Ok(false); }
        {
            let storage = self.storage.as_mut().context("projectiles require World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut world = ProjectileGrid { physics: GridPhysics(&mut grid), positions, root: root.as_ref(), database: db.as_ref() };
            match slot.destroy(&mut world) {
                Ok(list) => effects.extend(list),
                Err(error) => tracing::warn!(projectile = %slot.type_name(), %error, "projectile reap action failed"),
            }
        }
        call(self, slot, Op::Invoke { function: "destroy", arguments: serde_json::json!([]) }, effects)?;
        drop(call);
        // removeEntity -> Projectile::uninit.
        if let Some((lua, snapshot)) = script.as_mut() {
            let filler = spare.take().unwrap_or_else(|| slot.clone());
            let projectile = std::mem::replace(slot, filler);
            let returned = lua.remove_projectile(id, projectile, snapshot.clone())?;
            *spare = Some(std::mem::replace(slot, returned));
        }
        Ok(true)
    }

    /// One script operation on a scripted projectile; queued
    /// `projectile.processAction` requests run right after it.
    fn projectile_script_call(
        &mut self,
        ctx: &ProjectileTickContext<'_>,
        slot: &mut Projectile,
        spare: &mut Option<Projectile>,
        lua: &mut WorldGameplayLuaRuntime,
        snapshot: &Arc<GameplayWorldSnapshot>,
        op: crate::gameplay_lua::world_runtime::ProjectileScriptCall<'_>,
        effects: &mut Vec<ProjectileEffect>,
    ) -> Result<Option<serde_json::Value>> {
        if !slot.scripted() { return Ok(None); }
        let filler = spare.take().unwrap_or_else(|| slot.clone());
        let projectile = std::mem::replace(slot, filler);
        let outcome = {
            let storage = self.storage.as_mut().context("projectiles require World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: ctx.world_gravity, occupancy: tile_occupancy!(self), edits: None };
            lua.run_projectile(ctx.id, projectile, snapshot.clone(), op, grid.gameplay_tile_view(), None)
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                // The projectile was lost with the frame: the stand-in dies.
                slot.time_to_live = 0.0;
                slot.script_disabled = true;
                return Err(error);
            }
        };
        *spare = Some(std::mem::replace(slot, outcome.projectile));
        if !outcome.actions.is_empty() {
            let storage = self.storage.as_mut().context("projectiles require World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: ctx.world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut world = ProjectileGrid { physics: GridPhysics(&mut grid), positions: ctx.positions, root: ctx.root.as_ref(), database: ctx.db.as_ref() };
            for action in &outcome.actions { effects.extend(slot.script_action(action, &mut world)?); }
        }
        Ok(outcome.value)
    }

    /// Execute one projectile World effect (`doWithDelay` for delayed ones).
    fn apply_projectile_effect(&mut self, effect: ProjectileEffect, step: u64, delayed: bool) -> Result<()> {
        let delay = match &effect {
            ProjectileEffect::Spawn { delay_steps, .. } | ProjectileEffect::Explosion { delay_steps, .. } => *delay_steps,
            _ => 0,
        };
        if delay > 0 && !delayed {
            self.projectiles.delayed.push((step + u64::from(delay), effect));
            return Ok(());
        }
        let root = self.root.clone().context("projectile effects require RustRoot")?;
        let result: Result<()> = (|| match effect {
            ProjectileEffect::Spawn { projectile, .. } => self.add_projectile(*projectile).map(|_| ()),
            ProjectileEffect::Item { name, count, data, position } => {
                let descriptor = crate::root::ItemDescriptor::new(&name, count, data)?;
                self.spawn_randomized_item_drop(&descriptor, Vec2::new(position[0], position[1])).map(|_| ())
            }
            ProjectileEffect::Monster { kind, arguments, level, position } => {
                let seed = random::process_u64();
                self.spawn_scripted_monster(&kind, Vec2::new(position[0], position[1]), arguments, level, seed, WorldStep(step))
            }
            ProjectileEffect::Explosion { foreground_radius, background_radius, amount, damage_type, harvest_level, position, source, .. } => {
                let damage_type = match damage_type.to_ascii_lowercase().as_str() {
                    "protected" => TileDamageType::Protected, "plantish" => TileDamageType::Plantish,
                    "blockish" => TileDamageType::Blockish, "beamish" => TileDamageType::Beamish,
                    "explosive" => TileDamageType::Explosive, "fire" => TileDamageType::Fire,
                    "tilling" => TileDamageType::Tilling,
                    other => return Err(anyhow::anyhow!("unknown tileDamageType '{other}'")),
                };
                for (radius, layer) in [(foreground_radius, TileLayer::Foreground), (background_radius, TileLayer::Background)] {
                    let positions = tile_area_brush(radius, position);
                    if positions.is_empty() { continue; }
                    self.damage_tiles(DamageTileGroup {
                        positions,
                        layer,
                        source_position: Vec2::new(position[0], position[1]),
                        damage: crate::world::tile_protocol::TileDamage { damage_type, amount, harvest_level },
                        source_entity: source,
                    })?;
                }
                Ok(())
            }
            ProjectileEffect::PlaceMaterials { mut materials, center, radius, allow_entity_overlap } => {
                let open = self.find_empty_tiles(center, radius.max(0) as u32, materials.len())?;
                // random_shuffle with Random::randu64.
                for i in (1..materials.len()).rev() {
                    let j = (random::process_u64() % (i as u64 + 1)) as usize;
                    materials.swap(i, j);
                }
                for (position, name) in open.into_iter().zip(materials) {
                    let Some(material) = root.gameplay().material_id(&name) else {
                        tracing::warn!(material = %name, "projectile tile action: unknown material");
                        continue;
                    };
                    let failed = self.modify_tiles(ModifyTileList {
                        modifications: vec![PositionedTileModification {
                            position,
                            modification: TileModification::PlaceMaterial { layer: TileLayer::Foreground, material, hue_shift: None },
                        }],
                        allow_entity_overlap,
                    })?;
                    if !failed.is_empty() {
                        if let Some(drop) = root.gameplay().material(material).map(|m| m.item_drop.clone()).filter(|d| !d.is_empty()) {
                            self.spawn_randomized_item_drop(&drop, Vec2::new(position.x as f32, position.y as f32))?;
                        }
                    }
                }
                Ok(())
            }
            ProjectileEffect::SurfaceMod { previous_mod, new_mod, radius, chance, foreground, background, center } => {
                let previous = previous_mod.as_deref().and_then(|name| root.gameplay().mod_id(name));
                let new = root.gameplay().mod_id(&new_mod).with_context(|| format!("unknown mod '{new_mod}'"))?;
                let mut layers = Vec::new();
                if foreground { layers.push(TileLayer::Foreground); }
                if background { layers.push(TileLayer::Background); }
                let mut modifications = Vec::new();
                for layer in layers {
                    for x in center[0] - radius..=center[0] + radius {
                        let (above, _) = self.tile_and_liquid(TilePos::new(x, center[1] + radius + 1))?;
                        if tile_damage_runtime::layer_material(above, layer) != EMPTY_MATERIAL_ID { continue; }
                        let mut y = center[1] + radius;
                        while y >= center[1] - radius {
                            let (tile, _) = self.tile_and_liquid(TilePos::new(x, y))?;
                            let material = tile_damage_runtime::layer_material(tile, layer);
                            if (random::process_f64() as f32) <= chance && is_real_material(material) {
                                let current = tile_damage_runtime::layer_mod(tile, layer);
                                if previous.is_none_or(|p| p == current) {
                                    modifications.push(PositionedTileModification {
                                        position: TilePos::new(x, y),
                                        modification: TileModification::PlaceMod { layer, tile_mod: new, hue_shift: None },
                                    });
                                }
                            }
                            if material != EMPTY_MATERIAL_ID { break; }
                            y -= 1;
                        }
                    }
                }
                if !modifications.is_empty() {
                    self.modify_tiles(ModifyTileList { modifications, allow_entity_overlap: true })?;
                }
                Ok(())
            }
            ProjectileEffect::Liquid { liquid, quantity, radius, center } => {
                let liquid_id = root.gameplay().liquid_id(&liquid).with_context(|| format!("unknown liquid '{liquid}'"))?;
                for position in self.find_empty_tiles(center, radius.max(0) as u32, 50)? {
                    let from = Vec2::new(position.x as f32, position.y as f32);
                    let to = Vec2::new(center[0] as f32, center[1] as f32);
                    if self.projectile_line_tile_collision(from, to)? { continue; }
                    let current = self.liquid_at(position)?;
                    if current.is_none_or(|l| l.liquid_id == 0 || l.liquid_id == liquid_id) {
                        self.modify_tiles(ModifyTileList {
                            modifications: vec![PositionedTileModification {
                                position,
                                modification: TileModification::PlaceLiquid { liquid: liquid_id, level: quantity },
                            }],
                            allow_entity_overlap: true,
                        })?;
                        break;
                    }
                }
                Ok(())
            }
        })();
        if let Err(error) = result {
            tracing::warn!(world = %self.world_id(), %error, "projectile action failed");
        }
        Ok(())
    }

    fn projectile_line_tile_collision(&mut self, a: Vec2<f32>, b: Vec2<f32>) -> Result<bool> {
        let geometry = self.geometry();
        let world_gravity = self.world_gravity;
        let storage = self.storage.as_mut().context("World storage")?;
        let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
        crate::gameplay_lua::world_runtime::line_tile_collision(&mut grid, geometry, a, b)
    }

    /// `World::findEmptyTiles` (manhattan rings, counter-clockwise from right).
    pub(super) fn find_empty_tiles(&mut self, center: [i32; 2], max_distance: u32, max_amount: usize) -> Result<Vec<TilePos>> {
        let mut result = Vec::new();
        if max_amount == 0 { return Ok(result); }
        let pos = TilePos::new(center[0], center[1]);
        if !self.foreground_occupied(pos)? { result.push(pos); }
        if result.len() >= max_amount { return Ok(result); }
        for distance in 1..=max_distance as i32 {
            let (mut x, mut y, mut dx, mut dy) = (distance, 0, -1, 1);
            for _ in 0..4 * distance {
                let p = TilePos::new(pos.x + x, pos.y + y);
                if !self.foreground_occupied(p)? {
                    result.push(p);
                    if result.len() >= max_amount { return Ok(result); }
                }
                x += dx;
                y += dy;
                if x.abs() == distance { dx = -dx; }
                if y.abs() == distance { dy = -dy; }
            }
        }
        Ok(result)
    }

    /// `WorldImpl::tileIsOccupied(Foreground)`.
    fn foreground_occupied(&mut self, position: TilePos) -> Result<bool> {
        let (tile, _) = match self.tile_and_liquid(position) {
            Ok(value) => value,
            Err(_) => return Ok(true),
        };
        Ok(tile.foreground_material != EMPTY_MATERIAL_ID || self.entity_occupies_tile(position)?)
    }

    /// `ServerWeather::spawnWeatherProjectiles` + `pullNewProjectiles`.
    fn spawn_weather_projectiles(&mut self, dt: f32) -> Result<()> {
        let Some(weather) = self.weather.as_ref() else { return Ok(()); };
        let view = weather.snapshot();
        let Some(name) = view.current.clone() else { return Ok(()); };
        if view.intensity <= 0.0 { return Ok(()); }
        let regions: Vec<[i32; 4]> = self.server_entities.client_interests().map(|i| {
            [(i.center.x - i.radius).floor() as i32, (i.center.y - i.radius).floor() as i32,
             (i.center.x + i.radius).ceil() as i32, (i.center.y + i.radius).ceil() as i32]
        }).collect();
        if regions.is_empty() { return Ok(()); }
        let root = self.root.clone().context("weather projectiles require RustRoot")?;
        let cached = self.projectiles.weather_configs.get(&name).cloned();
        let configs = match cached {
            Some(configs) => configs,
            None => {
                let definition = root.worldgen().biomes().weather_type(&name)
                    .with_context(|| format!("unknown weather '{name}'"))?;
                let json = root.assets().read_json(definition.asset_path.as_ref())?;
                let configs = Arc::new(WeatherProjectileConfig::list_from_weather(json.as_ref())?);
                self.projectiles.weather_configs.insert(name.clone(), configs.clone());
                configs
            }
        };
        if configs.is_empty() { return Ok(()); }
        let geometry = self.geometry();
        let underground = self.world_underground_level;
        let wind = view.wind;
        let db = self.projectile_database()?;
        let mut spawns = Vec::new();
        for config in configs.iter() {
            let positions = {
                let mut active = |tile: [i32; 2]| -> Result<bool> {
                    // weatherEffectsActiveQuery: no real background material.
                    let (t, _) = self.tile_and_liquid(TilePos::new(tile[0], tile[1]))?;
                    Ok(!is_real_material(t.background_material))
                };
                crate::entity::projectile::weather_spawn_positions(config, &regions, geometry, underground, view.intensity, dt, &mut active)?
            };
            for p in positions {
                let mut projectile = db.create(&config.projectile, &config.parameters)?;
                projectile.set_initial_position(p);
                projectile.set_initial_velocity([config.velocity[0] + config.wind_affect_amount * wind, config.velocity[1]]);
                projectile.set_team(EntityDamageTeam { team_type: crate::combat::TeamType::Environment, team: 0 });
                spawns.push(projectile);
            }
        }
        for projectile in spawns { self.add_projectile(projectile)?; }
        Ok(())
    }
}

/// `isRealMaterial`: below the first meta material id.
fn is_real_material(material: u16) -> bool { material < 65_520 }

/// `tileAreaBrush(range, center, squareMode = false)`.
pub(crate) fn tile_area_brush(range: f32, center: V2) -> Vec<TilePos> {
    if range == 0.0 { return Vec::new(); }
    let working = range * 2.0 + 1.0;
    let offset = -working / 2.0;
    let int_offset = [(offset + center[0]).round() as i32, (offset + center[1]).round() as i32];
    let mut result = Vec::new();
    let mut x = 0;
    while (x as f32) < working {
        let mut y = 0;
        while (y as f32) < working {
            let from_center = [x as f32 + 0.5 + offset, y as f32 + 0.5 + offset];
            if (from_center[0] * from_center[0] + from_center[1] * from_center[1]).sqrt() <= range {
                result.push([x + int_offset[0], y + int_offset[1]]);
            }
            y += 1;
        }
        x += 1;
    }
    // Sorted by (|v|^2 of the absolute position, v), as Vanilla does.
    result.sort_by(|a, b| (a[0] * a[0] + a[1] * a[1], *a).cmp(&(b[0] * b[0] + b[1] * b[1], *b)));
    result.into_iter().map(|p| TilePos::new(p[0], p[1])).collect()
}
