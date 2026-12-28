//! Debug-only `/debug selftest`: spawn every Monster / NPC / Stagehand type
//! near the admin, let the world simulate them, and record what happened.

use super::*;

#[derive(Debug, Clone, serde::Serialize)]
pub struct SelftestRow {
    pub kind: &'static str,
    pub name: String,
    pub spawn_error: Option<String>,
    pub entity: i32,
    pub start: [f32; 2],
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SelftestOutcome {
    pub kind: &'static str,
    pub name: String,
    /// alive | knockedOut | gone | scriptFailed | spawnFailed
    pub state: &'static str,
    pub detail: String,
}

impl RustWorldRuntime {
    /// Type names per class ("monster", "npc", "stagehand").
    pub fn selftest_names(&self, kind: &str) -> Vec<String> {
        let Some(root) = self.root.as_ref() else { return Vec::new() };
        let entities = root.entities();
        let mut names: Vec<String> = match kind {
            "monster" => entities.monster_names().map(str::to_owned).collect(),
            "npc" => entities.npc_names().map(str::to_owned).collect(),
            "stagehand" => entities.stagehand_names().map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        names.sort();
        names
    }

    pub fn selftest_spawn(&mut self, kind: &'static str, names: &[String], center: [f32; 2]) -> Vec<SelftestRow> {
        names.iter().enumerate().map(|(index, name)| {
            let position = Vec2::new(center[0] + (index as f32 - names.len() as f32 / 2.0) * 3.0, center[1] + 2.0);
            let seed = 0x5e1f_7e57u64 ^ index as u64;
            let spawned = match kind {
                "monster" => self.spawn_monster(name, seed, position),
                "npc" => self.spawn_npc(name, seed, position),
                _ => self.spawn_stagehand(serde_json::json!({"type": name}), Some(position)),
            };
            match spawned {
                Ok(handle) => SelftestRow { kind, name: name.clone(), spawn_error: None, entity: handle.id.0, start: [position.x, position.y] },
                Err(error) => SelftestRow { kind, name: name.clone(), spawn_error: Some(format!("{error:#}")), entity: 0, start: [position.x, position.y] },
            }
        }).collect()
    }

    /// Classify the batch, then remove whatever is still there.
    pub fn selftest_collect(&mut self, rows: Vec<SelftestRow>) -> Result<Vec<SelftestOutcome>> {
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let (state, detail) = if let Some(error) = &row.spawn_error {
                ("spawnFailed", error.clone())
            } else if let Some(entity) = self.server_entities.entity(crate::game::EntityId(row.entity)) {
                let health = entity.status.stats.resource("health");
                let position = entity.transform.position;
                let dy = position.y - row.start[1];
                let knocked = entity.creature.as_ref().is_some_and(|c| c.combat.knocked_out);
                let detail = format!("health {health:.1}, dy {dy:.1}");
                if entity.script_failed { ("scriptFailed", detail) }
                else if knocked { ("knockedOut", detail) }
                else { ("alive", detail) }
            } else {
                ("gone", String::from("removed during the run (death or despawn)"))
            };
            if row.spawn_error.is_none() && self.server_entities.contains(crate::game::EntityId(row.entity)) {
                let recipients = self.server_entities.clients_knowing(crate::game::EntityId(row.entity));
                if self.entities.entity_exists(row.entity) {
                    let broadcast = self.entities.destroy_server_entity_for(recipients, EntityDestroy {
                        entity_id: row.entity, final_net_state: Vec::new(), death: false,
                    })?;
                    self.enqueue_entity_broadcast(broadcast);
                }
                self.server_entities.despawn_id(crate::game::EntityId(row.entity));
            }
            out.push(SelftestOutcome { kind: row.kind, name: row.name, state, detail });
        }
        Ok(out)
    }
}

impl RustWorldRuntime {
    /// `/worldmap`: one RGB pixel per tile, rows bottom-up (BMP order).
    /// Foreground = light grey (dungeon tiles tinted orange), background
    /// only = dark grey, liquid = blue, empty = black, spawn = green.
    pub fn debug_tile_map(&mut self, rect: Option<[i32; 4]>) -> Result<(u32, u32, Vec<u8>, String)> {
        let geometry = self.storage.as_ref().map(|s| s.metadata.geometry).context("no world storage")?;
        let spawn = self.storage.as_ref().map(|s| s.metadata.spawn).unwrap_or(Vec2::new(0.0, 0.0));
        let [x0, y0, x1, y1] = rect.unwrap_or([0, 0, geometry.width() as i32, geometry.height() as i32]);
        let (width, height) = ((x1 - x0).max(1) as u32, (y1 - y0).max(1) as u32);
        if u64::from(width) * u64::from(height) > 16_000_000 { bail!("map too large ({width}x{height}); pass a rect"); }
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        let mut dungeon_columns = [i32::MAX, i32::MIN];
        for y in y0..y0 + height as i32 {
            for x in x0..x0 + width as i32 {
                let (tile, liquid) = self.tile_and_liquid(TilePos::new(geometry.xwrap_i32(x), y)).unwrap_or_default();
                let dungeon = tile.dungeon_id != crate::game::DungeonId::NONE.0;
                if dungeon { dungeon_columns = [dungeon_columns[0].min(x), dungeon_columns[1].max(x)]; }
                let rgb = if (x - spawn.x.floor() as i32).abs() <= 1 && (y - spawn.y.floor() as i32).abs() <= 1 { [0, 255, 0] }
                    else if tile.foreground_material != crate::root::EMPTY_MATERIAL_ID { if dungeon { [230, 150, 60] } else { [190, 190, 190] } }
                    else if liquid.is_some_and(|l| l.level > 0.0) { [40, 80, 220] }
                    else if tile.background_material != crate::root::EMPTY_MATERIAL_ID { if dungeon { [110, 70, 30] } else { [70, 70, 70] } }
                    else { [0, 0, 0] };
                pixels.extend_from_slice(&[rgb[2], rgb[1], rgb[0]]);
            }
        }
        let note = if dungeon_columns[0] <= dungeon_columns[1] { format!("dungeon tiles span x {}..{}", dungeon_columns[0], dungeon_columns[1]) } else { "no dungeon tiles".into() };
        Ok((width, height, pixels, note))
    }
}
