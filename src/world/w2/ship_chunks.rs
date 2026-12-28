//! The ship a stock client keeps with its character.
//!
//! Vanilla has no server-side ship storage: `ClientConnect::shipChunks`
//! carries the ship World (WorldStorage chunks), `shipWorldPromise` builds
//! the ship from them, and `ServerClientContext::updateShipChunks` sends
//! the chunk differences back, which the client writes to its
//! `<uuid>.shipworld`. Flux keeps its own ship World on disk and converts at
//! this boundary only: export writes the Flux ship as Vanilla chunks, import
//! rebuilds the Flux ship from a client's chunks.
//!
//! Adoption on connect (`shipWorldPromise`, when the ship is not running):
//! - the client's chunks are what Flux last sent: Flux keeps its own ship;
//! - other chunks (another server, an older copy): the ship is rebuilt from
//!   them, as Vanilla does;
//! - no chunks: a new ship, as Vanilla does, except for a Flux ship that was
//!   never sent to the client (worlds from before this exchange), kept.

use super::service::W2Services;
use super::ships::ship_world_key;
use super::vanilla_worlds::{vec2, VanillaWorld};
use crate::game::{SectorPos, Vec2, WorldGeometry};
use crate::network::protocol::data_stream::DataWriter;
use crate::world::runtime::entity_store::{self, VanillaEntityStore};
use crate::world::vanilla_storage::{self as vs, ChunkKey, TileSector, VanillaTile, VersionedJson, WorldChunks, WorldMetadata};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// SHA-256 of the chunks Flux last made the client hold.
const DIGEST_FILE: &str = "ShipChunks.sha256";
const SECTOR: u32 = vs::SECTOR_SIZE as u32;
const EMPTY_MATERIAL: u16 = 65535;
/// Flux's level for a generated sector (Vanilla Complete and up).
pub(super) const FLUX_GENERATED_LEVEL: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShipAdoption {
    /// Flux's own ship is current.
    Kept,
    /// Rebuilt from the client's chunks.
    Imported,
    /// The client has no ship: the old Flux ship was removed.
    Reset,
    /// Neither side has a ship yet.
    New,
}

pub fn chunks_digest(chunks: &WorldChunks) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for (key, value) in chunks {
        hash.update((key.len() as u64).to_be_bytes());
        hash.update(key);
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value);
    }
    format!("{:x}", hash.finalize())
}

fn blank(tile: &VanillaTile) -> bool {
    tile.foreground == EMPTY_MATERIAL && tile.background == EMPTY_MATERIAL && tile.liquid == 0 && tile.root_source.is_none()
}

/// `WorldStorage::writeUniqueIndexStore` / `writeSectorUniqueStore` input.
#[derive(Default)]
struct Placed {
    entities: BTreeMap<(u16, u16), Vec<VersionedJson>>,
    uniques: BTreeMap<(u16, u16), BTreeMap<String, [f32; 2]>>,
}

impl Placed {
    /// `WorldStorage::belongsInSector`: the sector of the entity position.
    fn add(&mut self, geometry: WorldGeometry, position: [f32; 2], unique_id: Option<String>, store: VersionedJson) {
        let x = (position[0].floor() as i64).rem_euclid(i64::from(geometry.width())) as u32;
        let y = (position[1].floor() as i64).clamp(0, i64::from(geometry.height()) - 1) as u32;
        let sector = ((x / SECTOR) as u16, (y / SECTOR) as u16);
        if let Some(unique) = unique_id.filter(|u| !u.is_empty()) {
            self.uniques.entry(sector).or_default().insert(unique, position);
        }
        self.entities.entry(sector).or_default().push(store);
    }
}

