//! ItemDrop registration, spawning, pickup and tick.

use super::*;

impl RustWorldRuntime {
    pub(super) fn register_item_drop_state(&mut self, state: &ItemDropState) -> Result<i32> {
        self.register_item_drop_state_inner(state,true)
    }

    pub(super) fn register_item_drop_state_inner(&mut self,state:&ItemDropState,refresh:bool)->Result<i32> {
        let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
        let handle = self.server_entities.allocate_static_handle(Vec2::new(
            state.position[0],
            state.position[1],
        ))?;
        let wire = match service.build_wire_entity(state.id, handle.id) {
            Ok(wire) => wire,
            Err(error) => {
                self.server_entities.release_static_handle(handle);
                return Err(error);
            }
        };
        if let Err(error) = self.entities.register_server_entity_with_snapshot(
            wire.create,
            Some(wire.current_delta),
        ) {
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        self.item_drop_handles.insert(state.id, handle);
        Arc::make_mut(&mut self.item_drop_by_entity).insert(handle.id.0, state.id);
        if refresh {self.refresh_all_entity_interests()?;}
        Ok(handle.id.0)
    }

    pub fn spawn_client_item_drop(&mut self, connection_id: u64, drop: crate::item::drop::ClientItemDrop) -> Result<ItemDropState> {
        let interest = self.server_entities.client_interest(connection_id).context("client ItemDrop has no world interest")?;
        let geometry = self.geometry();
        let dx = geometry.diff_f32(drop.position[0], interest.center.x);
        let dy = drop.position[1] - interest.center.y;
        if dx.abs() > interest.radius || dy.abs() > interest.radius
            || drop.position[1] < 0.0 || drop.position[1] >= geometry.height() as f32
            || drop.velocity.iter().any(|v| v.abs() > 256.0) {
            bail!("client ItemDrop is outside its world interest or velocity limit");
        }
        self.spawn_item_drop(&drop.item, Vec2::new(geometry.xwrap_f32(drop.position[0]), drop.position[1]),
            Vec2::new(drop.velocity[0], drop.velocity[1]), false, drop.intangible_time)
    }

    pub fn spawn_item_drop(
        &mut self,
        descriptor: &crate::root::ItemDescriptor,
        position: Vec2<f32>,
        velocity: Vec2<f32>,
        eternal: bool,
        intangible_time: f32,
    ) -> Result<ItemDropState> {
        let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
        let state = service.spawn(
            descriptor,
            [position.x, position.y],
            [velocity.x, velocity.y],
            eternal,
            intangible_time,
        )?;
        if let Err(error) = self.register_item_drop_state(&state) {
            let _ = service.remove(state.id);
            let _ = service.flush();
            return Err(error);
        }
        service.flush()?;
        Ok(state)
    }

    pub fn remove_item_drop(&mut self, drop_id: u64) -> Result<Option<crate::root::ItemDescriptor>> {
        let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
        let descriptor = service.get(drop_id).map(|state| state.item);
        if descriptor.is_none() { return Ok(None); }
        self.destroy_item_drop_wire(drop_id, false)?;
        let removed = service.remove(drop_id)?;
        service.flush()?;
        Ok(removed)
    }

    pub fn pickup_item_drop_by_id(
        &mut self,
        connection_id: u64,
        drop_id: u64,
        player_uuid: &str,
        player_entity_id: i32,
    ) -> Result<crate::root::ItemDescriptor> {
        let entity_id = self.item_drop_handles.get(&drop_id)
            .map(|handle| handle.id.0)
            .with_context(|| format!("unknown live ItemDrop {drop_id}"))?;
        self.pickup_item_drop(connection_id, entity_id, player_uuid, player_entity_id)?
            .with_context(|| format!("ItemDrop {drop_id} is not takeable"))
    }

    pub(super) fn spawn_randomized_item_drop(
        &mut self,
        descriptor: &crate::root::ItemDescriptor,
        position: Vec2<f32>,
    ) -> Result<Option<i32>> {
        self.spawn_randomized_item_drop_inner(descriptor,position,true)
    }

    pub(super) fn spawn_randomized_item_drop_inner(&mut self,descriptor:&crate::root::ItemDescriptor,position:Vec2<f32>,refresh:bool)->Result<Option<i32>> {
        if descriptor.is_empty() { return Ok(None); }
        let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
        let state = service.spawn_randomized(descriptor, [position.x, position.y], false)?;
        match self.register_item_drop_state_inner(&state,refresh) {
            Ok(entity_id) => Ok(Some(entity_id)),
            Err(error) => {
                let _ = service.remove(state.id);
                Err(error)
            }
        }
    }

    pub(super) fn destroy_item_drop_wire(&mut self, drop_id: u64, death: bool) -> Result<()> {
        let Some(handle) = self.item_drop_handles.remove(&drop_id) else { return Ok(()); };
        Arc::make_mut(&mut self.item_drop_by_entity).remove(&handle.id.0);
        if self.entities.entity_exists(handle.id.0) {
            let recipients = self.server_entities.clients_knowing(handle.id);
            let broadcast = self.entities.destroy_server_entity_for(
                recipients,
                EntityDestroy {
                    entity_id: handle.id.0,
                    final_net_state: Vec::new(),
                    death,
                },
            )?;
            self.enqueue_entity_broadcast(broadcast);
        }
        self.server_entities.release_static_handle(handle);
        Ok(())
    }

    pub(super) fn tick_item_drops(&mut self, dt: f32) -> Result<()> {
        let Some(service) = self.item_drops.clone() else { return Ok(()); };
        let world_gravity = self.world_gravity;
        let owner_positions = self.server_entities.player_positions();
        let report = {
            let storage = self.storage.as_mut().context("Rust World has no persistent W2 storage")?;
            let epoch_time = Some(storage.metadata.epoch_time);
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut world = crate::entity::runtime::GridPhysics(&mut grid);
            service.tick(
                dt,
                epoch_time,
                &mut world,
                |entity_id| owner_positions.get(&entity_id).map(|position| [position.x, position.y]),
            )?
        };
        let mut deltas = BTreeMap::new();
        for state in report.changed {
            let Some(handle) = self.item_drop_handles.get(&state.id).copied() else { continue; };
            self.server_entities.update_static_handle(
                handle,
                Vec2::new(state.position[0], state.position[1]),
            )?;
            deltas.insert(handle.id.0, crate::item::drop::item_drop_delta(&state)?);
        }
        if !deltas.is_empty() {
            let broadcast = self.entities.apply_server_updates(deltas)?;
            self.enqueue_entity_broadcast(broadcast);
            self.refresh_all_entity_interests()?;
        }
        for drop_id in report.destroyed {
            self.destroy_item_drop_wire(drop_id, false)?;
        }
        Ok(())
    }

    pub fn pickup_item_drop(
        &mut self,
        connection_id: u64,
        entity_id: i32,
        player_uuid: &str,
        player_entity_id: i32,
    ) -> Result<Option<crate::root::ItemDescriptor>> {
        let Some(drop_id) = self.item_drop_by_entity.get(&entity_id).copied() else {
            return Ok(None);
        };
        let service = self.item_drops.clone().context("Rust World has no ItemDrop service")?;
        let Some(current) = service.get(drop_id) else { return Ok(None); };
        if current.mode != crate::item::drop::ItemDropMode::Available
            || current.owning_entity.is_some()
        {
            return Ok(None);
        }
        let _ = connection_id;
        let (descriptor, state) = service.pickup(drop_id, player_uuid, player_entity_id)?;
        let handle = self.item_drop_handles.get(&drop_id).copied()
            .with_context(|| format!("ItemDrop {drop_id} has no server entity handle"))?;
        self.server_entities.update_static_handle(
            handle,
            Vec2::new(state.position[0], state.position[1]),
        )?;
        let broadcast = self.entities.apply_server_updates(BTreeMap::from([
            (handle.id.0, crate::item::drop::item_drop_delta(&state)?),
        ]))?;
        self.enqueue_entity_broadcast(broadcast);
        self.refresh_all_entity_interests()?;
        service.flush()?;
        Ok(Some(descriptor))
    }
}
