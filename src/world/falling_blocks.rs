//! Falling / cascading materials (sand, gravel, ...).
//!
//! Direct port of Vanilla `FallingBlocksAgent`. The World facade
//! (`FallingBlocksWorld` in `WorldGeneration`) is implemented by
//! `RustWorldRuntime`, which owns the authoritative tiles.
//!
//! Vanilla visits the agent at the same places it wakes CellularLiquid
//! (destroyBlock, material placement, liquid placement, TileEntity
//! material-space changes) and runs `update()` on the
//! `fidelitySettings.*.fallingBlocksUpdate` step cadence.

use crate::game::TilePos;
use anyhow::Result;
use std::collections::HashSet;

/// Upper bound on block moves per update. Vanilla has no bound; a very tall
/// column of sand can therefore stall a Vanilla tick. Remaining work is kept
/// pending and continues on the next update, so the final result is the same.
const MAX_MOVES_PER_UPDATE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallingBlockType {
    Immovable,
    Falling,
    Cascading,
    Open,
}

pub trait FallingBlocksFacade {
    fn block_type(&mut self, position: TilePos) -> Result<FallingBlockType>;
    fn move_block(&mut self, from: TilePos, to: TilePos) -> Result<()>;
}

#[derive(Debug)]
pub struct FallingBlocksAgent {
    pending: HashSet<TilePos>,
    immediate_upward_propagate_probability: f32,
    rng: u64,
}

impl FallingBlocksAgent {
    pub fn new(immediate_upward_propagate_probability: f32, seed: u64) -> Self {
        Self {
            pending: HashSet::new(),
            immediate_upward_propagate_probability: immediate_upward_propagate_probability.clamp(0.0, 1.0),
            // xorshift must never be seeded with zero.
            rng: seed | 1,
        }
    }

    pub fn is_idle(&self) -> bool { self.pending.is_empty() }

    pub fn pending_len(&self) -> usize { self.pending.len() }

    /// `FallingBlocksAgent::visitLocation`.
    pub fn visit_location(&mut self, location: TilePos) {
        // visitRegion(RectI::withSize(location, {1, 1})): x in [xMin - 1, xMax],
        // y in [yMin, yMax] where xMax/yMax are exclusive bounds (+1).
        for x in (location.x - 1)..=(location.x + 1) {
            for y in location.y..=(location.y + 1) {
                self.pending.insert(TilePos::new(x, y));
            }
        }
    }

    /// Forget the visited tiles `keep` refuses.
    pub fn retain_visits(&mut self, keep: impl Fn(TilePos) -> bool) { self.pending.retain(|position| keep(*position)); }

    /// `FallingBlocksAgent::update`. Returns every position whose tile changed.
    pub fn update<F: FallingBlocksFacade>(&mut self, facade: &mut F) -> Result<Vec<TilePos>> {
        let mut changed = Vec::new();
        if self.pending.is_empty() { return Ok(changed); }
        let mut processing = std::mem::take(&mut self.pending);
        let mut moves = 0usize;

        while !processing.is_empty() {
            let mut positions: Vec<TilePos> = processing.drain().collect();
            self.shuffle(&mut positions);
            // Lowest blocks first so a column settles bottom-up.
            positions.sort_by_key(|position| position.y);

            for (index, position) in positions.iter().copied().enumerate() {
                if moves >= MAX_MOVES_PER_UPDATE {
                    // Budget exhausted: keep everything not yet examined.
                    self.pending.extend(positions[index..].iter().copied());
                    self.pending.extend(processing.drain());
                    return Ok(changed);
                }
                let below = TilePos::new(position.x, position.y - 1);
                let below_left = TilePos::new(position.x - 1, position.y - 1);
                let below_right = TilePos::new(position.x + 1, position.y - 1);

                let this_block = facade.block_type(position)?;
                let move_to = match this_block {
                    FallingBlockType::Falling => {
                        (facade.block_type(below)? == FallingBlockType::Open).then_some(below)
                    }
                    FallingBlockType::Cascading => {
                        if facade.block_type(below)? == FallingBlockType::Open {
                            Some(below)
                        } else {
                            let left_open = facade.block_type(below_left)? == FallingBlockType::Open;
                            let right_open = facade.block_type(below_right)? == FallingBlockType::Open;
                            match (left_open, right_open) {
                                (true, true) => Some(if self.next_bool() { below_left } else { below_right }),
                                (true, false) => Some(below_left),
                                (false, true) => Some(below_right),
                                (false, false) => None,
                            }
                        }
                    }
                    FallingBlockType::Immovable | FallingBlockType::Open => None,
                };

                if let Some(target) = move_to {
                    facade.move_block(position, target)?;
                    moves += 1;
                    changed.push(position);
                    changed.push(target);
                    if self.next_f32() < self.immediate_upward_propagate_probability {
                        processing.insert(TilePos::new(position.x, position.y + 1));
                        processing.insert(TilePos::new(position.x - 1, position.y + 1));
                        processing.insert(TilePos::new(position.x + 1, position.y + 1));
                    }
                    self.visit_location(position);
                    self.visit_location(target);
                }
            }
        }
        Ok(changed)
    }

    fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn next_bool(&mut self) -> bool { self.next_u64() >> 63 == 1 }

    fn next_f32(&mut self) -> f32 { (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32 }

    fn shuffle(&mut self, values: &mut [TilePos]) {
        for index in (1..values.len()).rev() {
            let other = (self.next_u64() % (index as u64 + 1)) as usize;
            values.swap(index, other);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Grid { cells: HashMap<TilePos, FallingBlockType> }

    impl FallingBlocksFacade for Grid {
        fn block_type(&mut self, position: TilePos) -> Result<FallingBlockType> {
            if position.y < 0 { return Ok(FallingBlockType::Immovable); }
            Ok(*self.cells.get(&position).unwrap_or(&FallingBlockType::Open))
        }
        fn move_block(&mut self, from: TilePos, to: TilePos) -> Result<()> {
            let block = self.cells.remove(&from).unwrap();
            self.cells.insert(to, block);
            Ok(())
        }
    }

    #[test]
    fn sand_column_falls_to_floor_and_cascade_spreads() {
        let mut grid = Grid::default();
        for x in -3..=3 { grid.cells.insert(TilePos::new(x, 0), FallingBlockType::Immovable); }
        for y in 5..8 { grid.cells.insert(TilePos::new(0, y), FallingBlockType::Falling); }
        grid.cells.insert(TilePos::new(2, 2), FallingBlockType::Cascading);
        grid.cells.insert(TilePos::new(2, 1), FallingBlockType::Cascading);

        let mut agent = FallingBlocksAgent::new(1.0, 7);
        for y in 5..8 { agent.visit_location(TilePos::new(0, y)); }
        agent.visit_location(TilePos::new(2, 2));
        for _ in 0..32 {
            agent.update(&mut grid).unwrap();
            if agent.is_idle() { break; }
        }
        for y in 1..4 {
            assert_eq!(grid.cells.get(&TilePos::new(0, y)), Some(&FallingBlockType::Falling), "y={y}");
        }
        // The upper cascading block slid off its partner to one side.
        assert_eq!(grid.cells.get(&TilePos::new(2, 1)), Some(&FallingBlockType::Cascading));
        assert!(grid.cells.get(&TilePos::new(2, 2)).is_none());
        assert!(agent.is_idle());
    }
}
