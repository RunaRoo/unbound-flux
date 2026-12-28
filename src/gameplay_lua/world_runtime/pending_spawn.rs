//! Synchronous initialization of script-created monsters before publication.
//! Vanilla WorldServer::addEntity initializes a master before spawnMonster
//! returns. The World owner publishes our prepared entity after Lua returns,
//! but its script and state are already available to nested scripted calls.
use super::*;
use crate::{entity::model::EntityHandle, game::EntityId, gameplay_lua::types::GameplayEntitySnapshot};

impl HostState {
    /// A successfully added Monster is visible to the caller's subsequent
    /// queries even though network publication waits for the Lua call to end.
    pub(super) fn refresh_pending_snapshot(&mut self) -> Result<()> {
        if self.prepared_spawns.is_empty() && self.pending_spawns.is_empty() && self.world_objects.pending_objects.is_empty() {
            return Ok(());
        }
        let mut snapshots = self.pending_static_snapshots();
        for entity in self.prepared_spawns.values() {
            if self.contexts.values().any(|context| {
                context.entity_id == entity.handle.id.0
                    && context.lane == GameplayLuaLane::Entity
                    && !context.initialized
            }) {
                continue;
            }
            let mut snapshot = GameplayEntitySnapshot::of_server_entity(entity)?;
            if let Some(frame) = self.executing_frame(entity.handle.id.0) {
                snapshot.refresh(frame.live_state(), Some(&frame.config))?;
                snapshot.collision_bounds = Some(frame.movement.collision_bounds);
                snapshot.persistent = frame.persistent;
            }
            snapshots.push(snapshot);
        }
        if let Some(frame) = self.current.as_mut() {
            let world = Arc::make_mut(&mut frame.world);
            for snapshot in snapshots {
                world.entities.insert(snapshot.id.0, snapshot);
            }
        }
        Ok(())
    }

    /// Before a question about the running creature itself: the World's view of
    /// it is from the start of the tick, the script may have changed it since.
    pub(super) fn refresh_own_snapshot(&mut self, name: &str, args: &[JsonValue]) -> Result<()> {
        let Some(frame) = self.current.as_mut() else { return Ok(()) };
        if !name.starts_with("entity") || frame.creature.is_none()
            || args.first().and_then(JsonValue::as_i64) != Some(i64::from(frame.entity_id)) { return Ok(()) }
        let Some(mut own) = frame.world.entity(frame.entity_id).cloned() else { return Ok(()) };
        own.refresh(frame.live_state(), Some(&frame.config))?;
        Arc::make_mut(&mut frame.world).entities.insert(frame.entity_id, own);
        Ok(())
    }

