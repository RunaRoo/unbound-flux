use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorldTopology {
    #[default]
    Cyclic,
    Barriered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldBackend {
    Rust,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldSectorInfo {
    pub x: i32,
    pub y: i32,
    pub load_level: u8,
    pub generation_level: u8,
    pub time_to_live: Option<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldInfo {
    pub world: String,
    pub backend: WorldBackend,
    pub actor_loaded: bool,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    pub topology: WorldTopology,
    pub protected_dungeon_ids: Vec<u16>,
    pub spawn: [f32; 2],
    pub respawn_in_world: bool,
    pub clock_scale: f32,
    pub epoch_time: f64,
    pub loaded_sectors: Vec<WorldSectorInfo>,
    pub persisted_sectors: usize,
}


#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherState {
    pub world: String,
    pub weather: String,
    pub locked: bool,
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldMutationResult {
    pub info: WorldInfo,
    pub backend: WorldBackend,
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileProtectionInfo {
    pub world: String,
    pub position: [i32; 2],
    pub dungeon_id: u16,
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionMutationResult {
    pub world: String,
    pub dungeon_id: u16,
    pub protected: bool,
    pub affected_tiles: usize,
    pub affected_sectors: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldStorageStats {
    pub world: String,
    pub backend: WorldBackend,
    pub persisted_sectors: usize,
    pub cached_sectors: usize,
    pub pinned_sectors: usize,
    pub dirty_sectors: usize,
    pub metadata_dirty: bool,
    pub estimated_cached_bytes: usize,
    pub evictions: u64,
    #[serde(default)]
    pub global_writeback: Option<crate::world::writeback::WriteBackStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldPhaseStats {
    pub phase: String,
    pub calls: u64,
    pub total_milliseconds: f64,
    pub average_milliseconds: f64,
    pub maximum_milliseconds: f64,
    /// Duration of this phase in the most recently completed simulation tick.
    pub last_milliseconds: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldPerformanceStats {
    pub world: String,
    pub backend: WorldBackend,
    pub world_step: u64,
    pub attached_clients: usize,
    pub target_tps: f64,
    pub measured_tick_steps: u64,
    pub last_tick_milliseconds: f64,
    pub average_tick_milliseconds: f64,
    pub p95_tick_milliseconds: f64,
    pub p99_tick_milliseconds: f64,
    pub maximum_tick_milliseconds: f64,
    pub last_tick_utilisation: f64,
    pub average_tick_utilisation: f64,
    pub p95_tick_utilisation: f64,
    pub p99_tick_utilisation: f64,
    pub maximum_tick_utilisation: f64,
    /// Actor scheduler delay observed immediately before the last due tick.
    pub last_scheduler_lag_milliseconds: f64,
    pub maximum_scheduler_lag_milliseconds: f64,
    pub catchup_ticks: u64,
    pub catchup_limit_hits: u64,
    /// Tick debt deliberately discarded after the bounded catch-up limit.
    pub dropped_tick_debt: u64,
    pub stall_count: u64,
    pub queue_capacity: usize,
    pub queue_depth: usize,
    pub queue_high_water: usize,
    pub processed_commands: u64,
    pub command_errors: u64,
    pub average_command_milliseconds: f64,
    pub maximum_command_milliseconds: f64,
    pub uptime_seconds: f64,
    pub tile_mutations: u64,
    pub sector_loads: u64,
    pub sector_cache_hits: u64,
    pub sector_cache_misses: u64,
    pub storage_flushes: u64,
    pub persisted_sector_writes: u64,
    pub entities: usize,
    pub player_entities: usize,
    pub entity_create_events: u64,
    pub entity_update_events: u64,
    pub entity_destroy_events: u64,
    pub entity_rejected_events: u64,
    pub phases: Vec<WorldPhaseStats>,
    /// TickTracing breakdown (feature `reporter`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_trace: Option<crate::world::tick_trace::TickTraceReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldStats {
    pub info: WorldInfo,
    pub storage: WorldStorageStats,
    /// Absent for stored Rust Worlds that have not activated their actor yet.
    pub performance: Option<WorldPerformanceStats>,
}
