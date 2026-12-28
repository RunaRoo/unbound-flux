//! Client attachment, entity interest/replication and server entity (monster/NPC) lifecycle.

use super::*;

impl RustWorldRuntime {
    pub fn attach_client(&mut self, connection_id: u64) -> Result<EntityBroadcast> {
        self.attached_clients.insert(connection_id);
        for (id, state) in self.client_combat.full_states() {
            self.entities.set_client_full_state(id, state)?;
        }
        self.entities.attach_client(connection_id)
    }

    pub fn detach_client(&mut self, connection_id: u64) -> Result<EntityBroadcast> {
        self.attached_clients.remove(&connection_id);
        self.client_sectors.remove(&connection_id);
        self.server_entities.remove_client_interest(connection_id);
        self.liquid_client_regions.remove(&connection_id);
        self.pending_entity_packets.remove(&connection_id);
        let broadcast=self.entities.detach_client(connection_id)?;
        self.client_combat.detach(connection_id);
        self.sync_player_positions();
        Ok(broadcast)
    }

    pub fn drain_entity_packets(
        &mut self,
        connection_id: u64,
        maximum_packets: usize,
    ) -> Result<Vec<Arc<PacketGroup>>> {
        if self.pending_entity_packets.get(&connection_id).is_some_and(|queue| queue.overflowed) {
            bail!("FLUX-REPLICATION-OVERFLOW: client queue exceeded its budget; reconnect required");
        }
        let maximum_packets = maximum_packets.clamp(1, 512);
        let Some(_) = self.pending_entity_packets.get(&connection_id) else {
            return Ok(Vec::new());
        };
        let (packets, empty) = {
            let queue = self.pending_entity_packets.get_mut(&connection_id).expect("queue checked above");
            let mut packets = Vec::with_capacity(maximum_packets.min(queue.packets.len()));
            while packets.len() < maximum_packets {
                let Some(packet) = queue.packets.pop_front() else { break; };
                queue.bytes = queue.bytes.saturating_sub(packet.payload.len());
                packets.push(packet);
            }
            (packets, queue.packets.is_empty())
        };
        if empty {
            self.pending_entity_packets.remove(&connection_id);
        }
        Ok(packets)
    }

    pub(super) fn refresh_client_entity_interest(&mut self, connection_id: u64) -> Result<()> {
        let delta = self.server_entities.interest_delta(connection_id)?;
        let broadcast = self.entities.interest_broadcast(connection_id, delta)?;
        self.enqueue_entity_broadcast(broadcast);
        Ok(())
    }

    pub(super) fn refresh_all_entity_interests(&mut self) -> Result<()> {
        let connections = self.attached_clients.iter().copied().collect::<Vec<_>>();
        for connection_id in connections {
            if self.server_entities.has_client_interest(connection_id) {
                self.refresh_client_entity_interest(connection_id)?;
            }
        }
        Ok(())
    }

    pub(super) fn enqueue_entity_broadcast(&mut self, broadcast: EntityBroadcast) {
        let packets = broadcast.packets.into_iter().map(Arc::new).collect::<Vec<_>>();
        let bytes = packets.iter().map(|packet| packet.payload.len()).sum::<usize>();
        for recipient in broadcast.recipients {
            if !self.attached_clients.contains(&recipient) { continue; }
            let queue = self.pending_entity_packets.entry(recipient).or_default();
            if queue.overflowed { continue; }
            if queue.packets.len().saturating_add(packets.len()) > MAX_PENDING_ENTITY_PACKETS_PER_CLIENT
                || queue.bytes.saturating_add(bytes) > MAX_PENDING_ENTITY_BYTES_PER_CLIENT {
                // A lifecycle batch is atomic. Stop the writer on its next
                // drain rather than claim a baseline the client never received.
                queue.overflowed = true;
                queue.packets.clear(); queue.bytes = 0;
                tracing::warn!(connection_id = recipient, "entity replication overflow; disconnecting lagging client");
                continue;
            }
            queue.bytes += bytes;
            queue.packets.extend(packets.iter().cloned());
        }
    }