impl W2Services {
    /// The ship World as Vanilla WorldChunks (`WorldServer::readChunks`).
    pub fn export_ship_chunks(&self, world: &str) -> Result<WorldChunks> {
        let root = self.root().clone();
        let assets = root.assets().clone();
        let (actors, spawning) = if self.is_world_loaded(world)? {
            self.execute_on_world(world, |runtime| {
                runtime.flush()?;
                Ok((runtime.vanilla_entity_stores()?, runtime.spawning_enabled))
            })?
        } else {
            (entity_store::stored_vanilla_entity_stores(self.repository(), world, &assets)?, false)
        };
        let repository = self.repository();
        let metadata = repository.load_metadata(world)?;
        let properties = repository.load_world_properties(world)?;
        let manifest = repository.load_generation_manifest(world)?;
        let geometry = metadata.geometry;
        let mut chunks = WorldChunks::new();

        let mut tile_sectors = BTreeSet::new();
        for position in repository.list_sectors(world)? {
            let sector = TileSector::from_flux(&repository.load_sector(world, position)?);
            if sector.tiles.iter().all(blank) { continue; }
            let key = (position.x as u16, position.y as u16);
            chunks.insert(ChunkKey::TileSector(key.0, key.1).encode(), sector.encode()?);
            tile_sectors.insert(key);
        }

        let mut placed = Placed::default();
        let skip = |kind: &str, error: anyhow::Error| tracing::warn!(world, kind, error = %format!("{error:#}"), "entity left out of the client ship");
        let objects = self.objects(world)?;
        for state in objects.list() {
            match objects.vanilla_disk_store(state.id).and_then(|store| VersionedJson::current(&assets, "ObjectEntity", store)) {
                Ok(store) => placed.add(geometry, [state.position[0] as f32, state.position[1] as f32],
                    state.unique_id.as_deref().map(str::to_owned), store),
                Err(error) => skip("ObjectEntity", error),
            }
        }
        let containers = self.containers(world)?;
        for container in containers.list() {
            match containers.vanilla_disk_store(container.id).and_then(|store| VersionedJson::current(&assets, "ObjectEntity", store)) {
                Ok(store) => {
                    let unique = store.content.get("uniqueId").and_then(Value::as_str).map(str::to_owned);
                    placed.add(geometry, [container.position[0] as f32, container.position[1] as f32], unique, store);
                }
                Err(error) => skip("ContainerObject", error),
            }
        }
        let drops = self.item_drops(world)?;
        for drop in drops.list() {
            match drops.vanilla_disk_store(drop.id).and_then(|store| VersionedJson::current(&assets, "ItemDropEntity", store)) {
                Ok(store) if store.content["mode"] != "Taken" && store.content["mode"] != "Dead" => placed.add(geometry, drop.position, None, store),
                Ok(_) => {}
                Err(error) => skip("ItemDropEntity", error),
            }
        }
        for VanillaEntityStore { position, unique_id, store } in actors { placed.add(geometry, position, unique_id, store); }

        let Placed { mut entities, uniques } = placed;
        let sectors: BTreeSet<(u16, u16)> = tile_sectors.iter().chain(entities.keys()).copied().collect();
        for sector in sectors {
            let list = entities.remove(&sector).unwrap_or_default();
            chunks.insert(ChunkKey::EntitySector(sector.0, sector.1).encode(), vs::encode_entity_sector(&list)?);
        }
        let mut index: BTreeMap<u32, BTreeMap<&str, ((u16, u16), [f32; 2])>> = BTreeMap::new();
        for (sector, ids) in &uniques {
            let mut w = DataWriter::new();
            w.write_vlq_u64(ids.len() as u64);
            for id in ids.keys() { w.write_string(id); }
            chunks.insert(ChunkKey::SectorUniques(sector.0, sector.1).encode(), vs::compress(&w.into_inner()));
            for (id, position) in ids {
                index.entry(crate::worldgen::random::xxh32(id.as_bytes(), 0)).or_default().insert(id, (*sector, *position));
            }
        }
        for (hash, entries) in index {
            let mut w = DataWriter::new();
            w.write_vlq_u64(entries.len() as u64);
            for (id, (sector, position)) in entries {
                w.write_string(id);
                w.write_u16(sector.0);
                w.write_u16(sector.1);
                w.write_f32(position[0]);
                w.write_f32(position[1]);
            }
            chunks.insert(ChunkKey::UniqueIndex(hash).encode(), vs::compress(&w.into_inner()));
        }

        // WorldServer::writeMetadata; the template is WorldTemplate(Vec2U).
        let (width, height) = (geometry.width(), geometry.height());
        let content = json!({
            "playerStart": [metadata.spawn.x, metadata.spawn.y],
            "respawnInWorld": metadata.respawn_in_world,
            "adjustPlayerStart": false,
            "worldTemplate": {
                "size": [width, height],
                "seed": u64::from(crate::worldgen::random::xxh32(world.as_bytes(), 0)),
                "worldParameters": null, "regionData": null, "celestialParameters": null,
                "skyParameters": manifest.as_ref().map(|m| m.sky_parameters.clone()).unwrap_or(Value::Null),
                "customTerrainRegions": [],
            },
            "centralStructure": manifest.as_ref().map(|m| m.central_structure.clone()).unwrap_or(Value::Null),
            "protectedDungeonIds": metadata.protected_dungeon_ids,
            "worldProperties": properties,
            "spawningEnabled": spawning,
            "dungeonIdGravity": metadata.dungeon_gravity.iter().map(|(id, g)| json!([id, g])).collect::<Vec<_>>(),
            "dungeonIdBreathable": metadata.dungeon_breathable.iter().map(|(id, b)| json!([id, b])).collect::<Vec<_>>(),
        });
        let user = VersionedJson::current(&assets, "WorldMetadata", content)?;
        chunks.insert(ChunkKey::Metadata.encode(), WorldMetadata { world_size: (width, height), user }.encode()?);
        Ok(chunks)
    }

