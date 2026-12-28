use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase},
    game::{DungeonId, TilePos, Vec2, WorldGeometry},
    root::GameplayDatabases,
    world::w2::sector::LiquidState,
    worldgen::random,
};
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};

use super::dungeon::DungeonDefinition;
use crate::core::star_hash::StarStringMap;

#[derive(Debug, Clone, Copy)]
pub struct DungeonBaseTile {
    pub foreground_solid: bool,
    pub background_solid: bool,
    pub liquid: bool,
    pub dungeon_id: u16,
}

impl Default for DungeonBaseTile {
    fn default() -> Self {
        Self {
            foreground_solid: false,
            background_solid: false,
            liquid: false,
            dungeon_id: DungeonId::NONE.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DungeonTileStamp {
    pub foreground_material: Option<u16>,
    pub background_material: Option<u16>,
    pub foreground_mod: Option<u16>,
    pub background_mod: Option<u16>,
    pub foreground_hue: Option<u8>,
    pub background_hue: Option<u8>,
    pub foreground_mod_hue: Option<u8>,
    pub background_mod_hue: Option<u8>,
    pub foreground_color: Option<u8>,
    pub background_color: Option<u8>,
    pub foreground_biome_variant: Option<u8>,
    pub background_biome_variant: Option<u8>,
    pub liquid: Option<LiquidState>,
    pub clear_liquid: bool,
    pub dungeon_id: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonDeferredEntity {
    pub family: String,
    pub name: String,
    pub position: [f32; 2],
    pub parameters: JsonValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    pub source_part: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonClearOperation {
    /// Unwrapped part bounds as [xMin, yMin, xMaxExclusive, yMaxExclusive].
    pub bounds: [i32; 4],
    pub positions: Vec<[i32; 2]>,
    pub clear_anchored_objects: bool,
    pub source_part: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DungeonStampStats {
    pub dungeon: String,
    pub placed_parts: usize,
    pub stamped_tiles: usize,
    pub deferred_entities: usize,
    pub closed_connectors: usize,
    /// "part@x,y" in placement order (debug: compare with the definition).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<String>,
    /// Bounding box of everything stamped [xMin, yMin, xMax, yMax].
    #[serde(default)]
    pub bounds: Option<[i32; 4]>,
    /// Every placed part's region (DungeonGenerator::generate's first
    /// result). WorldServer::init loads each sector they touch while
    /// placing the template dungeons (m_generatingDungeon).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub part_bounds: Vec<[i32; 4]>,
}

#[derive(Debug, Clone, Default)]
pub struct DungeonStampPlan {
    pub tiles: BTreeMap<TilePos, DungeonTileStamp>,
    pub deferred_entities: Vec<DungeonDeferredEntity>,
    pub clear_operations: Vec<DungeonClearOperation>,
    pub player_start: Option<Vec2<f32>>,
    /// Part bounds as [xMin, yMin, xMaxExclusive, yMaxExclusive].
    pub bounding_boxes: Vec<[i32; 4]>,
    pub modified_tiles: BTreeSet<TilePos>,
    pub stats: DungeonStampStats,
}

#[derive(Debug, Clone)]
pub struct DungeonPlacementRejection {
    pub code: String,
    pub reason: String,
    pub part: Option<String>,
    pub local_position: Option<[i32; 2]>,
    pub world_position: Option<[i32; 2]>,
    pub retryable: bool,
}

impl DungeonPlacementRejection {
    pub(super) fn new(code: impl Into<String>, reason: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
            part: None,
            local_position: None,
            world_position: None,
            retryable,
        }
    }

    pub(super) fn with_part(mut self, part: impl Into<String>) -> Self {
        self.part = Some(part.into());
        self
    }

    pub(super) fn with_positions(mut self, local: TilePos, world: TilePos) -> Self {
        self.local_position = Some([local.x, local.y]);
        self.world_position = Some([world.x, world.y]);
        self
    }
}

impl std::fmt::Display for DungeonPlacementRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.reason)
    }
}

#[derive(Debug, Clone)]
pub enum DungeonStampAttempt {
    Placed(DungeonStampPlan),
    Rejected(DungeonPlacementRejection),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layer {
    Foreground,
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Left,
    Right,
    Up,
    Down,
    Any,
    Unknown,
}

impl Direction {
    pub(super) fn parse(value: Option<&str>) -> Result<Self> {
        match value.unwrap_or("unknown").trim().to_ascii_lowercase().as_str() {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            "any" => Ok(Self::Any),
            "unknown" | "" => Ok(Self::Unknown),
            other => bail!("unknown dungeon connector direction '{other}'"),
        }
    }

    pub(super) const fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Up => Self::Down,
            Self::Down => Self::Up,
            value => value,
        }
    }

    pub(super) const fn adjustment(self) -> TilePos {
        match self {
            Self::Left => TilePos::new(-1, 0),
            Self::Right => TilePos::new(1, 0),
            Self::Up => TilePos::new(0, 1),
            Self::Down => TilePos::new(0, -1),
            Self::Any | Self::Unknown => TilePos::new(0, 0),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Connector {
    pub(super) value: Arc<str>,
    pub(super) forward_only: bool,
    pub(super) direction: Direction,
    pub(super) offset: TilePos,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Rule {
    ForegroundAir,
    ForegroundSolid,
    BackgroundAir,
    BackgroundSolid,
    ContainsLiquid,
    ExcludesLiquid,
    AllowOverdrawing,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Brush {
    Clear,
    Foreground {
        material: Arc<str>,
        tile_mod: Option<Arc<str>>,
        hue: Option<f32>,
        mod_hue: Option<f32>,
        color: Option<u8>,
    },
    Background {
        material: Arc<str>,
        tile_mod: Option<Arc<str>>,
        hue: Option<f32>,
        mod_hue: Option<f32>,
        color: Option<u8>,
    },
    Liquid {
        liquid: Arc<str>,
        level: f32,
        source: bool,
    },
    DungeonId(u16),
    Surface {
        variant: u8,
        tile_mod: Option<Arc<str>>,
        background_only: bool,
    },
    Random {
        seed: i64,
        options: Vec<Brush>,
    },
    PlayerStart,
    Entity {
        family: Arc<str>,
        name: Arc<str>,
        parameters: JsonValue,
        direction: Option<Arc<str>>,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct DungeonTile {
    pub(super) brushes: Vec<Brush>,
    pub(super) rules: Vec<Rule>,
    pub(super) connector: Option<Connector>,
    /// Some layer merged into this position occupies it on its own. Vanilla
    /// asks every layer's tile separately (`Tile::usesPlaces` in
    /// `Part::collidesWithPlaces` / `buildDungeon`), so an `allowOverdrawing`
    /// rule from one layer never frees a brush placed by another.
    pub(super) merged_occupies: bool,
}

impl DungeonTile {
    pub(super) fn modifies(&self) -> bool { !self.brushes.is_empty() }
    pub(super) fn overdrawable(&self) -> bool {
        self.rules.iter().any(|rule| matches!(rule, Rule::AllowOverdrawing))
    }
    /// `Tile::usesPlaces` / `collidesWithPlaces`, over the merged layers.
    pub(super) fn occupies(&self) -> bool {
        self.merged_occupies || (self.modifies() && !self.overdrawable())
    }
}

#[derive(Debug, Clone)]
pub(super) enum PlacementLevelConstraint {
    Valid(i32),
    Rejected(DungeonPlacementRejection),
}

#[derive(Debug, Clone)]
pub(super) struct Part {
    pub(super) name: Arc<str>,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) tiles: PartTiles,
    pub(super) connectors: Vec<Connector>,
    pub(super) anchor_point: TilePos,
    pub(super) placement_level_constraint: PlacementLevelConstraint,
    pub(super) chance: f64,
    pub(super) mark_dungeon_id: bool,
    pub(super) minimum_threat: Option<f32>,
    pub(super) maximum_threat: Option<f32>,
    pub(super) override_allow_always: bool,
    pub(super) clear_anchored_objects: bool,
    pub(super) ignore_part_maximum: bool,
    pub(super) maximum_placements: Option<usize>,
    pub(super) do_not_connect_to: BTreeSet<Arc<str>>,
    pub(super) do_not_combine_with: BTreeSet<Arc<str>>,
}

/// A part's tiles: a grid of indexes into the part's distinct tiles. Vanilla
/// keeps the part image plus one tile per colour; one map entry per pixel
/// cost ~100 bytes each (naturalcave alone: 1.9M pixels, ~180 MB).
/// Iterates in `TilePos` order (x, then y), as the map it replaces.
#[derive(Debug, Clone, Default)]
pub(super) struct PartTiles {
    origin: TilePos,
    columns: i32,
    rows: i32,
    /// 0 = no tile, else index + 1 into `palette`; column-major (x outer).
    cells: Vec<u32>,
    palette: Vec<DungeonTile>,
    len: usize,
}

impl PartTiles {
    pub(super) fn from_map(map: BTreeMap<TilePos, DungeonTile>) -> Self {
        let (Some(first), Some(last)) = (map.keys().next(), map.keys().next_back()) else { return Self::default(); };
        let (min_x, max_x) = (first.x, last.x);
        let min_y = map.keys().map(|p| p.y).min().unwrap_or(0);
        let max_y = map.keys().map(|p| p.y).max().unwrap_or(0);
        let (columns, rows) = (max_x - min_x + 1, max_y - min_y + 1);
        let mut cells = vec![0u32; columns as usize * rows as usize];
        let mut palette: Vec<DungeonTile> = Vec::new();
        let mut last_hit = None::<usize>;
        let len = map.len();
        for (position, tile) in map {
            // Neighbouring pixels mostly repeat a tile: try the last one first.
            let index = match last_hit.filter(|&i| palette[i] == tile)
                .or_else(|| palette.iter().position(|known| *known == tile)) {
                Some(index) => index,
                None => { palette.push(tile); palette.len() - 1 }
            };
            last_hit = Some(index);
            cells[((position.x - min_x) * rows + (position.y - min_y)) as usize] = index as u32 + 1;
        }
        palette.shrink_to_fit();
        Self { origin: TilePos::new(min_x, min_y), columns, rows, cells, palette, len }
    }

    fn cell(&self, position: &TilePos) -> Option<usize> {
        let (x, y) = (position.x - self.origin.x, position.y - self.origin.y);
        if x < 0 || y < 0 || x >= self.columns || y >= self.rows { return None; }
        Some((x * self.rows + y) as usize)
    }

    pub(super) fn get(&self, position: &TilePos) -> Option<&DungeonTile> {
        let cell = self.cells[self.cell(position)?];
        (cell != 0).then(|| &self.palette[cell as usize - 1])
    }

    pub(super) fn len(&self) -> usize { self.len }

    pub(super) fn iter(&self) -> impl Iterator<Item = (TilePos, &DungeonTile)> + '_ {
        self.cells.iter().enumerate().filter(|(_, cell)| **cell != 0).map(move |(i, cell)| {
            let i = i as i32;
            (TilePos::new(self.origin.x + i / self.rows, self.origin.y + i % self.rows), &self.palette[*cell as usize - 1])
        })
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &DungeonTile> + '_ { self.iter().map(|(_, tile)| tile) }
}

impl<'a> IntoIterator for &'a PartTiles {
    type Item = (TilePos, &'a DungeonTile);
    type IntoIter = Box<dyn Iterator<Item = (TilePos, &'a DungeonTile)> + 'a>;
    fn into_iter(self) -> Self::IntoIter { Box::new(self.iter()) }
}

impl Part {
    pub(super) fn threat_allowed(&self, threat: f32) -> bool {
        self.minimum_threat.map_or(true, |minimum| threat >= minimum)
            && self.maximum_threat.map_or(true, |maximum| threat <= maximum)
    }
}

pub fn build_stamp_plan<F>(
    definition: &DungeonDefinition,
    assets: &AssetDatabase,
    gameplay: &GameplayDatabases,
    geometry: WorldGeometry,
    anchor: TilePos,
    seed: u64,
    threat_level: f32,
    dungeon_id: u16,
    force_placement: bool,
    terrain_marking_surface_level: Option<i32>,
    base_tile: F,
) -> Result<DungeonStampAttempt>
where
    F: FnMut(TilePos) -> Result<DungeonBaseTile>,
{
    super::dungeon_generator::DungeonGeneratorService::generate(
        definition,
        assets,
        gameplay,
        geometry,
        anchor,
        seed,
        threat_level,
        dungeon_id,
        force_placement,
        terrain_marking_surface_level,
        base_tile,
    )
}

pub(super) fn read_parts(definition: &DungeonDefinition, assets: &AssetDatabase) -> Result<StarStringMap<Arc<Part>>> {
    let raw = definition.raw.as_object().context("dungeon definition must be an object")?;
    let image_tiles = raw.get("tiles").map(parse_image_tileset).transpose()?;
    let part_values = raw.get("parts").and_then(JsonValue::as_array)
        .context("dungeon definition parts must be an array")?;
    // Vanilla: DungeonDefinition::m_parts is a StringMap; its iteration
    // order feeds DungeonGenerator::findConnectablePart.
    let mut parts = StarStringMap::new();
    for (index, value) in part_values.iter().enumerate() {
        let object = value.as_object().with_context(|| format!("dungeon part {index} must be an object"))?;
        let name = required_text(object.get("name"), &format!("dungeon part {index}.name"))?;
        let def = object.get("def").and_then(JsonValue::as_array)
            .with_context(|| format!("dungeon part '{name}'.def must be an array"))?;
        let kind = def.first().and_then(JsonValue::as_str)
            .with_context(|| format!("dungeon part '{name}'.def[0] must be a string"))?;
        let paths = string_or_array(def.get(1), &format!("dungeon part '{name}'.def[1]"))?;
        let mut maps = Vec::new();
        for relative in paths {
            let path = relative_asset_path(&definition.directory, &relative)?;
            maps.push(match kind {
                "image" => read_image_part(assets, &path, image_tiles.as_ref().with_context(|| {
                    format!("image dungeon '{}' has no tiles table", definition.index_name)
                })?)?,
                "tmx" => read_tmx_part(assets, &path)?,
                other => bail!("dungeon part '{name}' has unsupported kind '{other}'"),
            });
        }
        let (width, height, mut tiles, connector_order) = merge_part_maps(maps)?;
        resolve_connectors(width, height, &mut tiles);
        let part_rules = part_level_rules(object.get("rules"))?;
        let anchor_point = scan_anchor_point(width, height, &tiles);
        let mut chance = object
            .get("chance")
            .and_then(JsonValue::as_f64)
            .unwrap_or(1.0);
        if chance <= 0.0 {
            chance = 0.0001;
        }
        let part = Arc::new(Part {
            name: Arc::from(name.clone()),
            width,
            height,
            // Part::scanConnectors order (reader visit order), not tile order:
            // it decides which connector consumes each random draw.
            connectors: connector_order.iter().filter_map(|position| tiles.get(position).and_then(|tile| tile.connector.clone())).collect(),
            anchor_point,
            placement_level_constraint: calculate_placement_level_constraint(
                height,
                &tiles,
                &name,
            ),
            tiles: PartTiles::from_map(tiles),
            chance,
            mark_dungeon_id: object.get("markDungeonId").and_then(JsonValue::as_bool).unwrap_or(true),
            minimum_threat: object.get("minimumThreatLevel").and_then(JsonValue::as_f64).map(|value| value as f32),
            maximum_threat: object.get("maximumThreatLevel").and_then(JsonValue::as_f64).map(|value| value as f32),
            override_allow_always: object.get("overrideAllowAlways").and_then(JsonValue::as_bool).unwrap_or(false),
            clear_anchored_objects: object.get("clearAnchoredObjects").and_then(JsonValue::as_bool).unwrap_or(true),
            ignore_part_maximum: part_rules.ignore_part_maximum,
            maximum_placements: part_rules.maximum_placements,
            do_not_connect_to: part_rules.do_not_connect_to,
            do_not_combine_with: part_rules.do_not_combine_with,
        });
        if !parts.insert(&name, part) {
            bail!("dungeon '{}' contains duplicate part '{name}'", definition.index_name);
        }
    }
    Ok(parts)
}

#[derive(Debug, Default)]
struct PartLevelRules {
    ignore_part_maximum: bool,
    maximum_placements: Option<usize>,
    do_not_connect_to: BTreeSet<Arc<str>>,
    do_not_combine_with: BTreeSet<Arc<str>>,
}

fn part_level_rules(raw: Option<&JsonValue>) -> Result<PartLevelRules> {
    let mut output = PartLevelRules::default();
    if let Some(values) = raw.and_then(JsonValue::as_array) {
        for value in values {
            let Some(rule) = value.as_array() else { continue; };
            match rule.first().and_then(JsonValue::as_str).unwrap_or("") {
                "ignorePartMaximumRule" => output.ignore_part_maximum = true,
                "maxSpawnCount" => {
                    output.maximum_placements = rule.get(1)
                        .and_then(JsonValue::as_array)
                        .and_then(|value| value.first())
                        .map(JsonValue::star_i32)
                        .transpose()?
                        .map(|value| value.max(0) as usize);
                }
                "doNotConnectToPart" => {
                    for name in rule.get(1).and_then(JsonValue::as_array).into_iter().flatten().filter_map(JsonValue::as_str) {
                        output.do_not_connect_to.insert(Arc::from(name.to_ascii_lowercase()));
                    }
                }
                "doNotCombineWith" => {
                    for name in rule.get(1).and_then(JsonValue::as_array).into_iter().flatten().filter_map(JsonValue::as_str) {
                        output.do_not_combine_with.insert(Arc::from(name.to_ascii_lowercase()));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(output)
}

fn scan_anchor_point(width: i32, height: i32, tiles: &BTreeMap<TilePos, DungeonTile>) -> TilePos {
    let mut center_x = 0i64;
    let mut center_y = 0i64;
    let mut count = 0i64;
    let mut lowest_air = height;
    let mut highest_ground = -1;
    let mut highest_liquid = -1;
    for (position, tile) in tiles {
        if tile.occupies() {
            center_x += i64::from(position.x);
            center_y += i64::from(position.y);
            count += 1;
        }
        for rule in &tile.rules {
            match rule {
                Rule::ForegroundAir | Rule::BackgroundAir => lowest_air = lowest_air.min(position.y),
                Rule::ForegroundSolid | Rule::BackgroundSolid => highest_ground = highest_ground.max(position.y),
                Rule::ContainsLiquid => highest_liquid = highest_liquid.max(position.y),
                Rule::ExcludesLiquid | Rule::AllowOverdrawing => {}
            }
        }
    }
    highest_ground = highest_ground.max(highest_liquid);
    if highest_ground == -1 {
        highest_ground = lowest_air - 1;
    }
    let (x, mut y) = if count == 0 {
        (width / 2, height / 2)
    } else {
        ((center_x / count) as i32, (center_y / count) as i32)
    };
    if highest_ground != -1 {
        y = highest_ground + 1;
    }
    TilePos::new(x, y)
}

fn calculate_placement_level_constraint(
    height: i32,
    tiles: &BTreeMap<TilePos, DungeonTile>,
    part_name: &str,
) -> PlacementLevelConstraint {
    // Vanilla computes this only for the selected anchor. Non-anchor pieces
    // may legally contain both ground and air rules at unrelated heights, so
    // an over-constrained piece must not abort dungeon database loading.
    let mut lowest_air = height;
    let mut highest_ground = 0;
    let mut highest_liquid = 0;
    for (position, tile) in tiles {
        for rule in &tile.rules {
            match rule {
                Rule::ForegroundAir | Rule::BackgroundAir => {
                    lowest_air = lowest_air.min(position.y);
                }
                Rule::ForegroundSolid | Rule::BackgroundSolid => {
                    highest_ground = highest_ground.max(position.y);
                }
                Rule::ContainsLiquid | Rule::ExcludesLiquid => {
                    highest_liquid = highest_liquid.max(position.y);
                }
                Rule::AllowOverdrawing => {}
            }
        }
    }
    highest_ground = highest_ground.max(highest_liquid);
    if lowest_air < highest_ground {
        return PlacementLevelConstraint::Rejected(
            DungeonPlacementRejection::new(
                "BadAir",
                format!(
                    "anchor part '{part_name}' has incompatible placement bands: highest ground/liquid {highest_ground}, lowest required air {lowest_air}"
                ),
                false,
            )
            .with_part(part_name.to_owned()),
        );
    }
    PlacementLevelConstraint::Valid(lowest_air)
}

/// One dungeon part map: width, height, merged tiles, and the connector
/// positions in the order Vanilla's part reader visits them
/// (`Part::scanConnectors` via `forEachTile`; duplicates kept).
type PartMap = (i32, i32, BTreeMap<TilePos, DungeonTile>, Vec<TilePos>);

fn merge_part_maps(maps: Vec<PartMap>) -> Result<PartMap> {
    if maps.is_empty() {
        bail!("dungeon part definition contains no image or TMX maps");
    }
    // PartReader::size is that of the first map; the others lie over it from
    // the bottom left corner and may be smaller or larger.
    let (width, height) = (maps[0].0, maps[0].1);
    let mut output = BTreeMap::<TilePos, DungeonTile>::new();
    let mut connector_order = Vec::new();
    for (_, _, tiles, order) in maps {
        // TMXPartReader / ImagePartReader::forEachTile: map by map.
        connector_order.extend(order);
        for (position, tile) in tiles {
            merge_dungeon_tile(output.entry(position).or_default(), tile);
        }
    }
    if width <= 0 || height <= 0 {
        bail!("dungeon part dimensions must be positive, got {width}x{height}");
    }
    Ok((width, height, output, connector_order))
}

fn parse_image_tileset(value: &JsonValue) -> Result<BTreeMap<u32, DungeonTile>> {
    use std::collections::btree_map::Entry;

    let entries = value.as_array().context("dungeon tiles must be an array")?;
    let mut tiles = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let object = entry.as_object().with_context(|| format!("dungeon tiles[{index}] must be an object"))?;
        let color = rgba_value(object.get("value").context("dungeon image tile value is required")?)?;
        let key = image_tileset_color_key(color).with_context(|| {
            format!(
                "dungeon tiles[{index}].value uses unsupported partial alpha {:?}",
                color
            )
        })?;
        let tile = tile_from_image_definition(object)?;

        // Vanilla ImageTileset uses Map::insert, not Map::add or Map::set.
        // std::map::insert retains the first value and silently ignores later
        // entries with the same color. Stock assets rely on that behaviour.
        match tiles.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(tile);
            }
            Entry::Occupied(_) => {
                tracing::debug!(?color, index, "duplicate dungeon image tile color ignored using Vanilla first-definition-wins semantics");
            }
        }
    }
    Ok(tiles)
}

fn tile_from_image_definition(object: &JsonMap<String, JsonValue>) -> Result<DungeonTile> {
    let brushes = object.get("brush").map(parse_brush_list).transpose()?.unwrap_or_default();
    let rules = object.get("rules").map(parse_rule_list).transpose()?.unwrap_or_default();
    let connector = if object.get("connector").and_then(JsonValue::as_bool).unwrap_or(false) {
        let value = object.get("connector-value").or_else(|| object.get("value"))
            .map(connector_value).transpose()?.unwrap_or_else(|| Arc::from(""));
        Some(Connector {
            value,
            forward_only: object.get("connectForwardOnly").and_then(JsonValue::as_bool).unwrap_or(false),
            direction: Direction::parse(object.get("direction").and_then(JsonValue::as_str))?,
            offset: TilePos::new(0, 0),
        })
    } else { None };
    Ok(DungeonTile { brushes, rules, connector, merged_occupies: false })
}

fn read_image_part(
    assets: &AssetDatabase,
    path: &str,
    tileset: &BTreeMap<u32, DungeonTile>,
) -> Result<PartMap> {
    let image = decode_png(&assets.read(path).with_context(|| format!("read dungeon image '{path}'"))?)
        .with_context(|| format!("decode dungeon image '{path}'"))?;
    let width = i32::try_from(image.width).context("dungeon image width exceeds i32")?;
    let height = i32::try_from(image.height).context("dungeon image height exceeds i32")?;
    if width <= 0 || height <= 0 {
        bail!("dungeon image '{path}' has invalid dimensions {width}x{height}");
    }
    let mut tiles = BTreeMap::new();
    let mut connector_order = Vec::new();
    // `Star::Image::readPng` reverses libPNG scanlines when loading so that
    // Image::get(x, 0) addresses the *bottom* row.  Our compact decoder keeps
    // PNG's native top-down storage, therefore image-authored dungeon parts
    // must explicitly translate the logical Starbound Y coordinate here.
    // Without this, placement-rule maps are vertically mirrored (air rules
    // become ground rules and official anchors such as `gardengate` fail with
    // BadAir before the dungeon ever reaches the world).
    for logical_y in 0..image.height {
        let png_y = starbound_png_row(image.height, logical_y);
        for x in 0..image.width {
            let rgba = image.pixel(x, png_y);
            let key = image_pixel_color_key(rgba).with_context(|| {
                format!(
                    "dungeon image '{path}' uses unknown tile color #{:02x}{:02x}{:02x}{:02x}",
                    rgba[0], rgba[1], rgba[2], rgba[3]
                )
            })?;
            let mut tile = tileset.get(&key)
                .with_context(|| format!("dungeon image '{path}' uses unknown color #{:02x}{:02x}{:02x}{:02x}", rgba[0], rgba[1], rgba[2], rgba[3]))?
                .clone();
            if let Some(connector) = tile.connector.as_mut() {
                connector.offset = TilePos::new(x as i32, logical_y as i32);

            }
            // ImagePartReader::forEachTile: bottom row first, x inner.
            if tile.connector.is_some() { connector_order.push(TilePos::new(x as i32, logical_y as i32)); }
            if tile.modifies() || !tile.rules.is_empty() || tile.connector.is_some() {
                tiles.insert(TilePos::new(x as i32, logical_y as i32), tile);
            }
        }
    }
    Ok((width, height, tiles, connector_order))
}

fn read_tmx_part(assets: &AssetDatabase, path: &str) -> Result<PartMap> {
    let map = assets.read_json(path).with_context(|| format!("read Tiled dungeon map '{path}'"))?;
    let tile_width = required_i32(map.get("tilewidth"), &format!("{path}.tilewidth"))?;
    let tile_height = required_i32(map.get("tileheight"), &format!("{path}.tileheight"))?;
    if tile_width != 8 || tile_height != 8 {
        bail!("Tiled map '{path}' must use Starbound 8x8 tiles, got {tile_width}x{tile_height}");
    }
    let width = required_i32(map.get("width"), &format!("{path}.width"))?;
    let height = required_i32(map.get("height"), &format!("{path}.height"))?;
    if width <= 0 || height <= 0 {
        bail!("Tiled map '{path}' dimensions must be positive, got {width}x{height}");
    }
    let tilesets = read_tmx_tilesets(assets, path, map.get("tilesets"))?;
    let mut output = BTreeMap::<TilePos, DungeonTile>::new();
    // TMXMap::forEachTile visits every tile layer, then every object group.
    let mut tile_layer_connectors = Vec::new();
    let mut object_group_connectors = Vec::new();
    for layer in map.get("layers").and_then(JsonValue::as_array).context("Tiled map layers must be an array")? {
        let layer_type = layer.get("type").and_then(JsonValue::as_str).unwrap_or("");
        match layer_type {
            "tilelayer" => {
                let name = layer.get("name").and_then(JsonValue::as_str).unwrap_or("front");
                let tile_layer = if name.eq_ignore_ascii_case("back") { Layer::Background } else { Layer::Foreground };
                let data = read_tmx_layer_gids(layer, width, height, path)?;
                for y in 0..height {
                    for x in 0..width {
                        let gid = data[(y as usize) * width as usize + x as usize] & 0x1fff_ffff;
                        let position = TilePos::new(x, height - 1 - y);
                        let tile = if gid == 0 {
                            // TMXTilesets::getTile: gid 0 is m_emptyBackTile ({"clear": "true"},
                            // back layer, a ClearBrush that empties both layers, liquid
                            // and mods) in the back layer, and the null tile in front.
                            if tile_layer == Layer::Background {
                                tile_from_tiled_properties(
                                    JsonMap::from_iter([("clear".to_owned(), JsonValue::String("true".to_owned()))]),
                                    Layer::Background,
                                )?
                            } else { continue; }
                        } else {
                            tmx_tile(&tilesets, gid, tile_layer)?
                        };
                        if tile.connector.is_some() { tile_layer_connectors.push(position); }
                        merge_tile(&mut output, position, tile);
                    }
                }
            }
            "objectgroup" => {
                let group_properties = parse_tiled_properties(layer.get("properties"))?;
                for object_value in layer.get("objects").and_then(JsonValue::as_array).into_iter().flatten() {
                    let object = object_value.as_object().with_context(|| {
                        format!("Tiled map '{path}' objectgroup entries must be objects")
                    })?;
                    if object.get("rotation").and_then(JsonValue::as_f64).unwrap_or(0.0) != 0.0 {
                        bail!("Tiled map '{path}' contains a rotated object, which Starbound does not support");
                    }
                    if object.contains_key("ellipse") || object.contains_key("polygon") {
                        bail!("Tiled map '{path}' contains an unsupported ellipse or polygon object");
                    }
                    let object_properties = parse_tiled_properties(object.get("properties"))?;
                    let tile_layer = object_properties.get("layer")
                        .or_else(|| group_properties.get("layer"))
                        .and_then(JsonValue::as_str)
                        .map(|value| if value.eq_ignore_ascii_case("back") { Layer::Background } else { Layer::Foreground })
                        .unwrap_or(Layer::Foreground);
                    // Vanilla merges TMX object properties in this precedence:
                    // Object > Tile/Tileset > ObjectGroup, then constructs one
                    // Tiled::Tile.  Building two brush sets and appending them
                    // changes both direction and image-position semantics.
                    let mut combined_properties = group_properties.clone();
                    let raw_gid = object.get("gid").and_then(JsonValue::as_u64)
                        .map(|gid| u32::try_from(gid).context("Tiled object gid exceeds u32"))
                        .transpose()?;
                    if let Some(raw_gid) = raw_gid {
                        if raw_gid & 0x6000_0000 != 0 {
                            bail!("Tiled map '{path}' contains a vertical or diagonal object flip");
                        }
                        let tile_properties = tmx_tile_properties(&tilesets, raw_gid & 0x1fff_ffff)?;
                        combined_properties = merge_properties(combined_properties, tile_properties);
                    }
                    combined_properties = merge_properties(combined_properties, object_properties.clone());

                    // TMX horizontal flip is meaningful for tile-objects only.
                    // `Tiled::Tile` injects flipX as a computed default, so an
                    // explicitly merged flipX property still takes precedence.
                    if raw_gid.is_some_and(|gid| gid & 0x8000_0000 != 0)
                        && !combined_properties.contains_key("flipX")
                    {
                        combined_properties.insert("flipX".to_owned(), JsonValue::Bool(true));
                    }

                    let image_x = property_f32(&combined_properties, "imagePositionX")?.unwrap_or(0.0) / 8.0;
                    let image_y = property_f32(&combined_properties, "imagePositionY")?.unwrap_or(0.0) / 8.0;
                    let origin_x = (object.get("x").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                    let origin_y = (object.get("y").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                    let origin_x = origin_x - image_x.trunc() as i32;
                    let origin_y = origin_y + image_y.trunc() as i32;
                    let object_width = (object.get("width").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                    let object_height = (object.get("height").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                    let stagehand_zone = object_properties.contains_key("stagehand")
                        .then(|| stagehand_zone([origin_x, origin_y], [object_width, object_height]));
                    if let Some((_, area)) = stagehand_zone {
                        combined_properties.entry("broadcastArea").or_insert_with(|| JsonValue::from(area.to_vec()));
                    }
                    let mut tile = tile_from_tiled_properties(combined_properties, tile_layer)?;
                    if let Some(points) = object.get("polyline").and_then(JsonValue::as_array) {
                        let group = format!("_polylineWire{}", object.get("id").and_then(JsonValue::as_u64).unwrap_or(0));
                        tile.brushes.push(Brush::Entity {
                            family: Arc::from("wire"),
                            name: Arc::from(group),
                            parameters: JsonValue::Object(JsonMap::from_iter([(
                                "local".to_owned(),
                                JsonValue::Bool(true),
                            )])),
                            direction: None,
                        });
                        for point in points {
                            let px = origin_x + (point.get("x").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                            let py = height - 1 - origin_y - (point.get("y").and_then(JsonValue::as_f64).unwrap_or(0.0) / 8.0).trunc() as i32;
                            if tile.connector.is_some() { object_group_connectors.push(TilePos::new(px, py)); }
                            merge_tile(&mut output, TilePos::new(px, py), tile.clone());
                        }
                    } else if let Some(([x, map_y], _)) = stagehand_zone {
                        let y = height - map_y;
                        if tile.connector.is_some() { object_group_connectors.push(TilePos::new(x, y)); }
                        merge_tile(&mut output, TilePos::new(x, y), tile);
                    } else if object.contains_key("gid") {
                        if tile.connector.is_some() { object_group_connectors.push(TilePos::new(origin_x, height - origin_y)); }
                        merge_tile(&mut output, TilePos::new(origin_x, height - origin_y), tile);
                    } else {
                        let width_tiles = object_width.max(1);
                        let height_tiles = object_height.max(1);
                        // TMXObject::forEachTile (Rectangle): x outer, y inner.
                        for dx in 0..width_tiles {
                            for dy in 0..height_tiles {
                                if tile.connector.is_some() {
                                    object_group_connectors.push(TilePos::new(origin_x + dx, height - 1 - origin_y - dy));
                                }
                                merge_tile(
                                    &mut output,
                                    TilePos::new(origin_x + dx, height - 1 - origin_y - dy),
                                    tile.clone(),
                                );
                            }
                        }
                    }
                }
            }
            other => bail!("Tiled map '{path}' contains unsupported layer type '{other}'"),
        }
    }
    for (position, tile) in output.iter_mut() {
        if let Some(connector) = tile.connector.as_mut() {
            connector.offset = *position;

        }
    }
    tile_layer_connectors.extend(object_group_connectors);
    Ok((width, height, output, tile_layer_connectors))
}

/// Where a stagehand drawn as a rectangle on a Tiled map stands (map tiles,
/// y down) and the `broadcastArea` Vanilla gives it: the rectangle around its
/// centre. TMXObject::TMXObject takes the integer centre for the area,
/// TMXObject::forEachTile rounds the y of the position up; neither flips y.
fn stagehand_zone(origin: [i32; 2], size: [i32; 2]) -> ([i32; 2], [i32; 4]) {
    let far = [origin[0] + size[0], origin[1] + size[1]];
    let center = [(origin[0] + far[0]) / 2, (origin[1] + far[1]) / 2];
    let area = [origin[0] - center[0], origin[1] - center[1], far[0] - center[0], far[1] - center[1]];
    let position_y = ((origin[1] + far[1]) as f32 / 2.0).ceil() as i32;
    ([center[0], position_y], area)
}

fn read_tmx_layer_gids(
    layer: &JsonValue,
    width: i32,
    height: i32,
    path: &str,
) -> Result<Vec<u32>> {
    let expected = usize::try_from(width)?
        .checked_mul(usize::try_from(height)?)
        .context("Tiled layer dimensions overflow usize")?;
    let compression = layer.get("compression").and_then(JsonValue::as_str).unwrap_or("");
    let gids = match compression {
        "" => layer
            .get("data")
            .and_then(JsonValue::as_array)
            .context("Tiled uncompressed tile layer data must be an array")?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                value
                    .star_u32()
                    .with_context(|| {
                        format!(
                            "Tiled map '{path}' tile layer data[{index}] must be readable as a Vanilla unsigned integer"
                        )
                    })
            })
            .collect::<Result<Vec<_>>>()?,
        "zlib" => {
            let encoded = layer.get("data").and_then(JsonValue::as_str)
                .context("Tiled zlib tile layer data must be a base64 string")?;
            let compressed = decode_base64(encoded)
                .with_context(|| format!("decode Tiled base64 data in '{path}'"))?;
            let mut decoder = ZlibDecoder::new(compressed.as_slice());
            let mut bytes = Vec::new();
            decoder.read_to_end(&mut bytes)
                .with_context(|| format!("inflate Tiled zlib data in '{path}'"))?;
            if bytes.len() % 4 != 0 {
                bail!("Tiled map '{path}' inflated layer byte length {} is not divisible by four", bytes.len());
            }
            bytes.chunks_exact(4)
                .map(|chunk| u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                .collect::<Vec<_>>()
        }
        other => bail!("Tiled map '{path}' uses unsupported compression mode '{other}'"),
    };
    if gids.len() != expected {
        bail!(
            "Tiled map '{path}' layer contains {} gids but dimensions require {expected}",
            gids.len()
        );
    }
    Ok(gids)
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    fn sextet(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let cleaned = input.bytes().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>();
    if cleaned.len() % 4 != 0 {
        bail!("base64 input length must be divisible by four");
    }
    let mut output = Vec::with_capacity(cleaned.len() / 4 * 3);
    for (group_index, group) in cleaned.chunks_exact(4).enumerate() {
        let a = sextet(group[0]).with_context(|| format!("invalid base64 byte in group {group_index}"))?;
        let b = sextet(group[1]).with_context(|| format!("invalid base64 byte in group {group_index}"))?;
        let c_padding = group[2] == b'=';
        let d_padding = group[3] == b'=';
        if c_padding && !d_padding {
            bail!("invalid base64 padding in group {group_index}");
        }
        let c = if c_padding { 0 } else { sextet(group[2]).with_context(|| format!("invalid base64 byte in group {group_index}"))? };
        let d = if d_padding { 0 } else { sextet(group[3]).with_context(|| format!("invalid base64 byte in group {group_index}"))? };
        output.push((a << 2) | (b >> 4));
        if !c_padding {
            output.push((b << 4) | (c >> 2));
        }
        if !d_padding {
            output.push((c << 6) | d);
        }
        if (c_padding || d_padding) && group_index + 1 != cleaned.len() / 4 {
            bail!("base64 padding is only valid in the final group");
        }
    }
    Ok(output)
}

#[derive(Debug, Clone)]
struct TmxTileset {
    first_gid: u32,
    tile_count: u32,
    properties: BTreeMap<u32, JsonMap<String, JsonValue>>,
    common: JsonMap<String, JsonValue>,
}

fn read_tmx_tilesets(assets: &AssetDatabase, map_path: &str, value: Option<&JsonValue>) -> Result<Vec<TmxTileset>> {
    let mut output = Vec::new();
    for (index, entry) in value.and_then(JsonValue::as_array).context("Tiled map tilesets must be an array")?.iter().enumerate() {
        let first_gid = entry.get("firstgid").and_then(JsonValue::as_u64)
            .with_context(|| format!("Tiled tilesets[{index}].firstgid is required"))? as u32;
        let source = entry.get("source").and_then(JsonValue::as_str)
            .with_context(|| format!("Tiled tilesets[{index}].source is required"))?;
        let path = tileset_asset_path(map_path, source)?;
        let json = assets.read_json(&path).with_context(|| format!("read Tiled tileset '{path}'"))?;
        let tile_count = json.get("tilecount").and_then(JsonValue::as_u64).unwrap_or(0) as u32;
        let common = parse_tiled_properties(json.get("properties"))?;
        let mut properties = BTreeMap::new();
        if let Some(values) = json.get("tileproperties").and_then(JsonValue::as_object) {
            for (key, value) in values {
                let id = key.parse::<u32>().with_context(|| format!("Tiled tileset '{path}' has invalid tile id '{key}'"))?;
                properties.insert(id, parse_tiled_properties(Some(value))?);
            }
        }
        if let Some(values) = json.get("tiles").and_then(JsonValue::as_array) {
            for tile in values {
                let Some(id) = tile.get("id").and_then(JsonValue::as_u64) else { continue; };
                properties.insert(id as u32, parse_tiled_properties(tile.get("properties"))?);
            }
        }
        output.push(TmxTileset { first_gid, tile_count, properties, common });
    }
    output.sort_by_key(|tileset| tileset.first_gid);
    Ok(output)
}

fn tmx_tile_properties(tilesets: &[TmxTileset], gid: u32) -> Result<JsonMap<String, JsonValue>> {
    let tileset = tilesets.iter().rev().find(|tileset| gid >= tileset.first_gid)
        .with_context(|| format!("Tiled gid {gid} does not belong to a tileset"))?;
    let local = gid - tileset.first_gid;
    if tileset.tile_count != 0 && local >= tileset.tile_count {
        bail!("Tiled gid {gid} exceeds tileset tile count");
    }
    // `Tiled::Tileset` inherits common properties first and then lets the
    // tile-local properties win. Keep the raw property map available because
    // TMX object properties must be merged *before* constructing brushes.
    Ok(merge_properties(
        tileset.common.clone(),
        tileset.properties.get(&local).cloned().unwrap_or_default(),
    ))
}

fn tmx_tile(tilesets: &[TmxTileset], gid: u32, layer: Layer) -> Result<DungeonTile> {
    tile_from_tiled_properties(tmx_tile_properties(tilesets, gid)?, layer)
}

fn tile_from_tiled_properties(mut properties: JsonMap<String, JsonValue>, mut layer: Layer) -> Result<DungeonTile> {
    if let Some(value) = properties.get("layer").and_then(JsonValue::as_str) {
        layer = if value.eq_ignore_ascii_case("back") { Layer::Background } else { Layer::Foreground };
    }
    if layer == Layer::Background && !properties.contains_key("clear") {
        properties.insert("clear".to_owned(), JsonValue::Bool(true));
    }
    let mut brushes = Vec::new();
    if property_bool(&properties, "clear")?.unwrap_or(false) { brushes.push(Brush::Clear); }
    let tile_mod = property_text(&properties, "mod").map(Arc::from);
    let hue = property_f32(&properties, "hueshift")?;
    let mod_hue = property_f32(&properties, "modhueshift")?;
    let color = property_u8(&properties, "colorVariant")?;
    if let Some(material) = property_text(&properties, "material") {
        brushes.push(match layer {
            Layer::Foreground => Brush::Foreground { material: Arc::from(material), tile_mod: tile_mod.clone(), hue, mod_hue, color },
            Layer::Background => Brush::Background { material: Arc::from(material), tile_mod: tile_mod.clone(), hue, mod_hue, color },
        });
    }
    if let Some(material) = property_text(&properties, "front") {
        brushes.push(Brush::Foreground { material: Arc::from(material), tile_mod: tile_mod.clone(), hue, mod_hue, color });
    }
    if let Some(material) = property_text(&properties, "back") {
        brushes.push(Brush::Background { material: Arc::from(material), tile_mod: tile_mod.clone(), hue, mod_hue, color });
    }
    if let Some(liquid) = property_text(&properties, "liquid") {
        brushes.push(Brush::Liquid {
            liquid: Arc::from(liquid),
            level: property_f32(&properties, "quantity")?.unwrap_or(1.0),
            source: property_bool(&properties, "source")?.unwrap_or(false),
        });
    }
    if let Some(surface) = property_text(&properties, "surface") {
        let variant = surface.parse::<u8>().with_context(|| {
            format!("Tiled surface variant '{surface}' must be an integer in 0..=5")
        })?;
        if variant > 5 {
            bail!("Tiled surface variant {variant} exceeds Vanilla range 0..=5");
        }
        brushes.push(Brush::Surface {
            variant,
            tile_mod: tile_mod.clone(),
            background_only: layer == Layer::Background,
        });
    }
    if let Some(id) = property_dungeon_id(&properties) { brushes.push(Brush::DungeonId(id)); }
    if properties.contains_key("playerstart") { brushes.push(Brush::PlayerStart); }
    if let Some(name) = property_text(&properties, "object") {
        let direction = property_text(&properties, "tilesetDirection")
            .unwrap_or_else(|| "right".to_owned())
            .trim()
            .to_ascii_lowercase();
        if !matches!(direction.as_str(), "left" | "right") {
            bail!("Tiled object brush direction '{direction}' is not left or right");
        }
        let direction = if property_bool(&properties, "flipX")?.unwrap_or(false) {
            if direction == "left" { "right".to_owned() } else { "left".to_owned() }
        } else {
            direction
        };
        brushes.push(Brush::Entity {
            family: Arc::from("object"),
            name: Arc::from(name),
            parameters: property_json(&properties, "parameters")?.unwrap_or(JsonValue::Null),
            direction: Some(Arc::from(direction)),
        });
    }
    if let Some(name) = property_text(&properties, "vehicle") {
        brushes.push(Brush::Entity {
            family: Arc::from("vehicle"),
            name: Arc::from(name),
            parameters: property_json(&properties, "parameters")?.unwrap_or_else(empty_json_object),
            direction: None,
        });
    }
    if let Some(group) = property_text(&properties, "wire") {
        brushes.push(Brush::Entity {
            family: Arc::from("wire"),
            name: Arc::from(group),
            parameters: JsonValue::Object(JsonMap::from_iter([(
                "local".to_owned(),
                JsonValue::Bool(property_bool(&properties, "local")?.unwrap_or(true)),
            )])),
            direction: None,
        });
    }
    if let Some(species) = property_text(&properties, "npc") {
        let type_name = property_text(&properties, "typeName")
            .context("Tiled NPC brush requires typeName to select an .npctype archetype")?;
        let mut definition = JsonMap::new();
        definition.insert("kind".to_owned(), JsonValue::String("npc".to_owned()));
        definition.insert("species".to_owned(), JsonValue::String(species));
        definition.insert("typeName".to_owned(), JsonValue::String(type_name.clone()));
        if properties.get("seed").and_then(JsonValue::as_str) == Some("stable") {
            definition.insert("seed".to_owned(), JsonValue::from(random::process_u64()));
        } else if let Some(seed) = properties.get("seed").cloned() {
            definition.insert("seed".to_owned(), seed);
        }
        definition.insert("parameters".to_owned(), property_json(&properties, "parameters")?.unwrap_or_else(empty_json_object));
        brushes.push(Brush::Entity {
            family: Arc::from("npc"),
            name: Arc::from(type_name),
            parameters: JsonValue::Object(definition),
            direction: None,
        });
    }
    if let Some(type_name) = property_text(&properties, "monster") {
        let mut definition = JsonMap::new();
        definition.insert("kind".to_owned(), JsonValue::String("monster".to_owned()));
        definition.insert("typeName".to_owned(), JsonValue::String(type_name.clone()));
        if let Some(seed) = properties.get("seed").cloned() { definition.insert("seed".to_owned(), seed); }
        definition.insert("parameters".to_owned(), property_json(&properties, "parameters")?.unwrap_or_else(empty_json_object));
        brushes.push(Brush::Entity {
            family: Arc::from("monster"),
            name: Arc::from(type_name),
            parameters: JsonValue::Object(definition),
            direction: None,
        });
    }
    if let Some(type_name) = property_text(&properties, "stagehand") {
        let mut definition = JsonMap::new();
        definition.insert("type".to_owned(), JsonValue::String(type_name.clone()));
        let mut parameters = property_json(&properties, "parameters")?
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        if let Some(value) = property_json(&properties, "broadcastArea")? { parameters.insert("broadcastArea".to_owned(), value); }
        if type_name == "radiomessage" {
            if let Some(value) = property_json(&properties, "radioMessage")? { parameters.insert("radioMessage".to_owned(), value); }
        }
        definition.insert("parameters".to_owned(), JsonValue::Object(parameters));
        brushes.push(Brush::Entity {
            family: Arc::from("stagehand"),
            name: Arc::from(type_name),
            parameters: JsonValue::Object(definition),
            direction: None,
        });
    }
    if properties.contains_key("biomeitems") {
        brushes.push(Brush::Entity {
            family: Arc::from("biomeitems"),
            name: Arc::from("surface"),
            parameters: empty_json_object(),
            direction: None,
        });
    }
    if properties.contains_key("biometree") {
        brushes.push(Brush::Entity {
            family: Arc::from("biometree"),
            name: Arc::from("biome"),
            parameters: empty_json_object(),
            direction: None,
        });
    }
    if let Some(name) = property_text(&properties, "item") {
        let count = properties.get("count").and_then(JsonValue::as_u64).unwrap_or(1);
        let parameters = property_json(&properties, "parameters")?.unwrap_or_else(empty_json_object);
        brushes.push(Brush::Entity {
            family: Arc::from("item"),
            name: Arc::from(name),
            parameters: JsonValue::Object(JsonMap::from_iter([
                ("count".to_owned(), JsonValue::from(count)),
                ("parameters".to_owned(), parameters),
            ])),
            direction: None,
        });
    }
    let mut rules = Vec::new();
    if properties.contains_key("worldGenMustContainAir") {
        rules.push(if layer == Layer::Foreground { Rule::ForegroundAir } else { Rule::BackgroundAir });
    }
    if properties.contains_key("worldGenMustContainSolid") {
        rules.push(if layer == Layer::Foreground { Rule::ForegroundSolid } else { Rule::BackgroundSolid });
    }
    if properties.contains_key("worldGenMustContainLiquid") { rules.push(Rule::ContainsLiquid); }
    if properties.contains_key("worldGenMustNotContainLiquid") { rules.push(Rule::ExcludesLiquid); }
    if properties.contains_key("allowOverdrawing") { rules.push(Rule::AllowOverdrawing); }
    let connector = if let Some(value) = property_text(&properties, "connector") {
        Some(Connector {
            value: Arc::from(value),
            forward_only: property_bool(&properties, "connectForwardOnly")?.unwrap_or(false),
            direction: Direction::parse(
                property_text(&properties, "connectDirection").as_deref(),
            )?,
            offset: TilePos::new(0, 0),
        })
    } else {
        None
    };
    Ok(DungeonTile { brushes, rules, connector, merged_occupies: false })
}

fn parse_brush_list(value: &JsonValue) -> Result<Vec<Brush>> {
    value.as_array().context("dungeon brush list must be an array")?
        .iter().map(parse_brush).collect()
}

fn parse_brush(value: &JsonValue) -> Result<Brush> {
    if let Some(object) = value.as_object() {
        if object.contains_key("material") {
            let material = required_text(object.get("material"), "dungeon brush.material")?;
            return Ok(Brush::Foreground {
                material: Arc::from(material),
                tile_mod: object.get("mod").and_then(JsonValue::as_str).map(Arc::from),
                hue: object.get("hueshift").and_then(JsonValue::as_f64).map(|value| value as f32),
                mod_hue: object.get("modhueshift").and_then(JsonValue::as_f64).map(|value| value as f32),
                color: object.get("colorVariant").and_then(JsonValue::as_u64).map(|value| value as u8),
            });
        }
        bail!("unsupported object-form dungeon brush");
    }
    let values = value.as_array().context("dungeon brush must be an array or object")?;
    let kind = values.first().and_then(JsonValue::as_str).context("dungeon brush kind is required")?;
    match kind {
        "clear" => Ok(Brush::Clear),
        "front" | "back" => {
            let material = required_text(values.get(1), "dungeon material brush")?;
            let tile_mod = values.get(2).and_then(JsonValue::as_str).map(Arc::from);
            if kind == "front" {
                Ok(Brush::Foreground { material: Arc::from(material), tile_mod, hue: None, mod_hue: None, color: None })
            } else {
                Ok(Brush::Background { material: Arc::from(material), tile_mod, hue: None, mod_hue: None, color: None })
            }
        }
        "object" => {
            let name = required_text(values.get(1), "dungeon object brush")?;
            let settings = values
                .get(2)
                .and_then(JsonValue::as_object)
                .cloned()
                .unwrap_or_default();
            let direction = settings
                .get("direction")
                .and_then(JsonValue::as_str)
                .unwrap_or("left")
                .trim()
                .to_ascii_lowercase();
            if !matches!(direction.as_str(), "left" | "right") {
                bail!("dungeon object brush direction '{direction}' is not left or right");
            }
            let parameters = settings
                .get("parameters")
                .cloned()
                .unwrap_or(JsonValue::Null);
            Ok(Brush::Entity {
                family: Arc::from("object"),
                name: Arc::from(name),
                parameters,
                direction: Some(Arc::from(direction)),
            })
        }
        "biomeitems" => Ok(Brush::Entity {
            family: Arc::from("biomeitems"),
            name: Arc::from("surface"),
            parameters: empty_json_object(),
            direction: None,
        }),
        "biometree" => Ok(Brush::Entity {
            family: Arc::from("biometree"),
            name: Arc::from("biome"),
            parameters: empty_json_object(),
            direction: None,
        }),
        "item" => Ok(Brush::Entity {
            family: Arc::from("item"),
            name: Arc::from(required_text(values.get(1), "dungeon item brush")?),
            parameters: JsonValue::Object(JsonMap::from_iter([(
                "count".to_owned(),
                JsonValue::from(1u64),
            )])),
            direction: None,
        }),
        "npc" => {
            let mut definition = values.get(1).cloned().context("dungeon NPC brush definition is required")?;
            if let Some(object) = definition.as_object_mut() {
                if object.get("seed").and_then(JsonValue::as_str) == Some("stable") {
                    object.insert("seed".to_owned(), JsonValue::from(random::process_u64()));
                }
            }
            // Vanilla NpcBrush spawns whatever `kind` names
            // (DungeonGeneratorWorld::spawnNpc): "npc" or "monster".
            let kind = definition.get("kind").and_then(JsonValue::as_str)
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "npc".to_owned());
            let family = match kind.as_str() {
                "npc" => "npc",
                "monster" => "monster",
                other => bail!("Unknown spawnable kind '{other}'"),
            };
            let name = entity_definition_name(&definition, &["type", "npcType", "monsterType", "typeName"])
                .context("dungeon NPC brush definition must name an NPC or monster type")?;
            Ok(Brush::Entity {
                family: Arc::from(family),
                name: Arc::from(name),
                parameters: definition,
                direction: None,
            })
        }
        "monster" => {
            let definition = values.get(1).cloned().context("dungeon monster brush definition is required")?;
            let name = entity_definition_name(&definition, &["type", "monsterType", "typeName"])
                .context("dungeon monster brush definition must name a monster type")?;
            Ok(Brush::Entity {
                family: Arc::from("monster"),
                name: Arc::from(name),
                parameters: definition,
                direction: None,
            })
        }
        "stagehand" => {
            let definition = values.get(1).cloned().context("dungeon stagehand brush definition is required")?;
            let name = entity_definition_name(&definition, &["type", "stagehandType", "typeName"])
                .unwrap_or_else(|| "stagehand".to_owned());
            Ok(Brush::Entity {
                family: Arc::from("stagehand"),
                name: Arc::from(name),
                parameters: definition,
                direction: None,
            })
        }
        "vehicle" => {
            let name = required_text(values.get(1), "dungeon vehicle brush")?;
            Ok(Brush::Entity {
                family: Arc::from("vehicle"),
                name: Arc::from(name),
                parameters: values.get(2).cloned().unwrap_or_else(empty_json_object),
                direction: None,
            })
        }
        "random" => {
            let options = values.get(1).and_then(JsonValue::as_array)
                .context("dungeon random brush options must be an array")?;
            if options.is_empty() {
                bail!("dungeon random brush cannot contain an empty option list");
            }
            Ok(Brush::Random {
                seed: random::process_i64(),
                options: options.iter().map(parse_brush).collect::<Result<Vec<_>>>()?,
            })
        }
        "surface" | "surfacebackground" => {
            let settings = values.get(1).and_then(JsonValue::as_object);
            let variant = settings
                .and_then(|settings| settings.get("variant"))
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            if variant > 5 {
                bail!("dungeon {kind} brush variant {variant} exceeds Vanilla range 0..=5");
            }
            let tile_mod = settings
                .and_then(|settings| settings.get("mod"))
                .and_then(JsonValue::as_str)
                .map(Arc::from);
            Ok(Brush::Surface {
                variant: variant as u8,
                tile_mod,
                background_only: kind == "surfacebackground",
            })
        }
        "liquid" => Ok(Brush::Liquid {
            liquid: Arc::from(required_text(values.get(1), "dungeon liquid brush")?),
            level: 1.0,
            source: values.get(2).and_then(JsonValue::as_bool).unwrap_or(false),
        }),
        "wire" => {
            let settings = values.get(1).and_then(JsonValue::as_object)
                .context("dungeon wire brush settings must be an object")?;
            let group = required_text(settings.get("group"), "dungeon wire brush.group")?;
            let local = settings.get("local").and_then(JsonValue::as_bool).unwrap_or(true);
            Ok(Brush::Entity {
                family: Arc::from("wire"),
                name: Arc::from(group),
                parameters: JsonValue::Object(JsonMap::from_iter([(
                    "local".to_owned(),
                    JsonValue::Bool(local),
                )])),
                direction: None,
            })
        }
        "playerstart" => Ok(Brush::PlayerStart),
        other => bail!("unsupported dungeon brush '{other}'"),
    }
}

fn empty_json_object() -> JsonValue {
    JsonValue::Object(JsonMap::new())
}

fn entity_definition_name(value: &JsonValue, keys: &[&str]) -> Option<String> {
    if let Some(name) = value.as_str().map(str::trim).filter(|name| !name.is_empty()) {
        return Some(name.to_owned());
    }
    let object = value.as_object()?;
    keys.iter().find_map(|key| {
        object.get(*key).and_then(JsonValue::as_str).map(str::trim)
            .filter(|name| !name.is_empty()).map(str::to_owned)
    })
}

fn parse_rule_list(value: &JsonValue) -> Result<Vec<Rule>> {
    let mut output = Vec::new();
    for rule in value.as_array().context("dungeon rules must be an array")? {
        let kind = rule.as_array().and_then(|values| values.first()).and_then(JsonValue::as_str)
            .or_else(|| rule.as_str()).unwrap_or("");
        match kind {
            "worldGenMustContainLiquid" => output.push(Rule::ContainsLiquid),
            "worldGenMustNotContainLiquid" => output.push(Rule::ExcludesLiquid),
            "worldGenMustContainSolidForeground" => output.push(Rule::ForegroundSolid),
            "worldGenMustContainAirForeground" => output.push(Rule::ForegroundAir),
            "worldGenMustContainSolidBackground" => output.push(Rule::BackgroundSolid),
            "worldGenMustContainAirBackground" => output.push(Rule::BackgroundAir),
            "allowOverdrawing" => output.push(Rule::AllowOverdrawing),
            "ignorePartMaximumRule" | "maxSpawnCount" | "doNotConnectToPart" | "doNotCombineWith" => {}
            "" => {}
            other => {
                // Vanilla DungeonGenerator logs unknown tile rules and ignores
                // them rather than rejecting the whole dungeon definition. Keep
                // this at DEBUG because the parser can visit many tiles that
                // repeat the same rule.
                tracing::debug!(rule = other, "Unknown dungeon tile rule ignored using Vanilla semantics");
            },
        }
    }
    Ok(output)
}

fn connector_value(value: &JsonValue) -> Result<Arc<str>> {
    if let Some(text) = value.as_str() { return Ok(Arc::from(text)); }
    let rgba = rgba_value(value)?;
    Ok(Arc::from(format!("{},{},{},{}", rgba[0], rgba[1], rgba[2], rgba[3])))
}

fn resolve_connectors(
    width: i32,
    height: i32,
    tiles: &mut BTreeMap<TilePos, DungeonTile>,
) {
    let positions = tiles
        .iter()
        .filter_map(|(position, tile)| tile.connector.as_ref().map(|_| *position))
        .collect::<Vec<_>>();
    for position in positions {
        let mut direction = tiles
            .get(&position)
            .and_then(|tile| tile.connector.as_ref())
            .map(|connector| connector.direction)
            .unwrap_or(Direction::Unknown);
        if direction == Direction::Unknown {
            direction = neighbour_direction(position, width, height, tiles);
        }
        if direction == Direction::Unknown {
            direction = edge_direction(position.x, position.y, width, height);
        }
        if let Some(connector) = tiles.get_mut(&position).and_then(|tile| tile.connector.as_mut()) {
            connector.offset = position;
            connector.direction = direction;
        }
    }
}

fn neighbour_direction(
    position: TilePos,
    width: i32,
    height: i32,
    tiles: &BTreeMap<TilePos, DungeonTile>,
) -> Direction {
    if position.x == 0 { return Direction::Left; }
    if position.x == width - 1 { return Direction::Right; }
    if position.y == 0 { return Direction::Down; }
    if position.y == height - 1 { return Direction::Up; }
    let uses = |x: i32, y: i32| {
        tiles
            .get(&TilePos::new(x, y))
            .is_some_and(|tile| tile.occupies())
    };
    if uses(position.x + 1, position.y) && !uses(position.x - 1, position.y) { return Direction::Left; }
    if uses(position.x - 1, position.y) && !uses(position.x + 1, position.y) { return Direction::Right; }
    if uses(position.x, position.y + 1) && !uses(position.x, position.y - 1) { return Direction::Down; }
    if uses(position.x, position.y - 1) && !uses(position.x, position.y + 1) { return Direction::Up; }
    Direction::Unknown
}

fn edge_direction(x: i32, y: i32, width: i32, height: i32) -> Direction {
    // Direct translation of DungeonPartReader::pickByEdge.  This is also
    // used for connectors away from the literal border, so choose the nearest
    // edge rather than falling back to an unconstrained direction.
    let distances = [x, width - x, y, height - y];
    let minimum = *distances.iter().min().unwrap_or(&0);
    if distances[0] == minimum {
        Direction::Left
    } else if distances[1] == minimum {
        Direction::Right
    } else if distances[2] == minimum {
        Direction::Down
    } else {
        Direction::Up
    }
}

fn merge_tile(
    output: &mut BTreeMap<TilePos, DungeonTile>,
    position: TilePos,
    tile: DungeonTile,
) {
    let slot = output.entry(position).or_default();
    merge_dungeon_tile(slot, tile);
}

fn merge_dungeon_tile(slot: &mut DungeonTile, tile: DungeonTile) {
    let occupies = slot.occupies() || tile.occupies();
    slot.merged_occupies = occupies;
    slot.brushes.extend(tile.brushes);
    slot.rules.extend(tile.rules);
    if tile.connector.is_some() {
        slot.connector = tile.connector;
    }
}

fn parse_tiled_properties(value: Option<&JsonValue>) -> Result<JsonMap<String, JsonValue>> {
    let Some(value) = value else { return Ok(JsonMap::new()); };
    if let Some(object) = value.as_object() { return Ok(object.clone()); }
    let mut output = JsonMap::new();
    for entry in value.as_array().context("Tiled properties must be an object or array")? {
        let name = entry.get("name").and_then(JsonValue::as_str).context("Tiled property name is required")?;
        output.insert(name.to_owned(), entry.get("value").cloned().unwrap_or(JsonValue::Null));
    }
    Ok(output)
}

fn merge_properties(mut base: JsonMap<String, JsonValue>, overlay: JsonMap<String, JsonValue>) -> JsonMap<String, JsonValue> {
    base.extend(overlay);
    base
}

fn property_text(properties: &JsonMap<String, JsonValue>, key: &str) -> Option<String> {
    properties.get(key).and_then(|value| match value {
        JsonValue::String(value) => Some(value.clone()),
        JsonValue::Number(value) => Some(value.to_string()),
        JsonValue::Bool(value) => Some(value.to_string()),
        _ => None,
    })
}

fn property_bool(properties: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<bool>> {
    let Some(value) = properties.get(key) else { return Ok(None); };
    match value {
        JsonValue::Bool(value) => Ok(Some(*value)),
        JsonValue::String(value) if value.eq_ignore_ascii_case("true") => Ok(Some(true)),
        JsonValue::String(value) if value.eq_ignore_ascii_case("false") => Ok(Some(false)),
        _ => bail!("Tiled property '{key}' must be boolean"),
    }
}

fn property_f32(properties: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<f32>> {
    let Some(value) = properties.get(key) else { return Ok(None); };
    if let Some(value) = value.as_f64() { return Ok(Some(value as f32)); }
    if let Some(value) = value.as_str() {
        return Ok(Some(value.parse::<f32>().with_context(|| format!("Tiled property '{key}' = {value:?}"))?));
    }
    bail!("Tiled property '{key}' must be numeric")
}

fn property_u8(properties: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<u8>> {
    Ok(property_f32(properties, key)?.map(|value| value.clamp(0.0, 255.0) as u8))
}
/// TilesetDatabase getDungeonIdBrush: `maybeLexicalCast<DungeonId>(value)
/// .value(NoDungeonId)`. A value that is not an integer, such as the
/// Protectorate's "none", becomes NoDungeonId; the brush is still placed.
fn property_dungeon_id(properties: &JsonMap<String, JsonValue>) -> Option<u16> {
    const NO_DUNGEON_ID: u16 = 65535;
    let value = properties.get("dungeonid")?;
    Some(match value {
        JsonValue::String(text) => text.trim().parse::<u16>().unwrap_or(NO_DUNGEON_ID),
        JsonValue::Number(number) => number.as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(NO_DUNGEON_ID),
        _ => NO_DUNGEON_ID,
    })
}

fn property_json(properties: &JsonMap<String, JsonValue>, key: &str) -> Result<Option<JsonValue>> {
    let Some(value) = properties.get(key) else { return Ok(None); };
    if let Some(text) = value.as_str() {
        return Ok(Some(serde_json::from_str(text).with_context(|| format!("parse Tiled JSON property '{key}'"))?));
    }
    Ok(Some(value.clone()))
}

fn required_text(value: Option<&JsonValue>, path: &str) -> Result<String> {
    let text = value.and_then(JsonValue::as_str).with_context(|| format!("{path} must be a string"))?.trim();
    if text.is_empty() { bail!("{path} cannot be empty"); }
    Ok(text.to_owned())
}
fn required_i32(value: Option<&JsonValue>, path: &str) -> Result<i32> {
    i32::try_from(value.and_then(JsonValue::as_i64).with_context(|| format!("{path} must be an integer"))?)
        .with_context(|| format!("{path} exceeds i32"))
}
fn string_or_array(value: Option<&JsonValue>, path: &str) -> Result<Vec<String>> {
    let value = value.with_context(|| format!("{path} is required"))?;
    if let Some(text) = value.as_str() { return Ok(vec![text.to_owned()]); }
    value.as_array().with_context(|| format!("{path} must be a string or array"))?
        .iter().enumerate().map(|(index, value)| required_text(Some(value), &format!("{path}[{index}]"))).collect()
}

fn relative_asset_path(directory: &str, relative: &str) -> Result<String> {
    if relative.starts_with('/') { return normalize_lexical_asset_path(relative); }
    normalize_lexical_asset_path(&format!("{directory}/{relative}"))
}
fn tileset_asset_path(map_path: &str, source: &str) -> Result<String> {
    let normalized = source.replace('\\', "/");
    if let Some(index) = normalized.to_ascii_lowercase().rfind("/tilesets/") {
        return normalize_lexical_asset_path(&normalized[index..]);
    }
    let directory = map_path.rsplit_once('/').map(|(directory, _)| directory).unwrap_or("");
    relative_asset_path(directory, &normalized)
}
fn normalize_lexical_asset_path(path: &str) -> Result<String> {
    let mut components = Vec::<&str>::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => { components.pop().context("asset path escapes root")?; }
            value => components.push(value),
        }
    }
    if components.is_empty() { bail!("asset path resolves to root"); }
    Ok(format!("/{}", components.join("/")))
}

fn rgba_value(value: &JsonValue) -> Result<[u8; 4]> {
    let values = value.as_array().context("RGBA value must be an array")?;
    if values.len() != 4 { bail!("RGBA value must contain four channels"); }
    let mut output = [0u8; 4];
    for (index, value) in values.iter().enumerate() {
        output[index] = u8::try_from(
            value
                .star_u64()
                .context("RGBA channel must be readable as a Vanilla unsigned integer")?,
        )
        .context("RGBA channel exceeds 255")?;
    }
    Ok(output)
}
fn image_tileset_color_key(mut color: [u8; 4]) -> Option<u32> {
    // ImageTileset::colorAsInt accepts fully transparent tile definitions,
    // canonicalizes them to white-transparent, rejects partial alpha, and
    // stores RGB as B:G:R bits.
    match color[3] {
        0 => color = [255, 255, 255, 0],
        255 => {}
        _ => return None,
    }
    Some(u32::from(color[0]) | (u32::from(color[1]) << 8) | (u32::from(color[2]) << 16))
}

fn image_pixel_color_key(color: [u8; 4]) -> Option<u32> {
    // ImageTileset::getTile canonicalizes alpha-zero pixels and then rejects
    // every alpha other than 255. Preserve that slightly odd stock behavior.
    if color[3] != 255 {
        return None;
    }
    image_tileset_color_key(color)
}

pub(crate) struct DecodedPng {
    pub(crate) width: u32,
    pub(crate) height: u32,
    rgba: Vec<u8>,
}

#[inline]
pub(crate) fn starbound_png_row(height: u32, logical_y: u32) -> u32 {
    height - 1 - logical_y
}
impl DecodedPng {
    pub(crate) fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y as usize) * self.width as usize + x as usize) * 4;
        [self.rgba[index], self.rgba[index + 1], self.rgba[index + 2], self.rgba[index + 3]]
    }
}

pub(crate) fn decode_png(bytes: &[u8]) -> Result<DecodedPng> {
    let decoded = crate::assets::image_metadata::decode_png(bytes)?;
    Ok(DecodedPng { width: decoded.width, height: decoded.height, rgba: decoded.rgba })
}

fn paeth(left: u8, up: u8, upper_left: u8) -> u8 {
    let left = i32::from(left);
    let up = i32::from(up);
    let upper_left = i32::from(upper_left);
    let prediction = left + up - upper_left;
    let pa = (prediction - left).abs();
    let pb = (prediction - up).abs();
    let pc = (prediction - upper_left).abs();
    if pa <= pb && pa <= pc { left as u8 } else if pb <= pc { up as u8 } else { upper_left as u8 }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dungeon_base_tile_defaults_to_vanilla_no_dungeon_id() {
        assert_eq!(DungeonBaseTile::default().dungeon_id, DungeonId::NONE.0);
        assert_eq!(DungeonBaseTile::default().dungeon_id, 65_535);
    }

    #[test]
    fn dungeon_image_rows_match_starbound_bottom_left_coordinates() {
        assert_eq!(starbound_png_row(4, 0), 3);
        assert_eq!(starbound_png_row(4, 1), 2);
        assert_eq!(starbound_png_row(4, 2), 1);
        assert_eq!(starbound_png_row(4, 3), 0);
    }

    #[test]
    fn duplicate_image_tile_colors_keep_first_definition() {
        let tiles = parse_image_tileset(&serde_json::json!([
            {
                "value": [166, 87, 8, 255],
                "brush": [["clear"]]
            },
            {
                "value": [166, 87, 8, 255],
                "rules": [["worldGenMustContainSolidForeground"]]
            }
        ]))
        .unwrap();

        assert_eq!(tiles.len(), 1);
        let tile = tiles.values().next().unwrap();
        assert!(matches!(tile.brushes.as_slice(), [Brush::Clear]));
        assert!(tile.rules.is_empty());
    }

    #[test]
    fn image_tile_color_key_matches_vanilla_rgb_encoding() {
        assert_eq!(image_tileset_color_key([166, 87, 8, 255]), Some(0x0008_57a6));
        assert_eq!(image_tileset_color_key([1, 2, 3, 0]), Some(0x00ff_ffff));
        assert_eq!(image_tileset_color_key([1, 2, 3, 128]), None);
        assert_eq!(image_pixel_color_key([166, 87, 8, 255]), Some(0x0008_57a6));
        assert_eq!(image_pixel_color_key([1, 2, 3, 0]), None);
        assert_eq!(image_pixel_color_key([1, 2, 3, 128]), None);
    }

    #[test]
    fn placement_level_constraint_matches_vanilla_air_rule() {
        let mut tiles = BTreeMap::new();
        tiles.insert(
            TilePos::new(0, 2),
            DungeonTile {
                rules: vec![Rule::ForegroundAir],
                ..DungeonTile::default()
            },
        );
        tiles.insert(
            TilePos::new(0, 1),
            DungeonTile {
                rules: vec![Rule::ForegroundSolid],
                ..DungeonTile::default()
            },
        );
        assert!(matches!(
            calculate_placement_level_constraint(8, &tiles, "test"),
            PlacementLevelConstraint::Valid(2)
        ));
    }

    #[test]
    fn placement_level_constraint_rejects_inverted_ground_and_air() {
        let mut tiles = BTreeMap::new();
        tiles.insert(
            TilePos::new(0, 1),
            DungeonTile {
                rules: vec![Rule::ForegroundAir],
                ..DungeonTile::default()
            },
        );
        tiles.insert(
            TilePos::new(0, 3),
            DungeonTile {
                rules: vec![Rule::ForegroundSolid],
                ..DungeonTile::default()
            },
        );
        let PlacementLevelConstraint::Rejected(rejection) =
            calculate_placement_level_constraint(8, &tiles, "test")
        else {
            panic!("expected rejected placement constraint");
        };
        assert_eq!(rejection.code, "BadAir");
        assert!(!rejection.retryable);
        assert_eq!(rejection.part.as_deref(), Some("test"));
    }

    #[test]
    fn tiled_object_brush_defaults_to_vanilla_right_and_honors_flip_x() {
        let base = JsonMap::from_iter([("object".to_owned(), JsonValue::String("woodendoor".to_owned()))]);
        let normal = tile_from_tiled_properties(base.clone(), Layer::Foreground).unwrap();
        assert!(normal.brushes.iter().any(|brush| matches!(brush,
            Brush::Entity { family, direction: Some(direction), .. }
                if family.as_ref() == "object" && direction.as_ref() == "right"
        )));

        let mut flipped = base;
        flipped.insert("flipX".to_owned(), JsonValue::Bool(true));
        let flipped = tile_from_tiled_properties(flipped, Layer::Foreground).unwrap();
        assert!(flipped.brushes.iter().any(|brush| matches!(brush,
            Brush::Entity { family, direction: Some(direction), .. }
                if family.as_ref() == "object" && direction.as_ref() == "left"
        )));
    }

    #[test]
    fn tiled_object_property_precedence_is_object_then_tile_then_group() {
        let group = JsonMap::from_iter([("imagePositionX".to_owned(), JsonValue::from(8))]);
        let tile = JsonMap::from_iter([
            ("imagePositionX".to_owned(), JsonValue::from(16)),
            ("imagePositionY".to_owned(), JsonValue::from(8)),
        ]);
        let object = JsonMap::from_iter([("imagePositionX".to_owned(), JsonValue::from(24))]);
        let merged = merge_properties(merge_properties(group, tile), object);
        assert_eq!(property_f32(&merged, "imagePositionX").unwrap(), Some(24.0));
        assert_eq!(property_f32(&merged, "imagePositionY").unwrap(), Some(8.0));
    }

    #[test]
    fn a_stagehand_zone_is_the_rectangle_drawn_on_the_map() {
        // 74 x 41 tiles at (462, 148): odd height, the position rounds up.
        assert_eq!(stagehand_zone([462, 148], [74, 41]), ([499, 169], [-37, -20, 37, 21]));
        // Even size: the same centre for both.
        assert_eq!(stagehand_zone([10, 20], [8, 6]), ([14, 23], [-4, -3, 4, 3]));
    }
}
