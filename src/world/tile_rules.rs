//! The rules of `WorldImpl::splitTileModifications` and
//! `WorldServer::doApplyTileModifications` for one tile.
//!
//! The World runs them when it applies an edit, and the tile view lent to
//! scripts runs them when a script asks for one, so the answer a script gets
//! and what it reads back right after are what the World does.

use anyhow::{Context, Result};

use crate::game::TilePos;
use crate::root::GameplayDatabases;
use crate::world::tile_modification::TileModification;
use crate::world::tile_protocol::TileLayer;
use crate::world::w2::sector::{DenseTile, LiquidState};

const FIRST_META_MATERIAL_ID: u16 = 65_000;
const FIRST_META_MOD_ID: u16 = 65_520;
const EMPTY_MATERIAL_ID: u16 = 65_535;
const NO_MOD_ID: u16 = 65_535;
const EMPTY_LIQUID_ID: u8 = 0;
const CONSTRUCTION_DUNGEON_ID: u16 = 65_532;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileModificationApplicability {
    Apply,
    /// Only unsupported so far: another edit of the same list may support it.
    RetryAfterSibling,
    Reject,
}

/// What stands on the tile, as far as placing a foreground material cares.
#[derive(Debug, Clone, Copy, Default)]
pub struct TileOccupants {
    /// `EntityMap::tileIsOccupied`: an Object, Container or Plant.
    pub tile_entity: bool,
    /// `EntityMap::spaceIsOccupied`, already false when overlap is allowed.
    pub creature: bool,
}

pub fn collision_byte(kind: crate::root::CollisionKind) -> u8 {
    use crate::root::CollisionKind::*;
    match kind { Null => 0, None => 1, Platform => 2, Dynamic => 3, Slippery => 4, Block => 5 }
}

/// isConnectableMaterial.
pub fn is_connectable_material(material: u16) -> bool {
    !matches!(material, 65_534 | 65_535 | 65_526)
}

/// `neighbor` answers for the 3x3 neighbourhood; None is outside the World.
pub fn applicability(
    gameplay: &GameplayDatabases,
    position: TilePos,
    tile: &DenseTile,
    modification: TileModification,
    occupants: impl FnOnce() -> Result<TileOccupants>,
    mut neighbor: impl FnMut(TilePos) -> Result<Option<DenseTile>>,
) -> Result<TileModificationApplicability> {
    use TileModificationApplicability::*;
    let foreground_of = |layer: TileLayer| layer == TileLayer::Foreground;
    let answer = |good: bool| if good { Apply } else { Reject };
    Ok(match modification {
        TileModification::PlaceMaterial { layer, material, .. } => {
            let Some(definition) = gameplay.material(material) else { return Ok(Reject) };
            if material >= FIRST_META_MATERIAL_ID || definition.meta { return Ok(Reject); }
            let foreground = foreground_of(layer);
            if !foreground && definition.foreground_only { return Ok(Reject); }
            let (own, opposite) = if foreground { (tile.foreground_material, tile.background_material) }
                else { (tile.background_material, tile.foreground_material) };
            if own != EMPTY_MATERIAL_ID { return Ok(Reject); }
            if foreground {
                let occupants = occupants()?;
                if occupants.tile_entity || occupants.creature { return Ok(Reject); }
            }
            if is_connectable_material(opposite) { return Ok(Apply); }
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let position = TilePos::new(position.x + dx, position.y + dy);
                if position.y < 0 { return Ok(Apply); }
                let Some(tile) = neighbor(position)? else { continue };
                if is_connectable_material(if foreground { tile.foreground_material } else { tile.background_material }) {
                    return Ok(Apply);
                }
            }
            RetryAfterSibling
        }
        TileModification::PlaceMod { layer, tile_mod, .. } => {
            if tile_mod >= FIRST_META_MOD_ID || gameplay.tile_mod(tile_mod).is_none() { return Ok(Reject); }
            let (material, existing) = if foreground_of(layer) { (tile.foreground_material, tile.foreground_mod) }
                else { (tile.background_material, tile.background_mod) };
            answer(existing != tile_mod && gameplay.material(material).is_some_and(|value| value.supports_mods))
        }
        TileModification::PlaceMaterialColor { layer, color } => {
            if color >= 8 { return Ok(Reject); }
            let (material, existing, hue) = if foreground_of(layer) {
                (tile.foreground_material, tile.foreground_color, tile.foreground_hue)
            } else {
                (tile.background_material, tile.background_color, tile.background_hue)
            };
            answer(hue != 0 || (existing != color && gameplay.material(material).is_some_and(|value| value.multi_colored)))
        }
        // The server never refuses liquid; a solid tile just keeps none.
        TileModification::PlaceLiquid { .. } => Apply,
    })
}