    /// Remember that the client now holds `chunks` (its ship file matches
    /// the Flux ship).
    pub fn record_ship_export(&self, world: &str, chunks: &WorldChunks) -> Result<()> {
        let directory = self.repository().runtime_directory(world);
        std::fs::create_dir_all(&directory)?;
        std::fs::write(directory.join(DIGEST_FILE), chunks_digest(chunks))?;
        Ok(())
    }

    fn last_ship_export(&self, world: &str) -> Option<String> {
        std::fs::read_to_string(self.repository().runtime_directory(world).join(DIGEST_FILE)).ok()
    }

    /// `shipWorldPromise` with the client's ship chunks (see the module
    /// documentation). Run before `ensure_ship_world`.
    pub fn adopt_client_ship(&self, uuid_hex: &str, client: &WorldChunks) -> Result<ShipAdoption> {
        let key = ship_world_key(uuid_hex);
        if self.is_world_loaded(&key)? { return Ok(ShipAdoption::Kept); }
        let stored = self.repository().exists(&key);
        let last = self.last_ship_export(&key);
        if client.is_empty() {
            if stored && last.is_some() {
                tracing::info!(world = %key, "client has no ship: replacing the Flux ship with a new one");
                self.repository().delete_world(&key)?;
                return Ok(ShipAdoption::Reset);
            }
            return Ok(if stored { ShipAdoption::Kept } else { ShipAdoption::New });
        }
        if stored && last.as_deref() == Some(chunks_digest(client).as_str()) { return Ok(ShipAdoption::Kept); }
        self.import_ship_world(&key, client)?;
        Ok(ShipAdoption::Imported)
    }

    /// `WorldServer(WorldChunks)`: replace the Flux ship World with the one
    /// the chunks hold. Everything is decoded before the old ship goes.
    pub fn import_ship_world(&self, key: &str, chunks: &WorldChunks) -> Result<()> {
        let root = self.root().clone();
        let world = VanillaWorld::decode(chunks)?;
        let content = world.content();
        let (width, height) = world.metadata.world_size;
        let geometry = WorldGeometry::new(width, height);
        let player_start = vec2(content.get("playerStart")).unwrap_or([width as f32 / 2.0, height as f32 / 2.0]);

        if self.is_world_loaded(key)? { self.unload_world(key)?; }
        if self.repository().exists(key) { self.repository().delete_world(key)?; }
        let transaction = self.repository().begin_create_transaction(key)?;
        // A ship is mostly empty space: thousands of sector files, of which
        // the client sends only the ones it has.
        let positions = (0..width.div_ceil(SECTOR)).flat_map(|x| (0..height.div_ceil(SECTOR)).map(move |y| (x, y))).collect::<Vec<_>>();
        crate::worldgen::parallel::try_for_each(positions, |(x, y)| {
            if let Some(sector) = world.sectors.get(&(x as u16, y as u16)) { return transaction.save_sector(sector); }
            let mut sector = crate::world::w2::sector::CompactSector::new(SectorPos::new(x as i32, y as i32));
            for index in 0..(SECTOR * SECTOR) as u16 { sector.set_tile(index, crate::worldgen::empty_tile())?; }
            sector.generation_level = FLUX_GENERATED_LEVEL;
            sector.clear_dirty();
            transaction.save_sector(&sector)
        })?;
        let digest = chunks_digest(chunks);
        let mut stage_hashes = BTreeMap::new();
        stage_hashes.insert("Finalize".to_owned(), digest[..16].to_owned());
        let manifest = crate::worldgen::ship_generation_manifest(&root, key, "client ship", player_start,
            Vec::new(), stage_hashes, digest[..16].to_owned(), content.get("centralStructure").cloned().unwrap_or(Value::Null))?;
        let mut metadata = super::repository::RustWorldMetadata::new(key, geometry)?;
        metadata.topology = super::types::WorldTopology::Cyclic;
        metadata.spawn = Vec2::new(player_start[0], player_start[1]);
        world.apply_metadata(&mut metadata);
        transaction.save_generation_manifest(&manifest)?;
        transaction.commit(&metadata)?;
        self.restore_vanilla_entities(key, &world, true)?;
        tracing::info!(world = key, sectors = chunks.len(), "UniverseServer: built client ship world from its ship chunks");
        Ok(())
    }

