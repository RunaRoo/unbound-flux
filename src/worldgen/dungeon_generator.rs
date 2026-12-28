//! Direct Rust translation of the executable `DungeonGenerator` control
//! flow. Parsing remains in `dungeon_stamp`; this module owns selection,
//! connector traversal, phase ordering, collision rules and writer flushing.

use super::{
    dungeon::{CompiledDungeonDefinition, DungeonDefinition, DungeonDefinitionSummary},
    dungeon_stamp::{
        Brush, Connector, Direction, DungeonBaseTile, DungeonClearOperation,
        DungeonDeferredEntity, DungeonPlacementRejection, DungeonStampAttempt, DungeonStampPlan, DungeonStampStats,
        DungeonTile, Part, PlacementLevelConstraint, Rule,
    },
    random::{self, RandomSource, StaticPart},
};
use crate::{
    assets::AssetDatabase,
    game::{DungeonId, TilePos, Vec2, WorldGeometry},
    root::{gameplay::BIOME_MOD_ID, GameplayDatabases, EMPTY_MATERIAL_ID, NO_MOD_ID},
    world::w2::sector::LiquidState,
};
use anyhow::{bail, Context, Result};
use serde_json::Value as JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

const NO_DUNGEON_ID: u16 = DungeonId::NONE.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Clear,
    Wall,
    Mods,
    Object,
    BiomeTrees,
    BiomeItems,
    Wire,
    Item,
    Npc,
    DungeonId,
}

const PHASES: &[Phase] = &[
    Phase::Clear,
    Phase::Wall,
    Phase::Mods,
    Phase::Object,
    Phase::BiomeTrees,
    Phase::BiomeItems,
    Phase::Wire,
    Phase::Item,
    Phase::Npc,
    Phase::DungeonId,
];

#[derive(Debug, Clone, Copy)]
struct Bounds {
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
}

impl Bounds {
    fn point(position: TilePos) -> Self {
        Self {
            min_x: position.x,
            min_y: position.y,
            max_x: position.x,
            max_y: position.y,
        }
    }

    fn include(&mut self, position: TilePos) {
        self.min_x = self.min_x.min(position.x);
        self.min_y = self.min_y.min(position.y);
        self.max_x = self.max_x.max(position.x);
        self.max_y = self.max_y.max(position.y);
    }

    fn as_exclusive(self) -> [i32; 4] {
        [
            self.min_x,
            self.min_y,
            self.max_x.saturating_add(1),
            self.max_y.saturating_add(1),
        ]
    }
}


struct DungeonGeneratorWriter<'a, F>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    gameplay: &'a GameplayDatabases,
    geometry: WorldGeometry,
    base_tile: &'a mut F,
    plan: DungeonStampPlan,
    mark_dungeon_id: Option<u16>,
    pending_liquids: BTreeMap<TilePos, LiquidState>,
    global_wires: BTreeMap<Arc<str>, BTreeSet<TilePos>>,
    open_local_wires: BTreeMap<Arc<str>, BTreeSet<TilePos>>,
    local_wires: Vec<BTreeSet<TilePos>>,
    current_bounds: Option<Bounds>,
    /// `m_terrainMarkingSurfaceLevel`: set for dungeons that blend with the
    /// terrain (terrestrial layer dungeons). Placement rules then compare
    /// against this level instead of the generated terrain, which is blended
    /// around the dungeon afterwards.
    terrain_marking_surface_level: Option<i32>,
}

