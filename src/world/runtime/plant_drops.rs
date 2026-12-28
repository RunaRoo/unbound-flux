//! Falling tree parts (Vanilla `PlantDrop`).
//!
//! `Plant::breakAtPosition` turns every removed segment into one PlantDrop.
//! It leans over, falls with a fifth of the gravity, and turns into ItemDrops
//! when it lands. PlantDrops are not stored on disk.

use super::*;
use crate::entity::{
    physics::{MovementController, MovementParameters, PhysicsScratch, PhysicsWorld, PolyF, RectF},
    plant_drop_bounds, plant_drop_store, PlantPiece, PlantPieceKind,
};
use crate::network::protocol::data_stream::DataWriter;

const POSITION_QUANTUM: f32 = 0.0125;
const VELOCITY_QUANTUM: f32 = 0.00625;
const ROTATION_QUANTUM: f32 = 0.01;

#[derive(Debug)]
pub(super) struct RuntimePlantDrop {
    handle: EntityHandle,
    movement: MovementController,
    /// `m_time`: 5000 until the drop lands.
    time: f32,
    rotation_rate: f32,
    rotation_fall_threshold: f32,
    rotation_cap: f32,
    collision_poly: PolyF,
    pieces: Vec<PlantPiece>,
    /// stem, foliage and sapling drop configs.
    configs: Arc<[serde_json::Value; 3]>,
    spawned_drops: bool,
}

fn write_fixed(writer: &mut DataWriter, value: f32, quantum: f32) {
    let value = if value.is_finite() { value } else { 0.0 };
    writer.write_vlq_i64((value / quantum).round() as i64);
}

/// Full net state: MovementController, then `m_spawnedDrops`.
fn full_state(drop: &RuntimePlantDrop) -> Vec<u8> {
    let movement = &drop.movement;
    let mut writer = DataWriter::new();
    writer.write_bool(true);
    let poly = movement.collision_poly();
    writer.write_vlq_u64(poly.vertexes.len() as u64);
    for vertex in &poly.vertexes {
        writer.write_f32(vertex[0]);
        writer.write_f32(vertex[1]);
    }
    writer.write_f32(movement.mass());
    write_fixed(&mut writer, movement.position[0], POSITION_QUANTUM);
    write_fixed(&mut writer, movement.position[1], POSITION_QUANTUM);
    write_fixed(&mut writer, movement.velocity[0], VELOCITY_QUANTUM);
    write_fixed(&mut writer, movement.velocity[1], VELOCITY_QUANTUM);
    write_fixed(&mut writer, movement.rotation, ROTATION_QUANTUM);
    writer.write_bool(movement.colliding);
    writer.write_bool(movement.collision_stuck);
    writer.write_bool(movement.null_colliding);
    writer.write_bool(false); // Maybe stickingDirection
    writer.write_bool(movement.on_ground);
    writer.write_bool(movement.zero_g);
    writer.write_bool(false); // Maybe surfaceMovingCollision
    write_fixed(&mut writer, 0.0, POSITION_QUANTUM);
    write_fixed(&mut writer, 0.0, POSITION_QUANTUM);
    writer.write_bool(drop.spawned_drops);
    writer.into_inner()
}

fn delta_state(drop: &RuntimePlantDrop) -> Vec<u8> {
    let movement = &drop.movement;
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    writer.write_vlq_u64(1); // m_movementController
    for (index, value, quantum) in [
        (2u64, movement.position[0], POSITION_QUANTUM),
        (3, movement.position[1], POSITION_QUANTUM),
        (4, movement.velocity[0], VELOCITY_QUANTUM),
        (5, movement.velocity[1], VELOCITY_QUANTUM),
        (6, movement.rotation, ROTATION_QUANTUM),
    ] {
        writer.write_vlq_u64(index + 1);
        write_fixed(&mut writer, value, quantum);
    }
    for (index, value) in [
        (7u64, movement.colliding), (8, movement.collision_stuck), (9, movement.null_colliding),
        (11, movement.on_ground), (12, movement.zero_g),
    ] {
        writer.write_vlq_u64(index + 1);
        writer.write_bool(value);
    }
    writer.write_vlq_u64(0);
    writer.write_vlq_u64(2); // m_spawnedDrops
    writer.write_bool(drop.spawned_drops);
    writer.write_vlq_u64(0);
    writer.into_inner()
}