    /// Item drops, Projectiles and Objects added by scripts in this tick.
    fn pending_static_snapshots(&self) -> Vec<GameplayEntitySnapshot> {
        use crate::gameplay_lua::ScriptedSpawn;
        let known = |id: i32| self.current.as_ref().is_some_and(|frame| frame.world.entities.contains_key(&id));
        let snapshot = |id: EntityId, entity_type: &'static str, archetype: &str, position: Vec2<f32>| GameplayEntitySnapshot {
            id, entity_type, archetype: Some(Arc::from(archetype)), position: Some(position),
            velocity: None, collision_bounds: None, meta_bound_box: None, persistent: false, damage_team: None,
            aggressive: false, name: None, species: None, gender: None, description: None, extra: None,
        };
        let mut snapshots = Vec::new();
        for spawn in &self.pending_spawns {
            match spawn {
                ScriptedSpawn::Item { id, descriptor, position, velocity, .. } if !known(id.0) => {
                    let mut drop = snapshot(*id, "itemDrop", descriptor.name(), *position);
                    drop.velocity = *velocity;
                    drop.damage_team = Some(Default::default());
                    drop.persistent = true;
                    snapshots.push(drop);
                }
                ScriptedSpawn::Projectile { id, kind, position, .. } if !known(id.0) =>
                    snapshots.push(snapshot(*id, "projectile", kind, *position)),
                _ => {}
            }
        }
        for (id, object) in &self.world_objects.pending_objects {
            if known(*id) { continue; }
            let mut entity = snapshot(EntityId(*id), "object", &object.name, Vec2::new(object.position[0] as f32, object.position[1] as f32));
            entity.collision_bounds = Some(object.meta_bound_box());
            entity.meta_bound_box = entity.collision_bounds;
            entity.persistent = true;
            snapshots.push(entity);
        }
        snapshots
    }

    pub(super) fn allocate_context_id(&mut self) -> Result<u64> {
        self.next_context_id = self
            .next_context_id
            .max(self.contexts.last_key_value().map_or(0, |(id, _)| *id));
        self.next_context_id = self
            .next_context_id
            .checked_add(1)
            .context("gameplay Lua context id space exhausted")?;
        Ok(self.next_context_id)
    }

    pub(super) fn prepare_pending_monster(
        &mut self,
        caller: u64,
        entity_id: i32,
    ) -> Result<JsonValue> {
        if self.context(caller)?.lane != GameplayLuaLane::Entity {
            // A status VM cannot initialize an entity VM synchronously. It is
            // materialized by the existing owner path instead.
            return Ok(JsonValue::Null);
        }
        let Some(spawn) = self
            .pending_spawns
            .iter()
            .find(|spawn| {
                matches!(spawn,
            crate::gameplay_lua::ScriptedSpawn::Monster {id, ..}
            | crate::gameplay_lua::ScriptedSpawn::Npc {id, ..}
            | crate::gameplay_lua::ScriptedSpawn::Stagehand {id, ..} if id.0 == entity_id)
            })
            .cloned()
        else {
            return Ok(JsonValue::Null);
        };
        if let crate::gameplay_lua::ScriptedSpawn::Stagehand { id, config, position } = spawn {
            let world = self.current.as_ref()
                .context("spawn initialization outside an execution window")?.world.clone();
            let root = self.root.as_ref().context("spawn initialization requires assets")?.clone();
            // entity_store::spawn_stagehand_into, without publication.
            let (mut spec, state, storage) = crate::entity::stagehand::spawn_spec(root.entities(), config, Some(position))?;
            spec.transform.position = world.geometry.limit_f32(spec.transform.position);
            let mut entity = ServerEntity::from_spec(EntityHandle { id, generation: 0 }, spec, world.step)?;
            entity.stagehand = Some(Box::new(state));
            entity.script_storage = storage;
            return self.prepare_entity_context(id, entity, root.as_ref());
        }
        // WorldCallbacks::spawnNpc: addEntity runs the NPC's init before the
        // call returns, so the spawner may call it at once (siege waves give
        // each new cultist "beamin").
        if let crate::gameplay_lua::ScriptedSpawn::Npc { id, type_name, position, parameters, seed } = spawn {
            let world = self.current.as_ref()
                .context("spawn initialization outside an execution window")?.world.clone();
            let root = self.root.as_ref().context("spawn initialization requires assets")?.clone();
            let definition = root.entities().npc(&type_name).context("unknown pending NPC")?;
            let spec = definition.spawn_spec_with_parameters(seed, world.geometry.limit_f32(position), parameters);
            let mut entity = ServerEntity::from_spec(EntityHandle { id, generation: 0 }, spec, world.step)?;
            crate::entity::creature::prepare(&mut entity, root.as_ref(), world.threat_level)?;
            return self.prepare_entity_context(id, entity, root.as_ref());
        }
        let crate::gameplay_lua::ScriptedSpawn::Monster {
            id,
            archetype,
            position,
            parameters,
            level,
            seed,
        } = spawn
        else {
            unreachable!()
        };
        let world = self
            .current
            .as_ref()
            .context("spawn initialization outside an execution window")?
            .world
            .clone();
        let root = self
            .root
            .as_ref()
            .context("spawn initialization requires assets")?
            .clone();
        let definition = root
            .entities()
            .monster(&archetype)
            .context("unknown pending monster")?;
        let spec = definition.spawn_spec_with_parameters(
            seed,
            world.geometry.limit_f32(position),
            parameters,
        );
        let mut entity =
            ServerEntity::from_spec(EntityHandle { id, generation: 0 }, spec, world.step)?;
        crate::entity::creature::prepare(&mut entity, root.as_ref(), level.max(0.0))?;
        self.prepare_entity_context(id, entity, root.as_ref())
    }

    /// Register a prepared entity and, when scripted, the init request of its
    /// main context (run by the caller's VM before the spawn call returns).
    fn prepare_entity_context(&mut self, id: EntityId, entity: ServerEntity, root: &RustRoot) -> Result<JsonValue> {
        let Some(spec) = entity.script.clone().filter(|spec| spec.scripted()) else {
            self.prepared_spawns.insert(id, entity);
            return Ok(JsonValue::Null);
        };
        // A missing script fails the spawn itself (spawnMonster gives nil).
        if let Some(path) = spec.scripts.iter().find(|path| !root.assets().contains(path)) {
            bail!("no such gameplay Lua asset '{path}'");
        }
        let context_id = self.allocate_context_id()?;
        let storage = if entity.script_storage.is_object() { entity.script_storage.clone() } else { json!({}) };
        let request = json!({"id":context_id,"context":spec.context.name(),"entityId":id.0,
            "storage":storage,"callbackSet":callback_set(spec.context, ContextVariant::Normal),"scripts":script_descriptors(spec.scripts.as_ref())});
        self.contexts.insert(
            context_id,
            ContextState {
                id: context_id,
                lane: GameplayLuaLane::Entity,
                context: spec.context,
                entity_id: id.0,
                update_delta: spec.initial_update_delta,
                last_update_step: None, early: 0,
                controls: HeldMovementControls::vanilla_default(),
                failed: false,
                initialized: false,
                effect_name: None,
                item_generation: None,
                native_behavior: false,
                base_movement: Some(entity.movement.clone()),
                path: PathState::default(),
                handlers: BTreeSet::new(),
            },
        );
        self.prepared_spawns.insert(id, entity);
        Ok(json!({"context":context_id,"request":request}))
    }

    pub(super) fn finish_pending_monster(
        &mut self,
        context_id: u64,
        error: Option<&str>,
    ) -> Result<()> {
        let entity_id = self.context(context_id)?.entity_id;
        let context = self.context_mut(context_id)?;
        context.initialized = true;
        context.failed = error.is_some();
        self.index_context(context_id);
        if let Some(error) = error {
            if let Some(entity) = self.prepared_spawns.get_mut(&EntityId(entity_id)) {
                entity.script_failed = true;
            }
            tracing::error!(entity_id, %error, "script-created monster initialization failed");
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "rustlua"))]
mod tests {
    use super::*;
    use crate::game::{WorldGeometry, WorldStep};

    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn po_death_initializes_children_and_keeps_synchronous_script_mutations() {
        let path = std::path::PathBuf::from(
            std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"),
        );
        let assets =
            Arc::new(crate::assets::AssetDatabase::discover(&[path], Default::default()).unwrap());
        let root = Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let contract =
            LuaApiContract::resolve(crate::starbound_lua::dialect::LuaApiDialect::Vanilla);
        let geometry = WorldGeometry::new(64, 64);
        let world = Arc::new(GameplayWorldSnapshot {
            world_id: "pending-spawn-regression".into(),
            step: WorldStep(0),
            geometry,
            world_gravity: 0.0,
            world_breathable: true,
            epoch_time: 0.0,
            day_length: None,
            underground_level: 0.0,
            world_seed: 0,
            threat_level: 1.0,
            properties: Arc::new(BTreeMap::new()),
            static_entities: Arc::new(BTreeMap::new()),
            entities: BTreeMap::new(),
            environment: Default::default(),
            template: Default::default(), flying_type: "none", warp_phase: "maintain",
            loaded_area: Arc::new(crate::world::loaded_area::LoadedAreaView::everything()),
        });
        let mut lua =
            WorldGameplayLuaRuntime::new(root.clone(), contract, "pending-spawn-regression")
                .unwrap();
        let mut caller = crate::entity::creature::tests::sample_entity();
        caller.handle.id = crate::game::EntityId(-65536);
        {
            let mut host = lua.host.lock().unwrap();
            host.contexts.insert(
                1,
                ContextState {
                    id: 1,
                    lane: GameplayLuaLane::Entity,
                    context: ScriptContextKind::Monster,
                    entity_id: caller.handle.id.0,
                    update_delta: 1,
                    last_update_step: None, early: 0,
                    controls: HeldMovementControls::vanilla_default(),
                    failed: false,
                    initialized: true,
                    effect_name: None,
                    item_generation: None,
                    native_behavior: false,
                    base_movement: Some(caller.movement.clone()),
                    path: PathState::default(),
                    handlers: BTreeSet::new(),
                },
            );
            host.current_context = Some(1);
            host.current = Some(ExecutionFrame::from_entity(
                &caller,
                Arc::new(json!({})),
                Arc::new(json!({})),
                world,
            ));
        }
        lua.entity_lane
            .create_context(
                &json!({"id":1,"callbacks":callback_manifest(contract,ScriptContextKind::Monster),
            "scripts":[{"path":"/pending-spawn-caller.lua","source":r#"
                function go()
                  assert(world.spawnMonster('po', {12,12}, {scripts={'/missing-syncspawn-regression.lua'}}) == nil)
                  local parent = world.spawnMonster('po', {12,12}, {level=1})
                  assert(world.entityExists(parent))
                  assert(world.entityPosition(parent)[1] == 12)
                  assert(world.entityHealth(parent)[1] > 0)
                  local size = world.callScriptedEntity(parent, 'poSize')
                  world.callScriptedEntity(parent, 'setSpawnDirection', -1)
                  assert(world.entityVelocity(parent)[1] < 0)
                  world.callScriptedEntity(parent, 'die')
                  return {parent=parent, size=size}
                end
            "#}]}),
            )
            .unwrap();
        let answer = lua
            .entity_lane
            .call_context(1, "go", &json!([]))
            .unwrap()
            .unwrap();
        assert_eq!(
            answer["size"], "medium",
            "synchronous calls return the real initialized script result"
        );
        let spawns = lua.take_scripted_spawns();
        assert_eq!(
            spawns.len(),
            3,
            "po die must complete both child spawn calls"
        );
        let mut published = crate::entity::runtime::ServerEntityRuntime::new(geometry).unwrap();
        let mut child_velocities = Vec::new();
        for spawn in spawns {
            let crate::gameplay_lua::ScriptedSpawn::PreparedMonster { entity } = spawn else {
                panic!("spawn was not prepared")
            };
            assert!(
                !entity.script_failed,
                "vanilla init/calls must remain healthy"
            );
            assert!(
                lua.contexts
                    .contains_key(&ContextKey::Entity(entity.handle.id.0))
            );
            if entity.archetype.as_ref() == "micropo" {
                child_velocities.push(entity.transform.velocity);
            }
            let expected_velocity = entity.transform.velocity;
            let handle = published.insert_prepared(*entity, geometry).unwrap();
            assert_eq!(
                published.entity(handle.id).unwrap().transform.velocity,
                expected_velocity
            );
        }
        assert_eq!(child_velocities.len(), 2);
        assert!(
            child_velocities[0].x < 0.0 && child_velocities[1].x > 0.0,
            "setSpawnDirection mutations survive nested return and materialization"
        );
        assert_eq!(child_velocities[0].y, child_velocities[1].y);
        let host = lua.host.lock().unwrap();
        assert_eq!(host.current_context, Some(1));
        assert!(host.messaging.nested.is_empty());
        assert!(host.prepared_spawns.is_empty());
    }
}
