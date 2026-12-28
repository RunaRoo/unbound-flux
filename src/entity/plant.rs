use super::{EntityCreate, EntityType};
use crate::{
    assets::{star_json::StarJsonExt, AssetDatabase, AssetReference},
    game::{EntityId, TilePos, Vec2},
    network::protocol::data_stream::DataWriter,
    worldgen::{
        perlin::{Perlin, PerlinType},
        random::{self, RandomSource, StaticPart},
    },
};
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use serde::Serialize;
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Arc,
};

const TILE_PIXELS: f32 = 8.0;
const PLANT_SCAN_THRESHOLD: f32 = 0.1;

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlantDatabaseReport {
    pub grass_types: usize,
    pub bush_types: usize,
    pub tree_stem_types: usize,
    pub tree_foliage_types: usize,
    pub rejected_definitions: usize,
}

#[derive(Debug, Clone)]
struct PlantConfig {
    path: Arc<str>,
    settings: Arc<JsonValue>,
}

#[derive(Clone, Default)]
pub struct PlantDatabase {
    grasses: Arc<BTreeMap<String, PlantConfig>>,
    bushes: Arc<BTreeMap<String, PlantConfig>>,
    stems: Arc<BTreeMap<String, PlantConfig>>,
    foliages: Arc<BTreeMap<String, PlantConfig>>,
    report: PlantDatabaseReport,
}

#[derive(Debug, Clone)]
pub struct GrassVariant {
    directory: Arc<str>,
    images: Arc<[String]>,
    hue_shift: f32,
    descriptions: Arc<JsonValue>,
    ceiling: bool,
    ephemeral: bool,
    damage: TileDamageParametersWire,
}

#[derive(Debug, Clone)]
pub struct BushShape {
    image: String,
    mods: Arc<[String]>,
}

#[derive(Debug, Clone)]
pub struct BushVariant {
    directory: Arc<str>,
    shapes: Arc<[BushShape]>,
    base_hue_shift: f32,
    mod_hue_shift: f32,
    descriptions: Arc<JsonValue>,
    ceiling: bool,
    ephemeral: bool,
    damage: TileDamageParametersWire,
}

#[derive(Debug, Clone)]
pub struct TreeVariant {
    stem_name: Arc<str>,
    foliage_name: Arc<str>,
    stem_directory: Arc<str>,
    stem_settings: Arc<JsonValue>,
    stem_hue_shift: f32,
    foliage_directory: Arc<str>,
    foliage_settings: Arc<JsonValue>,
    foliage_hue_shift: f32,
    descriptions: Arc<JsonValue>,
    ceiling: bool,
    ephemeral: bool,
    stem_drop_config: Arc<JsonValue>,
    foliage_drop_config: Arc<JsonValue>,
    damage: TileDamageParametersWire,
}