impl<'a, F> DungeonGeneratorWriter<'a, F>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    fn new(
        gameplay: &'a GameplayDatabases,
        geometry: WorldGeometry,
        base_tile: &'a mut F,
        dungeon_name: &str,
        terrain_marking_surface_level: Option<i32>,
    ) -> Self {
        Self {
            terrain_marking_surface_level,
            gameplay,
            geometry,
            base_tile,
            plan: DungeonStampPlan {
                stats: DungeonStampStats {
                    dungeon: dungeon_name.to_owned(),
                    ..DungeonStampStats::default()
                },
                ..DungeonStampPlan::default()
            },
            mark_dungeon_id: None,
            pending_liquids: BTreeMap::new(),
            global_wires: BTreeMap::new(),
            open_local_wires: BTreeMap::new(),
            local_wires: Vec::new(),
            current_bounds: None,
        }
    }

    fn wrap(&self, position: TilePos) -> TilePos {
        TilePos::new(self.geometry.xwrap_i32(position.x), position.y)
    }

    fn mark_position(&mut self, position: TilePos) {
        match &mut self.current_bounds {
            Some(bounds) => bounds.include(position),
            None => self.current_bounds = Some(Bounds::point(position)),
        }
        if let Some(dungeon_id) = self.mark_dungeon_id {
            let wrapped = self.wrap(position);
            self.plan.tiles.entry(wrapped).or_default().dungeon_id = Some(dungeon_id);
        }
    }

    fn finish_part(&mut self) {
        for (_, positions) in std::mem::take(&mut self.open_local_wires) {
            self.local_wires.push(positions);
        }
        if let Some(bounds) = self.current_bounds.take() {
            self.plan.bounding_boxes.push(bounds.as_exclusive());
        }
        self.plan.stats.placed_parts = self.plan.stats.placed_parts.saturating_add(1);
    }

    fn merged_base_tile(&mut self, position: TilePos) -> Result<DungeonBaseTile> {
        let unwrapped = position;
        let position = self.wrap(position);
        let mut base = (self.base_tile)(position)?;
        if let Some(stamp) = self.plan.tiles.get(&position) {
            if let Some(material) = stamp.foreground_material {
                base.foreground_solid = material != EMPTY_MATERIAL_ID;
            }
            if let Some(material) = stamp.background_material {
                base.background_solid = material != EMPTY_MATERIAL_ID;
            }
            // A biome material is a real block.
            if stamp.foreground_biome_variant.is_some() { base.foreground_solid = true; }
            if stamp.background_biome_variant.is_some() { base.background_solid = true; }
            if stamp.clear_liquid {
                base.liquid = false;
            }
            if stamp.liquid.is_some() {
                base.liquid = true;
            }
            if let Some(dungeon_id) = stamp.dungeon_id {
                base.dungeon_id = dungeon_id;
            }
        }
        if self.pending_liquids.contains_key(&unwrapped) {
            base.liquid = true;
        }
        Ok(base)
    }

    fn other_dungeon_present(&mut self, position: TilePos) -> Result<bool> {
        let wrapped = self.wrap(position);
        Ok((self.base_tile)(wrapped)?.dungeon_id != NO_DUNGEON_ID)
    }

    fn check_solid(&mut self, position: TilePos, foreground: bool) -> Result<bool> {
        if let Some(level) = self.terrain_marking_surface_level {
            return Ok(position.y < level);
        }
        let base = self.merged_base_tile(position)?;
        Ok(if foreground { base.foreground_solid } else { base.background_solid })
    }

    fn check_open(&mut self, position: TilePos, foreground: bool) -> Result<bool> {
        if let Some(level) = self.terrain_marking_surface_level {
            return Ok(position.y >= level);
        }
        Ok(!self.check_solid(position, foreground)?)
    }

    fn check_liquid(&mut self, position: TilePos) -> Result<bool> {
        Ok(self.merged_base_tile(position)?.liquid)
    }

    fn set_mark_dungeon_id(&mut self, value: Option<u16>) {
        self.mark_dungeon_id = value;
    }

    fn set_foreground_material(
        &mut self,
        position: TilePos,
        material: u16,
        hue: u8,
        color: u8,
    ) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        // Vanilla keeps one foreground material per cell: the last write wins.
        stamp.foreground_material = Some(material);
        stamp.foreground_biome_variant = None;
        stamp.foreground_hue = Some(hue);
        stamp.foreground_color = Some(color);
        self.mark_position(position);
    }

    fn set_background_material(
        &mut self,
        position: TilePos,
        material: u16,
        hue: u8,
        color: u8,
    ) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.background_material = Some(material);
        stamp.background_biome_variant = None;
        stamp.background_hue = Some(hue);
        stamp.background_color = Some(color);
        self.mark_position(position);
    }

    fn set_foreground_mod(&mut self, position: TilePos, tile_mod: u16, hue: u8) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.foreground_mod = Some(tile_mod);
        stamp.foreground_mod_hue = Some(hue);
        self.mark_position(position);
    }

    fn set_background_mod(&mut self, position: TilePos, tile_mod: u16, hue: u8) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.background_mod = Some(tile_mod);
        stamp.background_mod_hue = Some(hue);
        self.mark_position(position);
    }

    fn set_foreground_biome_material(&mut self, position: TilePos, variant: u8) {
        // SurfaceBrush: setForegroundMaterial(biome material, 0, default
        // colour), replacing whatever material an earlier brush wrote.
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.foreground_biome_variant = Some(variant);
        stamp.foreground_material = None;
        stamp.foreground_hue = Some(0);
        stamp.foreground_color = Some(0);
        self.mark_position(position);
    }

    fn set_background_biome_material(&mut self, position: TilePos, variant: u8) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.background_biome_variant = Some(variant);
        stamp.background_material = None;
        stamp.background_hue = Some(0);
        stamp.background_color = Some(0);
        self.mark_position(position);
    }

    fn needs_foreground_biome_mod(&self, position: TilePos) -> bool {
        let position = self.wrap(position);
        let Some(stamp) = self.plan.tiles.get(&position) else { return false; };
        if stamp.foreground_biome_variant.is_none() {
            return false;
        }
        let above = self.wrap(TilePos::new(position.x, position.y.saturating_add(1)));
        self.plan.tiles.get(&above).map_or(true, |above| {
            above.foreground_material == Some(EMPTY_MATERIAL_ID)
                || (above.foreground_material.is_none() && above.foreground_biome_variant.is_none())
        })
    }

    fn needs_background_biome_mod(&self, position: TilePos) -> bool {
        let position = self.wrap(position);
        let Some(stamp) = self.plan.tiles.get(&position) else { return false; };
        if stamp.background_biome_variant.is_none() {
            return false;
        }
        let above = self.wrap(TilePos::new(position.x, position.y.saturating_add(1)));
        self.plan.tiles.get(&above).map_or(true, |above| {
            let back_open = above.background_material == Some(EMPTY_MATERIAL_ID)
                || (above.background_material.is_none() && above.background_biome_variant.is_none());
            let front_open = above.foreground_material == Some(EMPTY_MATERIAL_ID)
                || (above.foreground_material.is_none() && above.foreground_biome_variant.is_none());
            back_open && front_open
        })
    }

    fn clear(&mut self, position: TilePos) {
        let wrapped = self.wrap(position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.foreground_material = Some(EMPTY_MATERIAL_ID);
        stamp.background_material = Some(EMPTY_MATERIAL_ID);
        stamp.foreground_biome_variant = None;
        stamp.background_biome_variant = None;
        stamp.foreground_mod = Some(NO_MOD_ID);
        stamp.background_mod = Some(NO_MOD_ID);
        stamp.foreground_hue = Some(0);
        stamp.background_hue = Some(0);
        stamp.foreground_mod_hue = Some(0);
        stamp.background_mod_hue = Some(0);
        stamp.foreground_color = Some(0);
        stamp.background_color = Some(0);
        stamp.liquid = None;
        stamp.clear_liquid = true;
        self.pending_liquids.remove(&position);
        self.mark_position(position);
    }

    fn clear_liquid(&mut self, position: TilePos) {
        let wrapped = self.wrap(position);
        self.pending_liquids.remove(&position);
        let stamp = self.plan.tiles.entry(wrapped).or_default();
        stamp.liquid = None;
        stamp.clear_liquid = true;
        self.mark_position(position);
    }

    fn request_liquid(&mut self, position: TilePos, liquid: LiquidState) {
        self.pending_liquids.insert(position, liquid);
    }

    fn clear_tile_entities(
        &mut self,
        bounds: [i32; 4],
        positions: Vec<TilePos>,
        clear_anchored_objects: bool,
        source_part: &str,
    ) {
        let positions = positions
            .into_iter()
            .map(|position| {
                let wrapped = self.wrap(position);
                [wrapped.x, wrapped.y]
            })
            .collect();
        self.plan.clear_operations.push(DungeonClearOperation {
            bounds,
            positions,
            clear_anchored_objects,
            source_part: source_part.to_owned(),
        });
    }

    fn set_dungeon_id(&mut self, position: TilePos, dungeon_id: u16) {
        let wrapped = self.wrap(position);
        self.plan.tiles.entry(wrapped).or_default().dungeon_id = Some(dungeon_id);
    }

    fn place_entity(
        &mut self,
        family: &str,
        name: &str,
        position: TilePos,
        parameters: JsonValue,
        direction: Option<&str>,
        source_part: &str,
    ) {
        self.plan.deferred_entities.push(DungeonDeferredEntity {
            family: family.to_owned(),
            name: name.to_owned(),
            position: [position.x as f32, position.y as f32],
            parameters,
            direction: direction.map(str::to_owned),
            source_part: source_part.to_owned(),
        });
        self.mark_position(position);
    }

    fn request_wire(&mut self, position: TilePos, group: Arc<str>, local: bool) {
        if local {
            self.open_local_wires
                .entry(group.clone())
                .or_default()
                .insert(position);
        } else {
            self.global_wires
                .entry(group.clone())
                .or_default()
                .insert(position);
        }
    }

    fn set_player_start(&mut self, position: TilePos) {
        self.plan.player_start = Some(Vec2::new(position.x as f32, position.y as f32));
    }

    fn flush_liquid(&mut self) {
        let mut by_liquid = BTreeMap::<u8, BTreeSet<TilePos>>::new();
        for (position, liquid) in &self.pending_liquids {
            by_liquid.entry(liquid.liquid_id).or_default().insert(*position);
        }
        for positions in by_liquid.values_mut() {
            while let Some(first) = positions.iter().next().copied() {
                positions.remove(&first);
                let mut open = VecDeque::from([first]);
                let mut region = BTreeSet::from([first]);
                while let Some(position) = open.pop_front() {
                    for delta in [
                        TilePos::new(1, 0),
                        TilePos::new(-1, 0),
                        TilePos::new(0, 1),
                        TilePos::new(0, -1),
                    ] {
                        let neighbour = TilePos::new(
                            position.x.saturating_add(delta.x),
                            position.y.saturating_add(delta.y),
                        );
                        if positions.remove(&neighbour) {
                            region.insert(neighbour);
                            open.push_back(neighbour);
                        }
                    }
                }
                let highest = region.iter().map(|position| position.y).max().unwrap_or(first.y);
                for position in region {
                    if let Some(liquid) = self.pending_liquids.get_mut(&position) {
                        liquid.pressure = 1.0 + (highest - position.y) as f32;
                    }
                }
            }
        }
        for (position, liquid) in std::mem::take(&mut self.pending_liquids) {
            let wrapped = self.wrap(position);
            {
                let stamp = self.plan.tiles.entry(wrapped).or_default();
                stamp.liquid = Some(liquid);
                stamp.clear_liquid = false;
            }
            self.mark_position(position);
        }
    }

    fn flush(mut self, closed_connectors: usize) -> DungeonStampPlan {
        self.flush_liquid();

        // Wires are emitted as typed descriptors until the World entity wiring
        // facade admits exact object-node endpoints. They remain grouped here,
        // rather than being flattened into unrelated tile annotations.
        let geometry = self.geometry;
        for (index, group) in self.local_wires.iter().enumerate() {
            self.plan.deferred_entities.push(DungeonDeferredEntity {
                family: "wireGroupLocal".to_owned(),
                name: format!("local:{index}"),
                position: [0.0, 0.0],
                parameters: serde_json::json!({
                    "local": true,
                    "positions": group
                        .iter()
                        .map(|position| [geometry.xwrap_i32(position.x), position.y])
                        .collect::<Vec<_>>()
                }),
                direction: None,
                source_part: "<dungeon-writer>".to_owned(),
            });
        }
        for (name, group) in &self.global_wires {
            self.plan.deferred_entities.push(DungeonDeferredEntity {
                family: "wireGroupGlobal".to_owned(),
                name: name.to_string(),
                position: [0.0, 0.0],
                parameters: serde_json::json!({
                    "local": false,
                    "positions": group
                        .iter()
                        .map(|position| [geometry.xwrap_i32(position.x), position.y])
                        .collect::<Vec<_>>()
                }),
                direction: None,
                source_part: "<dungeon-writer>".to_owned(),
            });
        }

        for entity in &mut self.plan.deferred_entities {
            entity.position[0] = geometry.xwrap_f32(entity.position[0]);
        }

        // Preserve Vanilla's deterministic placement-family order. The real
        // object, NPC, item and wiring factories are still a separate service
        // boundary, so this plan retains typed descriptors without claiming
        // that those entities have already been instantiated.
        self.plan.deferred_entities.sort_by(|left, right| {
            entity_phase_rank(&left.family)
                .cmp(&entity_phase_rank(&right.family))
                .then_with(|| {
                    let left_key = left.position[1] + left.position[0] / 1000.0;
                    let right_key = right.position[1] + right.position[0] / 1000.0;
                    left_key.total_cmp(&right_key)
                })
                .then_with(|| left.source_part.cmp(&right.source_part))
                .then_with(|| left.name.cmp(&right.name))
        });

        self.plan.stats.stamped_tiles = self.plan.tiles.len();
        self.plan.stats.deferred_entities = self.plan.deferred_entities.len();
        self.plan.stats.closed_connectors = closed_connectors;
        self.plan
    }
}

