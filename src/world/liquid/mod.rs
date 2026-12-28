//! v0.35 development: Vanilla cellular-liquid authority.

pub mod cell_map;
mod cellular;
pub(crate) mod w2;

pub use cellular::{
    CellularLiquidCell, CellularLiquidFlowCell, CellularLiquidSourceCell,
    CellularLiquidWorld, LiquidCellEngine, LiquidId, NoProcessingLimitRegion,
};
