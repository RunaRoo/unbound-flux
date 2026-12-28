//! Server half of Vanilla combat on the World owner thread:
//! `DamageManager::update/pushRemote*` and the Monster entry points
//! (`applyDamage`, `hitOther`, `damagedOther`, `destroy`).

use super::*;
use crate::combat::Combatant;
use crate::network::protocol::{DamageNotification, DamageRequest, RemoteDamageNotification};
use serde_json::json;

use crate::combat::ServerCombatInput;

#[cfg(test)]
mod client_routing_tests {
    use super::*;
    use crate::{combat::{AuthoritativeHit,DamageSource},entity::EntityType,network::protocol::{RemoteHitRequest,RemoteDamageRequest,HitType,DamageType,PacketType}};
    #[test]
    fn remote_combat_packets_follow_owners_and_no_damage_sends_only_hit() {
        let mut world=RustWorldRuntime::ephemeral(crate::game::WorldId::parse("InstanceWorld:combat-routing:-:-").unwrap());
        world.attach_client(1).unwrap();world.attach_client(2).unwrap();
        for (owner,id) in [(1,-65535),(2,-131071)] {
            world.register_client_entity(owner,EntityCreate {entity_type:EntityType::Projectile,entity_id:id,
                store_data:vec![1],first_net_state:vec![1]}).unwrap();
        }
        let source=DamageSource::from_json(&json!({"poly":[[0,0]],"damage":20,"sourceEntityId":-65536})).unwrap();
        let request=source.request(HitType::ShieldHit,WorldGeometry::new(64,64),Vec2::new(0.0,0.0));
        let mut hit=AuthoritativeHit {causing_entity_id:-65535,target_entity_id:-131071,request:request.clone(),apply_damage:true};
        world.resolve_authoritative_hit(None,WorldStep(0),hit.clone()).unwrap();
        let attacker=world.drain_entity_packets(1,10).unwrap();let victim=world.drain_entity_packets(2,10).unwrap();
        assert_eq!(attacker.len(),1);assert_eq!(victim.len(),1);
        assert_eq!(attacker[0].packet_type,PacketType::HitRequest);assert_eq!(victim[0].packet_type,PacketType::DamageRequest);
        let decoded=RemoteHitRequest::decode(&attacker[0].payload).unwrap();
        assert_eq!(decoded.causing_entity_id,-65535);assert_eq!(decoded.damage_request.source_entity_id,-65536);
        assert_eq!(RemoteDamageRequest::decode(&victim[0].payload).unwrap().damage_request,request);
        hit.apply_damage=false;hit.request.damage_type=DamageType::NoDamage;
        world.resolve_authoritative_hit(None,WorldStep(1),hit).unwrap();
        assert_eq!(world.drain_entity_packets(1,10).unwrap().len(),1);
        assert!(world.drain_entity_packets(2,10).unwrap().is_empty());
    }
}

impl RustWorldRuntime {
    /// DamageManager::pushRemoteHitRequest / pushRemoteDamageRequest /
    /// pushRemoteDamageNotification for server-mastered entities.
    pub(crate) fn server_combat(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        input: ServerCombatInput,
    ) -> Result<()> {
        match input {
            ServerCombatInput::HitRequest(request) => {
                self.hit_other(request.causing_entity_id, request.target_entity_id, &request.damage_request);
                Ok(())
            }
            ServerCombatInput::DamageRequest(request) => {
                let step = WorldStep(self.world_step());
                let notifications = self.apply_entity_damage(lua, step, request.target_entity_id, &request.damage_request)?;
                tracing::debug!(target = request.target_entity_id, source = request.damage_request.source_entity_id,
                    hits = ?notifications.iter().map(|n| (n.hit_type, n.health_lost)).collect::<Vec<_>>(), "remote DamageRequest applied");
                for notification in notifications {
                    self.add_damage_notification(request.damage_request.source_entity_id, notification, true)?;
                }
                Ok(())
            }
            // The sending client already broadcast it; only the source entity
            // hook runs here (DamageManager::pushRemoteDamageNotification).
            ServerCombatInput::DamageNotification(notification) => {
                self.damaged_other(notification.source_entity_id, &notification.damage_notification);
                Ok(())
            }
        }
    }