#[derive(Debug, Clone)]
pub enum BiomePlantItem {
    Grass(GrassVariant),
    Bush(BushVariant),
    TreePair { primary: TreeVariant, alternate: TreeVariant },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BiomePlacementMode {
    Floor,
    Ceiling,
    Background,
    Ocean,
}

#[derive(Clone)]
enum DistributionKind {
    Random {
        block_probability: f32,
        block_seed: u64,
        items: Arc<[BiomePlantItem]>,
    },
    Periodic {
        density: Perlin,
        modulus_distortion: Perlin,
        modulus: i32,
        modulus_offset: i32,
        items: Arc<[(BiomePlantItem, Perlin)]>,
    },
}

#[derive(Clone)]
pub struct BiomePlantDistribution {
    pub mode: BiomePlacementMode,
    pub priority: f32,
    kind: DistributionKind,
}

#[derive(Debug, Clone)]
pub struct PlantPlacement {
    pub item: BiomePlantItem,
    pub position: TilePos,
    pub priority: f32,
}

#[derive(Debug, Clone)]
pub struct PlantAuthority {
    /// Whether the Plant is rooted into a ceiling. Vanilla primaryRoot is
    /// (0, 1) for ceiling Plants and (0, -1) otherwise.
    pub ceiling: bool,
    /// Occupied spaces relative to the Plant tile position. These are scanned
    /// from the exact alpha coverage of every PlantPiece using Vanilla's 0.1
    /// fill threshold.
    pub spaces: Arc<[TilePos]>,
    /// Required supporting spaces relative to the Plant tile position.
    pub roots: Arc<[TilePos]>,
    pub falls_when_dead: bool,
    pub ephemeral: bool,
    pub destructible: bool,
    /// Direct semantic copy of `Plant::m_tileDamageParameters`.  Keeping this
    /// with the runtime authority lets WorldServer route rootSource damage to
    /// the Plant instead of swallowing surface-block damage through a global
    /// occupancy scan.
    pub damage_factors: Arc<BTreeMap<u8, f32>>,
    pub damage_recovery_per_second: f32,
    pub damage_required_harvest_level: u32,
    pub damage_maximum_effect_time: f32,
    pub damage_total_health: f32,
    /// `m_pieces` with scanned spaces; shrinks when the Plant breaks.
    pub pieces: Arc<[PlantPiece]>,
    /// `m_stemDropConfig`, `m_foliageDropConfig`, `m_saplingDropConfig`.
    pub drop_configs: Arc<[JsonValue; 3]>,
    /// `Plant::description()`.
    pub description: Arc<str>,
}

#[derive(Debug, Clone)]
pub struct PlantWireEntity {
    pub create: EntityCreate,
    pub position: Vec2<f32>,
    pub authority: PlantAuthority,
}

impl PlantWireEntity {
    /// Restore a Plant that broke at `segment` before the World was saved:
    /// only the pieces below the cut remain.
    pub fn cut_at_segment(&mut self, segment: i32) {
        let pieces: Vec<PlantPiece> = self.authority.pieces.iter().filter(|piece| piece.segment_index < segment).cloned().collect();
        let (spaces, roots) = pieces_spaces_and_roots(&pieces, self.authority.ceiling);
        self.create.first_net_state = plant_full_state(&PlantDamageWire::default(), &pieces);
        self.authority.pieces = pieces.into();
        self.authority.spaces = spaces.into();
        self.authority.roots = roots.into();
    }
}

#[derive(Debug, Clone, Copy)]
enum RotationType {
    DontRotate = 0,
    RotateBranch = 1,
    RotateLeaves = 2,
    RotateCrownBranch = 3,
    RotateCrownLeaves = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlantPieceKind {
    None = 0,
    Stem = 1,
    Foliage = 2,
}

/// Vanilla `Plant::PlantPiece`.
#[derive(Debug, Clone)]
pub struct PlantPiece {
    pub image: String,
    pub offset: Vec2<f32>,
    pub segment_index: i32,
    pub structural: bool,
    pub kind: PlantPieceKind,
    rotation_type: RotationType,
    rotation_offset: f32,
    pub flip: bool,
    z_level: f32,
    /// `PlantPiece::spaces` (scanSpacesAndRoots), relative to the Plant.
    pub spaces: Vec<TilePos>,
}

/// Result of `Plant::breakAtPosition`.
#[derive(Debug, Clone)]
pub struct PlantBreak {
    /// Pieces that stay on the Plant.
    pub remaining: Vec<PlantPiece>,
    /// One PlantDrop per segment, in creation order; offsets and spaces are
    /// relative to the break point. The first one is the `master` drop.
    pub segments: Vec<Vec<PlantPiece>>,
    /// Break point relative to the Plant's tile position.
    pub break_point: Vec2<f32>,
}

/// Vanilla `Plant::breakAtPosition`: cut the Plant at the structural segment
/// under `internal` (relative tile), or at its highest structural piece.
/// `None`: the Plant has no structural piece and cannot break.
pub fn break_pieces(pieces: &[PlantPiece], ceiling: bool, internal: TilePos) -> Option<PlantBreak> {
    let mut found: Option<(usize, i32)> = None;
    for (index, piece) in pieces.iter().enumerate() {
        if piece.structural && piece.spaces.contains(&internal) && found.is_none_or(|(_, segment)| piece.segment_index < segment) {
            found = Some((index, piece.segment_index));
        }
    }
    // Default to the highest (last) structural piece.
    let (index, segment) = found.or_else(|| pieces.iter().enumerate().rev()
        .find(|(_, piece)| piece.structural).map(|(index, piece)| (index, piece.segment_index)))?;
    let break_piece = &pieces[index];
    let mut break_point = Vec2::new(internal.x as f32, internal.y as f32);
    if !break_piece.spaces.is_empty() {
        let min_x = break_piece.spaces.iter().map(|space| space.x).min().unwrap_or(0) as f32;
        let max_x = break_piece.spaces.iter().map(|space| space.x + 1).max().unwrap_or(0) as f32;
        let min_y = break_piece.spaces.iter().map(|space| space.y).min().unwrap_or(0) as f32;
        let max_y = break_piece.spaces.iter().map(|space| space.y + 1).max().unwrap_or(0) as f32;
        break_point = Vec2::new((max_x + min_x) / 2.0, if ceiling { max_y } else { min_y });
    }
    // The chosen piece is structural, so every piece from its segment up drops.
    let (mut dropped, remaining): (Vec<PlantPiece>, Vec<PlantPiece>) =
        pieces.iter().cloned().partition(|piece| piece.segment_index >= segment);
    let break_tile = TilePos::new(break_point.x.round() as i32, break_point.y.round() as i32);
    for piece in &mut dropped {
        piece.offset = Vec2::new(piece.offset.x - break_point.x, piece.offset.y - break_point.y);
        for space in &mut piece.spaces { *space = TilePos::new(space.x - break_tile.x, space.y - break_tile.y); }
    }
    let mut order: Vec<i32> = Vec::new();
    let mut by_segment: BTreeMap<i32, Vec<PlantPiece>> = BTreeMap::new();
    for piece in dropped {
        if !by_segment.contains_key(&piece.segment_index) { order.push(piece.segment_index); }
        by_segment.entry(piece.segment_index).or_default().push(piece);
    }
    order.reverse();
    let segments = order.into_iter().filter_map(|segment| by_segment.remove(&segment)).collect();
    Some(PlantBreak { remaining, segments, break_point })
}

/// `Plant::scanSpacesAndRoots` over already scanned pieces.
pub fn pieces_spaces_and_roots(pieces: &[PlantPiece], ceiling: bool) -> (Vec<TilePos>, Vec<TilePos>) {
    let mut spaces = BTreeSet::from([TilePos::new(0, 0)]);
    for piece in pieces { spaces.extend(piece.spaces.iter().copied()); }
    let roots = spaces.iter().filter(|space| space.y == 0)
        .map(|space| TilePos::new(space.x, if ceiling { 1 } else { -1 })).collect();
    (spaces.into_iter().collect(), roots)
}

/// `EntityTileDamageStatus` of a Plant as it goes on the wire.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlantDamageWire {
    pub percentage: f32,
    pub effect_time_factor: f32,
    pub harvested: bool,
    pub damage_type: u8,
    /// `m_tileDamageX`, `m_tileDamageY`, damage event counter.
    pub x: f32,
    pub y: f32,
    pub events: u64,
}

/// Plant net delta: `m_tileDamageStatus`, the pieces when they changed and,
/// after a hit, the damage position with the damage event counter.
pub fn plant_damage_delta(damage: &PlantDamageWire, pieces: Option<&[PlantPiece]>, hit: bool) -> Vec<u8> {
    let mut writer = DataWriter::new();
    writer.write_bool(false);
    writer.write_vlq_u64(1); // m_tileDamageStatus (NetElementGroup)
    writer.write_vlq_u64(1);
    writer.write_vlq_i64((damage.percentage / 0.001).round() as i64);
    writer.write_vlq_u64(2);
    writer.write_vlq_i64((damage.effect_time_factor / 0.001).round() as i64);
    writer.write_vlq_u64(3);
    writer.write_bool(damage.harvested);
    writer.write_vlq_u64(4);
    writer.write_u8(damage.damage_type);
    writer.write_vlq_u64(0);
    if let Some(pieces) = pieces {
        writer.write_vlq_u64(2); // m_piecesNetState
        writer.write_bytes(&encode_pieces(pieces));
    }
    if hit {
        writer.write_vlq_u64(3);
        writer.write_f32(damage.x);
        writer.write_vlq_u64(4);
        writer.write_f32(damage.y);
        writer.write_vlq_u64(5); // m_tileDamageEventNetState
        writer.write_vlq_u64(damage.events);
    }
    writer.write_vlq_u64(0);
    writer.into_inner()
}

/// Full Plant net state (what a client joining now receives).
pub fn plant_full_state(damage: &PlantDamageWire, pieces: &[PlantPiece]) -> Vec<u8> {
    let mut writer = DataWriter::new();
    writer.write_bool(true); // NetElementTop full store.
    writer.write_vlq_i64((damage.percentage / 0.001).round() as i64);
    writer.write_vlq_i64((damage.effect_time_factor / 0.001).round() as i64);
    writer.write_bool(damage.harvested);
    writer.write_u8(damage.damage_type);
    writer.write_bytes(&encode_pieces(pieces));
    writer.write_f32(damage.x);
    writer.write_f32(damage.y);
    writer.write_vlq_u64(damage.events);
    writer.into_inner()
}

/// Vanilla `PlantDrop::PlantDrop(pieces, ...)` geometry: (boundingBox,
/// collisionRect) as [xMin, yMin, xMax, yMax].
pub fn plant_drop_bounds(pieces: &[PlantPiece], position: Vec2<f32>) -> ([f32; 4], [f32; 4]) {
    let combine = |bounds: &mut Option<[f32; 4]>, space: &TilePos| {
        let (x, y) = (space.x as f32, space.y as f32);
        let b = bounds.get_or_insert([x, y, x, y]);
        *b = [b[0].min(x), b[1].min(y), b[2].max(x + 1.0), b[3].max(y + 1.0)];
    };
    let (mut full, mut stem) = (None, None);
    for piece in pieces {
        for space in &piece.spaces {
            combine(&mut full, space);
            if piece.structural { combine(&mut stem, space); }
        }
    }
    let at = [position.x, position.y, position.x, position.y];
    let full = full.unwrap_or(at);
    (full, stem.unwrap_or(full))
}

/// `PlantDrop::netStore`.
#[allow(clippy::too_many_arguments)]
pub fn plant_drop_store(
    time: f32, master: bool, description: &str, bounding_box: [f32; 4], collision_rect: [f32; 4], rotation_rate: f32,
    pieces: &[PlantPiece], stem_config: &JsonValue, foliage_config: &JsonValue, sapling_config: &JsonValue,
) -> Result<Vec<u8>> {
    let mut writer = DataWriter::new();
    writer.write_f32(time);
    writer.write_bool(master);
    writer.write_string(description);
    for value in bounding_box.into_iter().chain(collision_rect) { writer.write_f32(value); }
    writer.write_f32(rotation_rate);
    writer.write_vlq_u64(pieces.len() as u64);
    for piece in pieces {
        writer.write_string(&piece.image);
        writer.write_f32(piece.offset.x);
        writer.write_f32(piece.offset.y);
        writer.write_bool(piece.flip);
        writer.write_i32(piece.kind as i32);
    }
    writer.write_json(stem_config)?;
    writer.write_json(foliage_config)?;
    writer.write_json(sapling_config)?;
    Ok(writer.into_inner())
}

#[derive(Debug, Clone)]
struct PlantStore {
    tile_position: TilePos,
    ceiling: bool,
    stem_drop_config: JsonValue,
    foliage_drop_config: JsonValue,
    sapling_drop_config: JsonValue,
    descriptions: JsonValue,
    ephemeral: bool,
    damage: TileDamageParametersWire,
    falls_when_dead: bool,
    pieces: Vec<PlantPiece>,
}

#[derive(Debug, Clone)]
struct TileDamageParametersWire {
    factors: BTreeMap<u8, f32>,
    recovery_per_second: f32,
    required_harvest_level: u32,
    maximum_effect_time: f32,
    total_health: f32,
}

impl PlantDatabase {
    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut report = PlantDatabaseReport::default();
        let grasses = compile_config_family(assets, ".grass", "name", &mut report)?;
        let bushes = compile_config_family(assets, ".bush", "name", &mut report)?;
        let stems = compile_config_family(assets, ".modularstem", "name", &mut report)?;
        let foliages = compile_config_family(assets, ".modularfoliage", "name", &mut report)?;
        report.grass_types = grasses.len();
        report.bush_types = bushes.len();
        report.tree_stem_types = stems.len();
        report.tree_foliage_types = foliages.len();
        Ok(Self {
            grasses: Arc::new(grasses),
            bushes: Arc::new(bushes),
            stems: Arc::new(stems),
            foliages: Arc::new(foliages),
            report,
        })
    }

    pub fn report(&self) -> PlantDatabaseReport {
        self.report
    }

    /// Direct port of `PlantDatabase::treeStemDirectory`.
    pub fn tree_stem_directory(&self, stem_name: &str) -> Option<String> {
        self.stems
            .get(stem_name.trim().to_ascii_lowercase().as_str())
            .map(|config| asset_directory(config.path.as_ref()))
    }

    /// Direct port of `PlantDatabase::treeFoliageDirectory`.
    pub fn tree_foliage_directory(&self, foliage_name: &str) -> Option<String> {
        self.foliages
            .get(foliage_name.trim().to_ascii_lowercase().as_str())
            .map(|config| asset_directory(config.path.as_ref()))
    }

    /// Direct semantic port of the FarmableObject tree conversion path:
    /// `PlantDatabase::buildTreeVariant` + `createPlant`. This deliberately
    /// produces the same Plant wire/store authority used by biome trees so a
    /// sapling does not create a second, simplified tree implementation.
    pub fn build_farmable_tree_wire_entity(
        &self,
        assets: &AssetDatabase,
        stem_name: &str,
        stem_hue_shift: f32,
        foliage_name: &str,
        foliage_hue_shift: f32,
        seed: u64,
        tile_position: TilePos,
        entity_id: EntityId,
    ) -> Result<PlantWireEntity> {
        let variant = self.build_tree(assets, stem_name, stem_hue_shift, foliage_name, foliage_hue_shift)?;
        let selected = PlantStore::tree(assets, &variant, seed, tile_position)?;
        Ok(PlantWireEntity {
            create: EntityCreate {
                entity_type: EntityType::Plant,
                store_data: selected.net_store()?,
                first_net_state: selected.first_net_state()?,
                entity_id: entity_id.0,
            },
            position: Vec2::new(tile_position.x as f32, tile_position.y as f32),
            authority: selected.authority(assets, seed)?,
        })
    }

