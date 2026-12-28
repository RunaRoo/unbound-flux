//! Live, asset-driven spawn cells. Content names and thresholds come from
//! spawning.config, biome spawnProfile and .spawntypes; Flux budgets work only.
use crate::{assets::star_json::StarJsonExt, entity::spawn::{SpawnArea, SpawnTypeDatabase, SpawnTypeDefinition},
    game::{TilePos, Vec2, WorldGeometry}, worldgen::{GeneratedCreatureDescriptor, random::{self, StaticPart}}};
use anyhow::{bail, Context, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Default)]
pub struct SpawnTile { pub collision: u8, pub biome: u8, pub background_empty: bool,
    pub liquid_level: f32, pub protected: bool }
pub trait SpawnGrid {
    fn tile(&mut self, position: TilePos) -> Result<SpawnTile>;
    fn collision(&mut self, position: TilePos) -> Result<u8> { Ok(self.tile(position)?.collision) }
}
#[derive(Clone)]
pub struct SpawnPolicy {
    size: i32, minimum_empty: usize, minimum_liquid: usize, minimum_surface: usize,
    minimum_ceiling: usize, minimum_air: usize, minimum_exposed: usize,
    surface_distance: i32, ceiling_distance: i32, surface_check: i32, ceiling_check: i32,
    liquid_level: f32, day_level: f32, resolution: f32, padding: f32,
    lifetime: u64, border: f32, pub active: bool,
}
impl SpawnPolicy {
    pub fn compile(config: &Value) -> Result<Self> {
        let integer = |key: &str| -> Result<i32> { config.get(key).with_context(|| format!("spawning.config.{key} missing"))?.star_i32() };
        let count = |key: &str| -> Result<usize> { usize::try_from(integer(key)?).with_context(|| format!("negative spawning.config.{key}")) };
        let number = |key: &str| -> Result<f32> { config.get(key).with_context(|| format!("spawning.config.{key} missing"))?.star_f32() };
        let lifetime = number("spawnCellLifetime")?;
        let policy = Self { size: integer("spawnCellSize")?, minimum_empty: count("spawnCellMinimumEmptyTiles")?,
            minimum_liquid: count("spawnCellMinimumLiquidTiles")?, minimum_surface: count("spawnCellMinimumNearSurfaceTiles")?,
            minimum_ceiling: count("spawnCellMinimumNearCeilingTiles")?, minimum_air: count("spawnCellMinimumAirTiles")?,
            minimum_exposed: count("spawnCellMinimumExposedTiles")?, surface_distance: integer("spawnCellNearSurfaceDistance")?,
            ceiling_distance: integer("spawnCellNearCeilingDistance")?, surface_check: integer("spawnSurfaceCheckDistance")?,
            ceiling_check: integer("spawnCeilingCheckDistance")?, liquid_level: number("minimumLiquidLevel")?,
            day_level: number("minimumDayLevel")?, resolution: number("spawnCheckResolution")?, padding: number("spawnProhibitedCheckPadding")?,
            lifetime: (f64::from(lifetime) * 60.0).ceil() as u64, border: number("windowActivationBorder")?,
            active: config.get("defaultActive").and_then(Value::as_bool).unwrap_or(true) };
        if !(1..=128).contains(&policy.size) || policy.surface_distance < 0 || policy.surface_distance > 128
            || policy.ceiling_distance < 0 || policy.ceiling_distance > 128 || policy.surface_check < 0
            || policy.surface_check > 128 || policy.ceiling_check < 0 || policy.ceiling_check > 128
            || !lifetime.is_finite() || lifetime <= 0.0 || !policy.resolution.is_finite() || policy.resolution <= 0.0
            || !policy.padding.is_finite() || policy.padding < 0.0 || !policy.border.is_finite() || policy.border < 0.0
            || policy.size as f32 / policy.resolution > 256.0
            || policy.padding > 128.0 || policy.border > 4096.0
            || !policy.liquid_level.is_finite() || !policy.day_level.is_finite() {
            bail!("invalid or excessive spawning.config dimensions / thresholds");
        }
        Ok(policy)
    }
}
#[derive(Default, Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all="camelCase")]
pub struct SpawnStats { pub cells_checked: u64, pub requested: u64, pub admitted: u64, pub rejected: u64, pub despawned: u64 }
pub struct LiveSpawner {
    pub policy: SpawnPolicy, profiles: BTreeMap<u8, Value>, seed: u64,
    active_cells: BTreeMap<TilePos, u64>, pending: BTreeSet<TilePos>, pending_steps: BTreeMap<TilePos, u64>,
    pub tracked: BTreeSet<i32>, pub stats: SpawnStats,
}
impl LiveSpawner {
    pub fn new(policy: SpawnPolicy, biomes: &Value, seed: u64) -> Result<Self> {
        let mut profiles = BTreeMap::new();
        for (index, biome) in biomes.as_array().context("WorldLayout.biomes must be an array")?.iter().enumerate() {
            let id = u8::try_from(index + 1).context("biome index exceeds Vanilla capacity")?;
            profiles.insert(id, biome.get("spawnProfile").cloned().unwrap_or_else(|| json!({})));
        }
        Ok(Self { policy, profiles, seed, active_cells: BTreeMap::new(), pending: BTreeSet::new(),
            pending_steps: BTreeMap::new(), tracked: BTreeSet::new(), stats: SpawnStats::default() })
    }
    /// Vanilla: Spawner::cellIndexForPosition + m_activeSpawnCells lookup
    /// (Spawner::update despawns entities outside active cells).
    pub fn active_at(&self, position: Vec2<f32>, geometry: WorldGeometry) -> bool {
        self.active_cells.contains_key(&TilePos::new(
            geometry.xwrap_f32(position.x).floor() as i32 / self.policy.size,
            position.y.floor() as i32 / self.policy.size))
    }
    /// `activate_windows` for square observers (centre, radius).
    pub fn activate(&mut self, observers: &[(Vec2<f32>, f32)], geometry: WorldGeometry, step: u64) {
        let windows = observers.iter().map(|(center, radius)| [center.x - radius, center.y - radius, center.x + radius, center.y + radius]).collect::<Vec<_>>();
        self.activate_windows(&windows, geometry, step);
    }