    pub fn register_client_entity(
        &mut self,
        connection_id: u64,
        create: EntityCreate,
    ) -> Result<EntityBroadcast> {
        let id=create.entity_id;
        // Validate ownership before resolving any client-supplied assets.
        let broadcast=self.entities.register_client_entity(connection_id, create.clone())?;
        let prepared=self.prepare_client_combat(&create);
        match prepared {
            Ok(mirror)=>self.commit_client_combat(id,connection_id.try_into()?,mirror),
            Err(error)=>{
                self.client_combat.remove(id);
                self.sync_player_positions();
                tracing::warn!(entity_id=id,error=%format!("{error:#}"),"client combat mirror unavailable; entity bytes still relayed");
            }
        }
        Ok(broadcast)
    }

    pub fn apply_client_entity_updates(
        &mut self,
        connection_id: u64,
        updates: EntityUpdateSet,
    ) -> Result<EntityBroadcast> {
        let owner:u16=connection_id.try_into()?;
        if updates.for_connection!=owner {bail!("EntityUpdateSet connection mismatch");}
        for (&id,data) in &updates.deltas {
            if self.entities.entity_owner(id)==Some(owner) {self.client_combat.apply(id,owner,data);}
        }
        self.sync_player_positions();
        self.entities.apply_client_updates(connection_id, updates)
    }

    pub fn destroy_client_entity(
        &mut self,
        connection_id: u64,
        destroy: EntityDestroy,
    ) -> Result<EntityBroadcast> {
        let id=destroy.entity_id;
        let broadcast=self.entities.destroy_client_entity(connection_id, destroy)?;
        // The arena silently ignores destroys from a different owner.
        // Keep that entity's combat baseline until it really leaves.
        if !self.entities.entity_exists(id) {
            self.client_combat.remove(id);
            self.sync_player_positions();
        }
        Ok(broadcast)
    }

    pub fn entity_stats(&self) -> EntityArenaStats {
        let mut stats = self.entities.stats();
        stats.pending_packet_clients = self.pending_entity_packets.len();
        stats.pending_packets = self.pending_entity_packets.values()
            .map(|queue| queue.packets.len()).sum();
        stats.pending_packet_bytes = self.pending_entity_packets.values()
            .map(|queue| queue.bytes).sum();
        let mut unique_packets = BTreeMap::<usize, usize>::new();
        for packet in self.pending_entity_packets.values().flat_map(|queue| queue.packets.iter()) {
            unique_packets.entry(Arc::as_ptr(packet) as usize).or_insert(packet.payload.len());
        }
        stats.pending_unique_packets = unique_packets.len();
        stats.pending_unique_packet_bytes = unique_packets.values().copied().sum();
        stats
    }

    pub fn entity_type(&self, entity_id: i32) -> Option<EntityType> {
        self.entities.entity_type(entity_id).or_else(|| {
            self.server_entities
                .entity(crate::game::EntityId(entity_id))
                .map(|entity| entity.entity_type())
        })
    }

    /// The position of a client's Player (Player::position), if mirrored.
    pub fn client_player_position(&self, connection_id: u64) -> Option<Vec2<f32>> {
        self.client_combat.player_position(u16::try_from(connection_id).ok()?)
    }

    pub fn entity_owner(&self, entity_id: i32) -> Option<u16> {
        self.entities.entity_owner(entity_id).or_else(|| {
            (self.server_entities.contains(crate::game::EntityId(entity_id))
                || self.server_entities.contains_static(crate::game::EntityId(entity_id)))
                .then_some(crate::entity::SERVER_CONNECTION_ID)
        })
    }

    pub fn apply_server_entity_damage(
        &mut self,
        entity_id: i32,
        amount: f32,
    ) -> Result<EntityDamageResult> {
        self.server_entities
            .apply_damage(crate::game::EntityId(entity_id), amount)
    }

    pub fn set_client_entity_interest(
        &mut self,
        connection_id: u64,
        center: Vec2<f32>,
        radius: f32,
        window: Option<[i32; 4]>,
        player_entity_id: Option<i32>,
    ) -> Result<()> {
        self.server_entities.set_client_interest(ClientEntityInterest {
            connection_id,
            center,
            radius,
            window,
            player_entity_id: player_entity_id.map(crate::game::EntityId),
        })?;
        let liquid_regions = self.liquid_monitor_regions(center, radius)?;
        self.liquid_client_regions.insert(connection_id, liquid_regions);
        self.refresh_client_entity_interest(connection_id)
    }