pub(super) struct DungeonGeneratorService;

impl DungeonGeneratorService {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn generate<F>(
        definition: &DungeonDefinition,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        requested_position: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        terrain_marking_surface_level: Option<i32>,
        mut base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        geometry.validate()?;
        let compiled = definition.compiled(assets)?;
        let parts = &compiled.parts;
        let mut random = RandomSource::new(seed);
        let anchor = match pick_anchor(compiled, threat_level, &mut random)? {
            Ok(anchor) => anchor,
            Err(rejection) => return Ok(DungeonStampAttempt::Rejected(rejection)),
        };
        let level = match &anchor.placement_level_constraint {
            PlacementLevelConstraint::Valid(level) => *level,
            PlacementLevelConstraint::Rejected(rejection) => {
                return Ok(DungeonStampAttempt::Rejected(rejection.clone()));
            }
        };
        let base_position = TilePos::new(requested_position.x, requested_position.y - level);
        let mut writer = DungeonGeneratorWriter::new(
            gameplay,
            geometry,
            &mut base_tile,
            &compiled.summary.name,
            terrain_marking_surface_level,
        );
        // DungeonGenerator::generate: forcePlacement skips anchor->canPlace.
        if !force_placement {
            if let Some(rejection) = part_rejection(&anchor, base_position, &mut writer)? {
                return Ok(DungeonStampAttempt::Rejected(rejection));
            }
        }
        let plan = build_dungeon(
            &compiled.summary,
            parts,
            anchor,
            base_position,
            threat_level,
            dungeon_id,
            false,
            &mut random,
            writer,
        )?;
        Ok(DungeonStampAttempt::Placed(plan))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn generate_micro<F>(
        definition: &DungeonDefinition,
        assets: &AssetDatabase,
        gameplay: &GameplayDatabases,
        geometry: WorldGeometry,
        bounds: [i32; 4],
        requested_position: TilePos,
        seed: u64,
        threat_level: f32,
        dungeon_id: u16,
        force_placement: bool,
        mut base_tile: F,
    ) -> Result<DungeonStampAttempt>
    where
        F: FnMut(TilePos) -> Result<DungeonBaseTile>,
    {
        geometry.validate()?;
        let compiled = definition.compiled(assets)?;
        let parts = &compiled.parts;
        let mut random = RandomSource::new(seed);
        let anchor = match pick_anchor(compiled, threat_level, &mut random)? {
            Ok(anchor) => anchor,
            Err(rejection) => return Ok(DungeonStampAttempt::Rejected(rejection)),
        };
        let mut writer = DungeonGeneratorWriter::new(
            gameplay,
            geometry,
            &mut base_tile,
            &compiled.summary.name,
            None,
        );
        let base = TilePos::new(
            requested_position.x - anchor.anchor_point.x,
            requested_position.y - anchor.anchor_point.y,
        );
        if force_placement {
            return Ok(DungeonStampAttempt::Placed(build_dungeon(
                &compiled.summary,
                parts,
                anchor,
                base,
                threat_level,
                dungeon_id,
                true,
                &mut random,
                writer,
            )?));
        }

        for shift in [0, 1, 2, 3, -1, -2, -3] {
            let candidate = TilePos::new(base.x, base.y.saturating_add(shift));
            if !part_fits_bounds(&anchor, candidate, bounds) {
                continue;
            }
            // Vanilla asks for the collision first. Neither check changes
            // anything, and this one usually fails on its first tiles while a
            // part without a collision has to be read to the end.
            if part_misfit(&anchor, candidate, &mut writer)?.is_none()
                && !micro_anchor_collides(&anchor, candidate, &mut writer)?
            {
                return Ok(DungeonStampAttempt::Placed(build_dungeon(
                    &compiled.summary,
                    parts,
                    anchor,
                    candidate,
                    threat_level,
                    dungeon_id,
                    false,
                    &mut random,
                    writer,
                )?));
            }
        }

        Ok(DungeonStampAttempt::Rejected(
            DungeonPlacementRejection::new(
                "MicroDungeonPlacementFailed",
                format!(
                    "microdungeon '{}' did not fit any Vanilla placement shift at {},{}",
                    compiled.summary.name, requested_position.x, requested_position.y
                ),
                true,
            ),
        ))
    }
}

fn pick_anchor(
    dungeon: &CompiledDungeonDefinition,
    threat_level: f32,
    random: &mut RandomSource,
) -> Result<std::result::Result<Arc<Part>, DungeonPlacementRejection>> {
    if let Some(index) = dungeon.anchors.iter().position(Option::is_none) {
        bail!("dungeon '{}' references unknown anchor part '{}'", dungeon.summary.name, dungeon.summary.anchors[index]);
    }
    // Asked once per candidate, of packs with hundreds of anchors.
    let mut valid = dungeon.anchors.iter().flatten().filter(|part| part.threat_allowed(threat_level));
    let count = valid.clone().count();
    if count == 0 {
        return Ok(Err(DungeonPlacementRejection::new(
            "NoThreatCompatibleAnchor",
            format!(
                "dungeon '{}' has no anchor compatible with threat level {threat_level}",
                dungeon.summary.name
            ),
            false,
        )));
    }
    let index = random.u64_range(0, count as u64 - 1) as usize;
    Ok(Ok(valid.nth(index).expect("index below the count").clone()))
}

#[allow(clippy::too_many_arguments)]
fn build_dungeon<F>(
    summary: &DungeonDefinitionSummary,
    parts: &crate::core::star_hash::StarStringMap<Arc<Part>>,
    anchor: Arc<Part>,
    base_position: TilePos,
    threat_level: f32,
    dungeon_id: u16,
    force_placement: bool,
    random: &mut RandomSource,
    mut writer: DungeonGeneratorWriter<'_, F>,
) -> Result<DungeonStampPlan>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    let mut open = VecDeque::<(Arc<Part>, TilePos)>::new();
    let mut placement_counter = BTreeMap::<Arc<str>, usize>::new();
    let mut modified_tiles = BTreeSet::<TilePos>::new();
    let mut preserve_tiles = BTreeSet::<TilePos>::new();
    let mut closed_connectors = BTreeSet::<TilePos>::new();
    let mut pieces_placed = 0usize;
    let mut placed_log = vec![format!("{}@{},{}", anchor.name, base_position.x, base_position.y)];

