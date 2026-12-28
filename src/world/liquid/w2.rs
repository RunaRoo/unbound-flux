//! W2 adapter for the Vanilla `CellularLiquidWorld<LiquidId>` contract.
//!
//! `LiquidCellEngine` deliberately does not own this adapter. The World actor
//! lends authoritative W2 access for one liquid update, avoiding a
//! self-referential `WorldServer` pointer while preserving the same call order.

use super::{
    CellularLiquidCell, CellularLiquidFlowCell, CellularLiquidWorld, LiquidId, NoProcessingLimitRegion,
};
use crate::{game::{SectorPos, TilePos}, world::runtime::RustWorldRuntime};
use anyhow::Error;
use std::collections::BTreeSet;

pub(crate) struct W2LiquidWorld<'a> {
    runtime: &'a mut RustWorldRuntime,
    tile_updates: BTreeSet<TilePos>,
    liquid_updates: BTreeSet<TilePos>,
    reactivate: BTreeSet<TilePos>,
    error: Option<Error>,
    /// The last sector `liquid` found without any liquid (the engine only
    /// asks after its last write).
    dry_sector: Option<SectorPos>,
}

impl<'a> W2LiquidWorld<'a> {
    pub(crate) fn new(runtime: &'a mut RustWorldRuntime) -> Self {
        Self {
            runtime,
            tile_updates: BTreeSet::new(),
            liquid_updates: BTreeSet::new(),
            reactivate: BTreeSet::new(),
            error: None,
            dry_sector: None,
        }
    }

    fn fail<T>(&mut self, error: Error, fallback: T) -> T {
        if self.error.is_none() {
            self.error = Some(error);
        }
        fallback
    }

    pub(crate) fn finish(
        self,
    ) -> (BTreeSet<TilePos>, BTreeSet<TilePos>, BTreeSet<TilePos>, Option<Error>) {
        (self.tile_updates, self.liquid_updates, self.reactivate, self.error)
    }
}

impl CellularLiquidWorld for W2LiquidWorld<'_> {
    fn unique_location(&self, location: TilePos) -> TilePos {
        self.runtime.liquid_unique_location(location)
    }

    fn cell(&mut self, location: TilePos) -> CellularLiquidCell {
        if self.error.is_some() {
            return CellularLiquidCell::Collision;
        }
        match self.runtime.liquid_cell_for_engine(location) {
            Ok(cell) => cell,
            Err(error) => self.fail(error, CellularLiquidCell::Collision),
        }
    }

    fn liquid(&mut self, location: TilePos) -> Option<LiquidId> {
        if self.error.is_some() {
            return None;
        }
        match self.runtime.liquid_id_for_engine(location, &mut self.dry_sector) {
            Ok(liquid) => liquid,
            Err(error) => self.fail(error, None),
        }
    }

    fn prepare(&mut self, regions: &[NoProcessingLimitRegion]) {
        if self.error.is_some() { return; }
        if let Err(error) = self.runtime.preload_liquid_regions(regions) { self.fail(error, ()); }
    }

    fn region_dry(&mut self, region: NoProcessingLimitRegion) -> bool {
        if self.error.is_some() { return false; }
        match self.runtime.liquid_region_dry(region) {
            Ok(dry) => dry,
            Err(error) => self.fail(error, false),
        }
    }

    fn drain_level(&mut self, location: TilePos) -> f32 {
        if self.error.is_some() {
            return 0.0;
        }
        match self.runtime.liquid_drain_level_for_engine(location) {
            Ok(level) => level,
            Err(error) => self.fail(error, 0.0),
        }
    }

    fn set_flow(&mut self, location: TilePos, flow: CellularLiquidFlowCell) {
        if self.error.is_some() {
            return;
        }
        if let Err(error) = self.runtime.liquid_set_flow_for_engine(
            location,
            flow,
            &mut self.tile_updates,
            &mut self.liquid_updates,
            &mut self.reactivate,
        ) {
            let _ = self.fail(error, ());
        }
    }

    fn liquid_interaction(
        &mut self,
        a: TilePos,
        a_liquid: LiquidId,
        b: TilePos,
        b_liquid: LiquidId,
    ) {
        if self.error.is_some() {
            return;
        }
        if let Err(error) = self.runtime.liquid_interaction_for_engine(
            a,
            a_liquid,
            b,
            b_liquid,
            &mut self.liquid_updates,
            &mut self.reactivate,
        ) {
            let _ = self.fail(error, ());
        }
    }

    fn liquid_collision(
        &mut self,
        position: TilePos,
        liquid: LiquidId,
        collision_position: TilePos,
    ) {
        if self.error.is_some() {
            return;
        }
        if let Err(error) = self.runtime.liquid_collision_for_engine(
            position,
            liquid,
            collision_position,
            &mut self.tile_updates,
            &mut self.liquid_updates,
            &mut self.reactivate,
        ) {
            let _ = self.fail(error, ());
        }
    }
}
