//! Runtime memory ownership snapshots.
//!
//! This intentionally reports measured retained byte counters where Flux owns
//! the backing buffers, and count-only categories elsewhere. It does not
//! pretend `size_of::<T>()` is a heap profiler and it does not impose a byte
//! ceiling on the asset cache.

use crate::world::{w1::W1Services, w2::W2Services};
use anyhow::{Context, Result};
use serde::Serialize;
use std::{path::PathBuf, time::{SystemTime, UNIX_EPOCH}};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshot {
    pub captured_unix_millis: u128,
    pub process_rss_bytes: Option<u64>,
    pub asset_json_cache_entries: usize,
    pub asset_json_cache_entry_limit: usize,
    pub item_definitions: usize,
    pub world: String,
    pub world_generation: WorldGenerationMemory,
    pub sectors: SectorMemory,
    pub entity_wire: EntityWireMemory,
    pub entity_runtime: EntityRuntimeMemory,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldGenerationMemory {
    pub generated_plants: usize,
    pub generated_objects: usize,
    pub generated_creatures: usize,
    pub dungeon_deferred_entities: usize,
    pub plant_distributions: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SectorMemory {
    pub persisted: usize,
    pub cached: usize,
    pub pinned: usize,
    pub dirty: usize,
    pub estimated_cached_bytes: usize,
    pub evictions: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityWireMemory {
    pub entities: usize,
    pub players: usize,
    pub client_owned: usize,
    pub server_owned: usize,
    pub retained_store_bytes: usize,
    pub retained_state_bytes: usize,
    pub retained_delta_bytes: usize,
    pub retained_total_bytes: usize,
    pub pending_packet_clients: usize,
    pub pending_packets: usize,
    pub pending_logical_bytes: usize,
    pub pending_unique_packets: usize,
    pub pending_unique_bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityRuntimeMemory {
    pub server_entities: usize,
    pub active_entities: usize,
    pub background_entities: usize,
    pub dormant_entities: usize,
    pub indexed_entities: usize,
    pub observers: usize,
}

pub fn snapshot(world_w2: &W2Services, world: Option<&str>) -> Result<MemorySnapshot> {
    let world = world.context("name a World (there is no default World, like Vanilla)")?.to_owned();
    let storage = world_w2.storage_stats(&world)?;
    let entities = world_w2.loaded_entity_stats(&world)?.unwrap_or_default();
    let runtime = world_w2.loaded_server_entity_stats(&world)?.unwrap_or_default();
    let generation = world_w2.generation_manifest(&world)?;
    let generation = generation.as_ref().map(|manifest| WorldGenerationMemory {
        generated_plants: manifest.generated_plants.len(),
        generated_objects: manifest.generated_objects.len(),
        generated_creatures: manifest.generated_creatures.len(),
        dungeon_deferred_entities: manifest.dungeon_deferred_entities.len(),
        plant_distributions: manifest.plant_distributions.len(),
    }).unwrap_or_default();
    let assets = world_w2.root().assets();
    let captured_unix_millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    Ok(MemorySnapshot {
        captured_unix_millis,
        process_rss_bytes: process_resident_bytes(),
        asset_json_cache_entries: assets.json_cache_entries(),
        asset_json_cache_entry_limit: assets.maximum_json_cache_entries(),
        item_definitions: world_w2.root().item_count(),
        world,
        world_generation: generation,
        sectors: SectorMemory {
            persisted: storage.persisted_sectors,
            cached: storage.cached_sectors,
            pinned: storage.pinned_sectors,
            dirty: storage.dirty_sectors,
            estimated_cached_bytes: storage.estimated_cached_bytes,
            evictions: storage.evictions,
        },
        entity_wire: EntityWireMemory {
            entities: entities.entities,
            players: entities.players,
            client_owned: entities.client_owned,
            server_owned: entities.server_owned,
            retained_store_bytes: entities.retained_store_bytes,
            retained_state_bytes: entities.retained_state_bytes,
            retained_delta_bytes: entities.retained_delta_bytes,
            retained_total_bytes: entities.retained_total_bytes,
            pending_packet_clients: entities.pending_packet_clients,
            pending_packets: entities.pending_packets,
            pending_logical_bytes: entities.pending_packet_bytes,
            pending_unique_packets: entities.pending_unique_packets,
            pending_unique_bytes: entities.pending_unique_packet_bytes,
        },
        entity_runtime: EntityRuntimeMemory {
            server_entities: runtime.server_entities,
            active_entities: runtime.active_entities,
            background_entities: runtime.background_entities,
            dormant_entities: runtime.dormant_entities,
            indexed_entities: runtime.indexed_entities,
            observers: runtime.observers,
        },
    })
}

pub fn inspect_text(world_w2: &W2Services, world: Option<&str>) -> Result<String> {
    let value = snapshot(world_w2, world)?;
    let rss = value.process_rss_bytes.map(format_bytes).unwrap_or_else(|| "unavailable".to_owned());
    Ok(format!(
        "Memory: RSS {rss}; asset JSON cache {}/{} entries; sectors {} cached / {} persisted ({}) ; wire entities {} retaining {}; runtime entities {} (active {}, background {}, dormant {}); generated plants {}, objects {}, creatures {}",
        value.asset_json_cache_entries,
        value.asset_json_cache_entry_limit,
        value.sectors.cached,
        value.sectors.persisted,
        format_bytes(value.sectors.estimated_cached_bytes as u64),
        value.entity_wire.entities,
        format_bytes(value.entity_wire.retained_total_bytes as u64),
        value.entity_runtime.server_entities,
        value.entity_runtime.active_entities,
        value.entity_runtime.background_entities,
        value.entity_runtime.dormant_entities,
        value.world_generation.generated_plants,
        value.world_generation.generated_objects,
        value.world_generation.generated_creatures,
    ))
}

/// Console/root diagnostic dump. Player chat deliberately has no path to this
/// file-writing operation.
#[cfg(feature = "debug")]
pub fn dump(world_w2: &W2Services, world: Option<&str>) -> Result<PathBuf> {
    let value = snapshot(world_w2, world)?;
    let directory = PathBuf::from("reports").join("memory");
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("create memory report directory '{}'", directory.display()))?;
    let path = directory.join(format!("memory-{}.json", value.captured_unix_millis));
    let bytes = serde_json::to_vec_pretty(&value).context("serialize memory snapshot")?;
    std::fs::write(&path, bytes)
        .with_context(|| format!("write memory snapshot '{}'", path.display()))?;
    Ok(path)
}

/// Existing diagnostics entry point retained for `sysreport memory` and older
/// console plumbing.
pub fn print(_world_w1: &W1Services, world_w2: &W2Services) -> Result<()> {
    let value = snapshot(world_w2, None)?;
    tracing::info!(
        process_rss_bytes = value.process_rss_bytes.unwrap_or(0),
        asset_json_cache_entries = value.asset_json_cache_entries,
        asset_json_cache_limit = value.asset_json_cache_entry_limit,
        item_definitions = value.item_definitions,
        world = %value.world,
        cached_sectors = value.sectors.cached,
        cached_sector_bytes = value.sectors.estimated_cached_bytes,
        sector_evictions = value.sectors.evictions,
        wire_entities = value.entity_wire.entities,
        wire_retained_bytes = value.entity_wire.retained_total_bytes,
        wire_store_bytes = value.entity_wire.retained_store_bytes,
        wire_state_bytes = value.entity_wire.retained_state_bytes,
        wire_delta_bytes = value.entity_wire.retained_delta_bytes,
        pending_entity_clients = value.entity_wire.pending_packet_clients,
        pending_entity_packets = value.entity_wire.pending_packets,
        pending_entity_logical_bytes = value.entity_wire.pending_logical_bytes,
        pending_entity_unique_packets = value.entity_wire.pending_unique_packets,
        pending_entity_unique_bytes = value.entity_wire.pending_unique_bytes,
        server_entities = value.entity_runtime.server_entities,
        active_entities = value.entity_runtime.active_entities,
        background_entities = value.entity_runtime.background_entities,
        dormant_entities = value.entity_runtime.dormant_entities,
        generated_plants = value.world_generation.generated_plants,
        generated_objects = value.world_generation.generated_objects,
        generated_creatures = value.world_generation.generated_creatures,
        "memory ownership report"
    );
    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GIB { format!("{:.2} GiB", value / GIB) }
    else if value >= MIB { format!("{:.2} MiB", value / MIB) }
    else if value >= KIB { format!("{:.2} KiB", value / KIB) }
    else { format!("{bytes} B") }
}

fn process_resident_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
        return line.split_whitespace().nth(1)?.parse::<u64>().ok()?.checked_mul(1024);
    }
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        let pid = crate::runtime::process_id().to_string();
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", pid.as_str()])
            .output().ok()?;
        if !output.status.success() { return None; }
        let value = String::from_utf8(output.stdout).ok()?;
        return value.trim().parse::<u64>().ok()?.checked_mul(1024);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_formatter_is_human_readable() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
    }
}
