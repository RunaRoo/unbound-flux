//! Direct Rust port of `CellularLiquid`'s `LiquidCellEngine`.
//!
//! This module deliberately owns only the generic cellular solver. W2 tile
//! access, Material/Mod reactions, persistence and packet publication live in
//! the World adapter so the numerical/state-transition core can be tested
//! against a tiny deterministic grid before becoming production authority.

use crate::{
    game::TilePos,
    root::LiquidEngineParameters,
    worldgen::random::{self, RandomSource},
};
use super::cell_map::CellMap;
use std::collections::{BTreeMap, BTreeSet};

pub type LiquidId = u8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellularLiquidFlowCell {
    pub liquid: Option<LiquidId>,
    pub level: f32,
    pub pressure: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CellularLiquidSourceCell {
    pub liquid: LiquidId,
    pub pressure: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CellularLiquidCell {
    Collision,
    Flow(CellularLiquidFlowCell),
    Source(CellularLiquidSourceCell),
}

/// World-facing half of Vanilla's `CellularLiquidWorld<LiquidId>`.
pub trait CellularLiquidWorld {
    fn unique_location(&self, location: TilePos) -> TilePos { location }
    fn cell(&mut self, location: TilePos) -> CellularLiquidCell;
    /// The liquid of `cell(location)`, None for a collision or empty cell.
    fn liquid(&mut self, location: TilePos) -> Option<LiquidId> {
        match self.cell(location) {
            CellularLiquidCell::Collision => None,
            CellularLiquidCell::Flow(flow) => flow.liquid,
            CellularLiquidCell::Source(source) => Some(source.liquid),
        }
    }
    /// The visited regions, before `region_dry` and `liquid` look at them.
    fn prepare(&mut self, _regions: &[NoProcessingLimitRegion]) {}
    /// Whether the region certainly holds no liquid.
    fn region_dry(&mut self, _region: NoProcessingLimitRegion) -> bool { false }
    fn drain_level(&mut self, _location: TilePos) -> f32 { 0.0 }
    fn set_flow(&mut self, location: TilePos, flow: CellularLiquidFlowCell);
    fn liquid_interaction(
        &mut self,
        _a: TilePos,
        _a_liquid: LiquidId,
        _b: TilePos,
        _b_liquid: LiquidId,
    ) {}
    fn liquid_collision(
        &mut self,
        _position: TilePos,
        _liquid: LiquidId,
        _collision_position: TilePos,
    ) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NoProcessingLimitRegion {
    pub x_min: i32,
    pub y_min: i32,
    pub x_max: i32,
    pub y_max: i32,
}

impl NoProcessingLimitRegion {
    pub fn contains(self, position: TilePos) -> bool {
        position.x >= self.x_min
            && position.x < self.x_max
            && position.y >= self.y_min
            && position.y < self.y_max
    }
}

#[derive(Debug, Clone, Copy)]
enum Adjacency {
    Left,
    Right,
    Bottom,
    Top,
}

impl Adjacency {
    fn offset(self) -> TilePos {
        match self {
            Self::Left => TilePos::new(-1, 0),
            Self::Right => TilePos::new(1, 0),
            Self::Bottom => TilePos::new(0, -1),
            Self::Top => TilePos::new(0, 1),
        }
    }
}

#[derive(Debug, Clone)]
struct WorkingCell {
    position: TilePos,
    liquid: Option<LiquidId>,
    source_cell: bool,
    level: f32,
    pressure: f32,
}

#[derive(Debug, Clone, Default)]
struct OrderedPositions {
    values: Vec<Option<TilePos>>,
    /// Index into `values` plus one.
    membership: CellMap,
    count: usize,
}

impl OrderedPositions {
    fn add(&mut self, position: TilePos) {
        if self.membership.get(position) == 0 {
            self.values.push(Some(position));
            self.membership.set(position, self.values.len() as u32);
            self.count += 1;
        }
    }

    fn remove(&mut self, position: &TilePos) {
        let slot = self.membership.get(*position);
        if slot == 0 { return; }
        self.membership.set(*position, 0);
        self.values[slot as usize - 1] = None;
        self.count -= 1;
        // Preserve Vanilla iteration order; compact amortized rather than
        // shifting every later cell for every inactive liquid tile.
        if self.values.len() > 64 && self.count * 2 < self.values.len() {
            self.values.retain(Option::is_some);
            for (index, position) in self.values.iter().enumerate() {
                self.membership.set(position.unwrap(), index as u32 + 1);
            }
        }
    }

    fn contains(&self, position: &TilePos) -> bool { self.membership.get(*position) != 0 }
    fn is_empty(&self) -> bool { self.count == 0 }
    fn values_snapshot(&self) -> Vec<TilePos> { self.values.iter().filter_map(|position| *position).collect() }
}

/// Function-for-function port of Vanilla's generic liquid cell engine.
///
/// Vanilla stores a shared pointer to the `CellularLiquidWorld` adapter inside
/// the engine. W2 passes that adapter to `update()` instead, avoiding a
/// self-referential World actor while preserving the same phase/callback order.
pub struct LiquidCellEngine {
    random: RandomSource,
    parameters: LiquidEngineParameters,
    active_cells: BTreeMap<LiquidId, OrderedPositions>,
    liquid_tick_deltas: BTreeMap<LiquidId, u32>,
    processing_limit: Option<usize>,
    no_processing_limit_regions: Vec<NoProcessingLimitRegion>,
    step: u64,
    working_cells: Vec<WorkingCell>,
    /// 0 = not read yet, 1 = no flow cell, else index into `working_cells` + 2.
    working_index: CellMap,
    current_active_cells: Vec<usize>,
    /// Visited positions in any order, repeats included; `finish` walks
    /// them sorted and once each.
    next_active_cells: Vec<TilePos>,
    next_active_regions: Vec<NoProcessingLimitRegion>,
    liquid_interactions: BTreeSet<(TilePos, LiquidId, TilePos, LiquidId)>,
    liquid_collisions: BTreeSet<(TilePos, LiquidId, TilePos)>,
}

impl LiquidCellEngine {
    pub fn new(parameters: LiquidEngineParameters) -> Self {
        Self::with_seed(parameters, random::process_u64())
    }

    pub fn with_seed(parameters: LiquidEngineParameters, seed: u64) -> Self {
        Self {
            random: RandomSource::new(seed),
            parameters,
            active_cells: BTreeMap::new(),
            liquid_tick_deltas: BTreeMap::new(),
            processing_limit: None,
            no_processing_limit_regions: Vec::new(),
            step: 0,
            working_cells: Vec::new(),
            working_index: CellMap::default(),
            current_active_cells: Vec::new(),
            next_active_cells: Vec::new(),
            next_active_regions: Vec::new(),
            liquid_interactions: BTreeSet::new(),
            liquid_collisions: BTreeSet::new(),
        }
    }

    pub fn step(&self) -> u64 { self.step }

    pub fn liquid_tick_delta(&self, liquid: LiquidId) -> u32 {
        self.liquid_tick_deltas.get(&liquid).copied().unwrap_or(1)
    }

    pub fn set_liquid_tick_delta(&mut self, liquid: LiquidId, tick_delta: u32) {
        self.liquid_tick_deltas.insert(liquid, tick_delta);
    }

    pub fn set_processing_limit(&mut self, processing_limit: Option<usize>) {
        self.processing_limit = processing_limit;
    }

    pub fn no_processing_limit_regions(&self) -> &[NoProcessingLimitRegion] {
        &self.no_processing_limit_regions
    }

    pub fn set_no_processing_limit_regions(&mut self, regions: Vec<NoProcessingLimitRegion>) {
        self.no_processing_limit_regions = regions;
    }

    pub fn visit_location(&mut self, location: TilePos) {
        self.next_active_cells.push(location);
    }

    pub fn visit_region(&mut self, region: NoProcessingLimitRegion) {
        self.next_active_regions.push(region);
    }

    /// The cells of the visited regions. A region without liquid can only
    /// wake its neighbours, which its outermost cells reach.
    fn visit_region_cells<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let mut regions = std::mem::take(&mut self.next_active_regions);
        if regions.is_empty() { return; }
        regions.sort_unstable();
        regions.dedup();
        world.prepare(&regions);
        for region in regions {
            let dry = world.region_dry(region);
            for x in region.x_min..region.x_max {
                let inside = dry && x > region.x_min && x < region.x_max - 1;
                for y in region.y_min..region.y_max {
                    if inside && y > region.y_min && y < region.y_max - 1 { continue; }
                    self.next_active_cells.push(TilePos::new(x, y));
                }
            }
        }
    }

    pub fn update<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        self.setup(world);
        self.apply_pressure(world);
        self.spread_pressure(world);
        self.limit_pressure(world);
        self.pressure_move(world);
        self.spread_overfill(world);
        self.level_move(world);
        self.find_interactions(world);
        self.finish(world);
        self.step = self.step.wrapping_add(1);
    }

    pub fn active_cells(&self) -> usize {
        self.active_cells.values().map(|positions| positions.count).sum()
    }

    pub fn active_cells_for(&self, liquid: LiquidId) -> usize {
        self.active_cells.get(&liquid).map(|positions| positions.count).unwrap_or(0)
    }

    pub fn is_active(&self, position: TilePos) -> bool {
        self.active_cells.values().any(|positions| positions.contains(&position))
    }

    fn setup<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        // Vanilla clears stale temporary state first in case the previous update
        // threw. Rust errors do not unwind through this engine, but retaining the
        // reset keeps the same lifecycle boundary.
        self.working_cells.clear();
        self.working_index.clear();
        self.current_active_cells.clear();

        let liquids = self.active_cells.keys().copied().collect::<Vec<_>>();
        for liquid in liquids {
            let tick_delta = self.liquid_tick_delta(liquid);
            if tick_delta == 0 || self.step % u64::from(tick_delta) != 0 { continue; }
            let positions = self.active_cells.get(&liquid)
                .map(OrderedPositions::values_snapshot)
                .unwrap_or_default();
            let mut limited_cell_number = 0usize;
            for position in positions {
                if let Some(limit) = self.processing_limit {
                    let unlimited = self.no_processing_limit_regions.iter()
                        .any(|region| region.contains(position));
                    if !unlimited {
                        if limited_cell_number < limit {
                            limited_cell_number += 1;
                        } else {
                            continue;
                        }
                    }
                }

                let cell = self.working_cell(world, position);
                let matches_liquid = cell
                    .and_then(|index| self.working_cells.get(index))
                    .and_then(|cell| cell.liquid)
                    == Some(liquid);
                if let Some(active) = self.active_cells.get_mut(&liquid) {
                    active.remove(&position);
                }
                if matches_liquid {
                    if let Some(index) = cell { self.current_active_cells.push(index); }
                }
            }
        }
        self.active_cells.retain(|_, positions| !positions.is_empty());
        self.current_active_cells.sort_by_key(|index| self.working_cells[*index].position.y);
    }

    fn apply_pressure<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            let (liquid, source_cell, pressure) = {
                let cell = &self.working_cells[self_index];
                (cell.liquid, cell.source_cell, cell.pressure)
            };
            if liquid.is_none() || source_cell { continue; }
            let Some(top_index) = self.adjacent_cell(world, self_index, Adjacency::Top) else { continue; };
            let top = self.working_cells[top_index].clone();
            if liquid == top.liquid {
                self.set_pressure(pressure.max(top.pressure + top.level.min(1.0)), self_index);
            }
        }
    }

    fn spread_pressure<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            if self.working_cells[self_index].liquid.is_none() { continue; }
            let (first, second) = if self.random.bool() {
                (Adjacency::Left, Adjacency::Right)
            } else {
                (Adjacency::Right, Adjacency::Left)
            };
            self.spread_pressure_to(world, self_index, first, 0.0);
            self.spread_pressure_to(world, self_index, second, 0.0);
            self.spread_pressure_to(world, self_index, Adjacency::Bottom, 1.0);
            self.spread_pressure_to(world, self_index, Adjacency::Top, -1.0);
        }
    }

    fn spread_pressure_to<W: CellularLiquidWorld>(&mut self, world: &mut W, self_index: usize, adjacency: Adjacency, bias: f32) {
        let Some(target_index) = self.adjacent_cell(world, self_index, adjacency) else { return; };
        if self.working_cells[target_index].source_cell { return; }
        let amount = (self.working_cells[self_index].pressure + bias
            - self.working_cells[target_index].pressure)
            * self.parameters.pressure_equalize_factor;
        self.transfer_pressure(amount, self_index, target_index, true);
    }

    fn limit_pressure<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            let level = self.working_cells[self_index].level.min(1.0);
            let top = self.adjacent_cell(world, self_index, Adjacency::Top);
            let empty_above = top.is_some_and(|index| self.working_cells[index].liquid.is_none());
            if empty_above {
                self.set_pressure(level, self_index);
            } else {
                let pressure = self.working_cells[self_index].pressure.max(level);
                self.set_pressure(pressure, self_index);
            }
        }
    }

    fn pressure_move<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            if self.working_cells[self_index].liquid.is_none() { continue; }
            let (first, second) = if self.random.bool() {
                (Adjacency::Left, Adjacency::Right)
            } else {
                (Adjacency::Right, Adjacency::Left)
            };
            self.pressure_move_to(world, self_index, first);
            self.pressure_move_to(world, self_index, second);
        }
    }

    fn pressure_move_to<W: CellularLiquidWorld>(&mut self, world: &mut W, self_index: usize, adjacency: Adjacency) {
        let Some(target_index) = self.adjacent_cell(world, self_index, adjacency) else { return; };
        let self_level = self.working_cells[self_index].level;
        let target_level = self.working_cells[target_index].level;
        if self.working_cells[target_index].source_cell || target_level < self_level { return; }
        let mut amount = (self.working_cells[self_index].pressure
            - self.working_cells[target_index].pressure)
            * self.parameters.pressure_move_factor;
        amount = amount.min(self_level - (1.0 - self.parameters.maximum_pressure_level_imbalance));
        amount = amount.min((1.0 + self.parameters.maximum_pressure_level_imbalance) - target_level);
        self.transfer_level(amount, self_index, target_index, false);
    }

    fn spread_overfill<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            if self.working_cells[self_index].liquid.is_none()
                || self.working_cells[self_index].source_cell
            {
                continue;
            }
            self.spread_overfill_to(
                world,
                self_index,
                Adjacency::Top,
                self.parameters.spread_overfill_up_factor,
            );
            let (first, second) = if self.random.bool() {
                (Adjacency::Left, Adjacency::Right)
            } else {
                (Adjacency::Right, Adjacency::Left)
            };
            self.spread_overfill_to(
                world,
                self_index,
                first,
                self.parameters.spread_overfill_lateral_factor,
            );
            self.spread_overfill_to(
                world,
                self_index,
                second,
                self.parameters.spread_overfill_lateral_factor,
            );
            self.spread_overfill_to(
                world,
                self_index,
                Adjacency::Bottom,
                self.parameters.spread_overfill_down_factor,
            );
        }
    }

    fn spread_overfill_to<W: CellularLiquidWorld>(&mut self, world: &mut W, self_index: usize, adjacency: Adjacency, factor: f32) {
        let overfill = self.working_cells[self_index].level - 1.0;
        if overfill <= 0.0 { return; }
        let Some(target_index) = self.adjacent_cell(world, self_index, adjacency) else { return; };
        let amount = overfill
            .min(self.working_cells[self_index].level - self.working_cells[target_index].level)
            * factor;
        self.transfer_level(amount, self_index, target_index, false);
    }

    fn level_move<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            if self.working_cells[self_index].liquid.is_none() { continue; }
            if let Some(below_index) = self.adjacent_cell(world, self_index, Adjacency::Bottom) {
                let amount = (1.0 - self.working_cells[below_index].level)
                    .min(self.working_cells[self_index].level);
                self.transfer_level(amount, self_index, below_index, false);
            }

            let drain = world.drain_level(self.working_cells[self_index].position);
            let level = self.working_cells[self_index].level * (1.0 - drain);
            self.set_level(level, self_index);

            let (first, second) = if self.random.bool() {
                (Adjacency::Left, Adjacency::Right)
            } else {
                (Adjacency::Right, Adjacency::Left)
            };
            self.lateral_move_to(world, self_index, first);
            self.lateral_move_to(world, self_index, second);
        }
    }

    fn lateral_move_to<W: CellularLiquidWorld>(&mut self, world: &mut W, self_index: usize, adjacency: Adjacency) {
        let Some(target_index) = self.adjacent_cell(world, self_index, adjacency) else { return; };
        let amount = (self.working_cells[self_index].level - self.working_cells[target_index].level)
            * self.parameters.lateral_move_factor;
        self.transfer_level(amount, self_index, target_index, false);
    }

    fn find_interactions<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        let current = self.current_active_cells.clone();
        for self_index in current {
            if self.working_cells[self_index].liquid.is_none() { continue; }
            for adjacency in [Adjacency::Bottom, Adjacency::Top, Adjacency::Left, Adjacency::Right] {
                // A low-level interaction can change selfCell->liquid while this
                // adjacency loop is running; Vanilla observes that new type on
                // the very next side, so reload it each iteration.
                let Some(self_liquid) = self.working_cells[self_index].liquid else { break; };
                let self_position = self.working_cells[self_index].position;
                let target = self.adjacent_cell(world, self_index, adjacency);
                let Some(target_index) = target else {
                    let offset = adjacency.offset();
                    self.liquid_collisions.insert((
                        self_position,
                        self_liquid,
                        TilePos::new(self_position.x + offset.x, self_position.y + offset.y),
                    ));
                    continue;
                };

                let Some(target_liquid) = self.working_cells[target_index].liquid else { continue; };
                if target_liquid == self_liquid { continue; }
                let target_level = self.working_cells[target_index].level;
                let self_level = self.working_cells[self_index].level;
                if target_level <= self.parameters.interact_transformation_level
                    || self_level <= self.parameters.interact_transformation_level
                {
                    if self_level > target_level {
                        self.working_cells[target_index].liquid = Some(self_liquid);
                    } else {
                        self.working_cells[self_index].liquid = Some(target_liquid);
                    }
                } else {
                    let target_position = self.working_cells[target_index].position;
                    if self_position < target_position {
                        self.liquid_interactions.insert((self_position, self_liquid, target_position, target_liquid));
                    } else {
                        self.liquid_interactions.insert((target_position, target_liquid, self_position, self_liquid));
                    }
                }
            }
        }
    }

    fn finish<W: CellularLiquidWorld>(&mut self, world: &mut W) {
        self.current_active_cells.clear();

        for cell in &mut self.working_cells {
            if cell.source_cell { continue; }
            if cell.liquid.is_some() {
                if cell.level < self.parameters.minimum_liquid_level { cell.level = 0.0; }
            } else {
                cell.level = 0.0;
            }
            if cell.level == 0.0 {
                cell.liquid = None;
                cell.pressure = 0.0;
            }
            world.set_flow(
                cell.position,
                CellularLiquidFlowCell {
                    liquid: cell.liquid,
                    level: cell.level,
                    pressure: cell.pressure,
                },
            );
        }

        let interactions = std::mem::take(&mut self.liquid_interactions);
        for (a, a_liquid, b, b_liquid) in interactions {
            world.liquid_interaction(a, a_liquid, b, b_liquid);
        }
        let collisions = std::mem::take(&mut self.liquid_collisions);
        for (position, liquid, collision_position) in collisions {
            world.liquid_collision(position, liquid, collision_position);
        }

        self.working_cells.clear();
        self.working_index.clear();
        self.visit_region_cells(world);
        let mut next = std::mem::take(&mut self.next_active_cells);
        next.sort_unstable();
        next.dedup();
        for position in next.drain(..) {
            self.visit_neighborhood(world, position);
        }
        self.next_active_cells = next;
        self.working_index.clear();
        self.active_cells.retain(|_, positions| !positions.is_empty());
    }

    fn visit_neighborhood<W: CellularLiquidWorld>(&mut self, world: &mut W, position: TilePos) {
        for offset in [
            TilePos::new(0, 0),
            TilePos::new(-1, 0),
            TilePos::new(1, 0),
            TilePos::new(0, -1),
            TilePos::new(0, 1),
        ] {
            let position = world.unique_location(TilePos::new(
                position.x + offset.x,
                position.y + offset.y,
            ));
            // Whole sectors are visited when they load: ask each cell once.
            if self.working_index.get(position) != 0 { continue; }
            self.working_index.set(position, 1);
            if let Some(liquid) = world.liquid(position) {
                self.active_cells.entry(liquid).or_default().add(position);
            }
        }
    }

    fn working_cell<W: CellularLiquidWorld>(&mut self, world: &mut W, position: TilePos) -> Option<usize> {
        let position = world.unique_location(position);
        match self.working_index.get(position) {
            0 => {}
            1 => return None,
            index => return Some(index as usize - 2),
        }
        let cell = match world.cell(position) {
            CellularLiquidCell::Collision => None,
            CellularLiquidCell::Flow(flow) => {
                let index = self.working_cells.len();
                self.working_cells.push(WorkingCell {
                    position,
                    liquid: flow.liquid,
                    source_cell: false,
                    level: flow.level,
                    pressure: flow.pressure,
                });
                Some(index)
            }
            CellularLiquidCell::Source(source) => {
                let index = self.working_cells.len();
                self.working_cells.push(WorkingCell {
                    position,
                    liquid: Some(source.liquid),
                    source_cell: true,
                    level: 1.0,
                    pressure: source.pressure,
                });
                Some(index)
            }
        };
        self.working_index.set(position, cell.map_or(1, |index| index as u32 + 2));
        cell
    }

    fn adjacent_cell<W: CellularLiquidWorld>(&mut self, world: &mut W, cell_index: usize, adjacency: Adjacency) -> Option<usize> {
        let position = self.working_cells[cell_index].position;
        let offset = adjacency.offset();
        self.working_cell(world, TilePos::new(position.x + offset.x, position.y + offset.y))
    }

    fn set_pressure(&mut self, pressure: f32, cell_index: usize) {
        let cell = &mut self.working_cells[cell_index];
        if cell.liquid.is_none() || cell.source_cell { return; }
        if (cell.pressure - pressure).abs() > self.parameters.minimum_liven_pressure_change {
            self.next_active_cells.push(cell.position);
        }
        cell.pressure = pressure;
    }

    fn transfer_pressure(&mut self, amount: f32, source: usize, dest: usize, allow_reverse: bool) {
        if amount < 0.0 && allow_reverse {
            self.transfer_pressure(-amount, dest, source, false);
            return;
        }
        if amount <= 0.0 { return; }
        let source_liquid = self.working_cells[source].liquid;
        if source_liquid.is_none() { return; }
        if self.working_cells[source].source_cell && self.working_cells[dest].source_cell { return; }
        if self.working_cells[dest].liquid.is_some()
            && self.working_cells[dest].liquid != source_liquid
        {
            return;
        }
        let amount = amount.min(self.working_cells[source].pressure);
        if !self.working_cells[source].source_cell {
            self.working_cells[source].pressure -= amount;
        }
        if self.working_cells[dest].liquid.is_some() && !self.working_cells[dest].source_cell {
            self.working_cells[dest].pressure += amount;
        }
        if amount > self.parameters.minimum_liven_pressure_change {
            self.next_active_cells.push(self.working_cells[source].position);
            self.next_active_cells.push(self.working_cells[dest].position);
        }
    }

    fn set_level(&mut self, level: f32, cell_index: usize) {
        let cell = &mut self.working_cells[cell_index];
        if cell.liquid.is_none() || cell.source_cell { return; }
        if (cell.level - level).abs() > self.parameters.minimum_liven_level_change {
            self.next_active_cells.push(cell.position);
        }
        cell.level = level;
        if cell.level <= 0.0 {
            cell.liquid = None;
            cell.level = 0.0;
        }
    }

    fn transfer_level(&mut self, amount: f32, source: usize, dest: usize, allow_reverse: bool) {
        if amount < 0.0 && allow_reverse {
            self.transfer_level(-amount, dest, source, false);
            return;
        }
        if amount <= 0.0 { return; }
        let source_liquid = self.working_cells[source].liquid;
        if source_liquid.is_none() { return; }
        if self.working_cells[source].source_cell && self.working_cells[dest].source_cell { return; }
        if self.working_cells[dest].liquid.is_some()
            && self.working_cells[dest].liquid != source_liquid
        {
            return;
        }
        let amount = amount.min(self.working_cells[source].level);
        if !self.working_cells[source].source_cell {
            self.working_cells[source].level -= amount;
        }
        if !self.working_cells[dest].source_cell {
            self.working_cells[dest].level += amount;
            self.working_cells[dest].liquid = source_liquid;
        }
        if !self.working_cells[source].source_cell && self.working_cells[source].level == 0.0 {
            self.working_cells[source].liquid = None;
        }
        if amount > self.parameters.minimum_liven_level_change {
            self.next_active_cells.push(self.working_cells[source].position);
            self.next_active_cells.push(self.working_cells[dest].position);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_removal_preserves_order_and_reactivation_has_no_duplicates() {
        let mut positions=OrderedPositions::default();
        for x in 0..1000 { positions.add(TilePos::new(x,0)); }
        for x in (0..1000).step_by(2) { positions.remove(&TilePos::new(x,0)); }
        for x in 0..501 { positions.remove(&TilePos::new(x,0)); }
        positions.add(TilePos::new(0,0)); positions.add(TilePos::new(0,0));
        let mut expected=(501..1000).filter(|x|x%2==1).map(|x|TilePos::new(x,0)).collect::<Vec<_>>();
        expected.push(TilePos::new(0,0)); assert_eq!(positions.values_snapshot(),expected);
        assert!(positions.values.len()<=positions.count*2+64);
    }

    #[derive(Default)]
    struct FakeWorld {
        cells: BTreeMap<TilePos, CellularLiquidCell>,
        interactions: Vec<(TilePos, LiquidId, TilePos, LiquidId)>,
        collisions: Vec<(TilePos, LiquidId, TilePos)>,
    }

    impl CellularLiquidWorld for FakeWorld {
        fn cell(&mut self, location: TilePos) -> CellularLiquidCell {
            self.cells.get(&location).copied().unwrap_or(CellularLiquidCell::Flow(
                CellularLiquidFlowCell { liquid: None, level: 0.0, pressure: 0.0 },
            ))
        }

        fn set_flow(&mut self, location: TilePos, flow: CellularLiquidFlowCell) {
            self.cells.insert(location, CellularLiquidCell::Flow(flow));
        }

        fn liquid_interaction(&mut self, a: TilePos, a_liquid: LiquidId, b: TilePos, b_liquid: LiquidId) {
            self.interactions.push((a, a_liquid, b, b_liquid));
        }

        fn liquid_collision(&mut self, position: TilePos, liquid: LiquidId, collision_position: TilePos) {
            self.collisions.push((position, liquid, collision_position));
        }
    }

    fn parameters() -> LiquidEngineParameters {
        LiquidEngineParameters {
            lateral_move_factor: 0.5,
            spread_overfill_up_factor: 0.5,
            spread_overfill_lateral_factor: 0.5,
            spread_overfill_down_factor: 0.5,
            pressure_equalize_factor: 0.5,
            pressure_move_factor: 0.5,
            maximum_pressure_level_imbalance: 0.1,
            minimum_liven_pressure_change: 0.001,
            minimum_liven_level_change: 0.001,
            minimum_liquid_level: 0.001,
            interact_transformation_level: 0.05,
        }
    }

    /// Knows whole regions without liquid, like the World's sectors.
    #[derive(Default)]
    struct SectorWorld { cells: FakeWorld, asked: usize }

    impl CellularLiquidWorld for SectorWorld {
        fn cell(&mut self, location: TilePos) -> CellularLiquidCell { self.cells.cell(location) }
        fn liquid(&mut self, location: TilePos) -> Option<LiquidId> {
            self.asked += 1;
            match self.cells.cell(location) { CellularLiquidCell::Flow(flow) => flow.liquid, _ => None }
        }
        fn set_flow(&mut self, location: TilePos, flow: CellularLiquidFlowCell) { self.cells.set_flow(location, flow); }
        fn region_dry(&mut self, region: NoProcessingLimitRegion) -> bool {
            !self.cells.cells.iter().any(|(position, cell)| region.contains(*position)
                && matches!(cell, CellularLiquidCell::Flow(flow) if flow.liquid.is_some()))
        }
    }

    #[test]
    fn dry_regions_wake_the_same_cells() {
        let regions = [(0, 0), (32, 0), (0, 32), (80, 80)]
            .map(|(x, y)| NoProcessingLimitRegion { x_min: x, y_min: y, x_max: x + 32, y_max: y + 32 });
        let wet = [TilePos::new(40, 4), TilePos::new(32, 32), TilePos::new(-1, 3), TilePos::new(112, 81), TilePos::new(114, 81)];
        let mut plain = FakeWorld::default();
        for position in wet {
            plain.cells.insert(position, CellularLiquidCell::Flow(CellularLiquidFlowCell { liquid: Some(1), level: 1.0, pressure: 0.0 }));
        }
        let mut sectors = SectorWorld { cells: FakeWorld { cells: plain.cells.clone(), ..Default::default() }, asked: 0 };
        let (mut expected, mut engine) = (LiquidCellEngine::new(parameters()), LiquidCellEngine::new(parameters()));
        for region in regions { expected.visit_region(region); engine.visit_region(region); }
        expected.update(&mut plain);
        engine.update(&mut sectors);
        assert_eq!(engine.active_cells(), 4);
        for position in wet { assert_eq!(engine.is_active(position), expected.is_active(position), "{position:?}"); }
        assert!(sectors.asked < 2400, "{}", sectors.asked);
    }

    #[test]
    fn full_pool_spreads_into_top_row_gap() {
        // A closed pool whose top row has an empty cell between full ones
        // (bountylair1): Vanilla's levelMove spreads into the gap.
        let mut world = FakeWorld::default();
        for x in -1..=3 {
            world.cells.insert(TilePos::new(x, -1), CellularLiquidCell::Collision);
            world.cells.insert(TilePos::new(x, 2), CellularLiquidCell::Collision);
        }
        for y in 0..=1 {
            world.cells.insert(TilePos::new(-1, y), CellularLiquidCell::Collision);
            world.cells.insert(TilePos::new(3, y), CellularLiquidCell::Collision);
        }
        for (x, y) in [(0, 0), (1, 0), (2, 0), (0, 1), (2, 1)] {
            world.cells.insert(TilePos::new(x, y), CellularLiquidCell::Flow(CellularLiquidFlowCell {
                liquid: Some(1), level: 1.0, pressure: 0.0,
            }));
        }
        let mut engine = LiquidCellEngine::with_seed(parameters(), 11);
        engine.visit_region(NoProcessingLimitRegion { x_min: 0, y_min: 0, x_max: 3, y_max: 2 });
        for _ in 0..20 { engine.update(&mut world); }
        match world.cell(TilePos::new(1, 1)) {
            CellularLiquidCell::Flow(flow) => assert!(flow.level > 0.0, "gap stayed empty: {flow:?}"),
            other => panic!("unexpected gap cell: {other:?}"),
        }
    }

    #[test]
    fn source_cell_is_not_consumed_by_downward_flow() {
        let mut world = FakeWorld::default();
        world.cells.insert(
            TilePos::new(0, 1),
            CellularLiquidCell::Source(CellularLiquidSourceCell { liquid: 1, pressure: 1.0 }),
        );
        let mut engine = LiquidCellEngine::with_seed(parameters(), 7);
        engine.visit_location(TilePos::new(0, 1));
        // First update converts visited positions into active cells; the second
        // processes the source and pushes liquid into the cell below.
        engine.update(&mut world);
        engine.update(&mut world);
        assert!(matches!(world.cell(TilePos::new(0, 1)), CellularLiquidCell::Source(_)));
        match world.cell(TilePos::new(0, 0)) {
            CellularLiquidCell::Flow(flow) => assert!(flow.level > 0.0),
            other => panic!("unexpected cell below source: {other:?}"),
        }
    }

    #[test]
    fn finite_flow_falls_into_open_cell_and_conserves_level() {
        let mut world = FakeWorld::default();
        world.cells.insert(TilePos::new(0, 1), CellularLiquidCell::Flow(CellularLiquidFlowCell {
            liquid: Some(1), level: 0.75, pressure: 0.75,
        }));
        let mut engine = LiquidCellEngine::with_seed(parameters(), 9);
        engine.visit_location(TilePos::new(0, 1));
        engine.update(&mut world);
        engine.update(&mut world);

        let upper = match world.cell(TilePos::new(0, 1)) {
            CellularLiquidCell::Flow(flow) => flow,
            other => panic!("unexpected upper cell: {other:?}"),
        };
        let lower = match world.cell(TilePos::new(0, 0)) {
            CellularLiquidCell::Flow(flow) => flow,
            other => panic!("unexpected lower cell: {other:?}"),
        };
        assert!(lower.level > 0.0);
        assert!((upper.level + lower.level - 0.75).abs() < 0.0001);
    }

    #[test]
    fn solid_neighbor_emits_liquid_collision() {
        let mut world = FakeWorld::default();
        world.cells.insert(TilePos::new(0, 0), CellularLiquidCell::Flow(CellularLiquidFlowCell {
            liquid: Some(1), level: 1.0, pressure: 1.0,
        }));
        world.cells.insert(TilePos::new(0, -1), CellularLiquidCell::Collision);
        let mut engine = LiquidCellEngine::with_seed(parameters(), 10);
        engine.visit_location(TilePos::new(0, 0));
        engine.update(&mut world);
        engine.update(&mut world);
        assert!(world.collisions.iter().any(|(position, liquid, collision)| {
            *position == TilePos::new(0, 0)
                && *liquid == 1
                && *collision == TilePos::new(0, -1)
        }));
    }

    #[test]
    fn unlike_liquids_emit_one_ordered_interaction_pair() {
        let mut world = FakeWorld::default();
        // Keep both liquids adjacent instead of allowing gravity to drain them.
        world.cells.insert(TilePos::new(0, -1), CellularLiquidCell::Collision);
        world.cells.insert(TilePos::new(1, -1), CellularLiquidCell::Collision);
        world.cells.insert(TilePos::new(0, 0), CellularLiquidCell::Flow(CellularLiquidFlowCell {
            liquid: Some(1), level: 1.0, pressure: 1.0,
        }));
        world.cells.insert(TilePos::new(1, 0), CellularLiquidCell::Flow(CellularLiquidFlowCell {
            liquid: Some(2), level: 1.0, pressure: 1.0,
        }));
        let mut engine = LiquidCellEngine::with_seed(parameters(), 11);
        engine.visit_location(TilePos::new(0, 0));
        engine.visit_location(TilePos::new(1, 0));
        engine.update(&mut world);
        engine.update(&mut world);
        assert_eq!(world.interactions.len(), 1);
    }
}