    pub fn compile_distribution(
        &self,
        assets: &AssetDatabase,
        config: &JsonValue,
        seed: u64,
        biome_hue_shift: f32,
    ) -> Result<Option<BiomePlantDistribution>> {
        let object = config
            .as_object()
            .context("biome item distribution must be an object")?;
        let mode = parse_mode(
            object
                .get("mode")
                .and_then(JsonValue::as_str)
                .unwrap_or("floor"),
        )?;
        let priority = object
            .get("priority")
            .map(JsonValue::star_f32)
            .transpose()?
            .unwrap_or(0.0);
        let variants = object
            .get("variants")
            .map(JsonValue::star_i32)
            .transpose()?
            .unwrap_or(1)
            .max(0) as usize;
        let mut random = RandomSource::new(seed);
        let mut distribution = object
            .get("distribution")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(path) = distribution.as_str() {
            distribution = assets
                .read_json(path)
                .with_context(|| format!("read biome distribution asset '{path}'"))?
                .as_ref()
                .clone();
        }
        let distribution_object = distribution
            .as_object()
            .context("biome distribution settings must be an object or asset path")?;
        let distribution_type = distribution_object
            .get("type")
            .and_then(JsonValue::as_str)
            .context("biome distribution.type is required")?
            .to_ascii_lowercase();
        let kind = match distribution_type.as_str() {
            "random" => {
                let block_probability = distribution_object
                    .get("blockProbability")
                    .map(JsonValue::star_f32)
                    .transpose()?
                    .context("random biome distribution.blockProbability is required")?;
                let block_seed = random.u64();
                let mut items = Vec::new();
                for _ in 0..variants {
                    if let Some(item) = self.create_biome_item(assets, object, &mut random, biome_hue_shift)? {
                        items.push(item);
                    }
                }
                if items.is_empty() {
                    return Ok(None);
                }
                DistributionKind::Random {
                    block_probability,
                    block_seed,
                    items: items.into(),
                }
            }
            "periodic" => {
                let octaves = json_usize(distribution_object.get("octaves"), 1, "distribution.octaves")?;
                let alpha = json_f32(distribution_object.get("alpha"), 2.0, "distribution.alpha")?;
                let beta = json_f32(distribution_object.get("beta"), 2.0, "distribution.beta")?;
                let modulus_variance = json_f32(
                    distribution_object.get("modulusVariance"),
                    0.0,
                    "distribution.modulusVariance",
                )?;
                let density_period = json_f32(
                    distribution_object.get("densityPeriod"),
                    10.0,
                    "distribution.densityPeriod",
                )?;
                let density_offset = json_f32(
                    distribution_object.get("densityOffset"),
                    2.0,
                    "distribution.densityOffset",
                )?;
                let type_period = json_f32(
                    distribution_object.get("typePeriod"),
                    10.0,
                    "distribution.typePeriod",
                )?;
                let modulus = distribution_object
                    .get("modulus")
                    .map(JsonValue::star_i32)
                    .transpose()?
                    .unwrap_or(1)
                    .max(1);
                if density_period <= 0.0 || type_period <= 0.0 {
                    bail!("periodic biome densityPeriod and typePeriod must be positive");
                }
                let modulus_offset = random.i64_range(-(i64::from(modulus)), i64::from(modulus)) as i32;
                let density = Perlin::new(
                    PerlinType::Perlin,
                    octaves,
                    1.0 / density_period,
                    1.0,
                    density_offset,
                    alpha,
                    beta,
                    random.u64(),
                );
                let modulus_distortion = Perlin::new(
                    PerlinType::Perlin,
                    octaves,
                    1.0 / modulus as f32,
                    modulus_variance,
                    modulus_variance * 2.0,
                    alpha,
                    beta,
                    random.u64(),
                );
                let mut items = Vec::new();
                for _ in 0..variants {
                    if let Some(item) = self.create_biome_item(assets, object, &mut random, biome_hue_shift)? {
                        let weight = Perlin::new(
                            PerlinType::Perlin,
                            octaves,
                            1.0 / type_period,
                            1.0,
                            0.0,
                            alpha,
                            beta,
                            random.u64(),
                        );
                        items.push((item, weight));
                    }
                }
                if items.is_empty() {
                    return Ok(None);
                }
                DistributionKind::Periodic {
                    density,
                    modulus_distortion,
                    modulus,
                    modulus_offset,
                    items: items.into(),
                }
            }
            other => bail!("unknown biome distribution type '{other}'"),
        };
        Ok(Some(BiomePlantDistribution { mode, priority, kind }))
    }

    pub(crate) fn create_biome_item(
        &self,
        assets: &AssetDatabase,
        config: &JsonMap<String, JsonValue>,
        random: &mut RandomSource,
        biome_hue_shift: f32,
    ) -> Result<Option<BiomePlantItem>> {
        let item_type = config
            .get("type")
            .and_then(JsonValue::as_str)
            .context("biome item distribution.type is required")?
            .to_ascii_lowercase();
        match item_type.as_str() {
            "grass" => {
                let grasses = string_array(config.get("grasses"), "biome grasses")?;
                let Some(name) = choose(&grasses, random) else {
                    return Ok(None);
                };
                Ok(Some(BiomePlantItem::Grass(
                    self.build_grass(assets, name, biome_hue_shift)?,
                )))
            }
            "bush" => {
                let bushes = config
                    .get("bushes")
                    .and_then(JsonValue::as_array)
                    .context("biome bushes must be an array")?;
                let Some(settings) = choose(bushes, random).and_then(JsonValue::as_object) else {
                    return Ok(None);
                };
                let name = settings
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .context("biome bush name is required")?;
                let config = self
                    .bushes
                    .get(&name.to_ascii_lowercase())
                    .with_context(|| format!("unknown bush '{name}'"))?;
                let mods = string_array(config.settings.get("mods"), "bush mods")?;
                let mod_name = choose(&mods, random).cloned().unwrap_or_default();
                let base_hue = random.f32_range(-1.0, 1.0)
                    * json_f32(settings.get("baseHueShiftMax"), 0.0, "bush.baseHueShiftMax")?;
                let mod_hue = random.f32_range(-1.0, 1.0)
                    * json_f32(settings.get("modHueShiftMax"), 0.0, "bush.modHueShiftMax")?;
                Ok(Some(BiomePlantItem::Bush(
                    self.build_bush(assets, name, base_hue, &mod_name, mod_hue)?,
                )))
            }
            "tree" => {
                let stems = string_array(config.get("treeStemList"), "treeStemList")?;
                let foliages = string_array(config.get("treeFoliageList"), "treeFoliageList")?;
                let mut pairs = Vec::new();
                for stem in &stems {
                    for foliage in &foliages {
                        if foliage.is_empty() || self.tree_shape(&self.stems, stem)? == self.tree_shape(&self.foliages, foliage)? {
                            pairs.push((stem.clone(), foliage.clone()));
                        }
                    }
                }
                let (stem, foliage) = choose(&pairs, random)
                    .cloned()
                    .unwrap_or_else(|| (String::new(), String::new()));
                // Vanilla consumes all three hue samples even when no matching
                // stem/foliage pair exists. Preserve that RandomSource order so
                // later variants in this distribution remain deterministic.
                let stem_hue = random.f32_range(-1.0, 1.0)
                    * json_f32(config.get("treeStemHueShiftMax"), 0.0, "treeStemHueShiftMax")?;
                let foliage_hue = random.f32_range(-1.0, 1.0)
                    * json_f32(config.get("treeFoliageHueShiftMax"), 0.0, "treeFoliageHueShiftMax")?;
                let alternate_hue = random.f32_range(-1.0, 1.0)
                    * json_f32(config.get("treeFoliageHueShiftMax"), 0.0, "treeFoliageHueShiftMax")?;
                if stem.is_empty() {
                    tracing::debug!(stems = ?stems, foliages = ?foliages, "tree placement skipped because no compatible stem/foliage pair exists");
                    return Ok(None);
                }
                let primary = self.build_tree(assets, &stem, stem_hue, &foliage, foliage_hue)?;
                let alternate = self.build_tree(assets, &stem, stem_hue, &foliage, alternate_hue)?;
                Ok(Some(BiomePlantItem::TreePair { primary, alternate }))
            }
            // Objects, treasure boxes, and microdungeons are real biome items,
            // but they belong to their own entity/dungeon families. They are
            // deliberately retained for those family implementations instead
            // of being misrepresented as Plants.
            "object" | "treasurebox" | "microdungeon" => Ok(None),
            other => bail!("unknown biome item type '{other}'"),
        }
    }

    fn build_grass(&self, assets: &AssetDatabase, name: &str, hue_shift: f32) -> Result<GrassVariant> {
        let config = self
            .grasses
            .get(&name.to_ascii_lowercase())
            .with_context(|| format!("unknown grass '{name}'"))?;
        let settings = config.settings.as_object().context("grass definition must be an object")?;
        Ok(GrassVariant {
            directory: config.path.clone(),
            images: string_array(settings.get("images"), "grass images")?.into(),
            hue_shift,
            descriptions: Arc::new(descriptions(settings, name)),
            ceiling: settings.get("ceiling").and_then(JsonValue::as_bool).unwrap_or(false),
            ephemeral: settings.get("ephemeral").and_then(JsonValue::as_bool).unwrap_or(true),
            damage: TileDamageParametersWire::compile(
                assets,
                settings.get("damageTable"),
                "/plants/grassDamage.config",
                json_f32(settings.get("health"), 1.0, "grass.health")?,
            )?,
        })
    }

