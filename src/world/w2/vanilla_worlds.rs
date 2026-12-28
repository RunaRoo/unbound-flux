//! Worlds stored by Vanilla, read into Flux Worlds.
//!
//! Vanilla keeps a planet as `<universe>/<x>_<y>_<z>_<planet>[_<satellite>].world`
//! and holds only the sectors somebody has visited; the rest is generated on
//! demand from the coordinate's seed. Flux generates the whole planet when it
//! is first used, so a Vanilla file found under that name in Flux's universe
//! directory is laid over the generated planet: its complete sectors, and
//! everything stored in them, replace the generated ones. The file is only
//! read. As on Vanilla the planet is the one the file describes, even when
//! the star map has another one, or none, at the coordinate (other mods).
//!
//! The decoding is shared with the ship a client brings (`ship_chunks`).

use super::repository::{RustWorldMetadata, RustWorldTransaction};
use super::service::W2Services;
use crate::game::{SectorPos, Vec2, WorldGeometry};
use crate::world::runtime::entity_store::{self, vanilla};
use crate::world::vanilla_storage::{self as vs, ChunkKey, TileSector, VersionedJson, WorldChunks, WorldMetadata};
use crate::world::w2::sector::CompactSector;
use crate::worldgen::celestial_master::{CelestialCoord, CelestialParameters};
use crate::worldgen::GeneratedPlanet;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

type SectorKey = (u16, u16);

/// The contents of a Vanilla World.
pub(super) struct VanillaWorld {
    pub(super) metadata: WorldMetadata,
    pub(super) sectors: BTreeMap<SectorKey, CompactSector>,
    pub(super) entities: BTreeMap<SectorKey, Vec<VersionedJson>>,
}

pub(super) fn vec2(value: Option<&Value>) -> Option<[f32; 2]> {
    let a = value?.as_array()?;
    Some([a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32])
}

impl VanillaWorld {
    pub(super) fn decode(chunks: &WorldChunks) -> Result<Self> {
        let metadata = WorldMetadata::decode(chunks.get(&ChunkKey::Metadata.encode()).context("Vanilla World has no metadata chunk")?)?;
        let (mut sectors, mut entities) = (BTreeMap::new(), BTreeMap::new());
        for (key, value) in chunks {
            match ChunkKey::parse(key)? {
                ChunkKey::TileSector(x, y) => {
                    let sector = TileSector::decode(value)?.to_flux(SectorPos::new(i32::from(x), i32::from(y)))
                        .with_context(|| format!("Vanilla World tile sector {x},{y}"))?;
                    sectors.insert((x, y), sector);
                }
                ChunkKey::EntitySector(x, y) => { entities.insert((x, y), vs::decode_entity_sector(value)?); }
                _ => {}
            }
        }
        Ok(Self { metadata, sectors, entities })
    }

    pub(super) fn content(&self) -> &Value { &self.metadata.user.content }

    /// `WorldServer::readMetadata`: what a Flux World keeps of it.
    pub(super) fn apply_metadata(&self, metadata: &mut RustWorldMetadata) {
        let content = self.content();
        if let Some(respawn) = content.get("respawnInWorld").and_then(Value::as_bool) { metadata.respawn_in_world = respawn; }
        if let Some([x, y]) = vec2(content.get("playerStart")) { metadata.spawn = Vec2::new(x, y); }
        for id in content.get("protectedDungeonIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64) {
            metadata.protected_dungeon_ids.insert(id as u16);
        }
        let pairs = |name: &str| content.get(name).and_then(Value::as_array).cloned().unwrap_or_default();
        for pair in pairs("dungeonIdGravity") {
            if let (Some(id), Some(g)) = (pair.get(0).and_then(Value::as_u64), pair.get(1).and_then(Value::as_f64)) { metadata.dungeon_gravity.insert(id as u16, g as f32); }
        }
        for pair in pairs("dungeonIdBreathable") {
            if let (Some(id), Some(b)) = (pair.get(0).and_then(Value::as_u64), pair.get(1).and_then(Value::as_bool)) { metadata.dungeon_breathable.insert(id as u16, b); }
        }
    }

    fn properties(&self) -> BTreeMap<String, Value> {
        self.content().get("worldProperties").and_then(Value::as_object)
            .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
    }
}

/// `CelestialCoordinate::filename`.
fn world_file_name(c: CelestialCoord) -> String {
    let [x, y, z] = c.location;
    if c.satellite == 0 { format!("{x}_{y}_{z}_{}.world", c.planet) } else { format!("{x}_{y}_{z}_{}_{}.world", c.planet, c.satellite) }
}

impl W2Services {
    /// The Vanilla World file of a planet, when there is one, with the planet
    /// it holds. Like `celestialWorldPromise`, what the file says about the
    /// planet counts, not the star map: other mods may have changed the map.
    pub(super) fn vanilla_planet(&self, coordinate: CelestialCoord) -> Option<(VanillaWorld, CelestialParameters)> {
        let path = self.universe_directory().join(world_file_name(coordinate));
        if !path.is_file() { return None; }
        let read = || -> Result<(VanillaWorld, CelestialParameters)> {
            let world = VanillaWorld::decode(&vs::read_world_file(&std::fs::read(&path)?)?)?;
            let stored = CelestialParameters::from_disk(world.content().pointer("/worldTemplate/celestialParameters").context("no celestialParameters")?)?;
            let kind = stored.visitable.as_ref().and_then(|v| v.get("type")).and_then(Value::as_str);
            if kind != Some("TerrestrialWorldParameters") { bail!("{kind:?} is not a planet"); }
            Ok((world, CelestialParameters { coordinate, ..stored }))
        };
        match read() {
            Ok(planet) => Some(planet),
            Err(error) => {
                tracing::warn!(path = %path.display(), error = %format!("{error:#}"), "Vanilla world file not used");
                None
            }
        }
    }

