//! Server `world.*` callbacks for World template queries and World-owner
//! mutations (`WorldLuaBindings` WorldCallbacks /
//! ServerWorldCallbacks / WorldEnvironmentCallbacks).
//!
//! Queries answer synchronously from the snapshot and the live tile view.
//! Mutations are queued as `ScriptTileEffect`s and applied by the World
//! owner right after the script call, together with their packets.

use super::*;
use crate::gameplay_lua::DungeonChange;
use super::world_objects::ScriptTileEffect;
use crate::game::TilePos;

pub(super) fn dispatch_world_server(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Option<Result<JsonValue>> {
    let handled = matches!(name,
        "surfaceLevel" | "terrestrial" | "inSurfaceLayer" | "oceanLevel" | "skyTime" | "setSkyTime"
        | "setTileProtection" | "setDungeonGravity" | "setDungeonBreathable" | "setDungeonId" | "setPlayerStart"
        | "tileIsOccupied" | "radialTileQuery" | "liquidAlongLine" | "isPlayerModified" | "forceDestroyLiquid" | "loadRegion"
        | "pregenerateAddBiome" | "pregenerateExpandBiome" | "addBiomeRegion" | "expandBiomeRegion"
        | "setLayerEnvironmentBiome" | "setPlanetType");
    handled.then(|| callback(host, id, name, args))
}

fn opt_bool(args: &[JsonValue], index: usize) -> Option<bool> { args.get(index).and_then(JsonValue::as_bool) }

/// RectI from `[xMin, yMin, xMax, yMax]` (Lua RectI form).
fn rect_arg(args: &[JsonValue], index: usize) -> Result<[i32; 4]> {
    let a = array_arg(args, index)?;
    if a.len() != 4 { bail!("argument {} must be a rect [x0, y0, x1, y1]", index + 1); }
    Ok([f32_arg(a, 0)?.floor() as i32, f32_arg(a, 1)?.floor() as i32, f32_arg(a, 2)?.floor() as i32, f32_arg(a, 3)?.floor() as i32])
}

fn callback(host: &mut HostState, id: u64, name: &str, args: &[JsonValue]) -> Result<JsonValue> {
    let world = host.frame(id)?.world.clone();
    let template = world.template.clone();
    let width = world.geometry.width();
    match name {
        // WorldTemplate::surfaceLevel / worldParameters type / inSurfaceLayer
        // / blockInfo().oceanLiquidLevel.
        "surfaceLevel" => Ok(json!(template.surface_level.unwrap_or(world.geometry.height() as f32 / 2.0))),
        "terrestrial" => Ok(json!(template.terrestrial)),
        "inSurfaceLayer" => {
            let p = vec2_arg(args, 0)?;
            Ok(json!(template.in_surface_layer(p.x.floor() as i32, p.y.floor() as i32, width)))
        }
        "oceanLevel" => {
            let p = vec2_arg(args, 0)?;
            Ok(json!(template.ocean_level(p.x.floor() as i32, p.y.floor() as i32, width)))
        }
        // Sky::epochTime / setEpochTime.
        "skyTime" => Ok(json!(world.epoch_time)),
        "setSkyTime" => {
            let time = args.first().and_then(JsonValue::as_f64).context("setSkyTime expects a number")?;
            host.world_objects.tile_effects.push(ScriptTileEffect::SetSkyTime(time));
            Ok(JsonValue::Null)
        }
        "setTileProtection" => {
            let dungeon_id = i32_arg(args, 0)? as u16;
            let protected = bool_arg(args, 1)?;
            super::live_tiles(host, name)?.set_dungeon(dungeon_id, DungeonChange::Protected(protected));
            host.world_objects.tile_effects.push(ScriptTileEffect::SetTileProtection { dungeon_id, protected });
            Ok(JsonValue::Null)
        }
        "setDungeonGravity" => {
            let dungeon_id = i32_arg(args, 0)? as u16;
            let gravity = args.get(1).and_then(JsonValue::as_f64).map(|g| g as f32);
            super::live_tiles(host, name)?.set_dungeon(dungeon_id, DungeonChange::Gravity(gravity));
            host.world_objects.tile_effects.push(ScriptTileEffect::SetDungeonGravity { dungeon_id, gravity });
            Ok(JsonValue::Null)
        }
        "setDungeonBreathable" => {
            let dungeon_id = i32_arg(args, 0)? as u16;
            let breathable = opt_bool(args, 1);
            super::live_tiles(host, name)?.set_dungeon(dungeon_id, DungeonChange::Breathable(breathable));
            host.world_objects.tile_effects.push(ScriptTileEffect::SetDungeonBreathable { dungeon_id, breathable });
            Ok(JsonValue::Null)
        }
        "setDungeonId" => {
            let rect = rect_arg(args, 0)?;
            let dungeon_id = i32_arg(args, 1)? as u16;
            super::live_tiles(host, name)?.set_dungeon(dungeon_id, DungeonChange::Tiles(rect));
            host.world_objects.tile_effects.push(ScriptTileEffect::SetDungeonId { rect, dungeon_id });
            Ok(JsonValue::Null)
        }
        // ServerWorldCallbacks::setPlayerStart(pos, respawnInWorld = false).
        "setPlayerStart" => {
            let p = vec2_arg(args, 0)?;
            host.world_objects.tile_effects.push(ScriptTileEffect::SetPlayerStart { position: [p.x, p.y], respawn_in_world: opt_bool(args, 1).unwrap_or(false) });
            Ok(JsonValue::Null)
        }
        // WorldCallbacks::tileIsOccupied(pos, foreground = true, includeEphemeral = false)
        // -> WorldImpl::tileIsOccupied.
        "tileIsOccupied" => {
            let p = vec2_arg(args, 0)?;
            let (x, y) = (p.x.floor() as i32, p.y.floor() as i32);
            let foreground = opt_bool(args, 1).unwrap_or(true);
            let tiles = super::live_tiles(host, name)?;
            let (tile, _) = super::view_tile(tiles, x, y)?;
            if !foreground { return Ok(json!(tile.background_material != super::TILE_EMPTY_MATERIAL)); }
            if tile.foreground_material != super::TILE_EMPTY_MATERIAL { return Ok(json!(true)); }
            // EntityMap::tileIsOccupied: Objects, Containers and Plants;
            // ephemeral Plants only count with includeEphemeral.
            let include_ephemeral = opt_bool(args, 2).unwrap_or(false);
            if host.world_objects.pending_object_at(x, y, world.geometry.width() as i32).is_some() { return Ok(json!(true)); }
            Ok(json!(tiles.tile_entity_occupied(crate::game::TilePos::new(x, y), include_ephemeral)))
        }
        // tileAreaBrush(radius, center, false) filtered by material != Empty.
        "radialTileQuery" => {
            let center = vec2_arg(args, 0)?;
            let radius = f32_arg(args, 1)?;
            let foreground = string_arg(args, 2)?.eq_ignore_ascii_case("foreground");
            let tiles = super::live_tiles(host, name)?;
            let mut out = Vec::new();
            for t in crate::world::runtime::tile_area_brush(radius, [center.x, center.y]) {
                let (tile, _) = super::view_tile(tiles, t.x, t.y)?;
                let material = if foreground { tile.foreground_material } else { tile.background_material };
                if material != super::TILE_EMPTY_MATERIAL { out.push(json!([t.x, t.y])); }
            }
            Ok(JsonValue::Array(out))
        }
        // WorldCallbacks::liquidAlongLine: liquidLevel(RectF(x, y, 1, 1)) of
        // each block along the line.
        "liquidAlongLine" => {
            let start = vec2_arg(args, 0)?;
            let end = vec2_arg(args, 1)?;
            let delta = Vec2::new(world.geometry.diff_f32(end.x, start.x), end.y - start.y);
            let tiles = super::live_tiles(host, name)?;
            let mut out = Vec::new();
            super::for_blocks_along_line(start, delta, |x, y| {
                if let Some(liquid) = super::view_tile(tiles, x, y)?.1.filter(|l| l.liquid_id != 0) {
                    out.push(json!([[x, y], [liquid.liquid_id, liquid.level.min(1.0)]]));
                }
                Ok(true)
            })?;
            Ok(JsonValue::Array(out))
        }
        // WorldServer::isPlayerModified: any Construction / DestroyedBlock tile.
        "isPlayerModified" => {
            let [x0, y0, x1, y1] = rect_arg(args, 0)?;
            let tiles = super::live_tiles(host, name)?;
            for x in x0..x1 {
                for y in y0..y1 {
                    let id = super::view_tile(tiles, x, y)?.0.dungeon_id;
                    if id == crate::game::DungeonId::CONSTRUCTION.0 || id == crate::game::DungeonId::DESTROYED_BLOCK.0 { return Ok(json!(true)); }
                }
            }
            Ok(json!(false))
        }
        // ServerWorldCallbacks::forceDestroyLiquid: forceModifyTile(PlaceLiquid
        // empty) ignoring protection; returns the liquid that was there.
        "forceDestroyLiquid" => {
            let p = vec2_arg(args, 0)?;
            let position = TilePos::new(p.x.floor() as i32, p.y.floor() as i32);
            let gameplay = host.root.as_ref().context("tile modification requires assets")?.gameplay().clone();
            let tiles = super::live_tiles(host, name)?;
            let removal = crate::world::tile_modification::TileModification::PlaceLiquid { liquid: 0, level: 0.0 };
            match super::view_tile(tiles, position.x, position.y)?.1.filter(|l| l.liquid_id != 0) {
                Some(liquid) if tiles.modify_tile(&gameplay, position, removal, false, true)? => {
                    host.world_objects.tile_effects.push(ScriptTileEffect::ForceDestroyLiquid(position));
                    Ok(json!([liquid.liquid_id, liquid.level]))
                }
                _ => Ok(JsonValue::Null),
            }
        }
        // ServerWorldCallbacks::loadRegion: WorldServer::signalRegion queues
        // the inactive sectors and answers whether all are active now.
        // A Flux World is generated whole, so the area is always ready
        // (WorldServer::signalRegion of generated sectors).
        "pregenerateAddBiome" | "pregenerateExpandBiome" => Ok(json!(true)),
        "addBiomeRegion" => {
            let p = vec2_arg(args, 0)?;
            let biome = args.get(1).and_then(JsonValue::as_str).context("addBiomeRegion expects a biome name")?.to_owned();
            let sub_block_selector = args.get(2).and_then(JsonValue::as_str).context("addBiomeRegion expects a sub block selector")?.to_owned();
            let width = args.get(3).and_then(JsonValue::as_f64).context("addBiomeRegion expects a width")? as i32;
            host.world_objects.tile_effects.push(ScriptTileEffect::Terraform(crate::worldgen::TerraformEdit::AddBiome {
                position: [p.x.floor() as i32, p.y.floor() as i32], biome, sub_block_selector, width }));
            Ok(JsonValue::Null)
        }
        "expandBiomeRegion" => {
            let p = vec2_arg(args, 0)?;
            let width = args.get(1).and_then(JsonValue::as_f64).context("expandBiomeRegion expects a width")? as i32;
            host.world_objects.tile_effects.push(ScriptTileEffect::Terraform(crate::worldgen::TerraformEdit::ExpandBiome {
                position: [p.x.floor() as i32, p.y.floor() as i32], width }));
            Ok(JsonValue::Null)
        }
        "setLayerEnvironmentBiome" => {
            let p = vec2_arg(args, 0)?;
            host.world_objects.tile_effects.push(ScriptTileEffect::Terraform(crate::worldgen::TerraformEdit::LayerEnvironment {
                position: [p.x.floor() as i32, p.y.floor() as i32] }));
            Ok(JsonValue::Null)
        }
        "setPlanetType" => {
            let planet_type = args.first().and_then(JsonValue::as_str).context("setPlanetType expects a planet type")?.to_owned();
            let primary_biome = args.get(1).and_then(JsonValue::as_str).context("setPlanetType expects a primary biome")?.to_owned();
            host.world_objects.tile_effects.push(ScriptTileEffect::SetPlanetType { planet_type, primary_biome });
            Ok(JsonValue::Null)
        }
        "loadRegion" => {
            let region = super::integral_rect_arg(args, 0)?;
            host.region_signals.push(region);
            Ok(json!(world.loaded_area.region_active(region)))
        }
        _ => unreachable!(),
    }
}