    fn build_bush(
        &self,
        assets: &AssetDatabase,
        name: &str,
        base_hue_shift: f32,
        mod_name: &str,
        mod_hue_shift: f32,
    ) -> Result<BushVariant> {
        let config = self
            .bushes
            .get(&name.to_ascii_lowercase())
            .with_context(|| format!("unknown bush '{name}'"))?;
        let settings = config.settings.as_object().context("bush definition must be an object")?;
        let mut shapes = Vec::new();
        for (index, value) in settings
            .get("shapes")
            .and_then(JsonValue::as_array)
            .context("bush shapes must be an array")?
            .iter()
            .enumerate()
        {
            let shape = value
                .as_object()
                .with_context(|| format!("bush shape {index} must be an object"))?;
            let image = shape
                .get("base")
                .and_then(JsonValue::as_str)
                .with_context(|| format!("bush shape {index}.base is required"))?
                .to_owned();
            let mods = if mod_name.is_empty() {
                Vec::new()
            } else {
                shape
                    .get("mods")
                    .and_then(JsonValue::as_object)
                    .and_then(|mods| mods.get(mod_name))
                    .map(|value| string_array(Some(value), "bush shape mods"))
                    .transpose()?
                    .unwrap_or_default()
            };
            shapes.push(BushShape { image, mods: mods.into() });
        }
        Ok(BushVariant {
            directory: config.path.clone(),
            shapes: shapes.into(),
            base_hue_shift,
            mod_hue_shift,
            descriptions: Arc::new(descriptions(settings, &format!("{name} with {mod_name}"))),
            ceiling: settings.get("ceiling").and_then(JsonValue::as_bool).unwrap_or(false),
            ephemeral: settings.get("ephemeral").and_then(JsonValue::as_bool).unwrap_or(true),
            damage: TileDamageParametersWire::compile(
                assets,
                settings.get("damageTable"),
                "/plants/bushDamage.config",
                json_f32(settings.get("health"), 1.0, "bush.health")?,
            )?,
        })
    }

    fn build_tree(
        &self,
        assets: &AssetDatabase,
        stem_name: &str,
        stem_hue_shift: f32,
        foliage_name: &str,
        foliage_hue_shift: f32,
    ) -> Result<TreeVariant> {
        let stem = self
            .stems
            .get(&stem_name.to_ascii_lowercase())
            .with_context(|| format!("unknown modular stem '{stem_name}'"))?;
        let stem_settings = stem.settings.as_object().context("modular stem must be an object")?;
        let foliage = if foliage_name.is_empty() {
            None
        } else {
            Some(
                self.foliages
                    .get(&foliage_name.to_ascii_lowercase())
                    .with_context(|| format!("unknown modular foliage '{foliage_name}'"))?,
            )
        };
        let foliage_settings = foliage
            .map(|value| value.settings.clone())
            .unwrap_or_else(|| Arc::new(json!({})));
        let default_description = if foliage_name.is_empty() {
            stem_name.to_owned()
        } else {
            format!("{stem_name} with {foliage_name}")
        };
        let descriptions = descriptions(stem_settings, &default_description);
        Ok(TreeVariant {
            stem_name: Arc::from(stem_name),
            foliage_name: Arc::from(foliage_name),
            stem_directory: stem.path.clone(),
            stem_settings: stem.settings.clone(),
            stem_hue_shift,
            foliage_directory: foliage.map(|value| value.path.clone()).unwrap_or_else(|| Arc::from("/")),
            foliage_settings,
            foliage_hue_shift,
            descriptions: Arc::new(descriptions),
            ceiling: stem_settings.get("ceiling").and_then(JsonValue::as_bool).unwrap_or(false),
            ephemeral: if foliage_name.is_empty() {
                stem_settings
                    .get("ephemeral")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false)
            } else {
                stem_settings
                    .get("allowsBlockPlacement")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false)
            },
            stem_drop_config: Arc::new(stem_settings.get("dropConfig").cloned().unwrap_or_else(|| json!({}))),
            foliage_drop_config: Arc::new(
                foliage
                    .and_then(|value| value.settings.get("dropConfig"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ),
            damage: TileDamageParametersWire::compile(
                assets,
                stem_settings.get("damageTable"),
                "/plants/treeDamage.config",
                json_f32(stem_settings.get("health"), 1.0, "tree.health")?,
            )?,
        })
    }

    fn tree_shape(&self, family: &BTreeMap<String, PlantConfig>, name: &str) -> Result<String> {
        if name.is_empty() {
            return Ok(String::new());
        }
        family
            .get(&name.to_ascii_lowercase())
            .and_then(|config| config.settings.get("shape"))
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .with_context(|| format!("plant component '{name}' has no shape"))
    }
}

impl BiomePlantDistribution {
    /// `BiomePlaceables::firstTreeType`: first TreePair in distribution order,
    /// always selecting the pair's primary variant.
    pub fn first_tree_primary(&self) -> Option<BiomePlantItem> {
        match &self.kind {
            DistributionKind::Random { items, .. } => items.iter().find_map(primary_tree_item),
            DistributionKind::Periodic { items, .. } => items.iter().find_map(|(item, _)| primary_tree_item(item)),
        }
    }

    pub fn item_to_place(&self, x: i32, y: i32) -> Option<PlantPlacement> {
        let item = match &self.kind {
            DistributionKind::Random { block_probability, block_seed, items } => {
                if !(random::static_f32(&[
                    StaticPart::I32(x),
                    StaticPart::I32(y),
                    StaticPart::U64(*block_seed),
                ]) <= *block_probability)
                {
                    return None;
                }
                let index = random::static_i32_range(
                    0,
                    items.len().saturating_sub(1) as i32,
                    &[
                        StaticPart::I32(x),
                        StaticPart::I32(y),
                        StaticPart::U64(*block_seed),
                    ],
                ) as usize;
                items.get(index)?.clone()
            }
            DistributionKind::Periodic {
                density,
                modulus_distortion,
                modulus,
                modulus_offset,
                items,
            } => {
                if density.get2(x as f32, y as f32) <= 0.0 {
                    return None;
                }
                let distorted = (x as f32
                    + *modulus_offset as f32
                    + modulus_distortion.get2(x as f32, y as f32)) as i32;
                if distorted % *modulus != 0 {
                    return None;
                }
                let mut selected = None;
                let mut maximum_weight = f32::NEG_INFINITY;
                for (candidate, weight) in items.iter() {
                    let weight = weight.get2(x as f32, y as f32);
                    // Vanilla keeps the first candidate when weights tie.
                    if weight > maximum_weight {
                        maximum_weight = weight;
                        selected = Some(candidate.clone());
                    }
                }
                selected?
            }
        };
        Some(PlantPlacement {
            item,
            position: TilePos::new(x, y),
            priority: self.priority,
        })
    }
}

pub fn build_plant_wire_entity(
    assets: &AssetDatabase,
    item: &BiomePlantItem,
    seed: u64,
    tile_position: TilePos,
    entity_id: EntityId,
) -> Result<PlantWireEntity> {
    let selected = PlantStore::from_item(assets, item, seed, tile_position)?;
    let store_data = selected.net_store()?;
    let first_net_state = selected.first_net_state()?;
    let authority = selected.authority(assets, seed)?;
    Ok(PlantWireEntity {
        create: EntityCreate {
            entity_type: EntityType::Plant,
            store_data,
            first_net_state,
            entity_id: entity_id.0,
        },
        position: Vec2::new(tile_position.x as f32, tile_position.y as f32),
        authority,
    })
}

/// The Plant of a Vanilla `Plant::diskStore`, piece by piece.
pub fn build_stored_plant_wire_entity(assets: &AssetDatabase, store: &JsonValue, entity_id: EntityId) -> Result<PlantWireEntity> {
    let plant = PlantStore::from_disk_store(assets, store)?;
    Ok(PlantWireEntity {
        create: EntityCreate {
            entity_type: EntityType::Plant,
            store_data: plant.net_store()?,
            first_net_state: plant.first_net_state()?,
            entity_id: entity_id.0,
        },
        position: Vec2::new(plant.tile_position.x as f32, plant.tile_position.y as f32),
        // Drops of a stored Plant are rolled like those of any other.
        authority: plant.authority(assets, 0)?,
    })
}

/// Only the footprint and drops of `build_plant_wire_entity`, for testing
/// whether a plant fits before anyone sees it.
pub fn build_plant_authority(assets: &AssetDatabase, item: &BiomePlantItem, seed: u64, tile_position: TilePos) -> Result<PlantAuthority> {
    PlantStore::from_item(assets, item, seed, tile_position)?.authority(assets, seed)
}