    place_part(
        &anchor,
        base_position,
        dungeon_id,
        &preserve_tiles,
        &mut writer,
    )?;
    record_placed_part(
        &anchor,
        base_position,
        &mut preserve_tiles,
        &mut modified_tiles,
    );
    open.push_back((anchor.clone(), base_position));
    *placement_counter.entry(anchor.name.clone()).or_default() += 1;
    pieces_placed += 1;

    let origin = TilePos::new(
        base_position.x + anchor.width / 2,
        base_position.y + anchor.height / 2,
    );

    while let Some((parent, parent_position)) = open.pop_front() {
        for connector in &parent.connectors {
            let connector_position = TilePos::new(
                parent_position.x + connector.offset.x,
                parent_position.y + connector.offset.y,
            );
            if closed_connectors.contains(&connector_position) {
                continue;
            }
            let mut options = find_connectable_parts(parts, &parent, connector);
            while !options.is_empty() {
                let selected = choose_weighted_option(&options, random);
                let (part, option_connector) = options.remove(selected);
                let adjustment = option_connector.direction.adjustment();
                let part_position = TilePos::new(
                    connector_position.x - option_connector.offset.x + adjustment.x,
                    connector_position.y - option_connector.offset.y + adjustment.y,
                );
                let option_position = TilePos::new(
                    connector_position.x + adjustment.x,
                    connector_position.y + adjustment.y,
                );

                if !part.ignore_part_maximum {
                    if pieces_placed >= summary.max_parts.max(0) as usize {
                        continue;
                    }
                    let dx = (part_position.x - origin.x) as f64;
                    let dy = (part_position.y - origin.y) as f64;
                    if (dx * dx + dy * dy).sqrt() > f64::from(summary.max_radius) {
                        continue;
                    }
                }
                if part.maximum_placements.is_some_and(|maximum| {
                    placement_counter.get(&part.name).copied().unwrap_or(0) >= maximum
                }) {
                    continue;
                }
                if part.do_not_combine_with.iter().any(|name| {
                    placement_counter.get(name).copied().unwrap_or(0) > 0
                }) {
                    continue;
                }
                if part_collides_with_places(&part, part_position, &preserve_tiles) {
                    continue;
                }
                if !part.threat_allowed(threat_level) {
                    continue;
                }
                if !force_placement && part_misfit(&part, part_position, &mut writer)?.is_some() {
                    continue;
                }

                place_part(
                    &part,
                    part_position,
                    dungeon_id,
                    &preserve_tiles,
                    &mut writer,
                )?;
                record_placed_part(
                    &part,
                    part_position,
                    &mut preserve_tiles,
                    &mut modified_tiles,
                );
                placed_log.push(format!("{}@{},{}", part.name, part_position.x, part_position.y));
                open.push_back((part.clone(), part_position));
                *placement_counter.entry(part.name.clone()).or_default() += 1;
                pieces_placed += 1;
                closed_connectors.insert(connector_position);
                closed_connectors.insert(option_position);
                break;
            }
        }
    }