/// `PlantDrop::update`, drop spawning: one random option of the piece's
/// config per piece, every item at the piece's rotated centre.
fn roll_piece_drops(
    drop: &RuntimePlantDrop,
    assets: &crate::assets::AssetDatabase,
    output: &mut Vec<(crate::root::ItemDescriptor, Vec2<f32>)>,
) {
    let (sin, cos) = drop.movement.rotation.sin_cos();
    for piece in &drop.pieces {
        let config = match piece.kind {
            PlantPieceKind::Stem => &drop.configs[0],
            PlantPieceKind::Foliage => &drop.configs[1],
            PlantPieceKind::None => continue,
        };
        let Some(options) = config.get("drops").and_then(Value::as_array).filter(|options| !options.is_empty()) else { continue };
        let Some(option) = options[(random::process_u64() % options.len() as u64) as usize].as_array() else { continue };
        let size = crate::assets::image_metadata::image_size(assets, &piece.image).unwrap_or([0, 0]);
        for entry in option {
            let Some(item) = entry.get("item").and_then(Value::as_str) else { continue };
            let count = entry.get("count").and_then(Value::as_u64).unwrap_or(1);
            let centre = [piece.offset.x + size[0] as f32 * 0.5 / 8.0, piece.offset.y + size[1] as f32 * 0.5 / 8.0];
            let jitter = || random::process_f64() as f32 * 0.4 - 0.2;
            let position = Vec2::new(
                drop.movement.position[0] + centre[0] * cos - centre[1] * sin + jitter(),
                drop.movement.position[1] + centre[0] * sin + centre[1] * cos + jitter(),
            );
            let parameters = if item == "sapling" { drop.configs[2].clone() } else { Value::Null };
            match crate::root::ItemDescriptor::new(item, count, parameters) {
                Ok(descriptor) => output.push((descriptor, position)),
                Err(error) => tracing::warn!(item, error = %format!("{error:#}"), "PlantDrop item is not a valid descriptor"),
            }
        }
    }
}

impl RustWorldRuntime {
    /// `world()->addEntity(make_shared<PlantDrop>(...))`.
    pub(super) fn spawn_plant_drop(
        &mut self,
        pieces: Vec<PlantPiece>,
        position: Vec2<f32>,
        strike_vector: [f32; 2],
        plant: &RuntimePlantState,
        master: bool,
        random: f32,
    ) -> Result<()> {
        let defaults = self.item_drops.as_ref().map(|service| service.config().physics_defaults.clone())
            .context("PlantDrop needs the default movement parameters of the ItemDrop service")?;
        let (rotation_rate, rotation_fall_threshold, rotation_cap) = if plant.authority.ceiling {
            (0.0, 0.0, 0.0)
        } else {
            let threshold = std::f32::consts::PI / (3.0 + random);
            (0.00001f32.copysign(-strike_vector[0] + random), threshold, std::f32::consts::PI - threshold)
        };
        let (bounding_box, collision_rect) = plant_drop_bounds(&pieces, position);
        let rect = RectF::from_array(collision_rect);
        let centre = rect.center();
        // RectF::withCenter(center, size / 2): a quarter of the area.
        let (half_w, half_h) = (rect.width() / 4.0, rect.height() / 4.0);
        let collision_poly = PolyF::from_rect(&RectF::new(centre[0] - half_w, centre[1] - half_h, centre[0] + half_w, centre[1] + half_h));

        let mut movement = MovementController::new(&defaults, &MovementParameters::default())?;
        movement.init(self.geometry());
        movement.set_position([position.x, position.y]);
        movement.apply_parameters(&MovementParameters {
            collision_poly: Some(collision_poly.clone()),
            ignore_platform_collision: Some(true),
            gravity_multiplier: Some(0.2),
            physics_effect_categories: Some(vec!["plantdrop".to_string()]),
            ..Default::default()
        })?;

        let handle = self.server_entities.reserve_static_handle(position)?;
        self.server_entities.set_static_bounds(handle.id, bounding_box);
        let drop = RuntimePlantDrop {
            handle, movement, time: 5000.0, rotation_rate, rotation_fall_threshold, rotation_cap,
            collision_poly, pieces, configs: plant.authority.drop_configs.clone(), spawned_drops: false,
        };
        let registered = (|| -> Result<()> {
            let create = EntityCreate {
                entity_type: crate::entity::EntityType::PlantDrop,
                store_data: plant_drop_store(
                    drop.time, master, &plant.authority.description, bounding_box, collision_rect, rotation_rate,
                    &drop.pieces, &drop.configs[0], &drop.configs[1], &drop.configs[2],
                )?,
                first_net_state: full_state(&drop),
                entity_id: handle.id.0,
            };
            self.entities.register_server_entity_with_snapshot(create, None).context("register PlantDrop")?;
            self.server_entities.activate_static_handle(handle).context("publish PlantDrop into spatial interest")
        })();
        if let Err(error) = registered {
            if self.entities.entity_exists(handle.id.0) {
                let _ = self.entities.destroy_server_entity_for(Vec::new(), EntityDestroy {
                    entity_id: handle.id.0, final_net_state: Vec::new(), death: false,
                });
            }
            self.server_entities.release_static_handle(handle);
            return Err(error);
        }
        self.plant_drops.insert(handle.id.0, drop);
        Ok(())
    }