impl PlantStore {
    /// `Plant::Plant(Json const& diskStore)`.
    fn from_disk_store(assets: &AssetDatabase, store: &JsonValue) -> Result<Self> {
        let pair = |value: Option<&JsonValue>, what: &str| -> Result<[f64; 2]> {
            let list = value.and_then(JsonValue::as_array).filter(|list| list.len() == 2).with_context(|| format!("Plant {what}"))?;
            Ok([list[0].as_f64().context("Plant coordinate")?, list[1].as_f64().context("Plant coordinate")?])
        };
        let flag = |value: &JsonValue, key: &str| value.get(key).and_then(JsonValue::as_bool).unwrap_or(false);
        let config = |key: &str| store.get(key).cloned().unwrap_or(JsonValue::Null);
        let pieces = store.get("pieces").and_then(JsonValue::as_array).context("Plant pieces")?.iter().map(|piece| {
            let [x, y] = pair(piece.get("offset"), "piece offset")?;
            Ok(PlantPiece {
                image: piece.get("image").and_then(JsonValue::as_str).context("Plant piece image")?.to_owned(),
                offset: Vec2::new(x as f32, y as f32),
                segment_index: piece.get("segmentIdx").and_then(JsonValue::as_i64).unwrap_or(0) as i32,
                structural: flag(piece, "structuralSegment"),
                kind: match piece.get("kind").and_then(JsonValue::as_i64) {
                    Some(1) => PlantPieceKind::Stem,
                    Some(2) => PlantPieceKind::Foliage,
                    _ => PlantPieceKind::None,
                },
                rotation_type: match piece.get("rotationType").and_then(JsonValue::as_str).unwrap_or("dontRotate") {
                    "dontRotate" => RotationType::DontRotate,
                    "rotateBranch" => RotationType::RotateBranch,
                    "rotateLeaves" => RotationType::RotateLeaves,
                    "rotateCrownBranch" => RotationType::RotateCrownBranch,
                    "rotateCrownLeaves" => RotationType::RotateCrownLeaves,
                    other => bail!("unknown Plant rotationType '{other}'"),
                },
                rotation_offset: json_f32(piece.get("rotationOffset"), 0.0, "rotationOffset")?,
                flip: flag(piece, "flip"),
                z_level: 0.0,
                spaces: Vec::new(),
            })
        }).collect::<Result<Vec<_>>>()?;
        let damage = store.get("tileDamageParameters").context("Plant tileDamageParameters")?;
        let [x, y] = pair(store.get("tilePosition"), "tilePosition")?;
        Ok(Self {
            tile_position: TilePos::new(x as i32, y as i32),
            ceiling: flag(store, "ceiling"),
            stem_drop_config: config("stemDropConfig"),
            foliage_drop_config: config("foliageDropConfig"),
            sapling_drop_config: config("saplingDropConfig"),
            descriptions: config("descriptions"),
            ephemeral: flag(store, "ephemeral"),
            damage: TileDamageParametersWire::compile(assets, Some(damage), "", json_f32(damage.get("totalHealth"), 1.0, "totalHealth")?)?,
            falls_when_dead: flag(store, "fallsWhenDead"),
            pieces,
        })
    }

    fn from_item(assets: &AssetDatabase, item: &BiomePlantItem, seed: u64, tile_position: TilePos) -> Result<Self> {
        match item {
            BiomePlantItem::Grass(variant) => Self::grass(assets, variant, seed, tile_position),
            BiomePlantItem::Bush(variant) => Self::bush(assets, variant, seed, tile_position),
            BiomePlantItem::TreePair { primary, alternate } => {
                let use_alternate = seed % 2 != 0;
                Self::tree(assets, if use_alternate { alternate } else { primary }, seed, tile_position)
            }
        }
    }

    fn grass(assets: &AssetDatabase, variant: &GrassVariant, seed: u64, tile_position: TilePos) -> Result<Self> {
        let mut random = RandomSource::new(seed);
        let image_name = choose(variant.images.as_ref(), &mut random)
            .context("grass variant contains no images")?;
        let base_image = AssetReference::relative_to(variant.directory.as_ref(), image_name)?.join();
        let offset = if variant.ceiling {
            let height = crate::assets::image_metadata::image_size(assets, &base_image)?[1] as f32;
            Vec2::new(0.0, 1.0 - height / TILE_PIXELS)
        } else {
            Vec2::new(0.0, 0.0)
        };
        let image = relative_image(variant.directory.as_ref(), image_name, variant.hue_shift)?;
        Ok(Self {
            tile_position,
            ceiling: variant.ceiling,
            stem_drop_config: JsonValue::Null,
            foliage_drop_config: JsonValue::Null,
            sapling_drop_config: JsonValue::Null,
            descriptions: variant.descriptions.as_ref().clone(),
            ephemeral: variant.ephemeral,
            damage: variant.damage.clone(),
            falls_when_dead: false,
            pieces: vec![PlantPiece {
                image,
                offset,
                segment_index: 0,
                structural: true,
                kind: PlantPieceKind::None,
                rotation_type: RotationType::DontRotate,
                rotation_offset: 0.0,
                flip: false,
                z_level: 0.0,
                spaces: Vec::new(),
            }],
        })
    }

    fn bush(assets: &AssetDatabase, variant: &BushVariant, seed: u64, tile_position: TilePos) -> Result<Self> {
        let mut random = RandomSource::new(seed);
        let shape = choose(variant.shapes.as_ref(), &mut random)
            .context("bush variant contains no shapes")?;
        let shape_image = AssetReference::relative_to(variant.directory.as_ref(), &shape.image)?.join();
        let offset = if variant.ceiling {
            let height = crate::assets::image_metadata::image_size(assets, &shape_image)?[1] as f32;
            Vec2::new(0.0, 1.0 - height / TILE_PIXELS)
        } else {
            Vec2::new(0.0, 0.0)
        };
        let mut pieces = vec![PlantPiece {
            image: relative_image(variant.directory.as_ref(), &shape.image, variant.base_hue_shift)?,
            offset,
            segment_index: 0,
            structural: true,
            kind: PlantPieceKind::None,
            rotation_type: RotationType::DontRotate,
            rotation_offset: 0.0,
            flip: false,
            z_level: 0.0,
            spaces: Vec::new(),
        }];
        if let Some(image) = choose(shape.mods.as_ref(), &mut random).filter(|image| !image.is_empty()) {
            pieces.push(PlantPiece {
                image: relative_image(variant.directory.as_ref(), image, variant.mod_hue_shift)?,
                offset,
                segment_index: 0,
                structural: false,
                kind: PlantPieceKind::None,
                rotation_type: RotationType::DontRotate,
                rotation_offset: 0.0,
                flip: false,
                z_level: 1.0,
                spaces: Vec::new(),
            });
        }
        Ok(Self {
            tile_position,
            ceiling: variant.ceiling,
            stem_drop_config: JsonValue::Null,
            foliage_drop_config: JsonValue::Null,
            sapling_drop_config: JsonValue::Null,
            descriptions: variant.descriptions.as_ref().clone(),
            ephemeral: variant.ephemeral,
            damage: variant.damage.clone(),
            falls_when_dead: false,
            pieces,
        })
    }

    fn tree(assets: &AssetDatabase, variant: &TreeVariant, seed: u64, tile_position: TilePos) -> Result<Self> {
        let pieces = build_tree_pieces(assets, variant, seed)?;
        let mut stem_drop = variant.stem_drop_config.as_ref().clone();
        ensure_object(&mut stem_drop).insert("hueshift".to_owned(), json!(variant.stem_hue_shift));
        let mut foliage_drop = variant.foliage_drop_config.as_ref().clone();
        ensure_object(&mut foliage_drop)
            .insert("hueshift".to_owned(), json!(variant.foliage_hue_shift));
        let mut sapling = JsonMap::new();
        sapling.insert("stemName".to_owned(), json!(variant.stem_name));
        sapling.insert("stemHueShift".to_owned(), json!(variant.stem_hue_shift));
        sapling.insert("foliageName".to_owned(), json!(variant.foliage_name));
        sapling.insert("foliageHueShift".to_owned(), json!(variant.foliage_hue_shift));
        Ok(Self {
            tile_position,
            ceiling: variant.ceiling,
            stem_drop_config: stem_drop,
            foliage_drop_config: foliage_drop,
            sapling_drop_config: JsonValue::Object(sapling),
            descriptions: variant.descriptions.as_ref().clone(),
            ephemeral: variant.ephemeral,
            damage: variant.damage.clone(),
            falls_when_dead: true,
            pieces,
        })
    }

    fn authority(&self, assets: &AssetDatabase, _seed: u64) -> Result<PlantAuthority> {
        let pieces = self.scanned_pieces(assets)?;
        let (spaces, roots) = pieces_spaces_and_roots(&pieces, self.ceiling);
        let destructible = self.stem_drop_config.as_object()
            .and_then(|value| value.get("destructable"))
            .and_then(JsonValue::as_bool)
            .unwrap_or(true);
        Ok(PlantAuthority {
            ceiling: self.ceiling,
            spaces: spaces.into(),
            roots: roots.into(),
            pieces: pieces.into(),
            drop_configs: Arc::new([self.stem_drop_config.clone(), self.foliage_drop_config.clone(), self.sapling_drop_config.clone()]),
            description: Arc::from(self.descriptions.get("description").and_then(JsonValue::as_str).unwrap_or("")),
            falls_when_dead: self.falls_when_dead,
            ephemeral: self.ephemeral,
            destructible,
            damage_factors: Arc::new(self.damage.factors.clone()),
            damage_recovery_per_second: self.damage.recovery_per_second,
            damage_required_harvest_level: self.damage.required_harvest_level,
            damage_maximum_effect_time: self.damage.maximum_effect_time,
            damage_total_health: self.damage.total_health,
        })
    }