    /// Whether a DamageRequest for this server entity goes through
    /// `server_combat` (DamageManager::pushRemoteDamageRequest ->
    /// `applyDamage`): creatures (Monster/Npc status Lua), Vehicles (script
    /// `applyDamage`) and Objects (`Object::applyDamage`, Object).
    pub(crate) fn is_server_creature(&self, entity_id: i32) -> bool {
        self.server_entities.entity(EntityId(entity_id)).is_some_and(|entity| entity.creature.is_some() || entity.vehicle.is_some())
            || self.damage_object_id(entity_id).is_some()
    }

    /// Generic Object (ObjectService) behind an entity id, if any.
    fn damage_object_id(&self, entity_id: i32) -> Option<u64> {
        if !self.server_entities.contains_static(EntityId(entity_id)) { return None; }
        self.objects.as_ref()?.object_for_entity(entity_id)
    }

    /// Port of `Object::applyDamage` plus the
    /// `Object::shouldDestroy` / `destroy` consequence (health <= 0 smashes:
    /// Object, smash drops, EntityDestroy with death).
    fn apply_object_damage(&mut self, object_id: u64, entity_id: i32, request: &DamageRequest) -> Result<Vec<DamageNotification>> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let Some(state) = service.get(object_id) else { return Ok(Vec::new()); };
        let result = if let Some(scripted) = self.scripted_objects.get_mut(&object_id) {
            // Scripted Objects own m_health in their frame (object.health /
            // object.setHealth); the replicated model publishes it.
            let Some(frame) = scripted.frame.as_mut() else { return Ok(Vec::new()); };
            let mut combat = state.base_runtime.combat.clone();
            combat.health = frame.health;
            let Some(result) = combat.apply_damage(request.damage) else { return Ok(Vec::new()); };
            frame.health = result.health;
            self.scripted_dirty.insert(entity_id);
            result
        } else {
            let Some((result, update)) = service.apply_damage(object_id, request.damage)? else { return Ok(Vec::new()); };
            if let Some(update) = update {
                self.publish_static_deltas(BTreeMap::from([(update.entity_id, update.delta)]))?;
            }
            result
        };
        let notification = DamageNotification {
            source_entity_id: request.source_entity_id,
            target_entity_id: entity_id,
            position: [state.position[0] as f32, state.position[1] as f32],
            damage_dealt: request.damage,
            health_lost: result.health_lost,
            hit_type: if result.killed { crate::network::protocol::HitType::Kill } else { crate::network::protocol::HitType::Hit },
            damage_source_kind: request.damage_source_kind.clone(),
            target_material_kind: state.base_runtime.combat.damage_material_kind.to_string(),
        };
        tracing::debug!(object_id, entity_id, object_name = %state.object_name, health = result.health,
            health_lost = result.health_lost, killed = result.killed, "Object::applyDamage");
        if result.killed {
            // WorldServer removes entities whose shouldDestroy() holds with
            // andDie = true; destroy() smashes because m_health <= 0.
            self.break_object(object_id, true)?;
        }
        Ok(vec![notification])
    }

    /// `Object::queryHit` targets: smashable,
    /// breakable Objects with health left; hit poly is `volume()` at
    /// `position()`, meta bound box is the orientation bound box padded by
    /// one block (Object::metaBoundBox).
    /// Smashable Objects in the loaded area whose meta bound box (absolute)
    /// passes `reachable`; the hit polys are built only for those.
    fn smashable_combatants(&mut self, geometry: WorldGeometry, reachable: impl Fn([f32; 4]) -> bool) -> Vec<Combatant> {
        let loaded = self.loaded_objects();
        let Some(service) = self.objects.as_ref() else { return Vec::new(); };
        let mut out = Vec::new();
        for target in service.smashable_targets(&loaded) {
            let position = Vec2::new(target.position[0] as f32, target.position[1] as f32);
            if !self.server_entities.position_active(position, geometry) { continue; }
            let v = target.volume;
            if !reachable([position.x + v[0] - 1.0, position.y + v[1] - 1.0, position.x + v[2] + 1.0, position.y + v[3] + 1.0]) { continue; }
            let health = self.scripted_objects.get(&target.object_id)
                .and_then(|scripted| scripted.frame.as_ref()).map_or(target.health, |frame| frame.health);
            if health <= 0.0 { continue; }
            let poly = crate::combat::geometry::Poly::new(vec![
                crate::combat::geometry::v(position.x + v[0], position.y + v[1]),
                crate::combat::geometry::v(position.x + v[2], position.y + v[1]),
                crate::combat::geometry::v(position.x + v[2], position.y + v[3]),
                crate::combat::geometry::v(position.x + v[0], position.y + v[3]),
            ]);
            out.push(Combatant {
                id: target.entity_id,
                owner: crate::combat::manager::SERVER_CONNECTION,
                master_only: false,
                position,
                team: target.team,
                meta_bound_box: [v[0] - 1.0, v[1] - 1.0, v[2] + 1.0, v[3] + 1.0],
                hit_poly: Some(poly),
                shield_polys: Vec::new(),
                hittable: true,
                damage_sources: Vec::new(),
            });
        }
        out
    }

    /// Monster::hitOther -> StatusController::hitOther.
    fn hit_other(&mut self, causing: i32, target: i32, request: &DamageRequest) {
        if self.projectile_hit_other(causing, target) { return; }
        if let Some(entity) = self.server_entities.entity_mut(EntityId(causing)) {
            entity.status.inflicted_hits.add(json!([target, request.to_gameplay_json()]));
        }
    }

    /// Monster::damagedOther -> StatusController::damagedOther.
    fn damaged_other(&mut self, source: i32, notification: &DamageNotification) {
        if source == notification.target_entity_id { return; }
        if let Some(entity) = self.server_entities.entity_mut(EntityId(source)) {
            entity.status.inflicted_damage.add(notification.to_gameplay_json());
        }
    }

    /// DamageManager::addDamageNotification: source hook, then broadcast.
    fn add_damage_notification(&mut self, source: i32, notification: DamageNotification, broadcast: bool) -> Result<()> {
        self.damaged_other(source, &notification);
        if broadcast {
            self.native_notify(&RemoteDamageNotification { source_entity_id: source, damage_notification: notification })?;
        }
        Ok(())
    }

    /// Vanilla `Monster::applyDamage`.
    fn apply_entity_damage(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
        target: i32,
        request: &DamageRequest,
    ) -> Result<Vec<DamageNotification>> {
        // Flux World switch (`/combat entitydamage off`, plugins): no damage.
        if self.kernel_property(crate::combat::PROPERTY_INVINCIBLE_ENTITIES).and_then(|v| v.as_bool()) == Some(true) {
            return Ok(Vec::new());
        }
        if let Some(object_id) = self.damage_object_id(target) {
            return self.apply_object_damage(object_id, target, request);
        }
        let Some(entity) = self.server_entities.entity(EntityId(target)) else { return Ok(Vec::new()); };
        if entity.vehicle.is_some() {
            // Vanilla Vehicle::applyDamage: the script's applyDamage.
            return self.vehicle_script_notifications(lua, step, target, "applyDamage", json!([request.to_gameplay_json()]));
        }
        if entity.creature.is_none() { bail!("server entity {target} has no damage authority"); }
        let Some(lua) = lua else {
            bail!("CPS-0205: Monster damage requires the Rust gameplay Lua runtime (status primary script)");
        };
        // StatusController::applyDamageRequest invokes the primary script; with
        // no primary script Vanilla's invoke yields no notifications.
        if entity.status.primary_script_sources.is_empty() { return Ok(Vec::new()); }
        let snapshot = self.gameplay_lua_snapshot(step)?;
        let world_gravity = self.world_gravity;
        let entity = self.server_entities.entity_mut(EntityId(target))
            .context("damage target disappeared")?;
        let notifications = lua.apply_damage(entity, snapshot.clone(), request)?;
        let total: f32 = notifications.iter().map(|n| n.health_lost).sum();
        // Npc::applyDamage: at most hitDamageNotificationLimit `damage`
        // calls until the limiter runs down (one per tick).
        let notify = match entity.creature.as_mut().and_then(|c| c.npc.as_mut()) {
            Some(npc) => {
                let allowed = npc.hit_damage_notification_limiter < npc.hit_damage_notification_limit;
                if allowed && total > 0.0 { npc.hit_damage_notification_limiter += 1; }
                allowed
            }
            None => true,
        };
        if total > 0.0 && notify {
            let storage = self.storage.as_mut().context("damage script requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            lua.invoke_entity(entity, snapshot, "damage", json!([{
                "sourceId": request.source_entity_id,
                "damage": total,
                "sourceDamage": request.damage,
                "sourceKind": request.damage_source_kind,
            }]), Some(&mut grid))?;
        }
        if entity.status.stats.resource("health") <= 0.0 {
            if let Some(creature) = entity.creature.as_mut() {
                creature.combat.death_damage_source_kinds.insert(request.damage_source_kind.clone());
            }
        }
        entity.mark_dirty();
        Ok(notifications)
    }

    /// A vehicle script function returning `List<DamageNotification>`
    /// (`applyDamage`, `selfDamageNotifications`). As in LuaBaseComponent::invoke,
    /// an absent function or script error gives none; bad entries are skipped.
    fn vehicle_script_notifications(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
        id: i32,
        function: &str,
        arguments: serde_json::Value,
    ) -> Result<Vec<DamageNotification>> {
        let Some(lua) = lua else { return Ok(Vec::new()); };
        let snapshot = self.gameplay_lua_snapshot(step)?;
        let world_gravity = self.world_gravity;
        let storage = self.storage.as_mut().context("vehicle damage script requires World storage")?;
        let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
        let Some(entity) = self.server_entities.entity_mut(EntityId(id)) else { return Ok(Vec::new()); };
        let value = lua.invoke_entity(entity, snapshot, function, arguments, Some(&mut grid))?;
        entity.mark_dirty();
        let Some(serde_json::Value::Array(items)) = value else { return Ok(Vec::new()); };
        Ok(items.iter().filter_map(|item| match DamageNotification::from_gameplay_json(item) {
            Ok(n) => Some(n),
            Err(error) => {
                tracing::warn!(entity_id = id, %function, error = %format!("{error:#}"), "invalid vehicle damage notification skipped");
                None
            }
        }).collect())
    }

    /// Server half of `DamageManager::update`: server-vs-server and
    /// different-client hits (plus master-only entities/self notifications).
    pub(super) fn tick_damage_manager(&mut self, mut lua: Option<&mut WorldGameplayLuaRuntime>, step: WorldStep) -> Result<()> {
        let geometry = self.host_geometry();
        let mut sub = std::time::Instant::now();
        let mut combatants = Vec::new();
        let mut self_damage = Vec::new();
        let world_gravity = self.world_gravity;
        let mut storage = self.storage.as_mut();
        let mut vehicles = Vec::new();
        for entity in self.server_entities.entities() {
            // Unloaded-sector entities take no part in DamageManager::update.
            if entity.activity == crate::entity::EntityActivity::Dormant { continue; }
            if let Some(vehicle) = entity.vehicle.as_ref() {
                // Vanilla Vehicle: queryHit/hitPoly are the collision body,
                // metaBoundBox the configured boundBox.
                vehicles.push(entity.handle.id);
                combatants.push(Combatant {
                    id: entity.handle.id.0,
                    owner: crate::combat::manager::SERVER_CONNECTION,
                    master_only: false,
                    position: entity.transform.position,
                    team: vehicle.damage_team,
                    meta_bound_box: vehicle.bound_box,
                    hit_poly: Some(vehicle.hit_poly()),
                    shield_polys: Vec::new(),
                    hittable: true,
                    damage_sources: vehicle.damage_sources(entity.handle.id.0),
                });
                continue;
            }
            let Some(creature) = entity.creature.as_ref() else { continue; };
            if !entity.status.self_damage_notifications.is_empty() { self_damage.push(entity.handle.id); }
            let mut line_collision = |a: Vec2<f32>, b: Vec2<f32>| -> Result<Option<(Vec2<f32>, [i32; 2])>> {
                let storage = storage.as_deref_mut().context("animation damage line collision requires World storage")?;
                let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
                crate::gameplay_lua::world_runtime::line_tile_collision_point(&mut grid, geometry, a, b,
                    &crate::gameplay_lua::world_runtime::ENGINE_DEFAULT_COLLISION_SET)
            };
            let damage_sources = match crate::entity::creature::damage_sources(entity, &mut line_collision) {
                Ok(sources) => sources,
                Err(error) => {
                    tracing::warn!(entity_id = entity.handle.id.0, %error, "invalid Monster damage source skipped");
                    Vec::new()
                }
            };
            combatants.push(Combatant {
                id: entity.handle.id.0,
                owner: crate::combat::manager::SERVER_CONNECTION,
                master_only: false,
                position: entity.transform.position,
                team: crate::entity::creature::team(entity)?,
                meta_bound_box: creature.combat.meta_bound_box,
                hit_poly: crate::entity::creature::hit_poly(entity),
                shield_polys: crate::entity::npc::shield_polys(entity),
                // Monster::queryHit: not knocked out and not invulnerable.
                hittable: (if creature.npc.is_some() { entity.status.stats.resource("health") > 0.0 }
                    else { !creature.combat.knocked_out }) && !entity.status.stats.stat_positive("invulnerable"),
                damage_sources,
            });
        }
        self.metrics.record_tick_subphase("damage_manager.creatures", sub.elapsed());
        sub = std::time::Instant::now();
        // Projectiles: damage sources only (Projectile has no queryHit).
        combatants.extend(self.projectile_combatants());
        // Objects: Object::damageSources, and Object::queryHit for smashables.
        let mut objects = self.object_combatants();
        // Vanilla: client-vs-client hits are decided by the server. PvE/EVP
        // keep their original client authority; DamageManager filters those.
        self.client_combat.tick(crate::game::time::WORLD_TIMESTEP);
        self.sync_player_positions();
        let clients = self.client_combat.combatants(geometry)?;
        self.metrics.record_tick_subphase("damage_manager.objects", sub.elapsed());
        sub = std::time::Instant::now();
        for id in self_damage {
            let notifications = self.server_entities.entity_mut(id)
                .map(|entity| std::mem::take(&mut entity.status.self_damage_notifications))
                .unwrap_or_default();
            for notification in notifications {
                self.add_damage_notification(id.0, notification, true)?;
            }
        }
        // Vehicle::selfDamageNotifications (script).
        for id in vehicles {
            let notifications = self.vehicle_script_notifications(lua.as_deref_mut(), step, id.0, "selfDamageNotifications", json!([]))?;
            for notification in notifications {
                self.add_damage_notification(id.0, notification, true)?;
            }
        }
        // Smashable Objects are only hit targets (no damage sources), so with
        // no damage source anywhere the result is the same without them: skip
        // building their hit polys, the bulk of this phase on big Worlds.
        let has_sources = |list: &[Combatant]| list.iter().any(|c| !c.damage_sources.is_empty());
        if has_sources(&combatants) || has_sources(&objects) || has_sources(&clients) {
            // query_hit only considers targets whose meta bound box the
            // source area touches, so smashables out of reach of every
            // source cannot be hit: leave them out (same hits, and fewer
            // targets for every source to test).
            let areas = combatants.iter().chain(&objects).chain(&clients)
                .flat_map(|c| c.damage_sources.iter().map(move |source| {
                    if source.track_source_entity {
                        source.area_box_at(crate::combat::geometry::v(c.position.x, c.position.y))
                    } else {
                        source.area_box()
                    }
                }))
                .collect::<Vec<_>>();
            let area_grid = crate::combat::spatial::SpatialGrid::new(geometry, areas.iter().map(|area| area.bounds()));
            self.metrics.record_tick_subphase("damage_manager.smashables.areas", sub.elapsed());
            let t = std::time::Instant::now();
            let smashables = self.smashable_combatants(geometry, |meta| {
                area_grid.query(meta).into_iter().any(|index| areas[index].touches(geometry, meta))
            });
            self.metrics.record_tick_subphase("damage_manager.smashables.list", t.elapsed());
            for smashable in smashables {
                if let Some(scripted) = objects.iter_mut().find(|c| c.id == smashable.id) {
                    scripted.hittable = true;
                    scripted.hit_poly = smashable.hit_poly;
                } else {
                    objects.push(smashable);
                }
            }
        }
        self.metrics.record_tick_subphase("damage_manager.smashables", sub.elapsed());
        sub = std::time::Instant::now();
        combatants.extend(objects);
        combatants.extend(clients);
        if !combatants.iter().any(|c| !c.damage_sources.is_empty()) {
            // Still run down repeat timeouts.
            self.damage_manager.update(geometry, crate::game::time::WORLD_TIMESTEP, &[], |_| true, |_, _| false);
            return Ok(());
        }
        let hits = {
            let server_entities = &self.server_entities;
            let entities = &self.entities;
            let exists = |id: i32| server_entities.contains(EntityId(id)) || server_entities.contains_static(EntityId(id))
                || entities.entity_owner(id).is_some();
            let world_gravity = self.world_gravity;
            let storage = self.storage.as_mut().context("damage manager requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut collision_error = None;
            let hits = self.damage_manager.update(geometry, crate::game::time::WORLD_TIMESTEP, &combatants, exists, |a, b| {
                match crate::gameplay_lua::world_runtime::line_tile_collision(&mut grid, geometry, a, b) {
                    Ok(blocked) => blocked,
                    Err(error) => { collision_error.get_or_insert(error); true }
                }
            });
            if let Some(error) = collision_error { return Err(error); }
            hits
        };
        self.metrics.record_tick_subphase("damage_manager.hits", sub.elapsed());
        for hit in hits {
            self.resolve_authoritative_hit(lua.as_deref_mut(), step, hit)?;
        }
        Ok(())
    }

    /// Vanilla DamageManager::addHitRequest / addDamageRequest: source and
    /// target ownership are independent destinations, even for projectiles.
    fn resolve_authoritative_hit(
        &mut self,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        step: WorldStep,
        hit: crate::combat::AuthoritativeHit,
    ) -> Result<()> {
        // addHitRequest -> causing->hitOther; addDamageRequest -> target->applyDamage.
        if let Some(owner) = self.entity_owner(hit.causing_entity_id).filter(|owner| *owner != 0) {
            self.native_send(vec![u64::from(owner)], crate::network::protocol::RemoteHitRequest {
                causing_entity_id: hit.causing_entity_id,
                target_entity_id: hit.target_entity_id,
                damage_request: hit.request.clone(),
            }.encode()?);
        } else {
            self.hit_other(hit.causing_entity_id, hit.target_entity_id, &hit.request);
        }
        if hit.apply_damage {
            if let Some(owner) = self.entity_owner(hit.target_entity_id).filter(|owner| *owner != 0) {
                // Server-side diagnosis of what hurts client-owned entities
                // (Players): the server entity or projectile behind the hit.
                let source = hit.request.source_entity_id;
                let attacker = self.server_entities.entity(crate::game::EntityId(source))
                    .map(|e| format!("{:?} '{}'", e.class, e.archetype))
                    .or_else(|| self.projectiles.live.get(&source).map(|_| "Projectile".to_owned()))
                    .unwrap_or_else(|| "client entity".to_owned());
                tracing::info!(world = %self.world_id(), target = hit.target_entity_id, connection = owner,
                    causing = hit.causing_entity_id, source, %attacker, damage = hit.request.damage,
                    kind = %hit.request.damage_source_kind, "server hit on client-owned entity");
                self.native_send(vec![u64::from(owner)], crate::network::protocol::RemoteDamageRequest {
                    causing_entity_id: hit.causing_entity_id,
                    target_entity_id: hit.target_entity_id,
                    damage_request: hit.request,
                }.encode()?);
                return Ok(());
            }
            let notifications = self.apply_entity_damage(lua, step, hit.target_entity_id, &hit.request)?;
            for notification in notifications {
                self.add_damage_notification(hit.request.source_entity_id, notification, true)?;
            }
        }
        Ok(())
    }

    /// Publish this World's PhysicsEntity force regions (Monsters, NPC tools,
    /// Vehicles, enabled Projectile regions) for the movement controllers
    /// ticking this step.
    pub(super) fn publish_force_regions(&self) {
        use crate::entity::physics::force_regions::{ForceRegionEntry, set_world_force_regions};
        let mut regions = self.edge_force_regions.clone();
        for entity in self.server_entities.entities() {
            if let Some(vehicle) = entity.vehicle.as_ref() {
                for region in vehicle.force_regions() {
                    regions.push(ForceRegionEntry { owner: entity.handle.id.0, bound_box: region.bound_box(), region });
                }
            }
            let Some(creature) = entity.creature.as_ref() else { continue; };
            for region in &creature.physics_force_regions {
                regions.push(ForceRegionEntry { owner: entity.handle.id.0, bound_box: region.bound_box(), region: region.clone() });
            }
            // Vanilla: Npc::forceRegions -> ToolUser::forceRegions.
            match crate::entity::npc::force_regions(entity) {
                Ok(forces) => for region in forces {
                    regions.push(ForceRegionEntry { owner: entity.handle.id.0, bound_box: region.bound_box(), region });
                },
                Err(error) => tracing::warn!(entity_id = entity.handle.id.0, %error, "invalid NPC tool force region skipped"),
            }
        }
        for (id, (_, projectile)) in &self.projectiles.live {
            for region in projectile.force_regions() {
                regions.push(ForceRegionEntry { owner: *id, bound_box: region.bound_box(), region });
            }
        }
        regions.extend(self.client_combat.force_regions());
        set_world_force_regions(regions);
        // Vehicle moving collisions as they stand before this tick; each
        // Vehicle republishes its own right after it updates.
        let moving = self.server_entities.entities()
            .filter_map(|entity| entity.vehicle.as_ref().map(|vehicle| (entity.handle.id.0, vehicle.moving_collisions())))
            .chain(self.client_combat.moving_collisions())
            .filter(|(_, collisions)| !collisions.is_empty())
            .collect();
        crate::entity::physics::moving_collisions::publish_all(moving);
    }

    /// Vanilla `Object::damageSources`: script damage sources plus the
    /// orientation-merged touch damage with the Object's id and team.
    fn object_combatants(&mut self) -> Vec<Combatant> {
        let mut out = Vec::new();
        // Objects of unloaded sectors are not in the Vanilla World.
        for key in self.loaded_objects().iter() {
            let Some(scripted) = self.scripted_objects.get(key) else { continue; };
            let Some(frame) = scripted.frame.as_ref() else { continue; };
            if frame.damage_sources.is_empty() && scripted.touch_damage.is_none() { continue; }
            let mut damage_sources = frame.damage_sources.clone();
            damage_sources.extend(scripted.touch_damage.iter().cloned());
            out.push(Combatant {
                id: scripted.entity_id,
                owner: crate::combat::manager::SERVER_CONNECTION,
                master_only: false,
                position: Vec2::new(frame.tile_position[0] as f32, frame.tile_position[1] as f32),
                team: scripted.team,
                meta_bound_box: frame.meta_bound_box,
                hit_poly: None,
                shield_polys: Vec::new(),
                hittable: false,
                damage_sources,
            });
        }
        out
    }

    /// Vanilla `Monster::destroy` (master): invoke `die`, then spawn the drop
    /// pool chosen by the death damage kinds.
    pub(super) fn destroy_creature(
        &mut self,
        entity_id: i32,
        lua: Option<&mut WorldGameplayLuaRuntime>,
        snapshot: Option<&Arc<GameplayWorldSnapshot>>,
    ) -> Result<()> {
        let world_gravity = self.world_gravity;
        let Some(entity) = self.server_entities.entity_mut(EntityId(entity_id)) else { return Ok(()); };
        if entity.creature.is_none() { return Ok(()); }
        if let (Some(lua), Some(snapshot)) = (lua, snapshot) {
            let storage = self.storage.as_mut().context("Monster die requires World storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            lua.invoke_entity(entity, snapshot.clone(), "die", json!([]), Some(&mut grid))?;
        }
        let creature = entity.creature.as_ref().context("creature state disappeared")?;
        let level = creature.level;
        let npc_pool = creature.npc.as_ref().map(|npc| crate::entity::npc::drop_pool(npc));
        let pool = if let Some(pool) = npc_pool { pool } else { match &creature.drop_pool {
            Value::Null => None,
            Value::String(pool) => Some(pool.clone()),
            pools => {
                // Last matching death damage kind wins, else "default".
                let mut chosen = None;
                for kind in &creature.combat.death_damage_source_kinds {
                    if let Some(pool) = pools.get(kind).and_then(Value::as_str) { chosen = Some(pool.to_owned()); }
                }
                match chosen {
                    Some(pool) => Some(pool),
                    None => Some(pools.get("default").and_then(Value::as_str)
                        .context("Monster dropPool has no 'default' entry")?.to_owned()),
                }
            }
        } };
        let position = entity.transform.position;
        if let Some(entity) = self.server_entities.entity_mut(EntityId(entity_id)) {
            if let Some(creature) = entity.creature.as_mut() { creature.combat.death_damage_source_kinds.clear(); }
        }
        let Some(pool) = pool.filter(|pool| !pool.is_empty()) else { return Ok(()); };
        let root = self.root.clone().context("Monster drops require assets")?;
        for item in root.treasure().create_treasure_random(&pool, level)? {
            self.spawn_randomized_item_drop(&item.descriptor(), position)?;
        }
        Ok(())
    }
}