    /// `PlantDrop::update` for every live PlantDrop.
    pub(super) fn tick_plant_drops(&mut self, dt: f32) -> Result<()> {
        if self.plant_drops.is_empty() { return Ok(()); }
        let assets = self.root.clone();
        let world_gravity = self.world_gravity;
        let mut drops = std::mem::take(&mut self.plant_drops);
        let mut item_drops = Vec::new();
        let mut finished = Vec::new();
        let ticked = (|| -> Result<()> {
            let storage = self.storage.as_mut().context("Rust World has no persistent W2 storage")?;
            let mut grid = RuntimeEntityGrid { storage, base_gravity: world_gravity, occupancy: tile_occupancy!(self), edits: None };
            let mut world = crate::entity::runtime::GridPhysics(&mut grid);
            let mut scratch = PhysicsScratch::default();
            for (entity_id, drop) in drops.iter_mut() {
                drop.time -= dt;
                let gravity = world.gravity(drop.movement.position)?;
                // "think up a better curve then sin"
                let acceleration = 0.01 * gravity * 1.0f32.copysign(drop.rotation_rate) * dt;
                let rotation = drop.movement.rotation.abs();
                if rotation > drop.rotation_cap { drop.rotation_rate -= acceleration; }
                else if rotation < drop.rotation_fall_threshold { drop.rotation_rate += acceleration; }
                drop.movement.rotate(drop.rotation_rate, dt);
                if drop.time > 0.0 {
                    drop.movement.apply_parameters(&MovementParameters {
                        collision_poly: Some(drop.collision_poly.clone()),
                        gravity_enabled: Some(drop.movement.rotation.abs() >= drop.rotation_fall_threshold),
                        ..Default::default()
                    })?;
                    drop.movement.tick_master(&mut world, &mut scratch, dt)?;
                    if drop.movement.on_ground { drop.time = 0.0; }
                }
                if (drop.time <= 0.0 || gravity == 0.0) && !drop.spawned_drops {
                    drop.spawned_drops = true;
                    if let Some(root) = assets.as_ref() { roll_piece_drops(drop, root.assets(), &mut item_drops); }
                }
                if drop.time <= 0.0 { finished.push(*entity_id); }
            }
            Ok(())
        })();
        self.plant_drops = drops;
        ticked?;

        let mut deltas = BTreeMap::new();
        for (entity_id, drop) in &self.plant_drops {
            if !self.entities.entity_exists(*entity_id) { continue; }
            self.server_entities.update_static_handle(drop.handle, Vec2::new(drop.movement.position[0], drop.movement.position[1]))?;
            self.entities.set_server_replication(*entity_id, full_state(drop), None)?;
            deltas.insert(*entity_id, delta_state(drop));
        }
        if !deltas.is_empty() {
            let broadcast = self.entities.apply_server_updates(deltas)?;
            self.enqueue_entity_broadcast(broadcast);
        }
        for (descriptor, position) in item_drops {
            if let Err(error) = self.spawn_randomized_item_drop_inner(&descriptor, position, false) {
                tracing::warn!(item = %descriptor.name(), error = %format!("{error:#}"), "PlantDrop item could not be dropped");
            }
        }
        // shouldDestroy: m_time <= 0, after the landing state went out.
        for entity_id in finished {
            let Some(drop) = self.plant_drops.remove(&entity_id) else { continue };
            if self.entities.entity_exists(entity_id) {
                let recipients = self.server_entities.clients_knowing(drop.handle.id);
                let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                    entity_id, final_net_state: Vec::new(), death: true,
                })?;
                self.enqueue_entity_broadcast(broadcast);
            }
            self.server_entities.release_static_handle(drop.handle);
        }
        self.refresh_all_entity_interests()
    }
}