    /// `Plant::scanSpacesAndRoots`: every piece with its scanned spaces.
    fn scanned_pieces(&self, assets: &AssetDatabase) -> Result<Vec<PlantPiece>> {
        self.pieces.iter().map(|piece| {
            let mut piece = piece.clone();
            piece.spaces = image_spaces(
                assets,
                &piece.image,
                Vec2::new(piece.offset.x * TILE_PIXELS, piece.offset.y * TILE_PIXELS),
                PLANT_SCAN_THRESHOLD,
                piece.flip,
            ).with_context(|| format!("scan Plant piece image '{}'", piece.image))?;
            Ok(piece)
        }).collect()
    }

    fn net_store(&self) -> Result<Vec<u8>> {
        let pieces = encode_pieces(&self.pieces);
        let mut writer = DataWriter::new();
        writer.write_vlq_i64(i64::from(self.tile_position.x));
        writer.write_vlq_i64(i64::from(self.tile_position.y));
        writer.write_bool(self.ceiling);
        writer.write_json(&self.stem_drop_config)?;
        writer.write_json(&self.foliage_drop_config)?;
        writer.write_json(&self.sapling_drop_config)?;
        writer.write_json(&self.descriptions)?;
        writer.write_bool(self.ephemeral);
        self.damage.encode(&mut writer);
        writer.write_bool(self.falls_when_dead);
        // EntityTileDamageStatus::netStore default state.
        writer.write_vlq_i64(0);
        writer.write_vlq_i64(0);
        writer.write_bool(false);
        writer.write_u8(0); // TileDamageType::Protected.
        writer.write_bytes(&pieces);
        Ok(writer.into_inner())
    }

    fn first_net_state(&self) -> Result<Vec<u8>> {
        Ok(plant_full_state(&PlantDamageWire::default(), &self.pieces))
    }
}

impl TreeVariant {
    /// The image folders and hue shifts of a tree's background layers;
    /// none for the foliage when it has no such images.
    pub fn parallax_foliage(&self) -> Option<(String, f32)> {
        self.foliage_settings.get("parallaxFoliage").and_then(JsonValue::as_bool).unwrap_or(false)
            .then(|| (asset_directory(&self.foliage_directory), self.foliage_hue_shift))
    }
    pub fn parallax_stem(&self) -> (String, f32) {
        (asset_directory(&self.stem_directory), self.stem_hue_shift)
    }

    /// `TreeVariant::toJson`.
    pub fn to_json(&self) -> JsonValue {
        json!({
            "stemName": self.stem_name,
            "foliageName": self.foliage_name,
            "stemDirectory": asset_directory(&self.stem_directory),
            "stemSettings": self.stem_settings,
            "stemHueShift": self.stem_hue_shift,
            "foliageDirectory": asset_directory(&self.foliage_directory),
            "foliageSettings": self.foliage_settings,
            "foliageHueShift": self.foliage_hue_shift,
            "descriptions": self.descriptions,
            "ceiling": self.ceiling,
            "ephemeral": self.ephemeral,
            "stemDropConfig": self.stem_drop_config,
            "foliageDropConfig": self.foliage_drop_config,
            "tileDamageParameters": self.damage.to_json(),
        })
    }
}

impl TileDamageParametersWire {
    /// `TileDamageParameters::toJson`.
    fn to_json(&self) -> JsonValue {
        let factors = self.factors.iter()
            .map(|(kind, factor)| (TILE_DAMAGE_TYPES[*kind as usize].to_owned(), json!(factor)))
            .collect::<serde_json::Map<_, _>>();
        json!({
            "damageFactors": factors,
            "damageRecovery": self.recovery_per_second,
            "requiredHarvestLevel": self.required_harvest_level,
            "maximumEffectTime": self.maximum_effect_time,
            "totalHealth": self.total_health,
        })
    }

    fn compile(
        assets: &AssetDatabase,
        value: Option<&JsonValue>,
        default_path: &str,
        health_override: f32,
    ) -> Result<Self> {
        let mut config = value.cloned().unwrap_or_else(|| JsonValue::String(default_path.to_owned()));
        if let Some(path) = config.as_str() {
            config = assets
                .read_json(path)
                .with_context(|| format!("read plant damage table '{path}'"))?
                .as_ref()
                .clone();
        }
        let object = config
            .as_object()
            .context("plant damage table must be an object or asset path")?;
        let mut factors = BTreeMap::new();
        for (name, value) in object
            .get("damageFactors")
            .and_then(JsonValue::as_object)
            .into_iter()
            .flatten()
        {
            factors.insert(tile_damage_type(name)?, value.star_f32()?);
        }
        let recovery_per_second = json_f32(object.get("damageRecovery"), 0.0, "damageRecovery")?;
        let required_harvest_level = object
            .get("harvestLevel")
            .or_else(|| object.get("requiredHarvestLevel"))
            .map(JsonValue::star_u32)
            .transpose()?
            .unwrap_or(1);
        let maximum_effect_time = json_f32(object.get("maximumEffectTime"), 1.5, "maximumEffectTime")?;
        if !health_override.is_finite() || health_override <= 0.0 {
            bail!("plant health override must be finite and positive");
        }
        Ok(Self {
            factors,
            recovery_per_second,
            required_harvest_level,
            maximum_effect_time,
            total_health: health_override,
        })
    }

    fn encode(&self, writer: &mut DataWriter) {
        writer.write_vlq_u64(self.factors.len() as u64);
        for (kind, factor) in &self.factors {
            writer.write_u8(*kind);
            writer.write_f32(*factor);
        }
        writer.write_f32(self.recovery_per_second);
        writer.write_u32(self.required_harvest_level);
        writer.write_f32(self.maximum_effect_time);
        writer.write_f32(self.total_health);
    }
}

fn build_tree_pieces(assets: &AssetDatabase, variant: &TreeVariant, seed: u64) -> Result<Vec<PlantPiece>> {
    let stem = variant
        .stem_settings
        .as_object()
        .context("tree stem settings must be an object")?;
    let foliage = variant
        .foliage_settings
        .as_object()
        .context("tree foliage settings must be an object")?;
    let mut random = RandomSource::new(seed);
    // Vanilla uses the process-global visual RNG only for rotation phases. A
    // separately derived deterministic source preserves all structural
    // RandomSource consumption while keeping persistent Rust Worlds stable.
    let mut rotation_random = RandomSource::new(random::static_u64(&[
        StaticPart::U64(seed),
        StaticPart::Str("PlantRotation"),
    ]));
    let rotation_base = rotation_random.f32() * 0.5;
    let mut pieces = Vec::new();
    let mut x_offset = 0.0f32;
    let mut y_offset = 0.0f32;
    let mut segment = 0i32;
    let plant_rotation = |normal: RotationType| {
        if variant.ceiling { RotationType::DontRotate } else { normal }
    };

    let bases = required_object(stem.get("base"), "tree stem base")?;
    let (base_key, base) = choose_object_entry(bases, &mut random)?;
    let attachment = required_object(base.get("attachment"), "tree base attachment")?;
    x_offset += attachment_number(attachment, "bx")? / TILE_PIXELS;
    y_offset += attachment_number(attachment, "by")? / TILE_PIXELS;
    let base_image_name = required_string(base, "image", "tree base")?;
    let base_image_path = AssetReference::relative_to(variant.stem_directory.as_ref(), base_image_name)?.join();
    if variant.ceiling {
        let base_height = crate::assets::image_metadata::image_size(assets, &base_image_path)?[1] as f32;
        y_offset = 1.0 - base_height / TILE_PIXELS;
    }
    push_piece(
        &mut pieces,
        relative_image(
            variant.stem_directory.as_ref(),
            base_image_name,
            variant.stem_hue_shift,
        )?,
        Vec2::new(x_offset, y_offset),
        segment,
        true,
        PlantPieceKind::Stem,
        RotationType::DontRotate,
        rotation_random.f32() + rotation_base,
        0.0,
    );
    append_foliage_pair(
        &mut pieces,
        foliage.get("baseLeaves"),
        base_key,
        variant,
        Vec2::new(x_offset, y_offset),
        segment,
        plant_rotation(RotationType::RotateLeaves),
        rotation_random.f32() + rotation_base,
    )?;
    x_offset += attachment_number(attachment, "x")? / TILE_PIXELS;
    y_offset += attachment_number(attachment, "y")? / TILE_PIXELS;
    segment += 1;

    let mut branch_y_offset = y_offset;
    let middles = required_object(stem.get("middle"), "tree stem middle")?;
    let middle_min = stem.get("middleMinSize").map(JsonValue::star_i32).transpose()?.unwrap_or(1);
    let middle_max = stem.get("middleMaxSize").map(JsonValue::star_i32).transpose()?.unwrap_or(6);
    let middle_height = middle_min
        + random.i64_range(0, i64::from((middle_max - middle_min).max(0))) as i32;
    let branches = stem.get("branch").and_then(JsonValue::as_object);
    let has_branches = branches.map(|branches| !branches.is_empty()).unwrap_or(false);
    for index in 0..middle_height {
        let (middle_key, middle) = choose_object_entry(middles, &mut random)?;
        let attachment = required_object(middle.get("attachment"), "tree middle attachment")?;
        x_offset += attachment_number(attachment, "bx")? / TILE_PIXELS;
        y_offset += attachment_number(attachment, "by")? / TILE_PIXELS;
        push_piece(
            &mut pieces,
            relative_image(
                variant.stem_directory.as_ref(),
                required_string(middle, "image", "tree middle")?,
                variant.stem_hue_shift,
            )?,
            Vec2::new(x_offset, y_offset),
            segment,
            true,
            PlantPieceKind::Stem,
            RotationType::DontRotate,
            rotation_random.f32() + rotation_base,
            1.0,
        );
        append_foliage_pair(
            &mut pieces,
            foliage.get("trunkLeaves"),
            middle_key,
            variant,
            Vec2::new(x_offset, y_offset),
            segment,
            plant_rotation(RotationType::RotateLeaves),
            rotation_random.f32() + rotation_base,
        )?;
        x_offset += attachment_number(attachment, "x")? / TILE_PIXELS;
        y_offset += attachment_number(attachment, "y")? / TILE_PIXELS;

        while has_branches && y_offset >= branch_y_offset && (middle_height - index) > 0 {
            let branches = branches.expect("checked nonempty branch object");
            let (branch_key, branch) = choose_object_entry(branches, &mut random)?;
            let branch_attachment = required_object(branch.get("attachment"), "tree branch attachment")?;
            let height = attachment_number(branch_attachment, "h")? / TILE_PIXELS;
            if y_offset < branch_y_offset + height / 2.0 {
                break;
            }
            let position = Vec2::new(
                x_offset + attachment_number(branch_attachment, "bx")? / TILE_PIXELS,
                branch_y_offset + attachment_number(branch_attachment, "by")? / TILE_PIXELS,
            );
            let always_branch = stem.get("alwaysBranch").and_then(JsonValue::as_bool).unwrap_or(false);
            if always_branch || random.i64_range(0, i64::from(2 + index)) != 0 {
                let rotation = rotation_random.f32() + rotation_base;
                push_piece(
                    &mut pieces,
                    relative_image(
                        variant.stem_directory.as_ref(),
                        required_string(branch, "image", "tree branch")?,
                        variant.stem_hue_shift,
                    )?,
                    position,
                    segment,
                    false,
                    PlantPieceKind::Stem,
                    plant_rotation(RotationType::RotateBranch),
                    rotation,
                    0.0,
                );
                branch_y_offset += height;
                append_foliage_pair(
                    &mut pieces,
                    foliage.get("branchLeaves"),
                    branch_key,
                    variant,
                    position,
                    segment,
                    plant_rotation(RotationType::RotateLeaves),
                    rotation,
                )?;
            } else {
                branch_y_offset += height / (1 + random.i64_range(0, 4) as i32) as f32;
            }
        }
        segment += 1;
    }

    if let Some(crowns) = stem.get("crown").and_then(JsonValue::as_object).filter(|value| !value.is_empty()) {
        let (crown_key, crown) = choose_object_entry(crowns, &mut random)?;
        let attachment = required_object(crown.get("attachment"), "tree crown attachment")?;
        x_offset += attachment_number(attachment, "bx")? / TILE_PIXELS;
        y_offset += attachment_number(attachment, "by")? / TILE_PIXELS;
        let rotation = rotation_random.f32() + rotation_base;
        let position = Vec2::new(x_offset, y_offset);
        push_piece(
            &mut pieces,
            relative_image(
                variant.stem_directory.as_ref(),
                required_string(crown, "image", "tree crown")?,
                variant.stem_hue_shift,
            )?,
            position,
            segment,
            false,
            PlantPieceKind::Stem,
            plant_rotation(RotationType::RotateCrownBranch),
            rotation,
            0.0,
        );
        append_foliage_pair(
            &mut pieces,
            foliage.get("crownLeaves"),
            crown_key,
            variant,
            position,
            segment,
            plant_rotation(RotationType::RotateCrownLeaves),
            rotation,
        )?;
    }
    pieces.sort_by(|left, right| left.z_level.total_cmp(&right.z_level));
    if pieces.is_empty() {
        bail!("tree constructor produced no pieces");
    }
    Ok(pieces)
}

