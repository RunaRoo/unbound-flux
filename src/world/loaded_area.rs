//! Vanilla's loaded area (WorldStorage sector metadata, WorldServer
//! signalRegion / regionActive).
//!
//! A sector (WorldSectorSize 32 tiles) is active while its time to live
//! (worldstorage.config `sectorTimeToLive`, random in [9, 11] s) has not run
//! out. Every tick, after the entities update, WorldServer:
//! 1. ticks WorldStorage: the generation queue entries and sector TTLs count
//!    down; a sector holding a keep-alive entity gets a fresh TTL, an expired
//!    one unloads;
//! 2. runs the generation queue: queued sectors become active;
//! 3. signals every client's monitoring regions padded by worldserver.config
//!    `playerActiveRegionPad`: those sectors get a fresh TTL, the inactive
//!    ones are queued (generationQueueTimeToLive 1 s).
//!
//! Flux generates a World whole, so "activating" a queued sector needs no
//! generation; it only becomes active on the next queue run, as in Vanilla.

use std::collections::{BTreeMap, BTreeSet};

use crate::game::WorldGeometry;

pub const SECTOR_SIZE: i32 = 32;

pub type Sector = (i32, i32);

#[derive(Debug, Clone, Copy)]
pub struct LoadedAreaConfig {
    pub sector_ttl: [f32; 2],
    pub generation_queue_ttl: f32,
    pub player_active_region_pad: [i32; 2],
}

impl Default for LoadedAreaConfig {
    fn default() -> Self {
        Self { sector_ttl: [9.0, 11.0], generation_queue_ttl: 1.0, player_active_region_pad: [50, 25] }
    }
}

impl LoadedAreaConfig {
    /// worldstorage.config and worldserver.config, Vanilla defaults when the
    /// assets lack a value.
    pub fn from_assets(storage: Option<&serde_json::Value>, server: Option<&serde_json::Value>) -> Self {
        let mut config = Self::default();
        if let Some(ttl) = storage.and_then(|s| s.get("sectorTimeToLive")).and_then(|v| v.as_array()) {
            if let (Some(a), Some(b)) = (ttl.first().and_then(|v| v.as_f64()), ttl.get(1).and_then(|v| v.as_f64())) {
                config.sector_ttl = [a as f32, b as f32];
            }
        }
        if let Some(ttl) = storage.and_then(|s| s.get("generationQueueTimeToLive")).and_then(|v| v.as_f64()) {
            config.generation_queue_ttl = ttl as f32;
        }
        if let Some(pad) = server.and_then(|s| s.get("playerActiveRegionPad")).and_then(|v| v.as_array()) {
            if let (Some(x), Some(y)) = (pad.first().and_then(|v| v.as_i64()), pad.get(1).and_then(|v| v.as_i64())) {
                config.player_active_region_pad = [x as i32, y as i32];
            }
        }
        config
    }
}

/// TileSectorArray::sectorFor, None outside the World vertically.
pub fn sector_for(geometry: WorldGeometry, position: [f32; 2]) -> Option<Sector> {
    let width = geometry.width() as i32;
    if width <= 0 || !position[0].is_finite() || !position[1].is_finite() { return None; }
    let x = (position[0].floor() as i64).rem_euclid(width as i64) as i32;
    let y = position[1].floor() as i64;
    if y < 0 || y >= geometry.height() as i64 { return None; }
    Some((x / SECTOR_SIZE, y as i32 / SECTOR_SIZE))
}

#[derive(Debug, Clone)]
pub struct LoadedArea {
    config: LoadedAreaConfig,
    geometry: WorldGeometry,
    /// Active sectors and their remaining time to live.
    sectors: BTreeMap<Sector, f32>,
    /// WorldStorage::m_generationQueue, in signal order (front = newest).
    queue: Vec<(Sector, f32)>,
    /// Bumped whenever the set of active sectors changes.
    revision: u64,
    /// Sectors that became loaded since the last `take_newly_loaded`
    /// (WorldGenerator::sectorLoadLevelChanged wakes their liquids).
    newly_loaded: Vec<Sector>,
}

