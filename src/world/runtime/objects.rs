//! Objects and containers: placement, anchors, interaction, tick and material spaces.

use super::*;

impl RustWorldRuntime {
    /// Publish server-made Object/Container deltas. Previously the delta was
    /// stored but the static entity's version never advanced, so clients that
    /// already knew the Object never received it (frozen campfire frames,
    /// harvested crops still looking ripe); only late joiners saw changes.
    pub(super) fn publish_static_deltas(&mut self, mut deltas: BTreeMap<i32, Vec<u8>>) -> Result<()> {
        // Scripted Objects and ContainerObjects publish their own complete
        // model (including Container items): fold these into its next publish.
        let scripted_entities = &self.scripted_entities;
        let scripted_dirty = &mut self.scripted_dirty;
        deltas.retain(|entity_id, _| {
            if scripted_entities.contains_key(entity_id) { scripted_dirty.insert(*entity_id); false } else { true }
        });
        if deltas.is_empty() { return Ok(()); }
        let ids = deltas.keys().copied().collect::<Vec<_>>();
        let broadcast = self.entities.apply_server_updates(deltas)?;
        self.enqueue_entity_broadcast(broadcast);
        for id in ids {
            self.server_entities.touch_static(crate::game::EntityId(id));
        }
        self.refresh_all_entity_interests()
    }

    pub(super) fn tick_containers(&mut self, dt: f32) -> Result<()> {
        let Some(service) = self.containers.clone() else { return Ok(()); };
        let epoch_time = self.storage.as_ref().map_or(0.0, |storage| storage.metadata.epoch_time);
        let root = self.root.clone().context("container item aging requires assets")?;
        let cache = &mut self.container_age_config;
        let updates = service.tick(dt, epoch_time, &mut |object: &str, parameters: &Value| {
            // configValue("ageItemsEvery", 10) / configValue("itemAgeMultiplier", 1.0).
            crate::item::container::cached_age_config(root.as_ref(), cache, object, parameters)
        })?;
        if updates.is_empty() { return Ok(()); }
        let deltas = updates.into_iter().map(|update| (update.entity_id, update.delta)).collect();
        self.publish_static_deltas(deltas)
    }