/// Change one tile. The caller has asked `applicability` first.
pub fn apply(
    gameplay: &GameplayDatabases,
    tile: &mut DenseTile,
    liquid: &mut Option<LiquidState>,
    modification: TileModification,
) -> Result<()> {
    match modification {
        TileModification::PlaceMaterial { layer, material, hue_shift } => {
            let definition = gameplay.material(material).context("validated material definition disappeared")?;
            match layer {
                TileLayer::Foreground => {
                    tile.foreground_material = material;
                    if let Some(hue) = hue_shift { tile.foreground_hue = hue; }
                    tile.foreground_color = 0;
                    tile.collision = collision_byte(definition.collision_kind);
                    if material == EMPTY_MATERIAL_ID { tile.foreground_mod = NO_MOD_ID; }
                    if definition.blocks_liquid_flow { *liquid = None; }
                }
                TileLayer::Background => {
                    tile.background_material = material;
                    if let Some(hue) = hue_shift { tile.background_hue = hue; }
                    tile.background_color = 0;
                    if material == EMPTY_MATERIAL_ID {
                        tile.background_mod = NO_MOD_ID;
                    } else if let Some(source) = liquid.as_mut().filter(|liquid| liquid.source) {
                        // Placing a real background behind a source turns it
                        // into ordinary pressure-1 flow in Vanilla.
                        source.pressure = 1.0;
                        source.source = false;
                    }
                }
            }
            tile.dungeon_id = CONSTRUCTION_DUNGEON_ID;
        }
        TileModification::PlaceMod { layer: TileLayer::Foreground, tile_mod, hue_shift } => {
            tile.foreground_mod = tile_mod;
            if let Some(hue) = hue_shift { tile.foreground_mod_hue = hue; }
        }
        TileModification::PlaceMod { layer: TileLayer::Background, tile_mod, hue_shift } => {
            tile.background_mod = tile_mod;
            if let Some(hue) = hue_shift { tile.background_mod_hue = hue; }
        }
        TileModification::PlaceMaterialColor { layer: TileLayer::Foreground, color } => {
            tile.foreground_hue = 0;
            tile.foreground_color = color;
        }
        TileModification::PlaceMaterialColor { layer: TileLayer::Background, color } => {
            tile.background_hue = 0;
            tile.background_color = color;
        }
        TileModification::PlaceLiquid { liquid: placed, level } => {
            // WorldServer::modifyLiquid: isSolidColliding(foreground).
            use crate::root::CollisionKind::{None as Open, Platform};
            if tile.foreground_material != EMPTY_MATERIAL_ID
                && !gameplay.material(tile.foreground_material).is_some_and(|value| matches!(value.collision_kind, Open | Platform)) {
                return Ok(());
            }
            let current = liquid.unwrap_or(LiquidState { liquid_id: EMPTY_LIQUID_ID, source: false, level: 0.0, pressure: 0.0 });
            let level = if placed == EMPTY_LIQUID_ID { 0.0 }
                else if current.liquid_id == placed { current.level + level }
                else { level };
            let next = if current.source && current.liquid_id != placed { current } else {
                let empty = level <= 0.0;
                LiquidState {
                    liquid_id: if empty { EMPTY_LIQUID_ID } else { placed },
                    source: current.source,
                    level: if empty { 0.0 } else { level },
                    pressure: if empty { 0.0 } else { current.pressure },
                }
            };
            *liquid = (!next.is_empty()).then_some(next);
        }
    }
    Ok(())
}