    /// Object or ContainerObject, by the Object's `objectType`.
    pub(super) fn restore_vanilla_object(
        &self,
        objects: &crate::item::ObjectService,
        containers: &crate::item::ContainerService,
        store: &Value,
    ) -> Result<()> {
        let name = store.get("name").and_then(Value::as_str).context("Object diskStore name")?;
        let parameters = store.get("parameters").cloned().unwrap_or_else(|| json!({}));
        let root = self.root();
        let resolved = root.object_database().resolve_config(name, parameters)?;
        let object_type = resolved.config.get("objectType").and_then(Value::as_str).unwrap_or("object");
        if !object_type.eq_ignore_ascii_case("container") {
            return objects.restore_vanilla_disk_store(store).map(|_| ());
        }
        let orientations = crate::item::object::compile_object_placement_orientations(&resolved, root.gameplay().as_ref(), root.assets().as_ref())?;
        let index = store.get("orientationIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
        let selected = orientations.get(index).with_context(|| format!("container '{name}' orientation {index} does not exist"))?;
        let direction = if store.get("direction").and_then(Value::as_str) == Some("right") { 1 } else { 0 };
        containers.restore_vanilla_disk_store(&resolved, selected, direction, store).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A ship a Vanilla client stored imports into Flux and exports back
    /// with the same built tiles, Objects and the pet. Needs
    /// FLUX_TEST_SHIPWORLD and FLUX_TEST_ASSETS.
    #[test]
    #[ignore]
    fn vanilla_ship_imports_and_exports() {
        use crate::assets::{AssetDatabase, AssetDatabaseOptions};
        let original = vs::read_world_file(&std::fs::read(std::env::var("FLUX_TEST_SHIPWORLD").unwrap()).unwrap()).unwrap();
        let assets = Arc::new(AssetDatabase::discover(&[std::path::PathBuf::from(std::env::var("FLUX_TEST_ASSETS").unwrap())], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let directory = std::env::temp_dir().join(format!("flux-ship-chunks-{}", crate::runtime::process_id()));
        let _ = std::fs::remove_dir_all(&directory);
        let mut config = crate::config::FluxConfig::default();
        config.worlds.directory = directory.join("worlds").to_string_lossy().into_owned();
        let inventories = Arc::new(crate::item::PlayerInventoryService::compile(root.assets(), root.items().clone(), directory.join("players")).unwrap());
        let crafting = Arc::new(crate::item::CraftingService::new(root.items().clone(), inventories.clone()));
        let metrics = crate::api::metrics::MetricsApi::new(directory.join("reports"), 16);
        let services = W2Services::initialize(&config, root.clone(), inventories, crafting, metrics, None).unwrap();

        let key = ship_world_key("3fea1f7eb39ad4430b21bf35a4d8e2cd");
        services.import_ship_world(&key, &original).unwrap();
        let exported = services.export_ship_chunks(&key).unwrap();

        let entity_names = |chunks: &WorldChunks| {
            let mut names = Vec::new();
            for (key, value) in chunks {
                if !matches!(ChunkKey::parse(key).unwrap(), ChunkKey::EntitySector(..)) { continue; }
                for entity in vs::decode_entity_sector(value).unwrap() {
                    let name = entity.content.get("name").or_else(|| entity.content.pointer("/monsterVariant/type"))
                        .and_then(Value::as_str).unwrap_or("").to_owned();
                    names.push(format!("{} {}", entity.identifier, name));
                }
            }
            names.sort();
            names
        };
        assert_eq!(entity_names(&exported), entity_names(&original));
        // Every built Vanilla tile sector is exported equal.
        for (key, value) in &original {
            let ChunkKey::TileSector(..) = ChunkKey::parse(key).unwrap() else { continue; };
            let tiles = TileSector::decode(value).unwrap();
            if tiles.tiles.iter().all(blank) { continue; }
            let back = TileSector::decode(exported.get(key).expect("built sector exported")).unwrap();
            assert_eq!(back.tiles, tiles.tiles, "{:?}", ChunkKey::parse(key));
        }
        let metadata = WorldMetadata::decode(&exported[&ChunkKey::Metadata.encode()]).unwrap();
        let before = WorldMetadata::decode(&original[&ChunkKey::Metadata.encode()]).unwrap();
        for field in ["playerStart", "worldProperties", "protectedDungeonIds", "dungeonIdGravity", "centralStructure"] {
            assert_eq!(metadata.user.content[field], before.user.content[field], "{field}");
        }
        let uniques = |chunks: &WorldChunks| chunks.keys().filter(|k| matches!(ChunkKey::parse(k).unwrap(), ChunkKey::UniqueIndex(..))).cloned().collect::<Vec<_>>();
        assert_eq!(uniques(&exported), uniques(&original));
        // The export is stable: the same World gives the same chunks.
        assert_eq!(chunks_digest(&services.export_ship_chunks(&key).unwrap()), chunks_digest(&exported));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
