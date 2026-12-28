//! Vanilla-compatible MicroDungeon factory.
//!
//! Biome distribution compilation now lives exclusively in
//! `worldgen::biome_placement`; this module owns only the dungeon-stamp backend
//! used after a shared `BiomeItem::MicroDungeonNames` placement is selected.

use super::{
    dungeon::DungeonDefinition,
    dungeon_generator::DungeonGeneratorService,
    dungeon_stamp::{DungeonBaseTile, DungeonStampAttempt},
};
use crate::{
    assets::AssetDatabase,
    game::{TilePos, WorldGeometry},
    root::GameplayDatabases,
};
use anyhow::{bail, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

#[derive(Clone, Default)]
pub(crate) struct MicroDungeonFactory {
    generating: Arc<AtomicBool>,
}

struct GenerationGuard<'a> {
    flag: &'a AtomicBool,
}

impl Drop for GenerationGuard<'_> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

impl MicroDungeonFactory {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn generate<F>(
        &self,
        definition: &DungeonDefinition,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        bounds: [i32; 4],
        position: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        if self
            .generating
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            bail!("MicroDungeonFactory is not reentrant");
        }
        let _guard = GenerationGuard {
            flag: self.generating.as_ref(),
        };
        DungeonGeneratorService::generate_micro(
            definition,
            assets,
            gameplay,
            geometry,
            bounds,
            position,
            seed,
            threat_level,
            dungeon_id,
            force_placement,
            base_tile,
        )
    }
}