    /// Vanilla: Spawner::update / Spawner::activateRegion (cell lifetimes).
    /// `windows` are the client windows (`WorldClientState::window`,
    /// [xMin, yMin, xMax, yMax]); each is padded by `windowActivationBorder`
    /// and covered with spawn cells (Spawner::cellIndexesForRange).
    pub fn activate_windows(&mut self, windows: &[[f32; 4]], geometry: WorldGeometry, step: u64) {
        self.active_cells.retain(|_, until| *until >= step);
        let border = self.policy.border;
        let padded = windows.iter().map(|w| [w[0] - border, w[1] - border, w[2] + border, w[3] + border]).collect::<Vec<_>>();
        let visible = self.cells_for(&padded, geometry);
        self.pending.retain(|cell| visible.contains(cell));
        self.pending_steps.retain(|cell, _| self.pending.contains(cell));
        for cell in visible {
            if self.active_cells.contains_key(&cell) {
                self.active_cells.insert(cell, step.saturating_add(self.policy.lifetime));
            } else { self.pending.insert(cell); self.pending_steps.entry(cell).or_insert(step); }
        }
    }

    /// Vanilla: Spawner::activateEmptyRegion (WorldServer::addClient marks
    /// the region around the player start active without spawning in it).
    pub fn activate_empty_region(&mut self, region: [f32; 4], geometry: WorldGeometry, step: u64) {
        for cell in self.cells_for(&[region], geometry) {
            self.pending.remove(&cell);
            self.pending_steps.remove(&cell);
            self.active_cells.insert(cell, step.saturating_add(self.policy.lifetime));
        }
    }