    writer.plan.modified_tiles = modified_tiles
        .into_iter()
        .map(|position| writer.wrap(position))
        .collect();
    let mut plan = writer.flush(closed_connectors.len());
    plan.stats.parts = placed_log;
    plan.stats.part_bounds = plan.bounding_boxes.clone();
    plan.stats.bounds = plan.bounding_boxes.iter().copied().reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
    Ok(plan)
}

fn record_placed_part(
    part: &Part,
    position: TilePos,
    preserve_tiles: &mut BTreeSet<TilePos>,
    modified_tiles: &mut BTreeSet<TilePos>,
) {
    for (offset, tile) in &part.tiles {
        let world = TilePos::new(position.x + offset.x, position.y + offset.y);
        if tile.occupies() {
            preserve_tiles.insert(world);
        }
        if tile.modifies() {
            modified_tiles.insert(world);
        }
    }
}

fn find_connectable_parts(
    parts: &crate::core::star_hash::StarStringMap<Arc<Part>>,
    parent: &Part,
    connector: &Connector,
) -> Vec<(Arc<Part>, Connector)> {
    let mut output = Vec::new();
    for part in parts.values() {
        if does_not_connect(part, parent) {
            continue;
        }
        for candidate in &part.connectors {
            if connectors_match(candidate, connector) {
                output.push((part.clone(), candidate.clone()));
            }
        }
    }
    output
}

