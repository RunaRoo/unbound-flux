use crate::game::{SectorPos, TilePos, WORLD_SECTOR_SIZE};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::mem::size_of;

pub const TILES_PER_SECTOR: usize = (WORLD_SECTOR_SIZE as usize) * (WORLD_SECTOR_SIZE as usize);

/// Exact persistent, commonly-read tile state represented by W2.
///
/// The layout deliberately mirrors Vanilla's scalar tile fields while leaving
/// transient collision polygons and sparse optional state outside the dense
/// array. The record remains exactly 20 bytes on every supported target.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DenseTile {
    pub foreground_material: u16,
    pub background_material: u16,
    pub foreground_mod: u16,
    pub background_mod: u16,
    pub dungeon_id: u16,
    pub foreground_hue: u8,
    pub foreground_mod_hue: u8,
    pub foreground_color: u8,
    pub background_hue: u8,
    pub background_mod_hue: u8,
    pub background_color: u8,
    pub collision: u8,
    pub block_biome: u8,
    pub environment_biome: u8,
    /// Bit 0 is Vanilla's biome-transition flag. Remaining bits are reserved.
    pub flags: u8,
}

const _: () = assert!(size_of::<DenseTile>() == 20);

impl Default for DenseTile {
    fn default() -> Self {
        Self {
            foreground_material: u16::MAX,
            background_material: u16::MAX,
            foreground_mod: u16::MAX,
            background_mod: u16::MAX,
            dungeon_id: u16::MAX,
            foreground_hue: 0,
            foreground_mod_hue: 0,
            foreground_color: 0,
            background_hue: 0,
            background_mod_hue: 0,
            background_color: 0,
            collision: 1,
            block_biome: 0,
            environment_biome: 0,
            flags: 0,
        }
    }
}

impl DenseTile {
    pub const BIOME_TRANSITION: u8 = 1 << 0;

    pub fn biome_transition(self) -> bool {
        self.flags & Self::BIOME_TRANSITION != 0
    }

    pub fn set_biome_transition(&mut self, value: bool) {
        if value {
            self.flags |= Self::BIOME_TRANSITION;
        } else {
            self.flags &= !Self::BIOME_TRANSITION;
        }
    }
}

/// Exact Vanilla `LiquidStore` values. Empty liquids are omitted from the
/// sparse overlay unless source/pressure state requires preservation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LiquidState {
    pub liquid_id: u8,
    pub source: bool,
    pub level: f32,
    pub pressure: f32,
}

impl LiquidState {
    pub fn is_empty(self) -> bool {
        self.liquid_id == 0 && !self.source && self.level == 0.0 && self.pressure == 0.0
    }
}

/// Exact serialised `TileDamageStatus` state. `damage_effect_percentage` is a
/// derived value in Vanilla and is intentionally not persisted here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TileDamageState {
    pub damage_percentage: f32,
    pub damage_effect_time_factor: f32,
    pub source_x: f32,
    pub source_y: f32,
    pub damage_type: u8,
    pub harvested: bool,
}

impl TileDamageState {
    pub const fn healthy() -> Self {
        Self {
            damage_percentage: 0.0,
            damage_effect_time_factor: 0.0,
            source_x: 0.0,
            source_y: 0.0,
            damage_type: 0,
            harvested: false,
        }
    }

    pub fn is_healthy(self) -> bool { self.damage_percentage <= 0.0 }
    pub fn is_damaged(self) -> bool { self.damage_percentage > 0.0 }
    pub fn is_dead(self) -> bool { self.damage_percentage >= 1.0 && self.damage_type != 0 }

    pub fn apply_damage(
        &mut self,
        profile: crate::root::MaterialDamageProfile,
        source: crate::game::Vec2<f32>,
        damage: crate::world::tile_protocol::TileDamage,
    ) {
        let percentage_delta = profile.damage_fraction(damage.damage_type, damage.amount);
        self.damage_percentage = (self.damage_percentage + percentage_delta).min(1.0);
        self.harvested = damage.harvest_level >= profile.required_harvest_level();
        self.source_x = source.x;
        self.source_y = source.y;
        self.damage_type = damage.damage_type as u8;
        if percentage_delta > 0.0 {
            self.damage_effect_time_factor = profile.maximum_effect_time();
        }
    }

