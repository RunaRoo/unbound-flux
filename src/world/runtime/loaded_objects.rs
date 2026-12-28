//! Which Objects and Plants stand in loaded sectors.
//!
//! Vanilla's World holds only the entities of loaded sectors; Flux keeps a
//! planet's Objects and Plants all registered. The passes that Vanilla runs over its
//! entities (Object::update, the DamageManager) go over this list, so their
//! cost follows what is near the players, not the size of the planet.

use super::*;
use super::scripted_objects::CONTAINER_SCRIPT_KEY;
use crate::world::loaded_area::{LoadedAreaView, Sector};
use std::collections::HashMap;

/// Entities that never move, by sector: Objects and containers under their
/// `scripted_objects` keys, or Plants under their entity ids.
#[derive(Default)]
pub(super) struct SectorIndex {
    sectors: HashMap<u64, Option<Sector>>,
    by_sector: BTreeMap<Sector, BTreeSet<u64>>,
    /// The last answer and the loaded area it was for.
    loaded: Option<(Arc<LoadedAreaView>, Arc<[u64]>)>,
}

impl SectorIndex {
    fn insert(&mut self, key: u64, sector: Option<Sector>) {
        self.remove(key);
        self.loaded = None;
        self.sectors.insert(key, sector);
        if let Some(sector) = sector { self.by_sector.entry(sector).or_default().insert(key); }
    }

    fn remove(&mut self, key: u64) {
        let Some(sector) = self.sectors.remove(&key) else { return; };
        self.loaded = None;
        let Some(sector) = sector else { return; };
        if let Some(keys) = self.by_sector.get_mut(&sector) {
            keys.remove(&key);
            if keys.is_empty() { self.by_sector.remove(&sector); }
        }
    }

    /// Ascending, as the registries are.
    fn loaded(&mut self, view: &Arc<LoadedAreaView>) -> Arc<[u64]> {
        if let Some((of, keys)) = self.loaded.as_ref() {
            if Arc::ptr_eq(of, view) { return keys.clone(); }
        }
        let keys = Arc::<[u64]>::from(self.within(view));
        self.loaded = Some((view.clone(), keys.clone()));
        keys
    }

    fn within(&self, view: &LoadedAreaView) -> Vec<u64> {
        let mut keys = match view.sectors() {
            Some(sectors) => sectors.iter().filter_map(|sector| self.by_sector.get(sector)).flatten().copied().collect::<Vec<_>>(),
            None => self.sectors.keys().copied().collect(),
        };
        keys.sort_unstable();
        keys
    }
}

impl RustWorldRuntime {
    fn object_sector(&self, handle: EntityHandle) -> Option<Sector> {
        let geometry = self.storage.as_ref()?.metadata.geometry;
        let position = self.server_entities.entity_position(handle.id)?;
        crate::world::loaded_area::sector_for(geometry, [position.x, position.y])
    }

    fn plant_sector(&self, entity_id: i32) -> Option<Sector> {
        let position = self.plants.get(&entity_id)?.tile_position;
        crate::world::loaded_area::sector_for(self.storage.as_ref()?.metadata.geometry, [position.x as f32, position.y as f32])
    }

    /// Call after `plants` gained this Plant.
    pub(super) fn plant_placed(&mut self, entity_id: i32) {
        let sector = self.plant_sector(entity_id);
        if let Some(placed) = self.placed_plants.as_mut() { placed.insert(entity_id as u32 as u64, sector); }
    }

    pub(super) fn plant_gone(&mut self, entity_id: i32) {
        if let Some(placed) = self.placed_plants.as_mut() { placed.remove(entity_id as u32 as u64); }
        self.gameplay_object_revision = self.gameplay_object_revision.wrapping_add(1);
    }

    /// `loaded_objects` for a shared borrow.
    pub(super) fn objects_within(&self, view: &LoadedAreaView) -> Vec<u64> {
        match self.placed_objects.as_ref() {
            Some(placed) => placed.within(view),
            None => self.index_objects().within(view),
        }
    }

    /// Entity ids of the Plants in loaded sectors.
    pub(super) fn plants_within(&self, view: &LoadedAreaView) -> Vec<i32> {
        let keys = match self.placed_plants.as_ref() {
            Some(placed) => placed.within(view),
            None => self.index_plants().within(view),
        };
        keys.into_iter().map(|key| key as u32 as i32).collect()
    }

    fn index_objects(&self) -> SectorIndex {
        let mut placed = SectorIndex::default();
        for (id, handle) in &self.object_handles { placed.insert(*id, self.object_sector(*handle)); }
        for (id, handle) in &self.container_handles { placed.insert(CONTAINER_SCRIPT_KEY | id, self.object_sector(*handle)); }
        placed
    }

    fn index_plants(&self) -> SectorIndex {
        let mut placed = SectorIndex::default();
        for entity_id in self.plants.keys() { placed.insert(*entity_id as u32 as u64, self.plant_sector(*entity_id)); }
        placed
    }

    /// Call after `object_handles` / `container_handles` gained this key.
    pub(super) fn object_placed(&mut self, key: u64, handle: EntityHandle) {
        let sector = self.object_sector(handle);
        if let Some(placed) = self.placed_objects.as_mut() { placed.insert(key, sector); }
    }

    pub(super) fn object_gone(&mut self, key: u64) {
        if let Some(placed) = self.placed_objects.as_mut() { placed.remove(key); }
    }

    /// Objects (by id) and containers (`CONTAINER_SCRIPT_KEY | id`) in loaded
    /// sectors, ascending; all of them for a World without a loaded area.
    pub(super) fn loaded_objects(&mut self) -> Arc<[u64]> {
        if self.placed_plants.is_none() { self.placed_plants = Some(self.index_plants()); }
        let mut placed = self.placed_objects.take().unwrap_or_else(|| self.index_objects());
        let keys = placed.loaded(&self.loaded_area_view);
        self.placed_objects = Some(placed);
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::loaded_area::{LoadedArea, LoadedAreaConfig};

    #[test]
    fn lists_objects_of_loaded_sectors_and_follows_changes() {
        let mut area = LoadedArea::new(LoadedAreaConfig::default(), WorldGeometry::new(1000, 600));
        area.activate_region([0, 0, 32, 32]);
        let view = Arc::new(area.view());
        let mut placed = SectorIndex::default();
        placed.insert(7, Some((0, 0)));
        placed.insert(3, Some((0, 0)));
        placed.insert(4, Some((9, 9)));
        placed.insert(5, None);
        assert_eq!(&*placed.loaded(&view), &[3, 7]);
        placed.remove(3);
        assert_eq!(&*placed.loaded(&view), &[7]);
        area.activate_region([9 * 32, 9 * 32, 10 * 32, 10 * 32]);
        assert_eq!(&*placed.loaded(&Arc::new(area.view())), &[4, 7]);
        assert_eq!(&*placed.loaded(&Arc::new(LoadedAreaView::everything())), &[4, 5, 7]);
    }
}
