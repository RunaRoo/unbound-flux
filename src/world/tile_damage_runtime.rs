//! Vanilla-compatible tile damage lifecycle and block-drop resolution.
//!
//! The actor owns the active damaged-position set. This module keeps the
//! material/Mod selection and destruction rules separate from persistence,
//! networking, and ItemDrop spawning so later World implementations can reuse
//! the same gameplay contract.

use crate::{
    root::{ItemDescriptor, MaterialDamageProfile, RustRoot, EMPTY_MATERIAL_ID, NO_MOD_ID},
    world::{
        tile_protocol::{TileDamageType, TileLayer},
        w2::sector::DenseTile,
    },
};
use anyhow::Result;

pub const DESTROYED_BLOCK_DUNGEON_ID: u16 = 65_531;

#[derive(Debug, Clone)]
pub struct DestroyedTileLayer {
    pub drops: Vec<ItemDescriptor>,
    pub removed_material: bool,
    pub removed_mod: bool,
}

pub fn layer_material(tile: DenseTile, layer: TileLayer) -> u16 {
    match layer {
        TileLayer::Foreground => tile.foreground_material,
        TileLayer::Background => tile.background_material,
    }
}

pub fn layer_mod(tile: DenseTile, layer: TileLayer) -> u16 {
    match layer {
        TileLayer::Foreground => tile.foreground_mod,
        TileLayer::Background => tile.background_mod,
    }
}

pub fn damage_profile(
    root: &RustRoot,
    tile: DenseTile,
    layer: TileLayer,
    damage_type: TileDamageType,
) -> Result<Option<MaterialDamageProfile>> {
    let material_id = layer_material(tile, layer);
    let Some(material) = root.material_definition(material_id) else {
        return Ok(None);
    };
    if material.meta {
        return Ok(None);
    }
    let mod_id = layer_mod(tile, layer);
    let tile_mod = root.mod_definition(mod_id);
    let profile = match tile_mod {
        None => material.damage,
        Some(_) if damage_type == TileDamageType::Explosive => material.damage,
        Some(tile_mod) if tile_mod.breaks_with_tile => tile_mod.damage.sum(material.damage),
        Some(tile_mod) => tile_mod.damage,
    };
    Ok(Some(profile))
}

pub fn destroy_layer(
    root: &RustRoot,
    tile: &mut DenseTile,
    layer: TileLayer,
    generate_items: bool,
    destroy_mod_first: bool,
) -> Result<DestroyedTileLayer> {
    let material_id = layer_material(*tile, layer);
    let mod_id = layer_mod(*tile, layer);
    let material = root.material_definition(material_id);
    let tile_mod = root.mod_definition(mod_id);
    let remove_only_mod = tile_mod
        .is_some_and(|definition| destroy_mod_first && !definition.breaks_with_tile);

    let mut drops = Vec::new();
    let mut removed_material = false;
    let removed_mod;

    if remove_only_mod {
        if generate_items {
            push_drop(&mut drops, tile_mod.map(|definition| &definition.item_drop));
        }
        set_layer_mod(tile, layer, NO_MOD_ID);
        removed_mod = true;
    } else {
        if generate_items {
            push_drop(&mut drops, material.map(|definition| &definition.item_drop));
            push_drop(&mut drops, tile_mod.map(|definition| &definition.item_drop));
        }
        match layer {
            TileLayer::Foreground => {
                tile.foreground_material = EMPTY_MATERIAL_ID;
                tile.foreground_mod = NO_MOD_ID;
                tile.foreground_hue = 0;
                tile.foreground_mod_hue = 0;
                tile.foreground_color = 0;
                tile.collision = 1; // CollisionKind::None on the protocol wire.
            }
            TileLayer::Background => {
                tile.background_material = EMPTY_MATERIAL_ID;
                tile.background_mod = NO_MOD_ID;
                tile.background_hue = 0;
                tile.background_mod_hue = 0;
                tile.background_color = 0;
            }
        }
        removed_material = material_id != EMPTY_MATERIAL_ID;
        removed_mod = mod_id != NO_MOD_ID;
    }

    tile.dungeon_id = DESTROYED_BLOCK_DUNGEON_ID;
    Ok(DestroyedTileLayer { drops, removed_material, removed_mod })
}

fn set_layer_mod(tile: &mut DenseTile, layer: TileLayer, mod_id: u16) {
    match layer {
        TileLayer::Foreground => {
            tile.foreground_mod = mod_id;
            tile.foreground_mod_hue = 0;
        }
        TileLayer::Background => {
            tile.background_mod = mod_id;
            tile.background_mod_hue = 0;
        }
    }
}

fn push_drop(target: &mut Vec<ItemDescriptor>, descriptor: Option<&ItemDescriptor>) {
    if let Some(descriptor) = descriptor.filter(|descriptor| !descriptor.is_empty()) {
        target.push(descriptor.clone());
    }
}