impl LoadedArea {
    pub fn new(config: LoadedAreaConfig, geometry: WorldGeometry) -> Self {
        Self { config, geometry, sectors: BTreeMap::new(), queue: Vec::new(), revision: 0, newly_loaded: Vec::new() }
    }

    pub fn config(&self) -> LoadedAreaConfig { self.config }
    pub fn revision(&self) -> u64 { self.revision }
    pub fn active_sector_count(&self) -> usize { self.sectors.len() }

    /// Sectors loaded since the last call, as tile rectangles [x0, y0, x1, y1).
    pub fn take_newly_loaded(&mut self) -> Vec<[i32; 4]> {
        let height = self.geometry.height() as i32;
        std::mem::take(&mut self.newly_loaded).into_iter().map(|(x, y)| {
            [x * SECTOR_SIZE, y * SECTOR_SIZE, (x + 1) * SECTOR_SIZE, ((y + 1) * SECTOR_SIZE).min(height)]
        }).collect()
    }

    fn randomized_ttl(&self) -> f32 {
        let [a, b] = self.config.sector_ttl;
        a + (b - a) * crate::worldgen::random::process_f64() as f32
    }

    fn sectors_x(&self) -> i32 { (self.geometry.width() as i32 + SECTOR_SIZE - 1) / SECTOR_SIZE }
    fn sectors_y(&self) -> i32 { (self.geometry.height() as i32 + SECTOR_SIZE - 1) / SECTOR_SIZE }

    pub fn sector_for(&self, position: [f32; 2]) -> Option<Sector> { sector_for(self.geometry, position) }

    /// TileSectorArray::validSectorsFor of the integral rect
    /// [x_min, y_min, x_max, y_max) (yClampRect, then splitRect at the seam).
    pub fn sectors_for_region(&self, region: [i32; 4]) -> Vec<Sector> {
        let width = self.geometry.width() as i32;
        let height = self.geometry.height() as i32;
        let (y0, y1) = (region[1].clamp(0, height), region[3].clamp(0, height));
        if width <= 0 || y1 <= y0 || region[2] <= region[0] { return Vec::new(); }
        let mut spans = Vec::new();
        let span = region[2] as i64 - region[0] as i64;
        if span >= width as i64 {
            spans.push((0, width));
        } else {
            let x0 = (region[0] as i64).rem_euclid(width as i64) as i32;
            let x1 = x0 + span as i32;
            if x1 <= width { spans.push((x0, x1)); } else { spans.push((x0, width)); spans.push((0, x1 - width)); }
        }
        let mut sectors = Vec::new();
        for (x0, x1) in spans {
            for sx in (x0 / SECTOR_SIZE)..((x1 + SECTOR_SIZE - 1) / SECTOR_SIZE).min(self.sectors_x()) {
                for sy in (y0 / SECTOR_SIZE)..((y1 + SECTOR_SIZE - 1) / SECTOR_SIZE).min(self.sectors_y()) {
                    sectors.push((sx, sy));
                }
            }
        }
        sectors
    }

    pub fn sector_active(&self, sector: Sector) -> bool { self.sectors.contains_key(&sector) }

    pub fn sector_ttl(&self, sector: Sector) -> Option<f32> { self.sectors.get(&sector).copied() }

    /// WireProcessor::loadNetwork: every sector of a wire network that has
    /// a loaded sector is loaded, and all share the highest TTL among the
    /// sectors that were loaded, so the network lives or dies together.
    /// Returns whether the network is loaded.
    pub fn load_wire_network(&mut self, sectors: &BTreeSet<Sector>) -> bool {
        let Some(highest) = sectors.iter().filter_map(|sector| self.sector_ttl(*sector)).reduce(f32::max) else { return false; };
        for sector in sectors {
            if self.sectors.insert(*sector, highest).is_none() { self.revision += 1; }
        }
        true
    }

    /// WorldServer::regionActive.
    pub fn region_active(&self, region: [i32; 4]) -> bool {
        self.sectors_for_region(region).into_iter().all(|sector| self.sector_active(sector))
    }