    pub fn spawn_container_object(&mut self, container_id: u64) -> Result<i32> {
        if self.container_handles.contains_key(&container_id) {
            bail!("container {container_id} already has a live Object entity");
        }
        let service = self.containers.clone().context("Rust World has no Container service")?;
        self.repair_unoriented_container_wire(&service, container_id)?;
        let record = service.wire_object(container_id)?;
        let handle = self.server_entities.allocate_static_handle(Vec2::new(
            record.position[0] as f32,
            record.position[1] as f32,
        ))?;
        let create = EntityCreate {
            entity_type: EntityType::Object,
            store_data: record.store_data,
            first_net_state: record.first_net_state,
            entity_id: handle.id.0,
        };
        let current_delta = service.wire_snapshot_delta(container_id)?;
        if let Err(error) = self.entities.register_server_entity_with_snapshot(create, Some(current_delta)) {
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        if let Err(error) = service.bind_entity(container_id, handle.id.0) {
            let _ = self.entities.destroy_server_entity(EntityDestroy {
                entity_id: handle.id.0,
                final_net_state: Vec::new(),
                death: false,
            });
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        self.container_handles.insert(container_id, handle);
        self.object_placed(super::scripted_objects::CONTAINER_SCRIPT_KEY | container_id, handle);
        self.register_container_tile_entity(container_id, record.position)?;
        self.refresh_all_entity_interests()?;
        Ok(handle.id.0)
    }

    /// Client ObjectItem placement of a ContainerObject. The container's
    /// TileEntity spaces/anchors come from the server-resolved orientation;
    /// they must be free and supported before the entity exists, exactly as
    /// for generic Objects (`spawn_object`). Generated/dungeon containers use
    /// `spawn_container_object` directly because their placement was already
    /// decided by worldgen (and may sit on protected dungeon tiles).
    pub fn spawn_placed_container_object(&mut self, container_id: u64) -> Result<i32> {
        if self.container_handles.contains_key(&container_id) {
            bail!("container {container_id} already has a live Object entity");
        }
        let (state, _) = self.compile_container_tile_entity(container_id)?;
        self.validate_tile_entity_placement(&state, None)?;
        self.spawn_container_object(container_id)
    }

    /// Alpha <= 56 replicated client-placed containers with the client's
    /// orientationIndex = NPos (P1-11): stock clients draw nothing for them.
    /// Their TileEntity spaces were already compiled from orientation 0, so
    /// give the wire state that same orientation before EntityCreate.
    fn repair_unoriented_container_wire(&self, service: &crate::item::ContainerService, container_id: u64) -> Result<()> {
        let Ok(record) = service.wire_object(container_id) else { return Ok(()); };
        let Ok(header) = crate::item::ObjectInitialHeader::decode(&record.first_net_state) else { return Ok(()); };
        if header.orientation_index.is_some() {
            // Alpha <= 56 also kept the client's interactive = false (P1-12);
            // ContainerObject::init(World, Master) always sets it.
            if !header.interactive {
                let mut repaired = record.first_net_state.clone();
                header.set_interactive(&mut repaired, true)?;
                service.replace_wire_first_net_state(container_id, repaired)?;
                tracing::warn!(container_id, position = ?record.position,
                    "repaired container saved as non-interactive (P1-12); it can be opened again");
            }
            return Ok(());
        }
        let root = self.root.as_ref().context("container orientation repair requires RustRoot")?;
        let source = service.script_source(container_id)?;
        let resolved = root.object_database().resolve_config(source.object_name.as_ref(), source.parameters.clone())
            .with_context(|| format!("resolve ObjectConfig '{}'", source.object_name))?;
        let orientations = crate::item::object::compile_object_placement_orientations(
            &resolved, root.gameplay().as_ref(), root.assets().as_ref())?;
        let selected = orientations.first().with_context(|| format!("'{}' has no orientations", source.object_name))?;
        let direction = selected.direction_affinity.unwrap_or(header.direction);
        let mut repaired = header.authoritative_first_net_state(&record.first_net_state, &selected.material_spaces, direction, 0)?;
        header.set_interactive(&mut repaired, true)?;
        service.replace_wire_first_net_state(container_id, repaired)?;
        tracing::warn!(container_id, object = %source.object_name, position = ?record.position,
            "repaired container saved with NPos orientation (P1-11); it is visible again");
        Ok(())
    }

    pub fn refresh_container_wire(&mut self, container_id: u64) -> Result<()> {
        let service = self.containers.clone().context("Rust World has no Container service")?;
        let Some(update) = service.wire_delta(container_id)? else { return Ok(()); };
        self.publish_static_deltas(BTreeMap::from([(update.entity_id, update.delta)]))?;
        service.persist_later()
    }

    /// Literal `ObjectConfig::findValidOrientation` authority pass.  Client
    /// `SpawnEntity` Objects may arrive with `m_orientationIndex == NPos`; the
    /// Vanilla server resolves that state only after `Object::init(World, Master)`.
    pub fn find_valid_object_orientation(
        &mut self,
        position: [i32; 2],
        direction_affinity: u8,
        orientations: &[ObjectPlacementOrientation],
    ) -> Result<Option<usize>> {
        if direction_affinity > 1 {
            bail!("Object placement direction enum is outside Vanilla Direction: {direction_affinity}");
        }
        for orientation in orientations.iter().filter(|orientation| orientation.direction_affinity == Some(direction_affinity)) {
            if self.object_orientation_valid(position, orientation)? {
                return Ok(Some(orientation.index));
            }
        }
        for orientation in orientations {
            if self.object_orientation_valid(position, orientation)? {
                return Ok(Some(orientation.index));
            }
        }
        Ok(None)
    }

    pub(super) fn object_orientation_valid(
        &mut self,
        position: [i32; 2],
        candidate: &ObjectPlacementOrientation,
    ) -> Result<bool> {
        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology, storage.metadata.protected_dungeon_ids.clone())
        };
        for relative in &candidate.orientation.spaces {
            let raw = TilePos::new(position[0].saturating_add(relative[0]), position[1].saturating_add(relative[1]));
            let tile_position = normalize_tile_position(geometry, topology, raw)?;
            let tile = self.tile_and_liquid(tile_position)?.0;
            let protected = protected_ids.contains(&tile.dungeon_id);
            let occupied = self.entity_occupies_tile(tile_position)?;
            if tile.foreground_material != EMPTY_MATERIAL_ID || protected || occupied {
                tracing::debug!(orientation = candidate.index, ?tile_position, foreground = tile.foreground_material,
                    protected, occupied, plant = self.plant_by_space.contains_key(&tile_position),
                    object = self.object_by_space.contains_key(&tile_position),
                    container = self.container_by_space.contains_key(&tile_position),
                    "Object orientation space not placeable");
                return Ok(false);
            }
        }
        if candidate.orientation.anchors.is_empty() {
            return Ok(true);
        }
        let mut any_valid = false;
        for anchor in &candidate.orientation.anchors {
            let raw = TilePos::new(position[0].saturating_add(anchor.position[0]), position[1].saturating_add(anchor.position[1]));
            let anchor_position = normalize_tile_position(geometry, topology, raw)?;
            let valid = self.object_anchor_valid(anchor_position, anchor)?;
            if valid {
                any_valid = true;
            } else {
                let tile = self.tile_and_liquid(anchor_position)?.0;
                tracing::debug!(orientation = candidate.index, ?anchor_position, layer = ?anchor.layer,
                    foreground = tile.foreground_material, background = tile.background_material, collision = tile.collision,
                    "Object orientation anchor not valid");
                if !candidate.orientation.anchor_any { return Ok(false); }
            }
        }
        Ok(any_valid)
    }

