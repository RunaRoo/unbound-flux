use crate::game::{EntityId, SectorPos, TilePos, Vec2, WorldGeometry, WORLD_SECTOR_SIZE};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct EntitySpatialIndex {
    by_sector: BTreeMap<SectorPos, BTreeSet<EntityId>>,
    entity_sector: BTreeMap<EntityId, SectorPos>,
}

impl EntitySpatialIndex {
    pub fn insert(&mut self, entity: EntityId, position: Vec2<f32>, geometry: WorldGeometry) {
        let sector = sector_for_position(position, geometry);
        self.entity_sector.insert(entity, sector);
        self.by_sector.entry(sector).or_default().insert(entity);
    }

    pub fn update(&mut self, entity: EntityId, position: Vec2<f32>, geometry: WorldGeometry) {
        let sector = sector_for_position(position, geometry);
        if self.entity_sector.get(&entity).copied() == Some(sector) {
            return;
        }
        self.remove(entity);
        self.entity_sector.insert(entity, sector);
        self.by_sector.entry(sector).or_default().insert(entity);
    }

    pub fn remove(&mut self, entity: EntityId) {
        let Some(sector) = self.entity_sector.remove(&entity) else { return; };
        if let Some(entities) = self.by_sector.get_mut(&sector) {
            entities.remove(&entity);
            if entities.is_empty() {
                self.by_sector.remove(&sector);
            }
        }
    }

    pub fn sector_of(&self, entity: EntityId) -> Option<SectorPos> {
        self.entity_sector.get(&entity).copied()
    }

    pub fn query_radius(
        &self,
        center: Vec2<f32>,
        radius: f32,
        geometry: WorldGeometry,
    ) -> BTreeSet<EntityId> {
        if radius < 0.0 || !radius.is_finite() { return BTreeSet::new(); }
        self.query_rect([center.x - radius, center.y - radius, center.x + radius, center.y + radius], geometry)
    }

    /// Entities in the sectors a rect [xMin, yMin, xMax, yMax] touches; the
    /// rect may cross the world's x seam.
    pub fn query_rect(&self, rect: [f32; 4], geometry: WorldGeometry) -> BTreeSet<EntityId> {
        let mut result = BTreeSet::new();
        if geometry.is_null() || rect.iter().any(|edge| !edge.is_finite()) || rect[2] < rect[0] {
            return result;
        }
        let min_y = rect[1].floor().max(0.0) as i32;
        let max_y = rect[3].ceil().min(geometry.height().saturating_sub(1) as f32) as i32;
        for sy in min_y.div_euclid(WORLD_SECTOR_SIZE)..=max_y.div_euclid(WORLD_SECTOR_SIZE) {
            for sx in geometry.sector_columns(rect[0].floor() as i32, rect[2].ceil() as i32) {
                if let Some(entities) = self.by_sector.get(&SectorPos::new(sx, sy)) {
                    result.extend(entities.iter().copied());
                }
            }
        }
        result
    }

    pub fn len(&self) -> usize { self.entity_sector.len() }
}

fn sector_for_position(position: Vec2<f32>, geometry: WorldGeometry) -> SectorPos {
    let tile = TilePos::new(
        geometry.xwrap_f32(position.x).floor() as i32,
        geometry.yclamp_f32(position.y).floor() as i32,
    );
    WorldGeometry::tile_to_sector(tile)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_radius_query_crosses_world_seam() {
        let geometry = WorldGeometry::new(512, 256);
        let mut index = EntitySpatialIndex::default();
        index.insert(EntityId(1), Vec2::new(510.0, 80.0), geometry);
        assert!(index.query_radius(Vec2::new(2.0, 80.0), 8.0, geometry).contains(&EntityId(1)));
    }
}