    pub(super) fn tick_live_spawner(&mut self, step: WorldStep, mut lua: Option<&mut WorldGameplayLuaRuntime>) -> Result<()> {
        let Some(mut spawner) = self.live_spawner.take() else { return Ok(()); };
        let result = (|| -> Result<()> {
            let root = self.root.clone().context("live spawner requires assets")?;
            let geometry = self.persistent_storage_mut()?.metadata.geometry;
            let observers = self.server_entities.observer_windows();
            // Vanilla activates around each client window, not around a
            // square: undo the monitoring border the interest window carries.
            let monitoring_border = root.assets().read_json("/client.config").ok()
                .and_then(|config| config.get("windowMonitoringBorder").and_then(Value::as_f64)).unwrap_or(0.0) as f32;
            let windows = self.server_entities.client_windows().into_iter().map(|w| [
                w[0] as f32 + monitoring_border, w[1] as f32 + monitoring_border,
                w[2] as f32 - monitoring_border, w[3] as f32 - monitoring_border,
            ]).collect::<Vec<_>>();
            spawner.activate_windows(&windows, geometry, step.0);
            let expired = spawner.tracked.iter().copied().filter(|id| {
                if self.server_entities.contains_static(EntityId(*id)) {
                    self.server_entities.entity_position(EntityId(*id)).is_none_or(|position| !spawner.active_at(position, geometry))
                } else {
                    self.server_entities.entity(EntityId(*id)).is_none_or(|entity| {
                        !entity.persistent && !spawner.active_at(entity.transform.position, geometry)
                    })
                }
            }).collect::<Vec<_>>();
            let snapshot = if !expired.is_empty() && lua.is_some() { Some(self.gameplay_lua_snapshot(step)?) } else { None };
            for id in expired {
                if self.server_entities.engine_config().native_monsters {
                    self.native_requests.push(crate::world::provider::NativeRequest::Remove(id));
                    spawner.tracked.remove(&id);
                    spawner.stats.despawned += 1;
                    continue;
                }
                if let (Some(lua), Some(snapshot)) = (lua.as_deref_mut(), snapshot.as_ref()) {
                    self.uninit_server_entity(lua, EntityId(id), snapshot)?;
                }
                let recipients = self.server_entities.clients_knowing(EntityId(id));
                if self.entities.entity_exists(id) {
                    let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                        entity_id: id, final_net_state: Vec::new(), death: false,
                    })?;
                    self.enqueue_entity_broadcast(broadcast);
                }
                self.server_entities.despawn_id(EntityId(id));
                spawner.tracked.remove(&id);
                spawner.stats.despawned += 1;
            }
            // Vanilla Spawner::setActive(false) keeps cell bookkeeping and
            // despawning; only spawnInCell stops.
            if !self.spawning_enabled || !spawner.policy.active { spawner.activate_pending_empty(step.0); return Ok(()); }
            if observers.is_empty() { return Ok(()); }
            let level = self.storage.as_ref().and_then(|storage| self.world_day_length.map(|length|
                crate::entity::cell_spawn::day_level(storage.metadata.epoch_time, length, self.spawn_day_transition))).unwrap_or(0.0);
            let threat = self.world_threat_level;
            // Limits constrain work and population, never biome/content rules.
            let config = self.server_entities.engine_config();
            let population_budget = config.maximum_live_wildlife.saturating_sub(spawner.tracked.len()).min(config.live_spawn_entities_per_step);
            let cell_budget = config.live_spawn_cells_per_step;
            let attempt_budget = config.live_spawn_attempts_per_entity;
            let requests = {
                let storage = self.storage.as_mut().context("live spawn storage missing")?;
                let mut grid = RuntimeEntityGrid { storage, base_gravity: self.world_gravity, occupancy: tile_occupancy!(self), edits: None };
                spawner.plan(&mut grid, root.entities().spawn_types(), geometry, step.0, level,
                    &observers, cell_budget, population_budget, attempt_budget, |name, seed, parameters| {
                        let result = (|| -> Result<[f32; 4]> {
                            if config.native_monsters {
                                let key = (name.to_owned(), seed, serde_json::to_string(parameters)?);
                                if let Some(bounds) = self.native_bounds.get(&key) { return Ok(*bounds); }
                                if self.native_bounds.len() >= 4096 { bail!("CPS-0001: native variant cache limit"); }
                                if !self.native_requests.iter().any(|request| matches!(request,
                                    crate::world::provider::NativeRequest::Bounds { key: other, .. } if other == &key)) {
                                    self.native_requests.push(crate::world::provider::NativeRequest::Bounds {
                                        key, parameters: parameters.clone() });
                                }
                                bail!("CPS-PENDING-BOUNDS");
                            }
                            let definition = root.entities().monster(name).with_context(|| format!("unknown spawn archetype {name}"))?;
                            let spec = definition.spawn_spec_with_parameters(seed, Vec2::new(0.0, 0.0), parameters.clone());
                            let mut entity = crate::entity::model::ServerEntity::from_spec(
                                EntityHandle { id: EntityId(1), generation: 1 }, spec, step)?;
                            crate::entity::creature::prepare(&mut entity, &root, threat)?;
                            Ok(entity.movement.collision_bounds)
                        })();
                        if let Err(error) = &result {
                            if !error.to_string().contains("CPS-PENDING-BOUNDS") {
                                // Aggregated in LuaReport ("entity-admission") instead of
                                // one warning per spawn attempt.
                                let message = format!("{error:#}");
                                tracing::debug!(monster = name, error = %message, "live creature preparation rejected");
                                crate::starbound_lua::gameplay::report::record_deferred(
                                    "entity-admission", "live-spawn preparation", name, &message);
                            }
                        }
                        result
                    })?
            };
            let mut changed = false;
            for (request, level_adjustment) in requests {
                if self.server_entities.engine_config().native_monsters {
                    self.native_requests.push(crate::world::provider::NativeRequest::Spawn {
                        kind: request.monster_type, seed: request.seed,
                        position: Vec2::new(request.position[0], request.position[1]),
                        parameters: request.parameters, level: threat + level_adjustment, // Spawner: no clamp
                    });
                    continue;
                }
                let Some(definition) = root.entities().monster(&request.monster_type) else { continue; };
                let mut spec = definition.spawn_spec_with_parameters(request.seed,
                    Vec2::new(request.position[0], request.position[1]), request.parameters);
                spec.persistent = false;
                spec.keep_alive = true;
                let (handle, _) = self.server_entities.spawn(spec, step, geometry)?;
                match register_simulated_entity_wire(&mut self.server_entities, &mut self.entities, &root, handle, threat+level_adjustment) {
                    Ok(broadcast) => {
                        self.enqueue_entity_broadcast(broadcast);
                        spawner.tracked.insert(handle.id.0);
                        spawner.stats.admitted += 1;
                        changed = true;
                    }
                    Err(error) => {
                        self.server_entities.despawn(handle);
                        spawner.stats.rejected += 1;
                        let message = format!("{error:#}");
                        tracing::debug!(monster = %request.monster_type, error = %message, "live creature wire rejected");
                        crate::starbound_lua::gameplay::report::record_deferred(
                            "entity-admission", "live-spawn wire", &request.monster_type, &message);
                    }
                }
            }
            if changed { self.refresh_all_entity_interests()?; }
            Ok(())
        })();
        self.live_spawner = Some(spawner);
        result
    }

    /// Commit `world.spawnItem` / `world.spawnMonster` requests with the ids
    /// already returned to their scripts. Failures are logged like Vanilla's
    /// caught exceptions; the reserved id then simply never appears.
    pub(super) fn apply_scripted_spawns(
        &mut self,
        spawns: Vec<crate::gameplay_lua::ScriptedSpawn>,
        step: WorldStep,
    ) -> Result<()> {
        let mut spawned = false;
        for spawn in spawns {
            let result: Result<()> = match spawn {
                crate::gameplay_lua::ScriptedSpawn::PreparedMonster { entity } => {
                    let level = entity.creature.as_ref().context("prepared Monster has no creature state")?.level;
                    let geometry = self.geometry();
                    match self.server_entities.insert_prepared(*entity, geometry) {
                        Ok(handle) => match register_simulated_entity_wire(&mut self.server_entities, &mut self.entities,
                            self.root.as_ref().context("prepared monster publication requires assets")?, handle, level) {
                            Ok(broadcast) => { self.enqueue_entity_broadcast(broadcast); Ok(()) }
                            Err(error) => { self.server_entities.despawn(handle); Err(error) }
                        },
                        Err(error) => Err(error),
                    }
                }
                crate::gameplay_lua::ScriptedSpawn::PreparedStagehand { entity } => {
                    let geometry = self.geometry();
                    let root = self.root.clone().context("prepared stagehand publication requires assets")?;
                    match self.server_entities.insert_prepared(*entity, geometry) {
                        Ok(handle) => match super::entity_store::register_stagehand_wire(&mut self.server_entities, &mut self.entities, root.as_ref(), handle) {
                            Ok(broadcast) => { self.enqueue_entity_broadcast(broadcast); Ok(()) }
                            Err(error) => { self.server_entities.despawn(handle); Err(error) }
                        },
                        Err(error) => Err(error),
                    }
                }
                crate::gameplay_lua::ScriptedSpawn::Item { id, descriptor, position, velocity, intangible_time } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = if velocity.is_some() || intangible_time.is_some() {
                        self.spawn_item_drop(
                            &descriptor,
                            position,
                            velocity.unwrap_or(Vec2::new(0.0, 0.0)),
                            false,
                            intangible_time.unwrap_or(0.0),
                        ).map(|_| ())
                    } else {
                        self.spawn_randomized_item_drop_inner(&descriptor, position, false).map(|_| ())
                    };
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
                crate::gameplay_lua::ScriptedSpawn::Projectile { id, kind, position, source, direction, track_source, parameters } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = self.spawn_projectile(&kind, position, source, direction, track_source, &parameters).map(|_| ());
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
                crate::gameplay_lua::ScriptedSpawn::Vehicle { id, name, position, dynamic_config } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = self.spawn_vehicle(&name, position, dynamic_config).map(|_| ());
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
                crate::gameplay_lua::ScriptedSpawn::Stagehand { id, config, position } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = self.spawn_stagehand(config, Some(position)).map(|_| ());
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
                crate::gameplay_lua::ScriptedSpawn::Npc { id, type_name, position, parameters, seed } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = self.spawn_npc_with_parameters(&type_name, seed, position, parameters).map(|_| ());
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
                crate::gameplay_lua::ScriptedSpawn::Monster { id, archetype, position, parameters, level, seed } => {
                    self.server_entities.use_reserved_entity_id(id);
                    let outcome = self.spawn_scripted_monster(&archetype, position, parameters, level, seed, step);
                    self.server_entities.clear_reserved_entity_id();
                    outcome
                }
            };
            match result {
                Ok(()) => spawned = true,
                Err(error) => tracing::warn!(world = %self.world_id(), %error, "scripted entity spawn failed"),
            }
        }
        if spawned {
            self.refresh_all_entity_interests()?;
        }
        Ok(())
    }

    pub(super) fn spawn_scripted_monster(
        &mut self,
        archetype: &str,
        position: Vec2<f32>,
        parameters: serde_json::Value,
        level: f32,
        seed: u64,
        step: WorldStep,
    ) -> Result<()> {
        let root = self.root.clone().context("server entity spawning requires RustRoot")?;
        let definition = root.entities().monster(archetype)
            .with_context(|| format!("unknown monster archetype '{archetype}'"))?;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry)
            .context("server entity spawning requires persistent World geometry")?;
        let spec = definition.spawn_spec_with_parameters(seed, geometry.limit_f32(position), parameters);
        let (handle, _) = self.server_entities.spawn(spec, step, geometry)?;
        match register_simulated_entity_wire(&mut self.server_entities, &mut self.entities, root.as_ref(), handle, level.max(0.0)) {
            Ok(broadcast) => {
                self.enqueue_entity_broadcast(broadcast);
                Ok(())
            }
            Err(error) => {
                let _ = self.server_entities.despawn(handle);
                Err(error)
            }
        }
    }

    pub fn spawn_monster(
        &mut self,
        archetype: &str,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        let root = self.root.clone().context("server entity spawning requires RustRoot")?;
        let definition = root.entities().monster(archetype)
            .with_context(|| format!("unknown monster archetype '{archetype}'"))?;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry)
            .context("server entity spawning requires persistent World geometry")?;
        let spec = definition.spawn_spec(seed, geometry.limit_f32(position));
        let step = crate::game::WorldStep(self.world_step());
        let (handle, _) = self.server_entities.spawn(spec, step, geometry)?;
        let broadcast = match register_simulated_entity_wire(
            &mut self.server_entities,
            &mut self.entities,
            root.as_ref(),
            handle,
            self.world_threat_level,
        ) {
            Ok(broadcast) => broadcast,
            Err(error) => {
                let _ = self.server_entities.despawn(handle);
                return Err(error);
            }
        };
        self.enqueue_entity_broadcast(broadcast);
        self.refresh_all_entity_interests()?;
        Ok(handle)
    }

    pub fn spawn_npc(
        &mut self,
        archetype: &str,
        seed: u64,
        position: Vec2<f32>,
    ) -> Result<EntityHandle> {
        self.spawn_npc_with_parameters(archetype, seed, position, serde_json::json!({}))
    }

    /// NPC spawn with the NPC parameter shape (`species`, `typeName`,
    /// `level`, `seed`, `parameters`; see entity::npc).
    pub fn spawn_npc_with_parameters(
        &mut self,
        archetype: &str,
        seed: u64,
        position: Vec2<f32>,
        parameters: serde_json::Value,
    ) -> Result<EntityHandle> {
        let root = self.root.clone().context("server entity spawning requires RustRoot")?;
        let definition = root.entities().npc(archetype)
            .with_context(|| format!("unknown NPC archetype '{archetype}'"))?;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry)
            .context("server entity spawning requires persistent World geometry")?;
        let spec = definition.spawn_spec_with_parameters(seed, geometry.limit_f32(position), parameters);
        let step = crate::game::WorldStep(self.world_step());
        let (handle, _) = self.server_entities.spawn(spec, step, geometry)?;
        let broadcast = match register_simulated_entity_wire(
            &mut self.server_entities,
            &mut self.entities,
            root.as_ref(),
            handle,
            self.world_threat_level,
        ) {
            Ok(broadcast) => broadcast,
            Err(error) => {
                let _ = self.server_entities.despawn(handle);
                return Err(error);
            }
        };
        self.enqueue_entity_broadcast(broadcast);
        self.refresh_all_entity_interests()?;
        Ok(handle)
    }

    /// `WorldServer::addEntity(Stagehand)`: `config` is the merged stagehand
    /// config (StagehandDatabase::createStagehand or a restored diskStore);
    /// `position` is the spawnStagehand `setPosition`.
    pub fn spawn_stagehand(&mut self, config: serde_json::Value, position: Option<Vec2<f32>>) -> Result<EntityHandle> {
        let root = self.root.clone().context("server entity spawning requires RustRoot")?;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry)
            .context("server entity spawning requires persistent World geometry")?;
        let (handle, broadcast) = super::entity_store::spawn_stagehand_into(
            &mut self.server_entities, &mut self.entities, root.as_ref(), geometry, config, position)?;
        let step = crate::game::WorldStep(self.world_step());
        if let Some(entity) = self.server_entities.entity_mut(handle.id) {
            entity.created_step = step;
            entity.last_tick_step = entity.created_step;
        }
        self.enqueue_entity_broadcast(broadcast);
        self.refresh_all_entity_interests()?;
        Ok(handle)
    }

    /// `VehicleDatabase::create` + `WorldServer::addEntity`.
    pub fn spawn_vehicle(&mut self, name: &str, position: Vec2<f32>, dynamic_config: serde_json::Value) -> Result<EntityHandle> {
        let root = self.root.clone().context("server entity spawning requires RustRoot")?;
        let geometry = self.storage.as_ref().map(|storage| storage.metadata.geometry)
            .context("server entity spawning requires persistent World geometry")?;
        let step = crate::game::WorldStep(self.world_step());
        let (handle, broadcast) = super::entity_store::spawn_vehicle_into(
            &mut self.server_entities, &mut self.entities, root.as_ref(), geometry,
            super::entity_store::VehicleSource::New { name, position, dynamic_config }, Some(step))?;
        if let Some(entity) = self.server_entities.entity_mut(handle.id) {
            entity.created_step = step;
            entity.last_tick_step = step;
        }
        self.enqueue_entity_broadcast(broadcast);
        self.refresh_all_entity_interests()?;
        Ok(handle)
    }

    /// Vanilla `WorldServer` SpawnEntityPacket: the World becomes master of
    /// a client-created Monster, Npc or Stagehand. A net-loaded Monster has
    /// no level, so `Monster::init` uses the World threat level.
    pub fn spawn_client_entity(&mut self, spawn: crate::entity::client_spawn::ClientSpawn) -> Result<()> {
        use crate::entity::client_spawn::ClientSpawn;
        match spawn {
            ClientSpawn::Monster { type_name, seed, unique_parameters, position } => {
                let step = crate::game::WorldStep(self.world_step());
                let level = self.world_threat_level;
                self.spawn_scripted_monster(&type_name, position, unique_parameters, level, seed, step)?;
                self.refresh_all_entity_interests()
            }
            ClientSpawn::Npc { type_name, seed, parameters, position } => {
                self.spawn_npc_with_parameters(&type_name, seed, position, parameters).map(|_| ())
            }
            ClientSpawn::Stagehand { config, position } => self.spawn_stagehand(config, Some(position)).map(|_| ()),
            ClientSpawn::Vehicle { name, dynamic_config, position } => self.spawn_vehicle(&name, position, dynamic_config).map(|_| ()),
        }
    }

    pub fn server_entity_stats(&self) -> EntityRuntimeStats {
        let mut stats = self.server_entities.stats();
        stats.live_spawning = self.live_spawner.as_ref().map(|spawner| spawner.stats);
        stats
    }

    pub fn has_attached_clients(&self) -> bool {
        !self.attached_clients.is_empty()
    }

    pub fn attached_client_count(&self) -> usize {
        self.attached_clients.len()
    }
}