    /// Vanilla: Spawner::update while inactive: newly covered cells still
    /// become active (no spawnInCell), so enabling spawning later does not
    /// fill the whole view at once.
    pub fn activate_pending_empty(&mut self, step: u64) {
        for cell in std::mem::take(&mut self.pending) {
            self.active_cells.insert(cell, step.saturating_add(self.policy.lifetime));
        }
        self.pending_steps.clear();
    }

    /// Spawner::cellIndexesForRange over already padded regions
    /// ([xMin, yMin, xMax, yMax]), x split at the wrap (splitRect).
    fn cells_for(&self, regions: &[[f32; 4]], geometry: WorldGeometry) -> BTreeSet<TilePos> {
        let size = self.policy.size;
        let cells_x = (geometry.width() as i32 + size - 1) / size;
        let cells_y = (geometry.height() as i32 + size - 1) / size;
        let width = geometry.width() as f32;
        let mut visible = BTreeSet::new();
        for window in regions {
            let (x_min, x_max) = (window[0], window[2]);
            let cy_min = ((window[1] / size as f32).floor() as i32).max(0);
            let cy_max = ((window[3] / size as f32).ceil() as i32).min(cells_y);
            // WorldGeometry::splitRect.
            let start = x_min.rem_euclid(width);
            let span = (x_max - x_min).min(width);
            let mut add_range = |lo: f32, hi: f32| {
                let lo = ((lo / size as f32).floor() as i32).max(0);
                let hi = ((hi / size as f32).ceil() as i32).min(cells_x);
                for cx in lo..hi { for cy in cy_min..cy_max { visible.insert(TilePos::new(cx, cy)); } }
            };
            add_range(start, (start + span).min(width));
            if start + span > width { add_range(0.0, start + span - width); }
        }
        visible
    }
    /// Vanilla: Spawner::spawnInCell for newly activated cells.
    pub fn plan<G: SpawnGrid>(
        &mut self, grid: &mut G, types: &SpawnTypeDatabase, geometry: WorldGeometry,
        step: u64, day_level: f32, observers: &[(Vec2<f32>, f32)], cell_budget: usize,
        entity_budget: usize, attempt_budget: usize,
        mut bounds: impl FnMut(&str, u64, &Value) -> Result<[f32; 4]>,
    ) -> Result<Vec<(GeneratedCreatureDescriptor, f32)>> {
        let mut cells = self.pending.iter().copied().collect::<Vec<_>>();
        cells.sort_by(|a, b| {
            let distance = |cell: &TilePos| observers.iter().map(|(center, _)| {
                let x = (cell.x * self.policy.size) as f32 + self.policy.size as f32 * 0.5;
                let y = (cell.y * self.policy.size) as f32 + self.policy.size as f32 * 0.5;
                geometry.diff_f32(x, center.x).powi(2) + (y - center.y).powi(2)
            }).fold(f32::INFINITY, f32::min);
            distance(a).total_cmp(&distance(b)).then_with(|| a.cmp(b))
        });
        let mut output = Vec::new();
        for cell in cells.into_iter().take(cell_budget) {
            if output.len() >= entity_budget { break; }
            let cell_start = output.len();
            let mut pending_bounds = false;
            // Vanilla: Spawner::spawnInCell always spawns whole groups. A
            // cell that does not fit this step's budget stays pending and is
            // retried with the same seed; the first cell of a step may
            // exceed the budget so a large cell can never starve.
            let mut over_budget = false;
            let (areas, exposed) = self.classify(grid, cell, geometry)?;
            let center = TilePos::new((cell.x * self.policy.size + self.policy.size / 2).min(geometry.width() as i32 - 1),
                (cell.y * self.policy.size + self.policy.size / 2).min(geometry.height() as i32 - 1));
            let biome = grid.tile(center)?.biome;
            if self.policy.active { if let Some(profile) = self.profiles.get(&biome) {
                for name in profile.get("spawnTypes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                    let Some(kind) = types.get(name) else { self.stats.rejected += 1; continue; };
                    if !compatible(kind, &areas, exposed, day_level >= self.policy.day_level) { continue; }
                    let seed = random::static_u64(&[StaticPart::U64(self.seed), StaticPart::I32(cell.x),
                        StaticPart::I32(cell.y), StaticPart::U64(*self.pending_steps.get(&cell).unwrap_or(&step)), StaticPart::Str(name)]);
                    if random::static_f32(&[StaticPart::U64(seed)]) >= kind.spawn_chance { continue; }
                    let variant_seed = random::static_u64(&[StaticPart::U64(kind.seed_mix), StaticPart::U64(self.seed)]);
                    let parameters = crate::entity::creature::merge(kind.monster_parameters.as_ref().clone(),
                        profile.get("monsterParameters").cloned().unwrap_or_else(|| json!({})));
                    let members = kind.deterministic_group_size(seed).max(0) as usize;
                    for member in 0..members {
                        if cell_start > 0 && output.len() >= entity_budget { over_budget = true; break; }
                        let Some(monster) = kind.select_monster(seed.wrapping_add(member as u64)) else { continue; };
                        let shape = match bounds(monster, variant_seed, &parameters) {
                            Ok(shape) => shape, Err(error) => {
                                if error.to_string().contains("CPS-PENDING-BOUNDS") { pending_bounds = true; }
                                else { self.stats.rejected += 1; }
                                continue; }
                        };
                        if let Some(position) = self.adjust(grid, cell, geometry, kind, shape, seed.wrapping_add(member as u64), attempt_budget)? {
                            let range = if day_level >= self.policy.day_level { kind.day_level_adjustment } else { kind.night_level_adjustment };
                            let adjustment = random::static_f32_range(range[0], range[1],
                                &[StaticPart::U64(seed), StaticPart::U64(member as u64), StaticPart::Str("Level")]);
                            output.push((GeneratedCreatureDescriptor { spawn_type: name.to_owned(), monster_type: monster.to_owned(),
                                seed: variant_seed, position: [position.x, position.y], parameters: parameters.clone() }, adjustment));
                        }
                    }
                }
            } }
            if over_budget { output.truncate(cell_start); break; }
            if pending_bounds { output.truncate(cell_start); continue; }
            self.pending.remove(&cell);
            self.pending_steps.remove(&cell);
            self.active_cells.insert(cell, step.saturating_add(self.policy.lifetime));
            self.stats.cells_checked += 1;
        }
        self.stats.requested += output.len() as u64;
        Ok(output)
    }
    /// Vanilla: Spawner::spawnParametersForCell.
    fn classify<G: SpawnGrid>(&self, grid: &mut G, cell: TilePos, geometry: WorldGeometry) -> Result<(Vec<SpawnArea>, bool)> {
        let mut counts = [0usize; 6];
        for x in cell.x * self.policy.size..((cell.x + 1) * self.policy.size).min(geometry.width() as i32) {
            for y in cell.y * self.policy.size..((cell.y + 1) * self.policy.size).min(geometry.height() as i32) {
                let tile = grid.tile(TilePos::new(x, y))?;
                if grid.collision(TilePos::new(x,y))? != 1 { continue; }
                counts[0] += 1; counts[1] += usize::from(tile.liquid_level > self.policy.liquid_level);
                counts[5] += usize::from(tile.background_empty);
                let mut surface = false; let mut ceiling = false;
                for distance in 1..=self.policy.surface_distance {
                    let c = grid.collision(TilePos::new(x, y - distance))?;
                    if c == 2 || c >= 4 { surface = true; break; }
                }
                if !surface { for distance in 1..=self.policy.ceiling_distance {
                    if grid.collision(TilePos::new(x, y + distance))? >= 4 { ceiling = true; break; }
                } }
                counts[if surface { 2 } else if ceiling { 3 } else { 4 }] += 1;
            }
        }
        let mut areas = Vec::new();
        for (index, threshold, area) in [(1, self.policy.minimum_liquid, SpawnArea::Liquid),
            (2, self.policy.minimum_surface, SpawnArea::Surface), (3, self.policy.minimum_ceiling, SpawnArea::Ceiling),
            (4, self.policy.minimum_air, SpawnArea::Air)] { if counts[index] > threshold { areas.push(area); } }
        if counts[0] < self.policy.minimum_empty { areas.push(SpawnArea::Solid); }
        Ok((areas, counts[5] >= self.policy.minimum_exposed))
    }
    /// Vanilla: Spawner::adjustSpawnRegion (every candidate, random order).
    fn adjust<G: SpawnGrid>(&self, grid: &mut G, cell: TilePos, geometry: WorldGeometry, kind: &SpawnTypeDefinition,
        shape: [f32; 4], seed: u64, attempts: usize) -> Result<Option<Vec2<f32>>> {
        let nx = (self.policy.size as f32 / self.policy.resolution).floor() as usize + 1;
        let total = nx.checked_mul(nx).context("spawn search size overflow")?;
        // A seeded permutation visits distinct candidates without allocating
        // and shuffling the entire search grid for each monster.
        let mut stride = (seed as usize % total).max(1);
        while gcd(stride, total) != 1 { stride += 1; }
        let start = (seed.rotate_left(29) as usize) % total;
        for attempt in 0..attempts.min(total) {
            let index = (start + attempt * stride) % total;
            let position = Vec2::new(geometry.xwrap_f32((cell.x * self.policy.size) as f32 + (index % nx) as f32 * self.policy.resolution),
                (cell.y * self.policy.size) as f32 + (index / nx) as f32 * self.policy.resolution);
            if self.position_valid(grid, geometry, position, kind, shape)? { return Ok(Some(position)); }
        }
        Ok(None)
    }
    /// Vanilla: Spawner::adjustSpawnRegion checkPosition.
    fn position_valid<G: SpawnGrid>(&self, grid: &mut G, geometry: WorldGeometry, position: Vec2<f32>, kind: &SpawnTypeDefinition, shape: [f32; 4]) -> Result<bool> {
        let [xmin, ymin, xmax, ymax] = [position.x + shape[0], position.y + shape[1], position.x + shape[2], position.y + shape[3]];
        // Vanilla: SpawnerWorld::isFreeSpace = !polyCollision(PolyF(area)),
        // DefaultCollisionSet = Null, Dynamic, Slippery, Block. Tiles outside
        // the World are Null, so such a spot is only valid for Solid spawns.
        let mut blocked = false;
        for x in xmin.floor() as i32..xmax.ceil() as i32 { for y in ymin.floor() as i32..ymax.ceil() as i32 {
            let tile = grid.tile(TilePos::new(geometry.xwrap_i32(x), y))?;
            blocked |= matches!(tile.collision, 0 | 3 | 4 | 5);
        } }
        if blocked { return Ok(kind.areas.contains(&SpawnArea::Solid)); }
        let center = TilePos::new(geometry.xwrap_i32(((xmin + xmax) * 0.5).floor() as i32), ((ymin + ymax) * 0.5).floor() as i32);
        if grid.tile(center)?.liquid_level >= self.policy.liquid_level { return Ok(kind.areas.contains(&SpawnArea::Liquid)); }
        for x in (xmin - self.policy.padding).floor() as i32..(xmax + self.policy.padding).ceil() as i32 {
            for y in (ymin - self.policy.padding).floor() as i32..(ymax + self.policy.padding).ceil() as i32 {
                if grid.tile(TilePos::new(geometry.xwrap_i32(x), y))?.protected { return Ok(false); }
            }
        }
        if kind.areas.contains(&SpawnArea::Air) { return Ok(true); }
        let x = center.x;
        if kind.areas.contains(&SpawnArea::Surface) { for distance in 0..=self.policy.surface_check {
            let c = grid.collision(TilePos::new(x, ymin.floor() as i32 - distance))?;
            if c == 2 || c >= 4 { return Ok(true); }
        } } else if kind.areas.contains(&SpawnArea::Ceiling) { for distance in 0..=self.policy.ceiling_check {
            if grid.collision(TilePos::new(x, ymax.floor() as i32 + distance))? >= 4 { return Ok(true); }
        } }
        Ok(false)
    }
}
/// Vanilla: SpawnParameters::compatible.
fn compatible(kind: &SpawnTypeDefinition, areas: &[SpawnArea], exposed: bool, day: bool) -> bool {
    kind.areas.iter().any(|area| areas.contains(area))
        && (kind.region.as_ref() == "all" || kind.region.as_ref() == if exposed { "exposed" } else { "enclosed" })
        && (kind.time.as_ref() == "all" || kind.time.as_ref() == if day { "day" } else { "night" })
}
pub fn day_level(epoch: f64, length: f32, transition: f32) -> f32 {
    let half_transition = transition * 0.5;
    let t = ((epoch + f64::from(half_transition * 0.5)).rem_euclid(f64::from(length))) as f32;
    if t < half_transition { (1.0 - (std::f32::consts::PI * t / half_transition).cos()) * 0.5 }
    else if t < length * 0.5 { 1.0 }
    else if t < length * 0.5 + half_transition { (1.0 + (std::f32::consts::PI * (t - length * 0.5) / half_transition).cos()) * 0.5 }
    else { 0.0 }
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 { let next = a % b; a = b; b = next; }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};
    fn config() -> Value {
        json!({"spawnCellSize":4,"spawnCellMinimumEmptyTiles":1,
            "spawnCellMinimumLiquidTiles":0,"spawnCellMinimumNearSurfaceTiles":0,
            "spawnCellMinimumNearCeilingTiles":0,"spawnCellMinimumAirTiles":0,
            "spawnCellMinimumExposedTiles":0,"spawnCellNearSurfaceDistance":2,
            "spawnCellNearCeilingDistance":2,"spawnSurfaceCheckDistance":2,
            "spawnCeilingCheckDistance":2,"minimumLiquidLevel":0.5,"minimumDayLevel":0.5,
            "spawnCheckResolution":0.5,"spawnProhibitedCheckPadding":0,
            "spawnCellLifetime":1,"windowActivationBorder":0,"defaultActive":true})
    }
    struct Grid { biome: u8, protected: bool, liquid: f32 }
    impl SpawnGrid for Grid {
        fn tile(&mut self, position: TilePos) -> Result<SpawnTile> {
            Ok(SpawnTile { collision: if position.y < 0 { 4 } else { 1 }, biome: self.biome,
                background_empty: true, protected: self.protected, liquid_level: self.liquid })
        }
    }
    fn types(area: &str, time: &str) -> SpawnTypeDatabase {
        let directory = std::env::temp_dir().join(format!("flux-live-types-{}-{}", crate::runtime::process_id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("_metadata"),br#"{"name":"live-spawn-test"}"#).unwrap();
        std::fs::write(directory.join("custom.spawntypes"), serde_json::to_vec(&json!([
            {"name":"modded-population","monsterType":"asset-only-animal","spawnChance":1,
             "groupSize":[5,5],"spawnParameters":{"areas":[area],"region":"exposed","time":time},
             "monsterParameters":{"custom":1},"seedMix":37,"dayLevelAdjustment":[2,2],"nightLevelAdjustment":[1,1]}])).unwrap()).unwrap();
        let assets = AssetDatabase::discover(&[directory.clone()], AssetDatabaseOptions::default()).unwrap();
        let types = SpawnTypeDatabase::compile(&assets).unwrap();
        assert_eq!(types.report().spawn_types, 1);
        std::fs::remove_dir_all(directory).unwrap(); types
    }
    fn spawner() -> LiveSpawner {
        LiveSpawner::new(SpawnPolicy::compile(&config()).unwrap(), &json!([
            {"spawnProfile":{}}, {"spawnProfile":{"spawnTypes":["modded-population"],"monsterParameters":{"custom":2}}}]), 37).unwrap()
    }
    /// Spawner::update activates the cells under the client window padded
    /// by windowActivationBorder: a wide window activates a wide cell rect.
    #[test]
    fn activation_covers_the_padded_client_window() {
        let geometry = WorldGeometry::new(64, 32);
        let mut spawner = spawner();
        let border = spawner.policy.border;
        spawner.activate_windows(&[[20.0 + border, 12.0 + border, 44.0 - border, 16.0 - border]], geometry, 1);
        let (xs, ys): (BTreeSet<i32>, BTreeSet<i32>) = spawner.pending.iter().map(|cell| (cell.x, cell.y)).unzip();
        assert_eq!(xs, (5..11).collect());
        assert_eq!(ys, (3..4).collect());
        // The window wraps around the World seam.
        let mut spawner = self::spawner();
        spawner.activate_windows(&[[60.0 + border, 12.0 + border, 68.0 - border, 16.0 - border]], geometry, 1);
        let xs: BTreeSet<i32> = spawner.pending.iter().map(|cell| cell.x).collect();
        assert_eq!(xs, [0, 15].into_iter().collect());
    }
    /// WorldServer::addClient -> Spawner::activateEmptyRegion: cells around
    /// the player start are active but spawn nothing; only cells outside it
    /// spawn when the window covers them.
    #[test]
    fn player_start_region_is_activated_empty() {
        let geometry = WorldGeometry::new(64, 32);
        let mut spawner = spawner(); let types = types("air","all");
        let mut grid = Grid { biome:2, protected:false, liquid:0.0 };
        spawner.activate_empty_region([8.0, 8.0, 16.0, 16.0], geometry, 1);
        let observers = [(Vec2::new(12.0, 12.0), 4.0)];
        spawner.activate(&observers, geometry, 1);
        assert!(spawner.pending.is_empty());
        assert!(spawner.plan(&mut grid,&types,geometry,1,1.0,&observers,16,64,128,|_,_,_|Ok([-0.2,-0.2,0.2,0.2])).unwrap().is_empty());
        // A wider window reaches cells outside the empty region.
        let wide = [(Vec2::new(12.0, 12.0), 8.0)];
        spawner.activate(&wide, geometry, 2);
        assert!(!spawner.pending.is_empty());
        assert!(spawner.pending.iter().all(|c| !(2..4).contains(&c.x) || !(2..4).contains(&c.y)));
        // Spawner::setActive(false): new cells still become active, empty.
        spawner.activate_pending_empty(2);
        assert!(spawner.pending.is_empty());
        assert!(spawner.plan(&mut grid,&types,geometry,3,1.0,&wide,64,64,128,|_,_,_|Ok([-0.2,-0.2,0.2,0.2])).unwrap().is_empty());
    }
    #[test]
    fn pending_native_bounds_retries_cell_without_duplicate_group() {
        let geometry = WorldGeometry::new(64,32); let observers = [(Vec2::new(12.0,12.0),1.0)];
        let mut spawner = spawner(); let types = types("air","all");
        let mut grid = Grid { biome:2, protected:false, liquid:0.0 };
        spawner.activate(&observers,geometry,1);
        let cell = *spawner.pending.iter().next().unwrap();
        spawner.pending.retain(|candidate| *candidate == cell);
        let requests = spawner.plan(&mut grid,&types,geometry,1,1.0,&observers,1,2,128,
            |_,_,_| anyhow::bail!("CPS-PENDING-BOUNDS")).unwrap();
        assert!(requests.is_empty());
        assert!(!spawner.pending.is_empty());
        let requests = spawner.plan(&mut grid,&types,geometry,2,1.0,&observers,1,2,128,
            |_,_,_| Ok([-0.2,-0.2,0.2,0.2])).unwrap();
        assert_eq!(requests.len(),5);
        assert!(spawner.plan(&mut grid,&types,geometry,3,1.0,&observers,1,2,128,
            |_,_,_| Ok([-0.2,-0.2,0.2,0.2])).unwrap().is_empty());
    }
    #[test]
    fn asset_only_population_obeys_work_budget_and_expires() {
        let geometry = WorldGeometry::new(64,32); let observers = [(Vec2::new(12.0,12.0),1.0)];
        let mut spawner = spawner(); let types = types("air","all");
        let mut grid = Grid { biome:2, protected:false, liquid:0.0 };
        spawner.activate(&observers,geometry,1);
        let requests = spawner.plan(&mut grid,&types,geometry,1,1.0,&observers,1,2,128,|_,_,_|Ok([-0.2,-0.2,0.2,0.2])).unwrap();
        // groupSize [5,5]: Vanilla spawns the whole group even past the step budget.
        assert_eq!(requests.len(),5); assert_eq!(spawner.stats.cells_checked,1);
        assert!(requests.iter().all(|(request,adjustment)| *adjustment==2.0 && request.monster_type == "asset-only-animal" && request.parameters["custom"] == 2));
        assert!(spawner.active_at(Vec2::new(requests[0].0.position[0],requests[0].0.position[1]),geometry));
        spawner.activate(&[],geometry,62);
        assert!(!spawner.active_at(Vec2::new(requests[0].0.position[0],requests[0].0.position[1]),geometry));
        spawner.activate(&observers,geometry,63); assert!(!spawner.pending.is_empty());
    }
    #[test]
    fn day_night_and_dungeon_protection_restrict_spawn() {
        let geometry = WorldGeometry::new(64,32); let observers = [(Vec2::new(12.0,12.0),1.0)];
        let types = types("air","night"); let mut grid = Grid { biome:2,protected:false,liquid:0.0 };
        let mut run = |day, protected| {
            grid.protected = protected; let mut spawner = spawner(); spawner.activate(&observers,geometry,1);
            spawner.plan(&mut grid,&types,geometry,1,day,&observers,1,2,128,|_,_,_|Ok([-0.2,-0.2,0.2,0.2])).unwrap()
        };
        assert!(run(1.0,false).is_empty()); assert!(run(0.0,true).is_empty());
        assert_eq!(run(0.0,false).len(),5);
    }
    #[test]
    fn liquid_area_admits_aquatic_asset() {
        let geometry = WorldGeometry::new(64,32); let observers = [(Vec2::new(12.0,12.0),1.0)];
        let mut spawner = spawner(); spawner.activate(&observers,geometry,1);
        let mut grid = Grid { biome:2,protected:false,liquid:1.0 };
        let requests=spawner.plan(&mut grid,&types("liquid","all"),geometry,1,1.0,&observers,1,2,128,|_,_,_|Ok([-0.2,-0.2,0.2,0.2])).unwrap();
        assert_eq!(requests.len(),5);
    }
    #[test]
    fn wrapped_cell_activation_includes_partial_last_cell() {
        let mut spawner = spawner(); let geometry = WorldGeometry::new(10,16);
        spawner.activate(&[(Vec2::new(9.0,8.0),3.0)],geometry,1);
        assert!(spawner.pending.contains(&TilePos::new(0,2)));
        assert!(spawner.pending.contains(&TilePos::new(1,2)));
        assert!(spawner.pending.contains(&TilePos::new(2,2)));
    }
    #[test]
    fn pathological_mod_search_rejected_and_sky_matches_reference_extrema() {
        let mut config = config(); config["spawnCheckResolution"] = json!(0.00001);
        assert!(SpawnPolicy::compile(&config).is_err());
        assert!((day_level(0.0,100.0,20.0)-0.5).abs()<0.00001);
        assert_eq!(day_level(25.0,100.0,20.0),1.0);
        assert_eq!(day_level(75.0,100.0,20.0),0.0);
    }
}