fn does_not_connect(left: &Part, right: &Part) -> bool {
    let right_name = right.name.to_ascii_lowercase();
    let left_name = left.name.to_ascii_lowercase();
    left.do_not_connect_to.iter().any(|name| name.as_ref() == right_name)
        || right.do_not_connect_to.iter().any(|name| name.as_ref() == left_name)
}

fn connectors_match(candidate: &Connector, parent: &Connector) -> bool {
    !candidate.forward_only
        && candidate.value == parent.value
        && (candidate.direction == Direction::Any
            || parent.direction == Direction::Any
            || candidate.direction == parent.direction.opposite())
}

fn choose_weighted_option(
    options: &[(Arc<Part>, Connector)],
    random: &mut RandomSource,
) -> usize {
    let distribution = options
        .iter()
        .map(|(part, _)| part.chance as f32)
        .sum::<f32>();
    let mut pick = random.f32() * distribution;
    for (index, (part, _)) in options.iter().enumerate() {
        pick -= part.chance as f32;
        if pick <= 0.0 {
            return index;
        }
    }
    options.len().saturating_sub(1)
}

fn part_collides_with_places(
    part: &Part,
    position: TilePos,
    places: &BTreeSet<TilePos>,
) -> bool {
    // This mirrors Vanilla literally. `overrideAllowAlways` returns
    // true here and true in canPlace; preserving that observable source
    // behavior is preferable to silently inventing alternate semantics.
    if part.override_allow_always {
        return true;
    }
    part.tiles.iter().any(|(offset, tile)| {
        tile.occupies()
            && places.contains(&TilePos::new(
                position.x + offset.x,
                position.y + offset.y,
            ))
    })
}

/// Why a part cannot stand somewhere. Tens of thousands of candidates fail
/// per planet, so the text is only made for the ones that are reported.
enum Misfit {
    BelowWorld,
    OtherDungeon,
    Rule { code: &'static str, reason: &'static str },
}

/// `Part::canPlace`: the first tile (as part offset) that does not fit.
fn part_misfit<F>(
    part: &Part,
    position: TilePos,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<Option<(TilePos, Misfit)>>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    if part.override_allow_always {
        return Ok(None);
    }
    for (offset, tile) in &part.tiles {
        let world = TilePos::new(position.x + offset.x, position.y + offset.y);
        if world.y < 0 {
            return Ok(Some((offset, Misfit::BelowWorld)));
        }
        if writer.other_dungeon_present(world)? {
            return Ok(Some((offset, Misfit::OtherDungeon)));
        }
        if let Some(misfit) = tile_misfit(tile, world, writer)? {
            return Ok(Some((offset, misfit)));
        }
    }
    Ok(None)
}