// ---- gameplay Lua entity messaging -------------------------------------

impl RustWorldRuntime {
    /// Deliver a message to a server-master entity through its Lua message
    /// handlers. `None` when `target` is not a server entity of this World.
    fn deliver_server_entity_message(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        world: Arc<GameplayWorldSnapshot>,
        target: i32,
        message: &str,
        arguments: &[serde_json::Value],
        is_local: bool,
    ) -> Option<std::result::Result<serde_json::Value, String>> {
        let base_gravity = self.world_gravity;
        let storage = self.storage.as_mut()?;
        let mut grid = RuntimeEntityGrid { storage, base_gravity, occupancy: tile_occupancy!(self), edits: None };
        self.server_entities.with_detached_entity(crate::game::EntityId(target), |entity, peers| {
            match lua.deliver_entity_message(
                entity, Some(peers), world, grid.gameplay_tile_view(), message, arguments, is_local,
            ) {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(crate::gameplay_lua::world_runtime::NOT_HANDLED.to_owned()),
                Err(error) => {
                    tracing::warn!(entity_id = target, entity_message = message, error = %format!("{error:#}"),
                        "server entity message delivery failed");
                    Err(crate::gameplay_lua::world_runtime::NOT_HANDLED.to_owned())
                }
            }
        })
    }