    /// Whether an entity at this position is in a loaded sector (Vanilla: the
    /// entity exists in the EntityMap). Positions outside the World
    /// vertically belong to no sector and are not loaded.
    pub fn position_active(&self, position: [f32; 2]) -> bool {
        self.sector_for(position).is_some_and(|sector| self.sector_active(sector))
    }

    /// WorldServer::signalRegion: active sectors get a fresh TTL, the others
    /// are queued; true if the whole region is active.
    pub fn signal_region(&mut self, region: [i32; 4]) -> bool {
        let sectors = self.sectors_for_region(region);
        let mut all_active = true;
        for sector in sectors {
            let ttl = self.randomized_ttl();
            if let Some(current) = self.sectors.get_mut(&sector) {
                *current = ttl;
                continue;
            }
            all_active = false;
            let queue_ttl = self.config.generation_queue_ttl;
            self.queue.retain(|(queued, _)| *queued != sector);
            self.queue.insert(0, (sector, queue_ttl));
        }
        all_active
    }

    /// WorldServer::generateRegion / WorldStorage::activateSector: active at
    /// once (player start, dungeon placement).
    pub fn activate_region(&mut self, region: [i32; 4]) {
        for sector in self.sectors_for_region(region) {
            let ttl = self.randomized_ttl();
            if self.sectors.insert(sector, ttl).is_none() { self.revision += 1; self.newly_loaded.push(sector); }
            self.queue.retain(|(queued, _)| *queued != sector);
        }
    }

    /// WorldStorage::tick. `keep_alive` holds the sectors of keep-alive
    /// entities: they never unload. One that walked into a sector that is
    /// not loaded activates it (Vanilla loads the tiles it touches).
    /// `lost` is time an overloaded World skipped: sectors nobody looks at
    /// unload after `sectorTimeToLive` real seconds, so a planet's freshly
    /// placed dungeons do not keep it overloaded.
    /// Returns the sectors that unloaded.
    pub fn tick(&mut self, dt: f32, lost: f32, keep_alive: &BTreeSet<Sector>) -> Vec<Sector> {
        for sector in keep_alive {
            if !self.sectors.contains_key(sector) {
                let ttl = self.randomized_ttl();
                self.sectors.insert(*sector, ttl);
                self.revision += 1;
                self.newly_loaded.push(*sector);
            }
        }
        self.queue.retain_mut(|(_, ttl)| { *ttl -= dt; *ttl > 0.0 });
        let mut unloaded = Vec::new();
        let fresh: Vec<Sector> = self.sectors.iter_mut().filter_map(|(sector, ttl)| {
            *ttl -= dt + lost;
            (*ttl <= 0.0).then_some(*sector)
        }).collect();
        for sector in fresh {
            if keep_alive.contains(&sector) {
                let ttl = self.randomized_ttl();
                self.sectors.insert(sector, ttl);
            } else {
                self.sectors.remove(&sector);
                unloaded.push(sector);
            }
        }
        if !unloaded.is_empty() { self.revision += 1; }
        unloaded
    }

    /// WorldStorage::generateQueue: every queued sector becomes active.
    pub fn run_queue(&mut self) {
        if self.queue.is_empty() { return; }
        for (sector, _) in std::mem::take(&mut self.queue) {
            let ttl = self.randomized_ttl();
            if self.sectors.insert(sector, ttl).is_none() { self.revision += 1; self.newly_loaded.push(sector); }
        }
    }

    /// WorldServer::update's client pass: monitoring regions padded by
    /// playerActiveRegionPad.
    pub fn signal_client_regions(&mut self, regions: &[[i32; 4]]) {
        let [px, py] = self.config.player_active_region_pad;
        for region in regions {
            self.signal_region([region[0] - px, region[1] - py, region[2] + px, region[3] + py]);
        }
    }

    /// Shared read-only view for scripts.
    pub fn view(&self) -> LoadedAreaView {
        LoadedAreaView { geometry: self.geometry, sectors: self.sectors.keys().copied().collect(), all: false }
    }
}