    pub fn spawn_object(&mut self, object_id: u64) -> Result<i32> {
        if self.object_handles.contains_key(&object_id) {
            bail!("Object {object_id} already has a live entity");
        }
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let state = service.get(object_id).with_context(|| format!("unknown Object {object_id}"))?;
        self.validate_object_placement(&state)?;
        let record = service.wire_object(object_id)?;
        let handle = self.server_entities.allocate_static_handle(Vec2::new(
            record.position[0] as f32,
            record.position[1] as f32,
        ))?;
        let create = EntityCreate {
            entity_type: EntityType::Object,
            store_data: record.store_data,
            first_net_state: record.first_net_state,
            entity_id: handle.id.0,
        };
        let current_delta = service.wire_snapshot_delta(object_id)?;
        if let Err(error) = self.entities.register_server_entity_with_snapshot(create, Some(current_delta)) {
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        if let Err(error) = service.bind_entity(object_id, handle.id.0) {
            let _ = self.entities.destroy_server_entity(EntityDestroy {
                entity_id: handle.id.0,
                final_net_state: Vec::new(),
                death: false,
            });
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        self.object_handles.insert(object_id, handle);
        self.object_placed(object_id, handle);
        self.register_object_tile_spaces(&state)?;
        self.refresh_all_entity_interests()?;
        Ok(handle.id.0)
    }

    pub fn harvest_object(&mut self, entity_id: i32) -> Result<bool> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let Some(object_id) = service.object_for_entity(entity_id) else { return Ok(false); };
        let epoch_time = self.persistent_storage_mut()?.metadata.epoch_time;
        let result = service.harvest(object_id, epoch_time, self.world_threat_level)?;
        if result.drops.is_empty() && result.update.is_none() && !result.destroy { return Ok(false); }
        let position = service.get(object_id).map(|state| state.position).unwrap_or([0, 0]);
        for descriptor in &result.drops {
            self.spawn_randomized_item_drop(descriptor, Vec2::new(position[0] as f32 + 0.5, position[1] as f32 + 0.5))?;
        }
        if let Some(update) = result.update {
            self.publish_static_deltas(BTreeMap::from([(update.entity_id, update.delta)]))?;
        }
        if result.destroy {
            self.remove_object_wire(object_id, true)?;
        }
        service.persist()?;
        Ok(true)
    }

    /// Vanilla `WorldServer::interact` dispatch for authoritative generic and
    /// Farmable Objects. Containers remain a distinct subclass path in the
    /// network layer; FarmableObject overrides base Object interaction with
    /// harvest, while ordinary Object falls back to interactAction/interactData.
    pub fn interact_object(&mut self, entity_id: i32) -> Result<Option<crate::entity::EntityInteractionAction>> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let Some(object_id) = service.object_for_entity(entity_id) else { return Ok(None); };
        let state = service.get(object_id).with_context(|| format!("unknown Object {object_id}"))?;
        if state.kind == crate::item::ObjectAuthorityKind::Farmable {
            let _ = self.harvest_object(entity_id)?;
            return Ok(Some(crate::entity::EntityInteractionAction::none()));
        }
        if !state.interactive { return Ok(Some(crate::entity::EntityInteractionAction::none())); }
        Ok(Some(state.base_runtime.interaction.unwrap_or_else(crate::entity::EntityInteractionAction::none)))
    }