    /// Messages scripts sent this tick that could not be delivered
    /// synchronously: other-lane handlers, re-entrant targets, entities
    /// spawned this tick and client-master entities.
    pub(super) fn deliver_deferred_entity_messages(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        world: Arc<GameplayWorldSnapshot>,
        step: WorldStep,
    ) -> Result<()> {
        use crate::gameplay_lua::world_runtime::{NOT_HANDLED, UNKNOWN_ENTITY};
        // Handlers may send further messages; bound the cascade per tick.
        for _round in 0..4 {
            let deferred = lua.take_deferred_messages(step.0);
            if deferred.is_empty() { break; }
            for message in deferred {
                if self.is_scripted_object_entity(message.target) {
                    let outcome = self.message_scripted_object(lua, message.target, &message.message, &message.arguments, true)?
                        .unwrap_or_else(|| Err(NOT_HANDLED.to_owned()));
                    lua.resolve_message(message.token, outcome);
                    continue;
                }
                let target = crate::game::EntityId(message.target);
                if let Some(entity) = self.server_entities.entity(target) {
                    let scripted = entity.script.as_ref().is_some_and(|spec| spec.scripted()) && !entity.script_failed;
                    if scripted && !lua.entity_script_initialized(message.target) {
                        lua.requeue_deferred_message(message);
                        continue;
                    }
                    let outcome = self.deliver_server_entity_message(
                        lua, world.clone(), message.target, &message.message, &message.arguments, true,
                    ).unwrap_or_else(|| Err(UNKNOWN_ENTITY.to_owned()));
                    lua.resolve_message(message.token, outcome);
                    continue;
                }
                match self.entities.entity_owner(message.target) {
                    Some(owner) if owner != 0 => {
                        let mut request_id = [0u8; 16];
                        getrandom::fill(&mut request_id)
                            .map_err(|error| anyhow::anyhow!("entity message request id: {error}"))?;
                        let packet = crate::world::tile_protocol::EntityMessage {
                            target: crate::world::tile_protocol::EntityMessageTarget::Entity(message.target),
                            message: message.message,
                            arguments: serde_json::Value::Array(message.arguments),
                            request_id,
                            from_connection: 0,
                        }.encode()?;
                        lua.register_remote_message(request_id, message.token, owner);
                        self.enqueue_entity_broadcast(EntityBroadcast { recipients: vec![u64::from(owner)], packets: vec![packet] });
                    }
                    // Server-owned but not script-capable here (objects).
                    Some(_) => lua.resolve_message(message.token, Err(NOT_HANDLED.to_owned())),
                    None => lua.resolve_message(message.token, Err(UNKNOWN_ENTITY.to_owned())),
                }
            }
        }
        Ok(())
    }