    pub fn recover(&mut self, profile: crate::root::MaterialDamageProfile, dt: f32) {
        if self.is_healthy() || self.is_dead() || !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let health = profile.total_health();
        self.damage_percentage -= profile.recovery_per_second() * dt / health;
        self.damage_effect_time_factor -= dt;
        if self.damage_percentage <= 0.0 {
            *self = Self::healthy();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileRoot {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SparseEntry<T> {
    pub index: u16,
    pub value: T,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactSector {
    pub position: SectorPos,
    pub generation_level: u8,
    pub load_level: u8,
    pub time_to_live: Option<f32>,
    #[serde(with = "dense_tiles_serde")]
    pub tiles: Box<[DenseTile; TILES_PER_SECTOR]>,
    pub liquids: Vec<SparseEntry<LiquidState>>,
    pub foreground_damage: Vec<SparseEntry<TileDamageState>>,
    pub background_damage: Vec<SparseEntry<TileDamageState>>,
    pub roots: Vec<SparseEntry<TileRoot>>,
    #[serde(skip, default)]
    dirty: [u64; TILES_PER_SECTOR / 64],
}

impl CompactSector {
    pub fn new(position: SectorPos) -> Self {
        Self {
            position,
            generation_level: 0,
            load_level: 0,
            time_to_live: None,
            tiles: Box::new([DenseTile::default(); TILES_PER_SECTOR]),
            liquids: Vec::new(),
            foreground_damage: Vec::new(),
            background_damage: Vec::new(),
            roots: Vec::new(),
            dirty: [0; TILES_PER_SECTOR / 64],
        }
    }

    pub fn local_index(local: TilePos) -> Result<u16> {
        if !(0..WORLD_SECTOR_SIZE).contains(&local.x)
            || !(0..WORLD_SECTOR_SIZE).contains(&local.y)
        {
            bail!(
                "local tile ({}, {}) is outside a {}x{} sector",
                local.x,
                local.y,
                WORLD_SECTOR_SIZE,
                WORLD_SECTOR_SIZE
            );
        }
        Ok((local.y as u16) * (WORLD_SECTOR_SIZE as u16) + local.x as u16)
    }

    pub fn tile(&self, index: u16) -> Result<&DenseTile> {
        self.tiles
            .get(index as usize)
            .ok_or_else(|| anyhow::anyhow!("tile index {index} outside sector"))
    }

    pub fn set_tile(&mut self, index: u16, tile: DenseTile) -> Result<()> {
        let slot = self
            .tiles
            .get_mut(index as usize)
            .ok_or_else(|| anyhow::anyhow!("tile index {index} outside sector"))?;
        *slot = tile;
        self.mark_dirty(index)
    }

    pub fn set_liquid(&mut self, index: u16, value: Option<LiquidState>) -> Result<()> {
        checked_index(index)?;
        sparse_set(&mut self.liquids, index, value.filter(|value| !value.is_empty()));
        self.mark_dirty(index)
    }

    pub fn set_foreground_damage(
        &mut self,
        index: u16,
        value: Option<TileDamageState>,
    ) -> Result<()> {
        checked_index(index)?;
        sparse_set(
            &mut self.foreground_damage,
            index,
            value.filter(|value| !value.is_healthy()),
        );
        self.mark_dirty(index)
    }

    pub fn set_background_damage(
        &mut self,
        index: u16,
        value: Option<TileDamageState>,
    ) -> Result<()> {
        checked_index(index)?;
        sparse_set(
            &mut self.background_damage,
            index,
            value.filter(|value| !value.is_healthy()),
        );
        self.mark_dirty(index)
    }

    pub fn set_root(&mut self, index: u16, value: Option<TileRoot>) -> Result<()> {
        checked_index(index)?;
        sparse_set(&mut self.roots, index, value);
        self.mark_dirty(index)
    }

    pub fn liquid(&self, index: u16) -> Option<LiquidState> {
        sparse_get(&self.liquids, index).copied()
    }

    pub fn foreground_damage(&self, index: u16) -> Option<TileDamageState> {
        sparse_get(&self.foreground_damage, index).copied()
    }

    pub fn background_damage(&self, index: u16) -> Option<TileDamageState> {
        sparse_get(&self.background_damage, index).copied()
    }

    pub fn root(&self, index: u16) -> Option<TileRoot> {
        sparse_get(&self.roots, index).copied()
    }

    pub fn is_dirty(&self, index: u16) -> bool {
        let i = index as usize;
        i < TILES_PER_SECTOR && (self.dirty[i / 64] & (1u64 << (i % 64))) != 0
    }

    pub fn clear_dirty(&mut self) {
        self.dirty.fill(0);
    }

    pub fn dirty_words(&self) -> &[u64; TILES_PER_SECTOR / 64] {
        &self.dirty
    }

    pub fn restore_dirty_words(&mut self, words: [u64; TILES_PER_SECTOR / 64]) {
        self.dirty = words;
    }

    pub fn dirty_count(&self) -> usize {
        self.dirty
            .iter()
            .map(|word| word.count_ones() as usize)
            .sum()
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(time_to_live) = self.time_to_live {
            if !time_to_live.is_finite() || time_to_live < 0.0 {
                bail!("sector time-to-live must be finite and non-negative");
            }
        }
        validate_sparse(&self.liquids, "liquid", |value| {
            value.level.is_finite()
                && value.pressure.is_finite()
                && !value.is_empty()
        })?;
        validate_sparse(&self.foreground_damage, "foreground damage", |value| {
            damage_is_finite(*value) && !value.is_healthy()
        })?;
        validate_sparse(&self.background_damage, "background damage", |value| {
            damage_is_finite(*value) && !value.is_healthy()
        })?;
        validate_sparse(&self.roots, "tile root", |_| true)?;
        Ok(())
    }

    pub fn estimated_heap_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of::<DenseTile>() * TILES_PER_SECTOR
            + self.liquids.capacity() * size_of::<SparseEntry<LiquidState>>()
            + self.foreground_damage.capacity()
                * size_of::<SparseEntry<TileDamageState>>()
            + self.background_damage.capacity()
                * size_of::<SparseEntry<TileDamageState>>()
            + self.roots.capacity() * size_of::<SparseEntry<TileRoot>>()
    }

    fn mark_dirty(&mut self, index: u16) -> Result<()> {
        checked_index(index)?;
        let i = index as usize;
        self.dirty[i / 64] |= 1u64 << (i % 64);
        Ok(())
    }
}

fn checked_index(index: u16) -> Result<()> {
    if index as usize >= TILES_PER_SECTOR {
        bail!("tile index {index} outside sector");
    }
    Ok(())
}

fn damage_is_finite(value: TileDamageState) -> bool {
    value.damage_percentage.is_finite()
        && value.damage_effect_time_factor.is_finite()
        && value.source_x.is_finite()
        && value.source_y.is_finite()
}

fn validate_sparse<T>(
    entries: &[SparseEntry<T>],
    label: &str,
    value_is_valid: impl Fn(&T) -> bool,
) -> Result<()> {
    let mut previous = None;
    for entry in entries {
        checked_index(entry.index)?;
        if previous.is_some_and(|index| entry.index <= index) {
            bail!("{label} entries must be strictly ordered without duplicates");
        }
        if !value_is_valid(&entry.value) {
            bail!("{label} entry {} contains invalid or redundant state", entry.index);
        }
        previous = Some(entry.index);
    }
    Ok(())
}

fn sparse_get<T>(entries: &[SparseEntry<T>], index: u16) -> Option<&T> {
    entries
        .binary_search_by_key(&index, |entry| entry.index)
        .ok()
        .map(|position| &entries[position].value)
}

fn sparse_set<T>(entries: &mut Vec<SparseEntry<T>>, index: u16, value: Option<T>) {
    match entries.binary_search_by_key(&index, |entry| entry.index) {
        Ok(position) => match value {
            Some(value) => entries[position].value = value,
            None => {
                entries.remove(position);
            }
        },
        Err(position) => {
            if let Some(value) = value {
                entries.insert(position, SparseEntry { index, value });
            }
        }
    }
}

mod dense_tiles_serde {
    use super::{DenseTile, TILES_PER_SECTOR};
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

    pub fn serialize<S>(
        tiles: &Box<[DenseTile; TILES_PER_SECTOR]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        (&tiles[..]).serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Box<[DenseTile; TILES_PER_SECTOR]>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let tiles = Vec::<DenseTile>::deserialize(deserializer)?;
        let length = tiles.len();
        tiles
            .into_boxed_slice()
            .try_into()
            .map_err(|_| D::Error::invalid_length(length, &"exactly 1024 dense tiles"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_tile_is_exactly_twenty_bytes() {
        assert_eq!(size_of::<DenseTile>(), 20);
    }

    #[test]
    fn new_tiles_begin_outside_every_dungeon() {
        assert_eq!(DenseTile::default().dungeon_id, u16::MAX);
    }

    #[test]
    fn dirty_bits_are_cache_only() {
        let mut sector = CompactSector::new(SectorPos::new(0, 0));
        sector.set_tile(7, DenseTile { foreground_material: 42, ..DenseTile::default() }).unwrap();
        assert!(sector.is_dirty(7));
        let encoded = bincode::serialize(&sector).unwrap();
        let decoded: CompactSector = bincode::deserialize(&encoded).unwrap();
        assert_eq!(decoded.tile(7).unwrap().foreground_material, 42);
        assert_eq!(decoded.dirty_count(), 0);
    }

    #[test]
    fn sparse_values_are_sorted_and_removed_when_empty() {
        let mut sector = CompactSector::new(SectorPos::new(0, 0));
        sector
            .set_liquid(
                9,
                Some(LiquidState {
                    liquid_id: 1,
                    source: false,
                    level: 0.5,
                    pressure: 0.25,
                }),
            )
            .unwrap();
        sector
            .set_liquid(
                2,
                Some(LiquidState {
                    liquid_id: 2,
                    source: true,
                    level: 1.0,
                    pressure: 1.0,
                }),
            )
            .unwrap();
        assert_eq!(sector.liquids[0].index, 2);
        assert_eq!(sector.liquids[1].index, 9);
        sector.set_liquid(2, None).unwrap();
        assert!(sector.liquid(2).is_none());
    }
}