/// What scripts see of the loaded area this tick.
#[derive(Debug, Clone, Default)]
pub struct LoadedAreaView {
    geometry: WorldGeometry,
    sectors: BTreeSet<Sector>,
    /// No loaded-area tracking (tests, rootless Worlds): all loaded.
    all: bool,
}

impl LoadedAreaView {
    pub fn everything() -> Self { Self { all: true, ..Self::default() } }

    /// The loaded sectors; None when everything counts as loaded.
    pub fn sectors(&self) -> Option<&BTreeSet<Sector>> { (!self.all).then_some(&self.sectors) }

    fn area(&self) -> LoadedArea {
        LoadedArea { config: LoadedAreaConfig::default(), geometry: self.geometry, sectors: BTreeMap::new(), queue: Vec::new(), revision: 0, newly_loaded: Vec::new() }
    }

    pub fn region_active(&self, region: [i32; 4]) -> bool {
        self.all || self.area().sectors_for_region(region).into_iter().all(|sector| self.sectors.contains(&sector))
    }

    pub fn position_active(&self, position: [f32; 2]) -> bool {
        self.all || sector_for(self.geometry, position).is_some_and(|sector| self.sectors.contains(&sector))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> LoadedArea { LoadedArea::new(LoadedAreaConfig::default(), WorldGeometry::new(1000, 600)) }

    #[test]
    fn signalled_sectors_activate_on_the_next_queue_run_and_expire() {
        let mut area = area();
        assert!(!area.signal_region([100, 100, 110, 110]));
        assert!(!area.region_active([100, 100, 110, 110]));
        area.run_queue();
        assert!(area.region_active([100, 100, 110, 110]));
        assert!(area.signal_region([100, 100, 110, 110]));
        let none = BTreeSet::new();
        assert!(area.tick(8.9, 0.0, &none).is_empty());
        assert_eq!(area.tick(2.2, 0.0, &none), vec![(3, 3)]);
        assert!(!area.region_active([100, 100, 110, 110]));
    }

    #[test]
    fn keep_alive_sectors_stay_and_queue_entries_expire() {
        let mut area = area();
        area.activate_region([0, 0, 1, 1]);
        let keep = BTreeSet::from([(0, 0), (5, 5)]);
        assert!(area.tick(12.0, 0.0, &keep).is_empty());
        assert!(area.sector_active((0, 0)));
        assert!(area.sector_active((5, 5)));
        area.signal_region([500, 500, 501, 501]);
        area.tick(1.5, 0.0, &keep);
        area.run_queue();
        assert!(!area.position_active([500.0, 500.0]));
    }

    #[test]
    fn wire_networks_share_the_highest_ttl_and_load_together() {
        let mut area = area();
        area.activate_region([0, 0, 1, 1]);
        area.tick(5.0, 0.0, &BTreeSet::new());
        area.activate_region([64, 0, 65, 1]);
        let fresh = area.sector_ttl((2, 0)).unwrap();
        assert!(area.load_wire_network(&BTreeSet::from([(0, 0), (2, 0), (9, 9)])));
        for sector in [(0, 0), (2, 0), (9, 9)] { assert_eq!(area.sector_ttl(sector), Some(fresh)); }
        assert!(!area.load_wire_network(&BTreeSet::from([(20, 1), (21, 1)])));
        assert!(!area.sector_active((20, 1)));
    }

    #[test]
    fn regions_wrap_at_the_seam_and_clamp_vertically() {
        let area = area();
        // Width 1000: sectors 0..=31, the last one 8 tiles wide.
        let mut sectors = area.sectors_for_region([990, -40, 1010, 10]);
        sectors.sort();
        assert_eq!(sectors, vec![(0, 0), (30, 0), (31, 0)]);
        assert_eq!(area.sector_for([-1.0, 5.0]), Some((31, 0)));
        assert_eq!(area.sector_for([5.0, 600.0]), None);
        assert_eq!(area.sectors_for_region([0, 0, 5000, 32]).len(), 32);
    }
}
