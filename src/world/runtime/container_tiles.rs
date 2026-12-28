//! ContainerObject as a TileEntity: occupied spaces, anchors, tile damage
//! and destruction (`Object::damageTiles`, `Object::checkBroken`,
//! `Object::destroy` + `ContainerObject::destroy`).
//!
//! Container contents and wire state live in the ContainerService. The
//! Object TileEntity authority (spaces, anchors, damage parameters, drop
//! configuration) is reconstructed from ObjectConfig when the container
//! entity is registered, as Vanilla rebuilds it from the config; tile damage
//! status is transient (Vanilla does not store it either).

use super::*;
use super::scripted_objects::CONTAINER_SCRIPT_KEY;
use crate::item::ObjectState;

impl RustWorldRuntime {
    /// Compile the Object TileEntity authority of a live container.
    pub(super) fn compile_container_tile_entity(&self, container_id: u64) -> Result<(ObjectState, Value)> {
        let service = self.containers.clone().context("Rust World has no Container service")?;
        let source = service.script_source(container_id)?;
        let root = self.root.as_ref().context("container TileEntity requires RustRoot")?;
        let resolved = root.object_database().resolve_config(source.object_name.as_ref(), source.parameters.clone())
            .with_context(|| format!("resolve ObjectConfig '{}'", source.object_name))?;
        let orientation_index = crate::item::ObjectInitialHeader::decode(&source.wire_first_net_state)
            .ok().and_then(|header| header.orientation_index).unwrap_or(0);
        let mut state = crate::item::object::compile_container_tile_state(
            &resolved, root.gameplay().as_ref(), root.assets().as_ref(), source.position,
            source.unique_id.clone(), orientation_index,
        )?;
        state.id = container_id;
        Ok((state, crate::item::object::merged_object_config(&resolved, Some(orientation_index))))
    }

    /// Index every space and anchor of a container (Vanilla registers all
    /// TileEntity spaces, not just the root tile).
    pub(super) fn register_container_tile_entity(&mut self, container_id: u64, root: [i32; 2]) -> Result<()> {
        match self.compile_container_tile_entity(container_id) {
            Ok((state, config)) => {
                for position in state.occupied_tiles() { self.container_by_space.insert(position, container_id); }
                for (position, _anchor) in state.anchor_tiles() {
                    self.container_by_support.entry(position).or_default().insert(container_id);
                }
                self.container_by_space.insert(TilePos::new(root[0], root[1]), container_id);
                self.container_roots.insert(container_id, TilePos::new(root[0], root[1]));
                // A ContainerObject is an Object: same material spaces/roots.
                self.install_tile_entity_tiles(&state)?;
                let bounds = crate::item::object::object_meta_bound_box(&config, &state.orientation.spaces);
                if let Some(handle) = self.container_handles.get(&container_id) { self.server_entities.set_static_bounds(handle.id, bounds); }
                self.container_bounds.insert(container_id, bounds);
                self.container_tile_entities.insert(container_id, state);
            }
            Err(error) => {
                tracing::warn!(container_id, error = %format!("{error:#}"),
                    "container TileEntity could not be compiled; only its root tile is indexed and it cannot be broken");
                self.container_by_space.insert(TilePos::new(root[0], root[1]), container_id);
                self.container_roots.insert(container_id, TilePos::new(root[0], root[1]));
            }
        }
        Ok(())
    }

    fn unregister_container_tile_entity(&mut self, container_id: u64) -> Result<()> {
        self.container_by_space.retain(|_, id| *id != container_id);
        self.container_by_support.retain(|_, ids| { ids.remove(&container_id); !ids.is_empty() });
        if let Some(state) = self.container_tile_entities.remove(&container_id) {
            self.remove_tile_entity_tiles(&state)?;
        }
        self.container_roots.remove(&container_id);
        self.container_bounds.remove(&container_id);
        self.damaged_containers.remove(&container_id);
        Ok(())
    }

    /// `Object::damageTiles` for containers. Returns the containers broken.
    pub(super) fn damage_container_tile_entities(&mut self, hits: BTreeMap<u64, crate::world::tile_protocol::TileDamage>) -> Result<()> {
        let mut broken = Vec::new();
        for (container_id, damage) in hits {
            let Some(state) = self.container_tile_entities.get_mut(&container_id) else { continue; };
            let result = state.damage_tiles(damage)?;
            tracing::trace!(entity_type = "ContainerObject", container_id, damage_type = ?damage.damage_type,
                damage_amount = damage.amount, damage_after = state.tile_damage_state.damage_percentage,
                broken = result.broken, "DamageTileGroup: TileEntity damage result");
            if result.broken { broken.push(container_id); }
            else if result.changed { self.damaged_containers.insert(container_id); }
        }
        for container_id in broken { self.break_container(container_id, false)?; }
        Ok(())
    }

