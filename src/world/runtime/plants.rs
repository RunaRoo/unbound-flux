//! Plants and farmable trees.

use super::*;

impl RustWorldRuntime {
    /// Vanilla Plants recover their EntityTileDamageStatus every world tick.
    /// Support checks are event-driven from tile mutations via rootSource; do
    /// not poll every Plant every 250ms (the old O(all plants) path caused the
    /// observed ~45ms p95 spikes).
    pub(super) fn tick_plants(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("Plant tick delta must be finite and non-negative"); }
        if self.damaged_plants.is_empty() { return Ok(()); }
        let active = self.damaged_plants.iter().copied().collect::<Vec<_>>();
        let mut recovered = Vec::new();
        let mut changed = Vec::new();
        for entity_id in active {
            let Some(state) = self.plants.get_mut(&entity_id) else {
                recovered.push(entity_id);
                continue;
            };
            let dead = state.damage_percentage >= 1.0 && state.damage_type != TileDamageType::Protected;
            if state.damage_percentage <= 0.0 || dead {
                recovered.push(entity_id);
                continue;
            }
            let health = state.authority.damage_total_health;
            state.damage_percentage -= state.authority.damage_recovery_per_second * dt / health;
            state.damage_effect_time -= dt;
            if state.damage_percentage <= 0.0 {
                state.damage_percentage = 0.0;
                state.damage_effect_time = 0.0;
                state.damage_type = TileDamageType::Protected;
                recovered.push(entity_id);
            }
            changed.push(entity_id);
        }
        for entity_id in recovered { self.damaged_plants.remove(&entity_id); }
        // The client is a slave of m_tileDamageStatus: it shakes the Plant
        // from the replicated values and never recovers on its own.
        self.publish_plant_states(&changed, false, false)
    }

    /// `m_tileDamageStatus` of a Plant in wire form.
    fn plant_damage_wire(state: &RuntimePlantState) -> crate::entity::PlantDamageWire {
        let maximum = state.authority.damage_maximum_effect_time;
        crate::entity::PlantDamageWire {
            percentage: state.damage_percentage,
            effect_time_factor: if maximum > 0.0 { (state.damage_effect_time / maximum).clamp(0.0, 1.0) } else { 0.0 },
            harvested: state.harvested,
            damage_type: state.damage_type as u8,
            x: state.damage_x,
            y: state.damage_y,
            events: state.damage_events,
        }
    }

    /// Replicate Plants: the join snapshot always, the delta to clients that
    /// already know the Plant. `pieces`: the Plant broke; `hit`: it was struck.
    pub(super) fn publish_plant_states(&mut self, entity_ids: &[i32], pieces: bool, hit: bool) -> Result<()> {
        let mut deltas = BTreeMap::new();
        for entity_id in entity_ids {
            let Some(state) = self.plants.get(entity_id) else { continue };
            if !self.entities.entity_exists(*entity_id) { continue; }
            let wire = Self::plant_damage_wire(state);
            let delta = crate::entity::plant_damage_delta(&wire, pieces.then_some(&state.authority.pieces[..]), hit);
            let full = crate::entity::plant_full_state(&wire, &state.authority.pieces);
            self.entities.set_server_replication(*entity_id, full, None)?;
            deltas.insert(*entity_id, delta);
        }
        if deltas.is_empty() { return Ok(()); }
        let broadcast = self.entities.apply_server_updates(deltas)?;
        self.enqueue_entity_broadcast(broadcast);
        Ok(())
    }

    /// `Plants.json:cut` key of a Plant.
    fn plant_cut_key(state: &RuntimePlantState) -> Arc<str> {
        state.key.clone().unwrap_or_else(|| Arc::from(format!("live:{}:{}", state.tile_position.x, state.tile_position.y)))
    }

    /// Vanilla `Plant::breakAtPosition`: the segments from `position` upwards
    /// leave the Plant as PlantDrops; what is below stays rooted.
    pub(super) fn break_plant(&mut self, entity_id: i32, position: TilePos, source_position: Vec2<f32>) -> Result<()> {
        let Some(state) = self.plants.get(&entity_id).cloned() else { return Ok(()) };
        let geometry = self.geometry();
        let tile = state.tile_position;
        let internal = TilePos::new(geometry.diff_f32(position.x as f32, tile.x as f32).round() as i32, position.y - tile.y);
        // No structural piece: Vanilla returns and the Plant stays.
        let Some(broken) = crate::entity::break_pieces(&state.authority.pieces, state.authority.ceiling, internal) else { return Ok(()) };
        let world_break = Vec2::new(tile.x as f32 + broken.break_point.x, tile.y as f32 + broken.break_point.y);
        let random = random::process_f64() as f32 * 0.6 - 0.3;
        let fall = crate::entity::physics::poly::normalized([
            geometry.diff_f32(world_break.x, source_position.x), world_break.y - source_position.y]);
        let cut_segment = broken.segments.iter().flatten().map(|piece| piece.segment_index).min();
        for (index, segment) in broken.segments.into_iter().enumerate() {
            if let Err(error) = self.spawn_plant_drop(segment, world_break, fall, &state, index == 0, random) {
                tracing::warn!(entity_id, error = %format!("{error:#}"), "PlantDrop could not be created; the segment is lost");
            }
        }
        if broken.remaining.is_empty() { return self.destroy_plant(entity_id); }

        self.unregister_plant_roots(&state)?;
        let (spaces, roots) = crate::entity::pieces_spaces_and_roots(&broken.remaining, state.authority.ceiling);
        let key = Self::plant_cut_key(&state);
        let Some(live) = self.plants.get_mut(&entity_id) else { return Ok(()) };
        live.authority.pieces = broken.remaining.into();
        live.authority.spaces = spaces.into();
        live.authority.roots = roots.into();
        let authority = live.authority.clone();
        self.register_plant_roots(entity_id, tile, authority.roots, authority.spaces, authority.ephemeral)?;
        if let Some(segment) = cut_segment {
            let entry = self.cut_plants.entry(key).or_insert(segment);
            *entry = (*entry).min(segment);
        }
        self.publish_plant_states(&[entity_id], true, true)?;
        self.persist_destroyed_plants()?;
        self.refresh_all_entity_interests()
    }

    pub(super) fn register_plant_roots(
        &mut self,
        entity_id: i32,
        tile_position: TilePos,
        roots: Arc<[TilePos]>,
        spaces: Arc<[TilePos]>,
        ephemeral: bool,
    ) -> Result<()> {
        self.plant_by_root.insert(tile_position, entity_id);
        // Plant::calcBoundBox: its spaces grown by one block, like an Object.
        let cells = spaces.iter().map(|space| [space.x, space.y]).collect::<Vec<_>>();
        self.server_entities.set_static_bounds(crate::game::EntityId(entity_id),
            crate::item::object::object_meta_bound_box(&serde_json::Value::Null, &cells));
        // Plant spaces feed the scripts' entity table (position, bounds).
        self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);
        if ephemeral { self.plant_ephemeral.insert(entity_id); } else { self.plant_ephemeral.remove(&entity_id); }
        for relative in spaces.iter().copied() {
            let position = TilePos::new(
                tile_position.x.saturating_add(relative.x),
                tile_position.y.saturating_add(relative.y),
            );
            self.plant_by_space.entry(position).or_default().insert(entity_id);
        }
        for relative in roots.iter().copied() {
            let position = TilePos::new(
                tile_position.x.saturating_add(relative.x),
                tile_position.y.saturating_add(relative.y),
            );
            self.plant_by_support.entry(position).or_default().insert(entity_id);
            // Exact Vanilla rule: `newRoots = removing || entity->ephemeral()
            // ? [] : entity->roots()`. Ephemeral grass/bush support tiles must
            // remain ordinary damageable foreground terrain.
            if !ephemeral { self.set_root_source(position, Some(tile_position))?; }
        }
        Ok(())
    }

    pub(super) fn unregister_plant_roots(&mut self, state: &RuntimePlantState) -> Result<()> {
        let entity_id = state.handle.id.0;
        self.plant_by_root.remove(&state.tile_position);
        self.plant_ephemeral.remove(&entity_id);
        for relative in state.authority.spaces.iter().copied() {
            let position = TilePos::new(
                state.tile_position.x.saturating_add(relative.x),
                state.tile_position.y.saturating_add(relative.y),
            );
            if let Some(ids) = self.plant_by_space.get_mut(&position) {
                ids.remove(&entity_id);
                if ids.is_empty() { self.plant_by_space.remove(&position); }
            }
        }
        for relative in state.authority.roots.iter().copied() {
            let position = TilePos::new(
                state.tile_position.x.saturating_add(relative.x),
                state.tile_position.y.saturating_add(relative.y),
            );
            if let Some(ids) = self.plant_by_support.get_mut(&position) {
                ids.remove(&entity_id);
                if ids.is_empty() { self.plant_by_support.remove(&position); }
            }
            if !state.authority.ephemeral && self.root_source(position)? == Some(state.tile_position) {
                self.set_root_source(position, None)?;
            }
        }
        Ok(())
    }

    /// Literal FarmableObject::enterStage(tree) transition.  Vanilla validates
    /// the Plant immediately, schedules `world()->addEntity(plant)` two ticks
    /// later, marks the Farmable final, and breaks the Object.  Crucially no
    /// EntityId is visible to spatial interest before EntityArena registration.
    pub(super) fn grow_farmable_tree(
        &mut self,
        transition: &FarmableTreeTransition,
        epoch_time: f64,
        world_step: u64,
    ) -> Result<Option<ObjectWireUpdate>> {
        let root = self.root.clone().context("Farmable tree conversion requires RustRoot")?;
        let tile_position = TilePos::new(transition.position[0], transition.position[1]);
        let seed = random::process_u64();
        let wire = root.entities().plants().build_farmable_tree_wire_entity(
            root.assets(),
            transition.stem_name.as_ref(),
            transition.stem_hue_shift,
            transition.foliage_name.as_ref(),
            transition.foliage_hue_shift,
            seed,
            tile_position,
            EntityId::NULL,
        )?;

        // FarmableObject: anySpacesOccupied(plant->spaces()) or
        // !allSpacesOccupied(plant->roots()) resets to stage zero. Ignore the
        // Farmable itself because it is the TileEntity being replaced.
        let mut plant_valid = true;
        for relative in wire.authority.spaces.iter().copied() {
            let position = TilePos::new(tile_position.x.saturating_add(relative.x), tile_position.y.saturating_add(relative.y));
            let tile = self.tile_and_liquid(position)?.0;
            if tile.foreground_material != EMPTY_MATERIAL_ID
                || self.entity_occupies_tile_except(position, Some(transition.object_id))?
            {
                plant_valid = false;
                break;
            }
        }
        if plant_valid {
            for relative in wire.authority.roots.iter().copied() {
                let position = TilePos::new(tile_position.x.saturating_add(relative.x), tile_position.y.saturating_add(relative.y));
                if !is_connectable_material(self.tile_and_liquid(position)?.0.foreground_material) {
                    plant_valid = false;
                    break;
                }
            }
        }
        if !plant_valid {
            let service = self.objects.clone().context("Rust World has no generic Object service")?;
            return service.reset_farmable_after_failed_tree(transition.object_id, epoch_time);
        }

        // Capture the validated Plant recipe/seed just as Vanilla captures the
        // `PlantPtr` in the two-tick timer.  The sapling disappears now; the
        // Plant is registered only when the timer expires.
        // `breakObject(true)` marks the Farmable for smash destruction before
        // the delayed Plant insertion. Route through the ordinary Object
        // destruction path so configured smash drops/effects semantics are not
        // silently skipped during the crop -> tree transition.  Commit the
        // actor-local timer only after the fallible Rust destruction transaction
        // succeeds, so Flux cannot leave a live sapling plus a pending tree.
        self.break_object(transition.object_id, true)?;
        self.pending_farmable_trees.push(PendingFarmableTree {
            transition: transition.clone(),
            seed,
            due_world_step: world_step.saturating_add(2),
        });
        Ok(None)
    }

    pub(super) fn process_pending_farmable_trees(&mut self, world_step: u64) -> Result<()> {
        if self.pending_farmable_trees.is_empty() { return Ok(()); }
        let mut due = Vec::new();
        self.pending_farmable_trees.retain(|pending| {
            if pending.due_world_step <= world_step {
                due.push(pending.clone());
                false
            } else {
                true
            }
        });
        if due.is_empty() { return Ok(()); }

        let root = self.root.clone().context("Farmable tree conversion requires RustRoot")?;
        for pending in due {
            let transition = &pending.transition;
            let tile_position = TilePos::new(transition.position[0], transition.position[1]);
            let record = LivePlantRecord::FarmableTree {
                position: transition.position,
                stem_name: transition.stem_name.to_string(),
                stem_hue_shift: transition.stem_hue_shift,
                foliage_name: transition.foliage_name.to_string(),
                foliage_hue_shift: transition.foliage_hue_shift,
                seed: pending.seed,
            };
            let wire = self.build_live_plant_wire(&root, &record)?.context("FarmableObject tree recipe is not a Plant")?;
            self.spawn_live_plant(wire, tile_position, Some(record)).context("Plant grown from FarmableObject")?;
        }
        self.persist_destroyed_plants()?;
        self.refresh_all_entity_interests()?;
        Ok(())
    }

    /// Remove a Plant (Vanilla `m_broken`). A Plant drops nothing itself:
    /// items come from the PlantDrops of `break_plant`.
    pub(super) fn destroy_plant(&mut self, entity_id: i32) -> Result<()> {
        self.damaged_plants.remove(&entity_id);
        let Some(state) = self.plants.get(&entity_id).cloned() else { return Ok(()); };
        self.cut_plants.remove(&Self::plant_cut_key(&state));
        self.unregister_plant_roots(&state)?;
        self.plants.remove(&entity_id);
        self.plant_gone(entity_id);
        if self.entities.entity_exists(entity_id) {
            let recipients = self.server_entities.clients_knowing(state.handle.id);
            let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                entity_id,
                final_net_state: Vec::new(),
                death: true,
            })?;
            self.enqueue_entity_broadcast(broadcast);
        }
        self.server_entities.release_static_handle(state.handle);
        let was_live = self.live_plants.remove(&entity_id).is_some();
        if let Some(key) = state.key { self.destroyed_plants.insert(key); }
        else if !was_live { self.refresh_all_entity_interests()?; return Ok(()); }
        self.persist_destroyed_plants()?;
        self.refresh_all_entity_interests()?;
        Ok(())
    }

    pub(super) fn persist_destroyed_plants(&self) -> Result<()> {
        let Some(path) = self.plant_store_path.as_deref() else { return Ok(()); };
        let live = self.live_plants.values().collect::<Vec<_>>();
        crate::world::writeback::save_json(self.storage.as_ref().and_then(|state| state.repository.writeback()).map(Arc::as_ref), path,
            super::plant_store_text(&self.destroyed_plants, &live, &self.cut_plants)?)
    }

    /// Rebuild the wire entity of a Plant created on the live World.
    /// `None`: the recipe no longer selects a Plant (assets changed).
    pub(super) fn build_live_plant_wire(&mut self, root: &Arc<RustRoot>, record: &LivePlantRecord) -> Result<Option<crate::entity::PlantWireEntity>> {
        match record {
            LivePlantRecord::FarmableTree { position, stem_name, stem_hue_shift, foliage_name, foliage_hue_shift, seed } =>
                root.entities().plants().build_farmable_tree_wire_entity(root.assets(), stem_name, *stem_hue_shift, foliage_name,
                    *foliage_hue_shift, *seed, TilePos::new(position[0], position[1]), EntityId::NULL).map(Some),
            LivePlantRecord::Stored { store, .. } => crate::entity::build_stored_plant_wire_entity(root.assets(), store, EntityId::NULL).map(Some),
            LivePlantRecord::Generated { position, distribution_index, selection_position, force_first_tree, seed } => {
                let storage = self.persistent_storage_mut()?;
                let manifest = storage.repository.load_generation_manifest(&storage.metadata.world_key)?
                    .context("generated Plant requires the World generation manifest")?;
                let Some(recipe) = manifest.plant_distributions.get(*distribution_index as usize) else { return Ok(None) };
                let Some(distribution) = root.entities().plants().compile_distribution(root.assets(), &recipe.config, recipe.seed, recipe.hue_shift)? else { return Ok(None) };
                let item = if *force_first_tree { distribution.first_tree_primary() }
                    else { distribution.item_to_place(selection_position[0], selection_position[1]).map(|placement| placement.item) };
                let Some(item) = item else { return Ok(None) };
                crate::entity::build_plant_wire_entity(root.assets(), &item, *seed, TilePos::new(position[0], position[1]), EntityId::NULL).map(Some)
            }
        }
    }

    /// Add a Plant to the live World (Vanilla: WorldServer::addEntity of a
    /// Plant). With a record it survives a World reload; the caller persists.
    pub(super) fn spawn_live_plant(&mut self, mut wire: crate::entity::PlantWireEntity, tile_position: TilePos, record: Option<LivePlantRecord>) -> Result<i32> {
        let authority = wire.authority.clone();
        // Reservation allocates identity but deliberately does not publish
        // to spatial interest. EntityArena becomes authoritative first.
        let handle = self.server_entities.reserve_static_handle(Vec2::new(tile_position.x as f32, tile_position.y as f32))?;
        wire.create.entity_id = handle.id.0;
        if let Err(error) = self.entities.register_server_entity_with_snapshot(wire.create, None) {
            self.server_entities.release_static_handle(handle);
            return Err(error).context("register Plant");
        }
        let state = RuntimePlantState {
            key: None, handle, tile_position, authority: authority.clone(),
            damage_percentage: 0.0, damage_effect_time: 0.0,
            damage_type: TileDamageType::Protected, harvested: false,
            damage_x: 0.0, damage_y: 0.0, damage_events: 0,
        };
        let published = self.server_entities.activate_static_handle(handle).context("publish Plant into spatial interest")
            .and_then(|()| self.register_plant_roots(handle.id.0, tile_position, authority.roots.clone(), authority.spaces.clone(), authority.ephemeral)
                .context("register Plant roots"));
        if let Err(error) = published {
            let _ = self.unregister_plant_roots(&state);
            let _ = self.entities.destroy_server_entity_for(Vec::new(), EntityDestroy {
                entity_id: handle.id.0, final_net_state: Vec::new(), death: false,
            });
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        self.plants.insert(handle.id.0, state);
        self.plant_placed(handle.id.0);
        if let Some(record) = record { self.live_plants.insert(handle.id.0, record); }
        Ok(handle.id.0)
    }

    /// Recreate the Plants of `Plants.json:live` when the World loads.
    pub(super) fn restore_live_plants(&mut self, records: Vec<LivePlantRecord>) -> Result<()> {
        let Some(root) = self.root.clone() else { return Ok(()) };
        for record in records {
            let position = match &record {
                LivePlantRecord::FarmableTree { position, .. } | LivePlantRecord::Generated { position, .. } | LivePlantRecord::Stored { position, .. } => TilePos::new(position[0], position[1]),
            };
            match self.build_live_plant_wire(&root, &record) {
                Ok(Some(mut wire)) => {
                    let key: Arc<str> = Arc::from(format!("live:{}:{}", position.x, position.y));
                    if let Some(segment) = self.cut_plants.get(&key) { wire.cut_at_segment(*segment); }
                    self.spawn_live_plant(wire, position, Some(record))?;
                }
                Ok(None) => tracing::warn!(x = position.x, y = position.y, "persisted Plant no longer resolves to a Plant; dropped"),
                Err(error) => tracing::warn!(x = position.x, y = position.y, error = %format!("{error:#}"), "persisted Plant could not be rebuilt; dropped"),
            }
        }
        Ok(())
    }
}