    /// Replace the generated sectors a Vanilla World holds, before the new
    /// World is published. What the generator put into them is dropped from
    /// the manifest; `restore_vanilla_entities` brings back what was stored.
    pub(super) fn overlay_vanilla_planet(&self, world: &mut VanillaWorld, transaction: &RustWorldTransaction, generated: &mut GeneratedPlanet) -> Result<()> {
        // Sectors Vanilla had not finished stay as Flux generated them.
        world.sectors.retain(|_, sector| sector.generation_level >= super::ship_chunks::FLUX_GENERATED_LEVEL);
        let VanillaWorld { sectors, entities, .. } = &mut *world;
        entities.retain(|key, _| sectors.contains_key(key));
        for sector in world.sectors.values() { transaction.save_sector(sector)?; }

        let geometry = generated.metadata.geometry;
        let replaced = |x: f32, y: f32| world.sectors.contains_key(&sector_of(geometry, x, y));
        let manifest = &mut generated.manifest;
        manifest.generated_objects.retain(|d| !replaced(d.position[0] as f32, d.position[1] as f32));
        manifest.generated_creatures.retain(|d| !replaced(d.position[0], d.position[1]));
        manifest.dungeon_deferred_entities.retain(|d| !replaced(d.position[0], d.position[1]));
        manifest.generated_plants.retain(|d| !replaced(d.position[0] as f32, d.position[1] as f32));
        // Only a World Vanilla generates now loads every dungeon at once
        // (WorldServer::init, firstTime); this one was played already.
        for stats in &mut manifest.dungeon_stamp_stats { stats.part_bounds.clear(); }
        world.apply_metadata(&mut generated.metadata);
        manifest.spawn = [generated.metadata.spawn.x, generated.metadata.spawn.y];
        if let Some(sky) = world.content().pointer("/worldTemplate/skyParameters") {
            manifest.sky_parameters = crate::worldgen::celestial_sky::sky_parameters_from_config(sky)?;
        }
        tracing::info!(world = %generated.metadata.world_key, sectors = world.sectors.len(), "Vanilla world file laid over the generated planet");
        Ok(())
    }

    /// Objects, item drops and actors of a Vanilla World, into the stores of
    /// the World `key`, which must exist and not be loaded.
    /// `generation_done`: the World has no generated actors left to spawn.
    pub(super) fn restore_vanilla_entities(&self, key: &str, world: &VanillaWorld, generation_done: bool) -> Result<()> {
        self.repository().save_world_properties(key, &world.properties())?;
        let objects = self.objects(key)?;
        let containers = self.containers(key)?;
        let drops = self.item_drops(key)?;
        let (mut records, mut plants) = (Vec::new(), Vec::new());
        let mut restored = 0usize;
        let mut skipped = BTreeMap::<String, usize>::new();
        for entity in world.entities.values().flatten() {
            let result = match entity.identifier.as_str() {
                "ObjectEntity" => self.restore_vanilla_object(&objects, &containers, &entity.content),
                "ItemDropEntity" => drops.restore_vanilla_disk_store(&entity.content).map(|_| ()),
                "PlantEntity" => { plants.push(entity.content.clone()); Ok(()) }
                _ => vanilla::flux_record(entity).and_then(|record| match record {
                    Some(record) => { records.push(record); Ok(()) }
                    None => Err(anyhow::anyhow!("{} is not supported yet", entity.identifier)),
                }),
            };
            match result {
                Ok(()) => restored += 1,
                Err(error) => {
                    let name = entity.content.get("name").and_then(Value::as_str).unwrap_or("");
                    *skipped.entry(format!("{} {name}: {error:#}", entity.identifier)).or_default() += 1;
                }
            }
        }
        objects.flush()?;
        containers.flush()?;
        drops.flush()?;
        if !plants.is_empty() { crate::world::runtime::write_stored_plants(self.repository(), key, plants)?; }
        entity_store::write_stored_records(self.repository(), key, records, generation_done)?;
        for (what, count) in &skipped { tracing::warn!(world = key, count, "Vanilla entity not imported: {what}"); }
        tracing::info!(world = key, sectors = world.sectors.len(), restored, skipped = skipped.values().sum::<usize>(), "Vanilla World entities restored");
        Ok(())
    }
}

/// `WorldStorage::belongsInSector`.
fn sector_of(geometry: WorldGeometry, x: f32, y: f32) -> SectorKey {
    let size = vs::SECTOR_SIZE as i64;
    let x = (x.floor() as i64).rem_euclid(i64::from(geometry.width().max(1)));
    let y = (y.floor() as i64).clamp(0, i64::from(geometry.height().max(1)) - 1);
    ((x / size) as u16, (y / size) as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planet_file_is_named_after_its_coordinate() {
        let planet = CelestialCoord { location: [-644978136, 67329870, -146222788], planet: 6, satellite: 0 };
        assert_eq!(world_file_name(planet), "-644978136_67329870_-146222788_6.world");
        assert_eq!(world_file_name(CelestialCoord { satellite: 3, ..planet }), "-644978136_67329870_-146222788_6_3.world");
    }

    #[test]
    fn entities_belong_to_the_sector_of_their_position() {
        let geometry = WorldGeometry::new(3000, 2000);
        assert_eq!(sector_of(geometry, 72.0, 734.0), (2, 22));
        assert_eq!(sector_of(geometry, -1.0, 5.0), (93, 0));
        assert_eq!(sector_of(geometry, 3001.0, 5000.0), (0, 62));
    }
}