#[allow(clippy::too_many_arguments)]
fn append_foliage_pair(
    pieces: &mut Vec<PlantPiece>,
    group: Option<&JsonValue>,
    key: &str,
    variant: &TreeVariant,
    base_position: Vec2<f32>,
    segment: i32,
    rotation_type: RotationType,
    rotation: f32,
) -> Result<()> {
    let Some(settings) = group
        .and_then(JsonValue::as_object)
        .and_then(|group| group.get(key))
        .and_then(JsonValue::as_object)
    else {
        return Ok(());
    };
    let attachment = required_object(settings.get("attachment"), "tree foliage attachment")?;
    let position = Vec2::new(
        base_position.x + attachment_number(attachment, "bx")? / TILE_PIXELS,
        base_position.y + attachment_number(attachment, "by")? / TILE_PIXELS,
    );
    if let Some(image) = settings.get("image").and_then(JsonValue::as_str).filter(|value| !value.is_empty()) {
        push_piece(
            pieces,
            relative_image(variant.foliage_directory.as_ref(), image, variant.foliage_hue_shift)?,
            position,
            segment,
            false,
            PlantPieceKind::Foliage,
            rotation_type,
            rotation,
            3.0,
        );
    }
    if let Some(image) = settings.get("backimage").and_then(JsonValue::as_str).filter(|value| !value.is_empty()) {
        push_piece(
            pieces,
            relative_image(variant.foliage_directory.as_ref(), image, variant.foliage_hue_shift)?,
            position,
            segment,
            false,
            PlantPieceKind::Foliage,
            rotation_type,
            rotation,
            -1.0,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_piece(
    pieces: &mut Vec<PlantPiece>,
    image: String,
    offset: Vec2<f32>,
    segment_index: i32,
    structural: bool,
    kind: PlantPieceKind,
    rotation_type: RotationType,
    rotation_offset: f32,
    z_level: f32,
) {
    pieces.push(PlantPiece {
        image,
        offset,
        segment_index,
        structural,
        kind,
        rotation_type,
        rotation_offset,
        flip: false,
        z_level,
        spaces: Vec::new(),
    });
}

fn encode_pieces(pieces: &[PlantPiece]) -> Vec<u8> {
    let mut writer = DataWriter::new();
    writer.write_vlq_u64(pieces.len() as u64);
    for piece in pieces {
        writer.write_string(&piece.image);
        writer.write_f32(piece.offset.x);
        writer.write_f32(piece.offset.y);
        // Plant enums are written as int.
        writer.write_i32(piece.rotation_type as i32);
        writer.write_f32(piece.rotation_offset);
        writer.write_bool(piece.structural);
        writer.write_i32(piece.kind as i32);
        writer.write_i32(piece.segment_index);
        writer.write_bool(piece.flip);
    }
    writer.into_inner()
}

fn compile_config_family(
    assets: &AssetDatabase,
    suffix: &str,
    name_key: &str,
    report: &mut PlantDatabaseReport,
) -> Result<BTreeMap<String, PlantConfig>> {
    let mut output: BTreeMap<String, PlantConfig> = BTreeMap::new();
    for path in assets.scan_suffix(suffix) {
        let value = match assets.read_json(&path) {
            Ok(value) => value,
            Err(error) => {
                report.rejected_definitions = report.rejected_definitions.saturating_add(1);
                tracing::warn!(asset = %path, error = %format!("{error:#}"), "plant definition rejected");
                continue;
            }
        };
        let Some(name) = value
            .get(name_key)
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .map(str::to_owned)
        else {
            report.rejected_definitions = report.rejected_definitions.saturating_add(1);
            tracing::warn!(asset = %path, "plant definition rejected because its name is missing");
            continue;
        };
        if name.is_empty() {
            report.rejected_definitions = report.rejected_definitions.saturating_add(1);
            continue;
        }
        let key = name.to_ascii_lowercase();
        // Vanilla PlantDatabase inserts scanned definitions into a Map and
        // intentionally keeps the first value when an internal plant name is
        // repeated.  The stock assets contain legitimate duplicate component
        // names (for example vine2 in ceilingtest and forestceiling), so a
        // duplicate is not a malformed asset and must not abort RustRoot.
        if let Some(previous) = output.get(&key) {
            tracing::trace!(
                plant = %name,
                retained_asset = %previous.path,
                skipped_asset = %path,
                "duplicate Plant component skipped; Vanilla keeps the first scanned definition"
            );
            continue;
        }
        output.insert(
            key,
            PlantConfig {
                path: Arc::from(path.as_str()),
                settings: value,
            },
        );
    }
    Ok(output)
}

fn descriptions(settings: &JsonMap<String, JsonValue>, default: &str) -> JsonValue {
    let mut output = JsonMap::new();
    for (key, value) in settings {
        if key.ends_with("Description") {
            output.insert(key.clone(), value.clone());
        }
    }
    output.insert(
        "description".to_owned(),
        JsonValue::String(
            settings
                .get("description")
                .and_then(JsonValue::as_str)
                .unwrap_or(default)
                .to_owned(),
        ),
    );
    JsonValue::Object(output)
}


fn primary_tree_item(item: &BiomePlantItem) -> Option<BiomePlantItem> {
    match item {
        BiomePlantItem::TreePair { primary, .. } => Some(BiomePlantItem::TreePair {
            primary: primary.clone(),
            alternate: primary.clone(),
        }),
        _ => None,
    }
}

fn parse_mode(value: &str) -> Result<BiomePlacementMode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "floor" => Ok(BiomePlacementMode::Floor),
        "ceiling" => Ok(BiomePlacementMode::Ceiling),
        "background" => Ok(BiomePlacementMode::Background),
        "ocean" => Ok(BiomePlacementMode::Ocean),
        other => bail!("unknown biome placement mode '{other}'"),
    }
}

fn asset_directory(path: &str) -> String {
    match path.rfind('/') {
        Some(index) => path[..=index].to_owned(),
        None => String::new(),
    }
}

fn relative_image(source_path: &str, image: &str, hue_shift: f32) -> Result<String> {
    let mut reference = AssetReference::relative_to(source_path, image)?;
    reference.directives.push(format!("hueshift={hue_shift}"));
    Ok(reference.join())
}

fn ensure_object(value: &mut JsonValue) -> &mut JsonMap<String, JsonValue> {
    if !value.is_object() {
        *value = json!({});
    }
    value.as_object_mut().expect("value replaced with object")
}

fn required_object<'a>(value: Option<&'a JsonValue>, field: &str) -> Result<&'a JsonMap<String, JsonValue>> {
    value
        .and_then(JsonValue::as_object)
        .with_context(|| format!("{field} must be an object"))
}