/// `part_misfit` described for logs and reports.
fn part_rejection<F>(
    part: &Part,
    position: TilePos,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<Option<DungeonPlacementRejection>>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    let Some((offset, misfit)) = part_misfit(part, position, writer)? else { return Ok(None); };
    let world = TilePos::new(position.x + offset.x, position.y + offset.y);
    let (code, reason) = match misfit {
        Misfit::BelowWorld => ("OutOfBounds", format!("part '{}' reaches negative World y={}", part.name, world.y)),
        Misfit::OtherDungeon => ("OtherDungeonPresent", format!("part '{}' overlaps an existing dungeon id", part.name)),
        Misfit::Rule { code, reason } => (code, reason.to_owned()),
    };
    Ok(Some(
        DungeonPlacementRejection::new(code, reason, true)
            .with_part(part.name.to_string())
            .with_positions(offset, writer.wrap(world)),
    ))
}

fn tile_misfit<F>(
    tile: &DungeonTile,
    position: TilePos,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<Option<Misfit>>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    for rule in &tile.rules {
        let failed = match rule {
            Rule::ForegroundAir => !writer.check_open(position, true)?,
            Rule::ForegroundSolid => !writer.check_solid(position, true)?,
            Rule::BackgroundAir => !writer.check_open(position, false)?,
            Rule::BackgroundSolid => !writer.check_solid(position, false)?,
            Rule::ContainsLiquid => !writer.check_liquid(position)?,
            Rule::ExcludesLiquid => writer.check_liquid(position)?,
            Rule::AllowOverdrawing => false,
        };
        if failed {
            let (code, reason) = match rule {
                Rule::ForegroundAir | Rule::BackgroundAir => ("BadAir", "required air is solid"),
                Rule::ForegroundSolid | Rule::BackgroundSolid => ("BadGround", "required ground is open"),
                Rule::ContainsLiquid => ("BadLiquid", "required liquid is absent"),
                Rule::ExcludesLiquid => ("BadWet", "required dry tile contains liquid"),
                Rule::AllowOverdrawing => unreachable!(),
            };
            return Ok(Some(Misfit::Rule { code, reason }));
        }
    }
    Ok(None)
}

fn place_part<F>(
    part: &Part,
    position: TilePos,
    dungeon_id: u16,
    preserve_tiles: &BTreeSet<TilePos>,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<()>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    let clear_positions = part.tiles.iter()
        .filter_map(|(offset, tile)| tile.modifies().then_some(TilePos::new(
            position.x + offset.x,
            position.y + offset.y,
        )))
        .collect::<Vec<_>>();
    writer.clear_tile_entities(
        [position.x, position.y, position.x + part.width, position.y + part.height],
        clear_positions,
        part.clear_anchored_objects,
        &part.name,
    );
    writer.set_mark_dungeon_id(part.mark_dungeon_id.then_some(dungeon_id));
    for phase in PHASES {
        for (offset, tile) in &part.tiles {
            let world = TilePos::new(position.x + offset.x, position.y + offset.y);
            if tile.occupies() || !preserve_tiles.contains(&world) {
                for (brush_index, brush) in tile.brushes.iter().enumerate() {
                    paint_brush(
                        brush,
                        *phase,
                        world,
                        &part.name,
                        brush_index,
                        writer,
                    )?;
                }
            }
        }
    }
    writer.finish_part();
    Ok(())
}