    /// `Object::checkBroken` for containers whose anchor tiles changed.
    pub(super) fn check_container_breaks(&mut self, changed: &BTreeSet<TilePos>) -> Result<()> {
        let ids = changed.iter()
            .filter_map(|position| self.container_by_support.get(position))
            .flat_map(|ids| ids.iter().copied())
            .collect::<BTreeSet<_>>();
        for container_id in ids {
            let Some(state) = self.container_tile_entities.get(&container_id).cloned() else { continue; };
            if !state.unbreakable && !self.object_anchors_valid(&state)? {
                self.break_container(container_id, false)?;
            }
        }
        Ok(())
    }

    /// `EntityTileDamageStatus::recover` for damaged containers.
    pub(super) fn tick_container_damage(&mut self, dt: f32) -> Result<()> {
        if self.damaged_containers.is_empty() { return Ok(()); }
        for container_id in self.damaged_containers.iter().copied().collect::<Vec<_>>() {
            let remains = match self.container_tile_entities.get_mut(&container_id) {
                Some(state) => state.recover_tile_damage(dt)?,
                None => false,
            };
            if !remains { self.damaged_containers.remove(&container_id); }
        }
        Ok(())
    }

    /// `Object::destroy` then `ContainerObject::destroy`: the script runs
    /// `die`/`uninit` (on the next scripted-object pass, as for Objects),
    /// the Object's break/smash drops spawn, then every stored item drops.
    pub(crate) fn break_container(&mut self, container_id: u64, smash: bool) -> Result<()> {
        self.destroy_container(container_id, smash, true)
    }

    /// `WorldServer::removeEntity(id, andDie)`: without `andDie` no
    /// `destroy` runs, so neither the Object nor its contents drop.
    pub(crate) fn destroy_container(&mut self, container_id: u64, smash: bool, and_die: bool) -> Result<()> {
        let service = self.containers.clone().context("Rust World has no Container service")?;
        let Some(handle) = self.container_handles.get(&container_id).copied() else { return Ok(()); };
        let position = self.container_tile_entities.get(&container_id).map(|state| state.position)
            .or_else(|| service.script_source(container_id).ok().map(|source| source.position))
            .context("broken container has no position")?;
        let drop_position = Vec2::new(position[0] as f32 + 0.5, position[1] as f32 + 0.5);
        let mut drops = Vec::new();
        if let Some(state) = self.container_tile_entities.get(&container_id).filter(|_| and_die) {
            let root = self.root.clone().context("container destruction requires RustRoot")?;
            let seed = container_id.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(handle.id.0 as u32);
            // Object::destroy: object item keeps parameters (incl. pet
            // tether owner removal) only when retainObjectParametersInItem.
            match state.destruction_drops(root.treasure().as_ref(), smash, self.world_threat_level, seed) {
                Ok(object_drops) => drops.extend(object_drops),
                Err(error) => tracing::warn!(container_id, %error, "Invalid dropID in entity death"),
            }
        }
        self.retire_scripted_object(CONTAINER_SCRIPT_KEY | container_id);
        self.unregister_container_tile_entity(container_id)?;
        self.container_handles.remove(&container_id);
        self.object_gone(CONTAINER_SCRIPT_KEY | container_id);
        if self.entities.entity_exists(handle.id.0) {
            let recipients = self.server_entities.clients_knowing(handle.id);
            let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                entity_id: handle.id.0,
                final_net_state: Vec::new(),
                death: smash && and_die,
            })?;
            self.enqueue_entity_broadcast(broadcast);
        }
        self.server_entities.release_static_handle(handle);
        // ContainerObject::destroy: every item in the bag drops.
        let contents = service.remove(container_id)?;
        if and_die { drops.extend(contents); }
        for descriptor in &drops {
            self.spawn_randomized_item_drop(descriptor, drop_position)?;
        }
        self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);
        self.refresh_all_entity_interests()?;
        tracing::debug!(container_id, entity_id = handle.id.0, drops = drops.len(), smash, "ContainerObject destroyed");
        Ok(())
    }
}