fn required_string<'a>(object: &'a JsonMap<String, JsonValue>, key: &str, field: &str) -> Result<&'a str> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .with_context(|| format!("{field}.{key} must be a string"))
}

fn attachment_number(object: &JsonMap<String, JsonValue>, key: &str) -> Result<f32> {
    object
        .get(key)
        .map(JsonValue::star_f32)
        .transpose()?
        .with_context(|| format!("plant attachment.{key} is required"))
}

fn choose_object_entry<'a>(
    object: &'a JsonMap<String, JsonValue>,
    random: &mut RandomSource,
) -> Result<(&'a str, &'a JsonMap<String, JsonValue>)> {
    if object.is_empty() {
        bail!("cannot choose from an empty plant component object");
    }
    let index = random.u64_range(0, object.len().saturating_sub(1) as u64) as usize;
    let (key, value) = object.iter().nth(index).context("plant object selection failed")?;
    Ok((
        key.as_str(),
        value
            .as_object()
            .with_context(|| format!("plant component '{key}' must be an object"))?,
    ))
}

fn choose<'a, T>(values: &'a [T], random: &mut RandomSource) -> Option<&'a T> {
    if values.is_empty() {
        None
    } else {
        values.get(random.u64_range(0, values.len().saturating_sub(1) as u64) as usize)
    }
}

fn string_array(value: Option<&JsonValue>, field: &str) -> Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .with_context(|| format!("{field} must be an array"))?
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .as_str()
                .map(str::to_owned)
                .with_context(|| format!("{field}[{index}] must be a string"))
        })
        .collect()
}

fn json_f32(value: Option<&JsonValue>, default: f32, field: &str) -> Result<f32> {
    value
        .map(JsonValue::star_f32)
        .transpose()
        .with_context(|| format!("{field} must be numeric"))
        .map(|value| value.unwrap_or(default))
}

fn json_usize(value: Option<&JsonValue>, default: usize, field: &str) -> Result<usize> {
    let value = value
        .map(JsonValue::star_i32)
        .transpose()
        .with_context(|| format!("{field} must be an integer"))?
        .unwrap_or(default as i32);
    if value < 0 {
        bail!("{field} cannot be negative");
    }
    Ok(value as usize)
}

/// `TileDamageTypeNames`, in the order of `TileDamageType`.
const TILE_DAMAGE_TYPES: [&str; 7] = ["protected", "plantish", "blockish", "beamish", "explosive", "fire", "tilling"];

fn tile_damage_type(value: &str) -> Result<u8> {
    TILE_DAMAGE_TYPES.iter().position(|name| name.eq_ignore_ascii_case(value.trim()))
        .map(|index| index as u8)
        .with_context(|| format!("unknown tile damage type '{value}'"))
}


#[derive(Debug)]
struct PlantDecodedPng {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl PlantDecodedPng {
    fn alpha(&self, x: u32, y: u32) -> u8 {
        // PNG scanlines are stored top-to-bottom, while Vanilla's Image uses
        // (0, 0) as the lower-left pixel.  Mirror Image::readPng's vertical
        // row reversal here so imageSpaces observes the same coordinates.
        let png_row = self.height - 1 - y;
        self.rgba[((png_row as usize) * self.width as usize + x as usize) * 4 + 3]
    }
}

fn image_spaces(
    assets: &AssetDatabase,
    path: &str,
    position_pixels: Vec2<f32>,
    fill_limit: f32,
    flip: bool,
) -> Result<Vec<TilePos>> {
    crate::assets::image_metadata::image_spaces(
        assets,
        path,
        [position_pixels.x, position_pixels.y],
        fill_limit,
        flip,
    )
}

fn decode_plant_png(bytes: &[u8]) -> Result<PlantDecodedPng> {
    let decoded = crate::assets::image_metadata::decode_png(bytes)?;
    Ok(PlantDecodedPng { width: decoded.width, height: decoded.height, rgba: decoded.rgba })
}

fn plant_paeth(left: u8, up: u8, upper_left: u8) -> u8 {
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
    use crate::network::protocol::data_stream::DataReader;

    #[test]
    fn breaking_a_tree_in_the_middle_keeps_the_stump_and_drops_one_plant_drop_per_segment() {
        let piece = |segment: i32, structural: bool, kind, x: i32| PlantPiece { image: "/stem.png".into(),
            offset: Vec2::new(x as f32, segment as f32 * 2.0), segment_index: segment, structural, kind,
            rotation_type: RotationType::DontRotate, rotation_offset: 0.0, flip: false, z_level: 0.0,
            spaces: vec![TilePos::new(x, segment * 2), TilePos::new(x, segment * 2 + 1)] };
        let pieces = vec![
            piece(0, true, PlantPieceKind::Stem, 0),
            piece(1, true, PlantPieceKind::Stem, 0),
            piece(1, false, PlantPieceKind::Foliage, 1),
            piece(2, true, PlantPieceKind::Stem, 0),
        ];
        // Hit the middle segment: the stump stays, segments 2 and 1 fall.
        let broken = break_pieces(&pieces, false, TilePos::new(0, 3)).unwrap();
        assert_eq!(broken.remaining.len(), 1);
        assert_eq!(broken.remaining[0].segment_index, 0);
        assert_eq!(broken.break_point, Vec2::new(0.5, 2.0));
        assert_eq!(broken.segments.len(), 2);
        assert_eq!(broken.segments[0].iter().map(|piece| piece.segment_index).collect::<Vec<_>>(), vec![2]);
        assert_eq!(broken.segments[1].len(), 2);
        // Dropped pieces are re-origined on the break point (round(0.5) = 1).
        assert_eq!(broken.segments[0][0].offset, Vec2::new(-0.5, 2.0));
        assert_eq!(broken.segments[0][0].spaces, vec![TilePos::new(-1, 2), TilePos::new(-1, 3)]);
        let (spaces, roots) = pieces_spaces_and_roots(&broken.remaining, false);
        assert_eq!(spaces, vec![TilePos::new(0, 0), TilePos::new(0, 1)]);
        assert_eq!(roots, vec![TilePos::new(0, -1)]);
        // A miss falls back to the highest structural piece.
        let top = break_pieces(&pieces, false, TilePos::new(9, 9)).unwrap();
        assert_eq!(top.remaining.len(), 3);
        assert_eq!(top.segments.len(), 1);
        let (full, stem) = plant_drop_bounds(&broken.segments[1], Vec2::new(0.0, 0.0));
        assert_eq!(full, [-1.0, 0.0, 1.0, 2.0]);
        assert_eq!(stem, [-1.0, 0.0, 0.0, 2.0]);
    }

    #[test]
    fn decoded_png_coordinates_use_vanilla_lower_left_origin() {
        let image = PlantDecodedPng {
            width: 1,
            height: 2,
            // PNG order: top row first, then bottom row.
            rgba: vec![0, 0, 0, 11, 0, 0, 0, 22],
        };
        assert_eq!(image.alpha(0, 0), 22);
        assert_eq!(image.alpha(0, 1), 11);
    }

    #[test]
    fn plant_piece_container_uses_int_sized_enums() {
        let bytes = encode_pieces(&[PlantPiece {
            image: "/plants/test.png?hueshift=0".to_owned(),
            offset: Vec2::new(1.0, 2.0),
            segment_index: 7,
            structural: true,
            kind: PlantPieceKind::Stem,
            rotation_type: RotationType::RotateBranch,
            rotation_offset: 0.25,
            flip: false,
            z_level: 0.0,
            spaces: Vec::new(),
        }]);
        let mut reader = DataReader::new(&bytes);
        assert_eq!(reader.read_vlq_u64().unwrap(), 1);
        assert_eq!(reader.read_string().unwrap(), "/plants/test.png?hueshift=0");
        assert_eq!(reader.read_f32().unwrap(), 1.0);
        assert_eq!(reader.read_f32().unwrap(), 2.0);
        assert_eq!(reader.read_i32().unwrap(), RotationType::RotateBranch as i32);
        assert_eq!(reader.read_f32().unwrap(), 0.25);
        assert!(reader.read_bool().unwrap());
        assert_eq!(reader.read_i32().unwrap(), PlantPieceKind::Stem as i32);
        assert_eq!(reader.read_i32().unwrap(), 7);
        assert!(!reader.read_bool().unwrap());
        reader.finish().unwrap();
    }
}