    /// Client `EntityMessage` aimed at a server entity (Vanilla
    /// `receiveMessage` with `localMessage = false`).
    pub fn client_entity_message(
        &mut self,
        lua: &mut WorldGameplayLuaRuntime,
        connection: u64,
        target: &crate::world::tile_protocol::EntityMessageTarget,
        message: &str,
        arguments: &[serde_json::Value],
    ) -> Result<Option<std::result::Result<serde_json::Value, String>>> {
        // Scripted Objects (Object::receiveMessage).
        let object_target = match target {
            crate::world::tile_protocol::EntityMessageTarget::Entity(id) => Some(*id),
            crate::world::tile_protocol::EntityMessageTarget::Unique(unique) => self.objects.as_ref()
                .and_then(|service| service.object_for_unique_id(unique))
                .and_then(|object_id| self.object_handles.get(&object_id))
                .or_else(|| self.containers.as_ref()
                    .and_then(|service| service.container_for_unique_id(unique))
                    .and_then(|container_id| self.container_handles.get(&container_id)))
                .map(|handle| handle.id.0),
        };
        if let Some(entity_id) = object_target.filter(|id| self.is_scripted_object_entity(*id)) {
            let outcome = self.message_scripted_object(lua, entity_id, message, arguments, false)?;
            let step = WorldStep(self.world_step());
            let world = self.gameplay_lua_snapshot(step)?;
            self.deliver_deferred_entity_messages(lua, world, step)?;
            return Ok(outcome);
        }
        let target = match target {
            crate::world::tile_protocol::EntityMessageTarget::Entity(id) => {
                if self.server_entities.entity(crate::game::EntityId(*id)).is_none() { return Ok(None); }
                *id
            }
            crate::world::tile_protocol::EntityMessageTarget::Unique(unique) => {
                match self.server_entities.entity_by_unique_id(unique) {
                    Some(id) => id.0,
                    None => return Ok(None),
                }
            }
        };
        // Vehicle::receiveMessage: lounge control messages before the script.
        if let Some(vehicle) = self.server_entities.entity_mut(crate::game::EntityId(target)).and_then(|e| e.vehicle.as_mut()) {
            match vehicle.receive_message(connection, message, arguments) {
                Ok(Some(reply)) => return Ok(Some(Ok(reply))),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(entity_id = target, entity_message = message, error = %format!("{error:#}"), "vehicle control message rejected");
                    return Ok(Some(Err(crate::gameplay_lua::world_runtime::NOT_HANDLED.to_owned())));
                }
            }
        }
        let step = WorldStep(self.world_step());
        let world = self.gameplay_lua_snapshot(step)?;
        let outcome = self.deliver_server_entity_message(lua, world.clone(), target, message, arguments, false);
        // Handlers may have sent messages of their own.
        self.deliver_deferred_entity_messages(lua, world, step)?;
        Ok(outcome)
    }
}