fn paint_brush<F>(
    brush: &Brush,
    phase: Phase,
    position: TilePos,
    part_name: &str,
    brush_index: usize,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<()>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    match brush {
        Brush::Random { seed, options } => {
            if options.is_empty() {
                bail!("dungeon random brush cannot contain an empty option list");
            }
            let selected = random::static_i32(&[
                StaticPart::I64(*seed),
                StaticPart::I32(position.x),
                StaticPart::I32(position.y),
            ]) as usize;
            paint_brush(
                &options[selected % options.len()],
                phase,
                position,
                part_name,
                brush_index,
                writer,
            )?;
        }
        Brush::Clear if phase == Phase::Clear => writer.clear(position),
        Brush::Foreground { material, tile_mod, hue, mod_hue, color } if phase == Phase::Wall => {
            let material_id = writer.gameplay.material_id(material)
                .with_context(|| format!("unknown dungeon foreground material '{material}'"))?;
            if writer.gameplay.material(material_id).is_some_and(|value| value.collision_kind.is_solid()) {
                writer.clear_liquid(position);
            }
            writer.set_foreground_material(
                position,
                material_id,
                hue.map_or(0, hue_byte),
                color.unwrap_or(0),
            );
            if let Some(tile_mod) = tile_mod {
                let mod_id = writer.gameplay.mod_id(tile_mod)
                    .with_context(|| format!("unknown dungeon foreground mod '{tile_mod}'"))?;
                if mod_id != NO_MOD_ID {
                    writer.set_foreground_mod(position, mod_id, mod_hue.map_or(0, hue_byte));
                }
            }
        }
        Brush::Background { material, tile_mod, hue, mod_hue, color } if phase == Phase::Wall => {
            let material_id = writer.gameplay.material_id(material)
                .with_context(|| format!("unknown dungeon background material '{material}'"))?;
            writer.set_background_material(
                position,
                material_id,
                hue.map_or(0, hue_byte),
                color.unwrap_or(0),
            );
            if let Some(tile_mod) = tile_mod {
                let mod_id = writer.gameplay.mod_id(tile_mod)
                    .with_context(|| format!("unknown dungeon background mod '{tile_mod}'"))?;
                if mod_id != NO_MOD_ID {
                    writer.set_background_mod(position, mod_id, mod_hue.map_or(0, hue_byte));
                }
            }
        }
        Brush::Surface { variant, background_only, .. } if phase == Phase::Wall => {
            if *variant > 5 {
                bail!("dungeon surface brush variant {} exceeds Vanilla range 0..=5", variant);
            }
            if !*background_only {
                writer.set_foreground_biome_material(position, *variant);
            }
            writer.set_background_biome_material(position, *variant);
        }
        Brush::Surface { tile_mod, background_only, .. } if phase == Phase::Mods => {
            if !*background_only {
                if let Some(tile_mod) = tile_mod {
                    let mod_id = writer.gameplay.mod_id(tile_mod)
                        .with_context(|| format!("unknown dungeon surface foreground mod '{tile_mod}'"))?;
                    writer.set_foreground_mod(position, mod_id, 0);
                } else if writer.needs_foreground_biome_mod(position) {
                    writer.set_foreground_mod(position, BIOME_MOD_ID, 0);
                }
            }
            if *background_only {
                if let Some(tile_mod) = tile_mod {
                    let mod_id = writer.gameplay.mod_id(tile_mod)
                        .with_context(|| format!("unknown dungeon surface background mod '{tile_mod}'"))?;
                    writer.set_background_mod(position, mod_id, 0);
                } else if writer.needs_background_biome_mod(position) {
                    writer.set_background_mod(position, BIOME_MOD_ID, 0);
                }
            }
        }
        Brush::Liquid { liquid, level, source } if phase == Phase::Wall => {
            writer.request_liquid(position, LiquidState {
                liquid_id: writer.gameplay.liquid_id(liquid)
                    .with_context(|| format!("unknown dungeon liquid '{liquid}'"))?,
                level: *level,
                pressure: 1.0,
                source: *source,
            });
        }
        Brush::DungeonId(dungeon_id) if phase == Phase::DungeonId => {
            writer.set_dungeon_id(position, *dungeon_id);
        }
        Brush::PlayerStart if phase == Phase::Npc => writer.set_player_start(position),
        Brush::Entity { family, name, parameters, direction } if entity_phase(family) == phase => {
            if family.as_ref() == "wire" {
                let local = parameters.get("local").and_then(JsonValue::as_bool).unwrap_or(true);
                writer.request_wire(position, name.clone(), local);
            } else {
                let parameters = if family.as_ref() == "npc" {
                    resolve_npc_parameters(parameters)
                } else {
                    parameters.clone()
                };
                writer.place_entity(
                    family,
                    name,
                    position,
                    parameters,
                    direction.as_deref(),
                    part_name,
                );
            }
        }
        _ => {}
    }
    Ok(())
}

fn entity_phase(family: &str) -> Phase {
    match family {
        "object" | "vehicle" => Phase::Object,
        "biometree" => Phase::BiomeTrees,
        "biomeitems" => Phase::BiomeItems,
        "wire" => Phase::Wire,
        "item" => Phase::Item,
        "npc" | "monster" | "stagehand" => Phase::Npc,
        _ => Phase::Npc,
    }
}

fn entity_phase_rank(family: &str) -> u8 {
    match family {
        "object" => 0,
        "vehicle" => 1,
        "biometree" => 2,
        "biomeitems" => 3,
        "npc" | "monster" => 4,
        "stagehand" => 5,
        "wireGroupGlobal" => 6,
        "wireGroupLocal" => 7,
        "item" => 8,
        _ => 9,
    }
}

fn resolve_npc_parameters(parameters: &JsonValue) -> JsonValue {
    let mut parameters = parameters.clone();
    let Some(object) = parameters.as_object_mut() else {
        return parameters;
    };
    let Some(species) = object.get("species").and_then(JsonValue::as_str) else {
        return parameters;
    };
    let options = species
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    if let Some(selected) = random::process_index(options.len()).and_then(|index| options.get(index)) {
        object.insert("species".to_owned(), JsonValue::String((*selected).to_owned()));
    }
    parameters
}

fn hue_byte(value: f32) -> u8 {
    if !value.is_finite() {
        return 0;
    }
    ((value.rem_euclid(360.0) / 360.0) * 255.0).round() as u8
}

fn part_fits_bounds(part: &Part, position: TilePos, bounds: [i32; 4]) -> bool {
    position.x >= bounds[0]
        && position.y >= bounds[1]
        && position.x.saturating_add(part.width).saturating_sub(1) < bounds[2]
        && position.y.saturating_add(part.height).saturating_sub(1) < bounds[3]
}

fn micro_anchor_collides<F>(
    part: &Part,
    position: TilePos,
    writer: &mut DungeonGeneratorWriter<'_, F>,
) -> Result<bool>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    for (offset, tile) in &part.tiles {
        if tile.occupies()
            && writer
                .merged_base_tile(TilePos::new(position.x + offset.x, position.y + offset.y))?
                .dungeon_id
                != NO_DUNGEON_ID
        {
            return Ok(true);
        }
    }
    Ok(false)
}