    pub(super) fn validate_object_placement(&mut self, state: &ObjectState) -> Result<()> {
        self.validate_tile_entity_placement(state, Some(state.id))
    }

    /// `excluded_object` is a generic Object id (object_by_space namespace);
    /// containers pass None because their ids live in a separate namespace.
    pub(super) fn validate_tile_entity_placement(&mut self, state: &ObjectState, excluded_object: Option<u64>) -> Result<()> {
        let (geometry, topology, protected_ids) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology, storage.metadata.protected_dungeon_ids.clone())
        };
        for raw_position in state.occupied_tiles() {
            let position = normalize_tile_position(geometry, topology, raw_position)?;
            let tile = self.tile_and_liquid(position)?.0;
            if tile.foreground_material != EMPTY_MATERIAL_ID {
                bail!("Object '{}' space ({}, {}) contains foreground material {}", state.object_name, position.x, position.y, tile.foreground_material);
            }
            if protected_ids.contains(&tile.dungeon_id) {
                bail!("Object '{}' space ({}, {}) is protected", state.object_name, position.x, position.y);
            }
            if self.entity_occupies_tile_except(position, excluded_object)? {
                bail!("Object '{}' space ({}, {}) overlaps another authoritative tile entity", state.object_name, position.x, position.y);
            }
        }
        if !self.object_anchors_valid(state)? {
            bail!("Object '{}' has no valid configured support orientation at {:?}", state.object_name, state.position);
        }
        Ok(())
    }

    pub(super) fn object_anchors_valid(&mut self, state: &ObjectState) -> Result<bool> {
        if state.orientation.anchors.is_empty() { return Ok(true); }
        let mut any_valid = false;
        for (position, anchor) in state.anchor_tiles() {
            let valid = self.object_anchor_valid(position, anchor)?;
            if valid { any_valid = true; }
            else if !state.orientation.anchor_any { return Ok(false); }
        }
        Ok(any_valid)
    }

    pub(super) fn object_anchor_valid(&mut self, position: TilePos, anchor: &ObjectAnchor) -> Result<bool> {
        let tile = self.tile_and_liquid(position)?.0;
        let (material, tile_mod) = match anchor.layer {
            TileLayer::Foreground => (tile.foreground_material, tile.foreground_mod),
            TileLayer::Background => (tile.background_material, tile.background_mod),
        };
        // Vanilla WorldTile::isConnectable also treats foreground Platform
        // and Block collision as connectable even when the material metadata
        // itself is not marked connectable.
        let collision_connectable = matches!(anchor.layer, TileLayer::Foreground)
            && matches!(tile.collision, 2 | 5);
        if !is_connectable_material(material) && !collision_connectable { return Ok(false); }
        let root = self.root.clone().context("Object support validation requires RustRoot")?;
        if anchor.require_tilled && !root.gameplay().tile_mod(tile_mod).is_some_and(|definition| definition.tilled) {
            return Ok(false);
        }
        if anchor.require_soil && !root.gameplay().material(material).is_some_and(|definition| definition.soil) {
            return Ok(false);
        }
        if anchor.material.is_some_and(|required| required != material) { return Ok(false); }
        Ok(true)
    }

    pub(super) fn register_object_tile_spaces(&mut self, state: &ObjectState) -> Result<()> {
        let root = TilePos::new(state.position[0], state.position[1]);
        self.object_by_root.insert(root, state.id);
        self.register_object_gameplay(state)?;
        for position in state.occupied_tiles() {
            self.object_by_space.insert(position, state.id);
        }
        for (position, _anchor) in state.anchor_tiles() {
            self.object_by_support.entry(position).or_default().insert(state.id);
        }
        self.install_tile_entity_tiles(state)
    }

    /// WorldServer::updateTileEntityTiles for one TileEntity (an Object or a
    /// ContainerObject): material spaces first, then explicit roots. The
    /// order is observable when a configured root overlaps a material space.
    /// Meta collision materials (objectsolid / objectplatform) never become
    /// rootSource merely by being materialSpaces.
    pub(super) fn install_tile_entity_tiles(&mut self, state: &ObjectState) -> Result<()> {
        let root = TilePos::new(state.position[0], state.position[1]);
        for (relative, material) in &state.material_spaces {
            let position = TilePos::new(state.position[0].saturating_add(relative[0]), state.position[1].saturating_add(relative[1]));
            self.set_object_material_space(position, *material, Some(root))?;
        }
        for position in state.root_tiles() { self.set_root_source(position, Some(root))?; }
        Ok(())
    }

    /// The removal half of WorldServer::updateTileEntityTiles: roots this
    /// TileEntity still owns, then every material space it registered (even
    /// meta collision materials that never carried rootSource).
    pub(super) fn remove_tile_entity_tiles(&mut self, state: &ObjectState) -> Result<()> {
        let root = TilePos::new(state.position[0], state.position[1]);
        for position in state.root_tiles() {
            if self.root_source(position)? == Some(root) { self.set_root_source(position, None)?; }
        }
        for (relative, _material) in &state.material_spaces {
            let position = TilePos::new(state.position[0].saturating_add(relative[0]), state.position[1].saturating_add(relative[1]));
            self.set_object_material_space(position, EMPTY_MATERIAL_ID, None)?;
        }
        Ok(())
    }

    /// The Object's gameplay presence: its position and metaBoundBox in the
    /// scripts' entity table (entityQuery / objectQuery) and its lounge and
    /// status-effect environment. Also run for Objects restored from disk.
    pub(super) fn register_object_gameplay(&mut self, state: &ObjectState) -> Result<()> {
        let config = self.objects.as_ref().and_then(|service| service.merged_config_shared(state.id).ok()).unwrap_or_default();
        let bounds = crate::item::object::object_meta_bound_box(&config, &state.orientation.spaces);
        if let Some(handle) = self.object_handles.get(&state.id) { self.server_entities.set_static_bounds(handle.id, bounds); }
        self.gameplay_object_spatial.insert(state.id, (
            Vec2::new(state.position[0] as f32, state.position[1] as f32),
            bounds,
            state.object_name.clone(),
        ));
        self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);
        self.refresh_object_environment(state)
    }

    /// Compile the Object's lounge anchors and status effect area
    /// (LoungeableObject / StatusEffectEntity) from its merged config.
    fn refresh_object_environment(&mut self, state: &ObjectState) -> Result<()> {
        self.gameplay_object_environment.remove(&state.id);
        let Some(service) = self.objects.clone() else { return Ok(()); };
        if service.get(state.id).is_none() { return Ok(()); }
        let config = service.merged_config(state.id)?;
        let header = crate::item::ObjectInitialHeader::decode(&state.wire_first_net_state).ok();
        let right = header.as_ref().map_or(true, |h| h.direction == 1);
        let orientation_index = header.and_then(|h| h.orientation_index);
        let environment = match crate::entity::environment::compile_object_environment(
            &config, state.position, right, &state.orientation.spaces, orientation_index,
        ) {
            Ok(environment) => environment,
            Err(error) => {
                // A malformed (modded) Object must not stop World loading.
                tracing::warn!(object = %state.object_name, %error, "Object lounge/status-effect config rejected");
                return Ok(());
            }
        };
        if !environment.is_empty() {
            self.gameplay_object_environment.insert(state.id, Arc::new(environment));
        }
        Ok(())
    }

    pub(super) fn unregister_object_tile_spaces(&mut self, state: &ObjectState) -> Result<()> {
        let root = TilePos::new(state.position[0], state.position[1]);
        self.object_by_root.remove(&root);
        if self.gameplay_object_spatial.remove(&state.id).is_some() {
            self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);
        }
        self.gameplay_object_environment.remove(&state.id);
        for position in state.occupied_tiles() {
            if self.object_by_space.get(&position) == Some(&state.id) {
                self.object_by_space.remove(&position);
            }
        }
        for (position, _anchor) in state.anchor_tiles() {
            if let Some(ids) = self.object_by_support.get_mut(&position) {
                ids.remove(&state.id);
                if ids.is_empty() { self.object_by_support.remove(&position); }
            }
        }
        self.remove_tile_entity_tiles(state)
    }

    pub(super) fn consume_farmable_moisture(&mut self, candidate: &crate::item::ObjectAdvanceCandidate) -> Result<bool> {
        if !candidate.consume_soil_moisture { return Ok(true); }
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        for anchor in &candidate.anchors {
            let position = TilePos::new(
                candidate.position[0].saturating_add(anchor.position[0]),
                candidate.position[1].saturating_add(anchor.position[1]),
            );
            let tile = self.tile_and_liquid(position)?.0;
            let current_mod = match anchor.layer {
                TileLayer::Foreground => tile.foreground_mod,
                TileLayer::Background => tile.background_mod,
            };
            let Some(dry_mod) = service.dry_mod_for(current_mod) else { return Ok(false); };
            let failures = self.modify_tiles(ModifyTileList {
                modifications: vec![PositionedTileModification {
                    position,
                    modification: TileModification::PlaceMod {
                        layer: anchor.layer,
                        tile_mod: dry_mod,
                        hue_shift: None,
                    },
                }],
                allow_entity_overlap: true,
            })?;
            if !failures.is_empty() { return Ok(false); }
        }
        Ok(true)
    }

    pub(super) fn object_liquid_fill_level(&mut self, state: &ObjectState) -> Result<f32> {
        if state.orientation.spaces.is_empty() { return Ok(0.0); }
        let mut total = 0.0f32;
        for position in state.occupied_tiles() {
            total += self.liquid_at(position)?.map(|liquid| liquid.level).unwrap_or(0.0);
        }
        Ok(total / state.orientation.spaces.len() as f32)
    }

    pub(super) fn tick_objects(&mut self, dt: f32, world_step: u64) -> Result<()> {
        let Some(service) = self.objects.clone() else { return Ok(()); };
        let epoch_time = self.persistent_storage_mut()?.metadata.epoch_time;
        let mut deltas = BTreeMap::new();
        let mut sub = std::time::Instant::now();

        // Object::update owns the frame/image-key lifecycle.  ObjectService
        // keeps a hot set so static one-frame Objects leave this path after
        // publishing their initial frame and animated Objects alone remain.
        let loaded_objects = self.loaded_objects();
        for update in service.tick_animations(dt, &loaded_objects)? {
            deltas.insert(update.entity_id, update.delta);
        }

        // WorldServer does not call Object::anchorsValid() for every Object on
        // every tick. Support loss is handled by the indexed TileEntity break
        // checks when terrain changes. FarmableObject alone needs periodic
        // update work here for its immersion SlidingWindow.
        self.metrics.record_tick_subphase("objects.animations", sub.elapsed());
        sub = std::time::Instant::now();
        let mut broken = Vec::new();
        for state in service.due_farmable_immersion_states(dt, &loaded_objects)? {
            // Vanilla passes Object::liquidFillLevel as a lazy callback to
            // SlidingWindow::update. Do the expensive W2 tile queries only
            // when the GameTimer actually wraps. Lunatic Engine additionally
            // staggers these transient timers so a whole planet does not wake
            // on the same simulation step.
            let fill = self.object_liquid_fill_level(&state)?;
            if service.record_farmable_immersion(state.id, fill)? {
                broken.push(state.id);
            }
        }
        for object_id in broken {
            self.break_object(object_id, false)?;
        }

        self.metrics.record_tick_subphase("objects.immersion", sub.elapsed());
        sub = std::time::Instant::now();
        let mut moisture_blocked = BTreeSet::new();
        let mut transitions = 0usize;
        let mut farmable_persistence_dirty = false;
        loop {
            let candidates = service.due_farmables(epoch_time)?;
            if candidates.is_empty() { break; }
            let mut progressed = false;
            for candidate in candidates {
                if !self.object_handles.contains_key(&candidate.object_id)
                    || moisture_blocked.contains(&candidate.object_id)
                {
                    continue;
                }
                let moisture_available = self.consume_farmable_moisture(&candidate)?;
                let result = service.advance_farmable_batched(
                    candidate.object_id,
                    epoch_time,
                    moisture_available,
                )?;
                farmable_persistence_dirty |= result.changed;
                if let Some(update) = result.update {
                    deltas.insert(update.entity_id, update.delta);
                }
                if result.moisture_blocked {
                    moisture_blocked.insert(candidate.object_id);
                }
                if let Some(tree_transition) = result.tree_transition.as_ref() {
                    if let Some(update) = self.grow_farmable_tree(tree_transition, epoch_time, world_step)? {
                        deltas.insert(update.entity_id, update.delta);
                    }
                    progressed = true;
                    transitions = transitions.saturating_add(1);
                } else {
                    progressed |= result.changed;
                    transitions = transitions.saturating_add(usize::from(result.advanced_stage));
                }
                if transitions > 16_384 {
                    bail!("FarmableObject catch-up exceeded 16384 stage transitions in one World tick");
                }
            }
            if !progressed { break; }
        }
        if farmable_persistence_dirty {
            // Commit all stage initialization/catch-up transitions once. The
            // previous path atomically rewrote the complete Object registry for
            // every crop, which dominated first-join and offline catch-up time.
            service.persist()?;
        }
        self.metrics.record_tick_subphase("objects.farmables", sub.elapsed());
        sub = std::time::Instant::now();
        // Scripted/animated Objects publish their own complete model.
        let scripted_entities = &self.scripted_entities;
        let scripted_dirty = &mut self.scripted_dirty;
        deltas.retain(|entity_id, _| {
            if scripted_entities.contains_key(entity_id) {
                scripted_dirty.insert(*entity_id);
                false
            } else {
                true
            }
        });
        let result = self.publish_static_deltas(deltas);
        self.metrics.record_tick_subphase("objects.publish", sub.elapsed());
        result
    }

    pub(super) fn break_object(&mut self, object_id: u64, smash: bool) -> Result<()> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        let state = service.get(object_id).with_context(|| format!("unknown Object {object_id}"))?;
        for descriptor in service.destruction_drops(object_id, smash, self.world_threat_level)? {
            self.spawn_randomized_item_drop(&descriptor, Vec2::new(state.position[0] as f32 + 0.5, state.position[1] as f32 + 0.5))?;
        }
        self.remove_object_wire(object_id, smash)
    }

    pub(super) fn remove_object_wire(&mut self, object_id: u64, death: bool) -> Result<()> {
        let service = self.objects.clone().context("Rust World has no generic Object service")?;
        self.retire_scripted_object(object_id);
        self.damaged_objects.remove(&object_id);
        let state = service.get(object_id);
        let Some(handle) = self.object_handles.remove(&object_id) else {
            if let Some(state) = state.as_ref() { self.unregister_object_tile_spaces(state)?; }
            let _ = service.remove(object_id)?;
            return Ok(());
        };
        self.object_gone(object_id);
        if let Some(state) = state.as_ref() { self.unregister_object_tile_spaces(state)?; }
        if self.entities.entity_exists(handle.id.0) {
            let recipients = self.server_entities.clients_knowing(handle.id);
            let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                entity_id: handle.id.0,
                final_net_state: Vec::new(),
                death,
            })?;
            self.enqueue_entity_broadcast(broadcast);
        }
        self.server_entities.release_static_handle(handle);
        let _ = service.remove(object_id)?;
        self.refresh_all_entity_interests()?;
        Ok(())
    }

    /// Event-driven `EntityTileDamageStatus::recover` for Objects. This keeps
    /// healthy placed Objects out of the hot world tick while preserving the
    /// same recovery state transition as Vanilla for Objects that were hit.
    pub(super) fn tick_object_damage(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("Object tick delta must be finite and non-negative"); }
        if self.damaged_objects.is_empty() { return Ok(()); }
        let Some(service) = self.objects.clone() else {
            self.damaged_objects.clear();
            return Ok(());
        };
        let active = self.damaged_objects.iter().copied().collect::<Vec<_>>();
        for object_id in active {
            if service.get(object_id).is_none() || !service.recover_tile_damage(object_id, dt)? {
                self.damaged_objects.remove(&object_id);
            }
        }
        Ok(())
    }

    pub(super) fn set_object_material_space(&mut self, position: TilePos, material: u16, root: Option<TilePos>) -> Result<()> {
        let (geometry, topology) = {
            let storage = self.persistent_storage_mut()?;
            (storage.metadata.geometry, storage.metadata.topology)
        };
        let position = normalize_tile_position(geometry, topology, position)?;
        let sector_position = WorldGeometry::tile_to_sector(position);
        self.ensure_sector_loaded(sector_position)?;
        let local = WorldGeometry::tile_offset_in_sector(position);
        let index = CompactSector::local_index(TilePos::new(i32::from(local.x), i32::from(local.y)))?;
        let collision = self.root.as_ref()
            .and_then(|rust_root| rust_root.gameplay().material(material))
            .map(|definition| match definition.collision_kind {
                crate::root::gameplay::CollisionKind::Null => 0,
                crate::root::gameplay::CollisionKind::None => 1,
                crate::root::gameplay::CollisionKind::Platform => 2,
                crate::root::gameplay::CollisionKind::Dynamic => 3,
                crate::root::gameplay::CollisionKind::Slippery => 4,
                crate::root::gameplay::CollisionKind::Block => 5,
            });
        // Vanilla only assigns rootSource for a materialSpace when the
        // material is a real foreground material. Engine/meta collision
        // materials are deliberately excluded; explicit TileEntity roots are
        // applied afterward by the caller.
        let material_root = root.filter(|_| material != EMPTY_MATERIAL_ID && material < FIRST_META_MATERIAL_ID);
        let collision_changed = {
            let sector = self.persistent_storage_mut()?.cache.get_mut(sector_position)
                .ok_or_else(|| anyhow::anyhow!("Rust sector disappeared during Object material-space mutation"))?;
            let mut tile = *sector.tile(index)?;
            let previous_collision = tile.collision;
            tile.foreground_material = material;
            tile.foreground_mod = NO_MOD_ID;
            if let Some(collision) = collision { tile.collision = collision; }
            sector.set_tile(index, tile)?;
            sector.set_root(index, material_root.map(|root| TileRoot { x: root.x, y: root.y }))?;
            tile.collision != previous_collision
        };
        match material_root {
            Some(root) => { self.tile_entity_roots.insert(position, root); }
            None => { self.tile_entity_roots.remove(&position); }
        }
        // updateTileEntityTiles only wakes liquids when the material-space
        // collision kind actually changes. Preserve that edge so removing an
        // Object collision space immediately lets nearby liquid occupy it.
        if collision_changed { self.activate_liquid_location(position); }
        // WorldServer::updateTileEntityTiles -> queueTileUpdates(pos): clients
        // simulate their own Player against these tiles (doors, placed and
        // broken Objects).
        self.pending_tile_updates.insert(position);
        Ok(())
    }
}
