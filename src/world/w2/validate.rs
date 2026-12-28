use super::{
    cache::{SectorCache, SectorCacheConfig},
    repository::{RustWorldMetadata, RustWorldRepository},
    sector::{CompactSector, DenseTile, LiquidState, TileDamageState, TileRoot},
};
use crate::{game::{SectorPos, Vec2, WorldGeometry}, world::actor::WorldActor};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{mem::size_of, path::Path, sync::Arc};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct W2Check {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct W2ValidationReport {
    pub passed: bool,
    pub rust_authoritative_storage: bool,
    pub single_owner_world_state: bool,
    pub tick_utilisation_metrics: bool,
    pub transactional_world_creation: bool,
    pub dense_tile_bytes: usize,
    pub dense_sector_payload_bytes: usize,
    pub empty_sector_estimated_bytes: usize,
    pub checks: Vec<W2Check>,
}

impl W2ValidationReport {
    pub fn write_json(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }

    pub fn failed_count(&self) -> usize {
        self.checks.iter().filter(|check| !check.passed).count()
    }
}

pub fn validate(temp_root: &Path) -> Result<W2ValidationReport> {
    let mut checks = Vec::new();
    let mut sector = CompactSector::new(SectorPos::new(3, -2));
    sector.generation_level = 4;
    sector.load_level = 2;
    sector.time_to_live = Some(12.5);
    let mut tile = DenseTile {
        foreground_material: 42,
        background_material: 7,
        dungeon_id: 65524,
        collision: 2,
        foreground_mod_hue: 3,
        background_mod_hue: 4,
        block_biome: 5,
        environment_biome: 6,
        ..DenseTile::default()
    };
    tile.set_biome_transition(true);
    sector.set_tile(17, tile)?;
    sector.set_liquid(
        17,
        Some(LiquidState {
            liquid_id: 1,
            source: true,
            level: 0.75,
            pressure: 1.25,
        }),
    )?;
    sector.set_foreground_damage(
        17,
        Some(TileDamageState {
            damage_percentage: 0.5,
            damage_effect_time_factor: 0.25,
            source_x: 10.0,
            source_y: 20.0,
            damage_type: 2,
            harvested: true,
        }),
    )?;
    sector.set_root(17, Some(TileRoot { x: 4, y: 9 }))?;
    check(
        &mut checks,
        "sector.rust_mutation",
        sector.tile(17)? == &tile
            && sector.liquid(17).is_some()
            && sector.foreground_damage(17).is_some()
            && sector.root(17).is_some()
            && sector.is_dirty(17),
        "Rust owns dense tile, liquid, damage, root and dirty state",
    );

    sector.clear_dirty();
    let mut cache = SectorCache::new(SectorCacheConfig { maximum_sectors: 2 })?;
    let _ = cache.insert(sector.clone())?;
    let _ = cache.insert(CompactSector::new(SectorPos::new(4, -2)))?;
    let evicted = cache.insert(CompactSector::new(SectorPos::new(5, -2)))?;
    check(
        &mut checks,
        "cache.bounded_eviction",
        evicted.len() == 1 && cache.stats().sectors == 2,
        "clean unpinned least-recently-used sector was evicted",
    );

    let repository_root = temp_root.join("rust-worlds");
    if repository_root.exists() {
        let _ = std::fs::remove_dir_all(&repository_root);
    }
    let repository = Arc::new(RustWorldRepository::new(&repository_root)?);
    let world_key = "InstanceWorld:validation-world:-:-";
    let mut metadata = RustWorldMetadata::new(
        world_key,
        WorldGeometry::new(1024, 512),
    )?;
    metadata.spawn = Vec2::new(10.5, 42.0);
    metadata.respawn_in_world = true;
    metadata.clock_scale = 0.5;
    repository.create_world(&metadata)?;
    repository.save_sector(world_key, &sector)?;

    let loaded_metadata = repository.load_metadata(world_key)?;
    let loaded_sector = repository.load_sector(world_key, sector.position)?;
    check(
        &mut checks,
        "repository.independent_records",
        loaded_metadata == metadata && loaded_sector == sector,
        "metadata and one compact sector round-tripped as independent checksummed records",
    );

    metadata.clock_scale = 2.0;
    metadata.generation += 1;
    repository.save_metadata(&metadata)?;
    let sector_after_metadata_commit =
        repository.load_sector(world_key, sector.position)?;
    check(
        &mut checks,
        "repository.no_whole_world_rewrite",
        sector_after_metadata_commit == sector,
        "metadata commit did not rewrite or alter the sector record",
    );

    check(
        &mut checks,
        "repository.sector_inventory",
        repository.list_sectors(world_key)? == vec![sector.position],
        "Rust repository indexes persisted sectors without a native snapshot archive",
    );

    let created_world = "InstanceWorld:validation-create:-:-";
    let transaction = repository.begin_create_transaction(created_world)?;
    let created_sector = CompactSector::new(SectorPos::new(0, 0));
    transaction.save_sector(&created_sector)?;
    let created_metadata = RustWorldMetadata::new(
        created_world,
        WorldGeometry::new(64, 64),
    )?;
    transaction.commit(&created_metadata)?;
    check(
        &mut checks,
        "repository.transactional_creation",
        repository.exists(created_world)
            && repository.load_metadata(created_world)? == created_metadata
            && repository.load_sector(created_world, SectorPos::new(0, 0))? == created_sector,
        "hidden creation staging published metadata and sectors atomically",
    );

    let actor = WorldActor::spawn_persistent(
        repository.load_metadata(world_key)?,
        repository.clone(),
        8,
        32,
    )?;
    actor.set_property("validation", serde_json::json!(true))?;
    actor.advance(4)?;
    actor.set_tile(
        SectorPos::new(0, 0),
        0,
        DenseTile {
            foreground_material: 99,
            ..DenseTile::default()
        },
    )?;
    let actor_info = actor.world_info()?;
    let actor_storage = actor.storage_stats()?;
    let actor_performance = actor.performance_stats()?;
    let actor_snapshot = actor.shutdown()?;
    check(
        &mut checks,
        "world.single_owner_actor",
        actor_info.backend == super::types::WorldBackend::Rust
            && actor_storage.dirty_sectors == 1
            && actor_snapshot.properties.get("validation") == Some(&serde_json::json!(true)),
        "kernel, metadata, sectors, persistence and properties were mutated through one actor",
    );
    check(
        &mut checks,
        "world.tick_utilisation_metrics",
        actor_performance.measured_tick_steps == 4
            && actor_performance.average_tick_milliseconds >= 0.0
            && actor_performance.average_tick_utilisation >= 0.0,
        format!(
            "steps={} average_ms={:.6} utilisation={:.6}",
            actor_performance.measured_tick_steps,
            actor_performance.average_tick_milliseconds,
            actor_performance.average_tick_utilisation
        ),
    );

    let dense_tile_bytes = size_of::<DenseTile>();
    let dense_sector_payload_bytes = dense_tile_bytes * super::sector::TILES_PER_SECTOR;
    let empty_sector_estimated_bytes =
        CompactSector::new(SectorPos::new(0, 0)).estimated_heap_bytes();
    check(
        &mut checks,
        "memory.dense_tile_size",
        dense_tile_bytes == 20,
        format!("DenseTile={dense_tile_bytes} bytes"),
    );
    check(
        &mut checks,
        "memory.compact_sector_layout",
        empty_sector_estimated_bytes <= 32 * 1024,
        format!(
            "empty compact sector uses approximately {empty_sector_estimated_bytes} bytes"
        ),
    );

    let passed = checks.iter().all(|check| check.passed);
    Ok(W2ValidationReport {
        passed,
        rust_authoritative_storage: passed,
        single_owner_world_state: checks
            .iter()
            .find(|check| check.name == "world.single_owner_actor")
            .is_some_and(|check| check.passed),
        tick_utilisation_metrics: checks
            .iter()
            .find(|check| check.name == "world.tick_utilisation_metrics")
            .is_some_and(|check| check.passed),
        transactional_world_creation: checks
            .iter()
            .find(|check| check.name == "repository.transactional_creation")
            .is_some_and(|check| check.passed),
        dense_tile_bytes,
        dense_sector_payload_bytes,
        empty_sector_estimated_bytes,
        checks,
    })
}

fn check(checks: &mut Vec<W2Check>, name: &str, passed: bool, detail: impl Into<String>) {
    checks.push(W2Check {
        name: name.into(),
        passed,
        detail: detail.into(),
    });
}
