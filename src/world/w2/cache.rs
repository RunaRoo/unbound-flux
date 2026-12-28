use super::sector::CompactSector;
use crate::game::SectorPos;
use anyhow::{bail, Result};
use std::{collections::HashMap, hash::{BuildHasherDefault, Hasher}};

#[derive(Debug, Clone, Copy)]
pub struct SectorCacheConfig {
    pub maximum_sectors: usize,
}

impl Default for SectorCacheConfig {
    fn default() -> Self {
        Self {
            maximum_sectors: 256,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SectorCacheStats {
    pub sectors: usize,
    pub pinned: usize,
    pub dirty: usize,
    pub estimated_bytes: usize,
    pub evictions: u64,
}

struct Entry {
    sector: CompactSector,
    pin_count: u32,
    last_access: u64,
}

/// Physics, liquids and scripts look up a sector per tile. Positions come
/// from the server's own World, so the hash needs no protection.
#[derive(Default)]
struct PositionHasher(u64);

impl Hasher for PositionHasher {
    fn finish(&self) -> u64 { self.0 ^ (self.0 >> 32) }
    fn write(&mut self, bytes: &[u8]) { for byte in bytes { self.write_i32(i32::from(*byte)); } }
    fn write_i32(&mut self, value: i32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(value as u32)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// Bounded compact-sector cache. Every access stamps its sector; the oldest
/// clean one makes room for a new one.
pub struct SectorCache {
    config: SectorCacheConfig,
    sectors: HashMap<SectorPos, Entry, BuildHasherDefault<PositionHasher>>,
    access_clock: u64,
    evictions: u64,
    /// Sectors the loaded area holds active. Vanilla WorldStorage keeps
    /// every loaded sector in memory, so the configured maximum only bounds
    /// the sectors kept beyond them.
    active_sectors: usize,
}

impl SectorCache {
    pub fn new(config: SectorCacheConfig) -> Result<Self> {
        if config.maximum_sectors == 0 {
            bail!("sector cache maximum must be greater than zero");
        }
        Ok(Self {
            config,
            sectors: HashMap::default(),
            access_clock: 0,
            evictions: 0,
            active_sectors: 0,
        })
    }

    /// The loaded area's active sector count (see `active_sectors`).
    pub fn set_active_sectors(&mut self, count: usize) { self.active_sectors = count; }

    /// Room for the active sectors and those around them: liquids, physics
    /// and lighting read across the edge, and a scan over one sector more
    /// than fits would evict and reload every one of them.
    fn limit(&self) -> usize { self.config.maximum_sectors.max(self.active_sectors + self.active_sectors / 2) }

    pub fn can_insert(&self, position: SectorPos) -> bool {
        self.sectors.contains_key(&position) || self.sectors.len() < self.limit()
            || self.sectors.values().any(|entry| entry.pin_count == 0 && entry.sector.dirty_count() == 0)
    }

    pub fn insert(&mut self, sector: CompactSector) -> Result<Vec<CompactSector>> {
        let position = sector.position;
        let previous = self.sectors.remove(&position);
        let pin_count = previous.as_ref().map_or(0, |entry| entry.pin_count);
        let last_access = self.next_access();
        self.sectors.insert(
            position,
            Entry {
                sector,
                pin_count,
                last_access,
            },
        );
        match self.evict_to_limit(Some(position)) {
            Ok(evicted) => Ok(evicted),
            Err(error) => {
                self.sectors.remove(&position);
                if let Some(previous) = previous {
                    self.sectors.insert(position, previous);
                }
                Err(error)
            }
        }
    }

    pub fn contains(&self, position: SectorPos) -> bool {
        self.sectors.contains_key(&position)
    }

    pub fn peek(&self, position: SectorPos) -> Option<&CompactSector> {
        self.sectors.get(&position).map(|entry| &entry.sector)
    }

    pub fn get(&mut self, position: SectorPos) -> Option<&CompactSector> {
        let stamp = self.next_access();
        let entry = self.sectors.get_mut(&position)?;
        entry.last_access = stamp;
        Some(&entry.sector)
    }

    pub fn get_mut(&mut self, position: SectorPos) -> Option<&mut CompactSector> {
        let stamp = self.next_access();
        let entry = self.sectors.get_mut(&position)?;
        entry.last_access = stamp;
        Some(&mut entry.sector)
    }

    pub fn pin(&mut self, position: SectorPos) -> Result<()> {
        let stamp = self.next_access();
        let entry = self
            .sectors
            .get_mut(&position)
            .ok_or_else(|| anyhow::anyhow!("sector {:?} not loaded", position))?;
        entry.pin_count = entry.pin_count.saturating_add(1);
        entry.last_access = stamp;
        Ok(())
    }

    pub fn unpin(&mut self, position: SectorPos) -> Result<()> {
        let entry = self
            .sectors
            .get_mut(&position)
            .ok_or_else(|| anyhow::anyhow!("sector {:?} not loaded", position))?;
        if entry.pin_count == 0 {
            bail!("sector {:?} is not pinned", position);
        }
        entry.pin_count -= 1;
        Ok(())
    }

    pub fn remove(&mut self, position: SectorPos) -> Result<Option<CompactSector>> {
        if let Some(entry) = self.sectors.get(&position) {
            if entry.pin_count != 0 {
                bail!("sector {:?} is pinned", position);
            }
            if entry.sector.dirty_count() != 0 {
                bail!("sector {:?} is dirty", position);
            }
        }
        Ok(self.sectors.remove(&position).map(|entry| entry.sector))
    }

    /// Every cached position, in order.
    pub fn positions(&self) -> impl Iterator<Item = SectorPos> {
        let mut positions = self.sectors.keys().copied().collect::<Vec<_>>();
        positions.sort_unstable();
        positions.into_iter()
    }

    pub fn stats(&self) -> SectorCacheStats {
        SectorCacheStats {
            sectors: self.sectors.len(),
            pinned: self
                .sectors
                .values()
                .filter(|entry| entry.pin_count > 0)
                .count(),
            dirty: self
                .sectors
                .values()
                .filter(|entry| entry.sector.dirty_count() > 0)
                .count(),
            estimated_bytes: self
                .sectors
                .values()
                .map(|entry| entry.sector.estimated_heap_bytes())
                .sum(),
            evictions: self.evictions,
        }
    }

    fn next_access(&mut self) -> u64 {
        self.access_clock = self.access_clock.wrapping_add(1);
        if self.access_clock == 0 {
            self.renormalize_access_stamps();
            self.access_clock = self.sectors.len() as u64 + 1;
        }
        self.access_clock
    }

    fn renormalize_access_stamps(&mut self) {
        let mut ordered = self
            .sectors
            .iter()
            .map(|(position, entry)| (*position, entry.last_access))
            .collect::<Vec<_>>();
        ordered.sort_by_key(|(_, stamp)| *stamp);
        for (index, (position, _)) in ordered.into_iter().enumerate() {
            if let Some(entry) = self.sectors.get_mut(&position) {
                entry.last_access = index as u64 + 1;
            }
        }
    }

    fn evict_to_limit(&mut self, protected: Option<SectorPos>) -> Result<Vec<CompactSector>> {
        let mut evicted = Vec::new();
        while self.sectors.len() > self.limit() {
            let candidate = self
                .sectors
                .iter()
                .filter(|(position, entry)| {
                    protected != Some(**position)
                        && entry.pin_count == 0
                        && entry.sector.dirty_count() == 0
                })
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(position, _)| *position);
            let Some(position) = candidate else {
                bail!("sector cache is over capacity but every sector is pinned or dirty");
            };
            if let Some(entry) = self.sectors.remove(&position) {
                evicted.push(entry.sector);
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        Ok(evicted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_capacity_insert_rolls_back() {
        let mut cache = SectorCache::new(SectorCacheConfig { maximum_sectors: 1 }).unwrap();
        let first = SectorPos::new(0, 0);
        let _ = cache.insert(CompactSector::new(first)).unwrap();
        cache.pin(first).unwrap();
        let second = SectorPos::new(1, 0);
        assert!(cache.insert(CompactSector::new(second)).is_err());
        assert!(cache.contains(first));
        assert!(!cache.contains(second));
    }

    #[test]
    fn replacing_sector_preserves_pin_count() {
        let mut cache = SectorCache::new(SectorCacheConfig { maximum_sectors: 2 }).unwrap();
        let position = SectorPos::new(0, 0);
        let _ = cache.insert(CompactSector::new(position)).unwrap();
        cache.pin(position).unwrap();
        let _ = cache.insert(CompactSector::new(position)).unwrap();
        assert_eq!(cache.stats().pinned, 1);
        cache.unpin(position).unwrap();
    }

    #[test]
    fn least_recently_used_clean_sector_is_evicted() {
        let mut cache = SectorCache::new(SectorCacheConfig { maximum_sectors: 2 }).unwrap();
        let first = SectorPos::new(0, 0);
        let second = SectorPos::new(1, 0);
        let third = SectorPos::new(2, 0);
        let _ = cache.insert(CompactSector::new(first)).unwrap();
        let _ = cache.insert(CompactSector::new(second)).unwrap();
        cache.get(first).unwrap();
        let evicted = cache.insert(CompactSector::new(third)).unwrap();
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].position, second);
    }
}
