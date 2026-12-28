//! Vanilla world storage format (`WorldStorage`, `BTreeDatabase`).
//!
//! A Vanilla world is a set of chunks: a 5-byte key and a zlib-compressed
//! value. The same chunks are stored in `.world` / `.shipworld` files (a
//! `BTreeDB5` database, content "World4") and sent in `ClientConnect` (the
//! ship a character brings) and `ClientContextUpdate` (ship changes the
//! server sends back). This module reads and writes those chunks; turning
//! them into a Flux World is the caller's job.
//!
//! Key layout (`WorldStorage::*Key`): one `StoreType` byte, then
//! - Metadata: 4 zero bytes;
//! - TileSector / EntitySector / SectorUniques: sector x, y as u16;
//! - UniqueIndex: xxHash32 of the unique id.

use crate::network::protocol::data_stream::{DataReader, DataWriter};
use anyhow::{bail, Context, Result};
use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// `WorldChunks`: key -> compressed value.
pub type WorldChunks = BTreeMap<Vec<u8>, Vec<u8>>;

/// `WorldSectorSize`: tiles per sector side.
pub const SECTOR_SIZE: usize = 32;
/// `ServerTile::CurrentSerializationVersion`.
pub const TILE_SERIALIZATION_VERSION: u64 = 418;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChunkKey {
    Metadata,
    TileSector(u16, u16),
    EntitySector(u16, u16),
    UniqueIndex(u32),
    SectorUniques(u16, u16),
}

impl ChunkKey {
    pub fn parse(key: &[u8]) -> Result<Self> {
        if key.len() != 5 { bail!("world chunk key has {} bytes, expected 5", key.len()); }
        let a = u16::from_be_bytes([key[1], key[2]]);
        let b = u16::from_be_bytes([key[3], key[4]]);
        Ok(match key[0] {
            0 => ChunkKey::Metadata,
            1 => ChunkKey::TileSector(a, b),
            2 => ChunkKey::EntitySector(a, b),
            3 => ChunkKey::UniqueIndex(u32::from_be_bytes([key[1], key[2], key[3], key[4]])),
            4 => ChunkKey::SectorUniques(a, b),
            other => bail!("unknown world chunk store type {other}"),
        })
    }

    pub fn encode(self) -> Vec<u8> {
        let (kind, rest) = match self {
            ChunkKey::Metadata => (0u8, [0u8; 4]),
            ChunkKey::TileSector(x, y) => (1, sector_bytes(x, y)),
            ChunkKey::EntitySector(x, y) => (2, sector_bytes(x, y)),
            ChunkKey::UniqueIndex(hash) => (3, hash.to_be_bytes()),
            ChunkKey::SectorUniques(x, y) => (4, sector_bytes(x, y)),
        };
        let mut key = vec![kind];
        key.extend_from_slice(&rest);
        key
    }
}

fn sector_bytes(x: u16, y: u16) -> [u8; 4] {
    let (x, y) = (x.to_be_bytes(), y.to_be_bytes());
    [x[0], x[1], y[0], y[1]]
}

pub fn uncompress(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 4);
    if data.is_empty() { return Ok(out); }
    ZlibDecoder::new(data).read_to_end(&mut out).context("inflate world chunk")?;
    Ok(out)
}

pub fn compress(data: &[u8]) -> Vec<u8> {
    if data.is_empty() { return Vec::new(); }
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(data.len() / 2), Compression::default());
    encoder.write_all(data).expect("deflate into memory");
    encoder.finish().expect("deflate into memory")
}

/// `VersionedJson`: identifier, optional version, content.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionedJson {
    pub identifier: String,
    pub version: Option<u32>,
    pub content: Value,
}

impl VersionedJson {
    /// `VersionedJson::readFile` (magic "SBVJ01").
    pub fn read_file(path: &std::path::Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let body = bytes.strip_prefix(b"SBVJ01").with_context(|| format!("{} is not a versioned json file", path.display()))?;
        Self::read(&mut DataReader::new(body)).with_context(|| format!("parse {}", path.display()))
    }

    pub fn read(r: &mut DataReader) -> Result<Self> {
        let identifier = r.read_string()?;
        let version = if r.read_bool()? { Some(r.read_u32()?) } else { None };
        Ok(Self { identifier, version, content: r.read_json()? })
    }

    pub fn write(&self, w: &mut DataWriter) -> Result<()> {
        w.write_string(&self.identifier);
        w.write_bool(self.version.is_some());
        if let Some(version) = self.version { w.write_u32(version); }
        w.write_json(&self.content)
    }
}

/// Current record version of `kind` (`/versioning.config`), as
/// `VersioningDatabase::makeCurrentVersionedJson` stamps it. Flux writes only
/// current versions and has no migration scripts: an older record is read
/// as it is.
pub fn current_version(assets: &crate::assets::AssetDatabase, kind: &str) -> Result<u32> {
    let config = assets.read_json("/versioning.config")?;
    config.get(kind).and_then(Value::as_u64).map(|v| v as u32)
        .with_context(|| format!("/versioning.config has no version for {kind}"))
}

impl VersionedJson {
    pub fn current(assets: &crate::assets::AssetDatabase, kind: &str, content: Value) -> Result<Self> {
        Ok(Self { identifier: kind.to_owned(), version: Some(current_version(assets, kind)?), content })
    }

    /// `VersionedJson::toJson` ({"id", "version", "content"}).
    pub fn to_json(&self) -> Value {
        serde_json::json!({"id": self.identifier, "version": self.version, "content": self.content})
    }

    /// `VersionedJson::fromJson` (also the old "__id" form).
    pub fn from_json(value: &Value) -> Result<Self> {
        let get = |a: &str, b: &str| value.get(a).or_else(|| value.get(b));
        Ok(Self {
            identifier: get("id", "__id").and_then(Value::as_str).context("versioned JSON id")?.to_owned(),
            version: get("version", "__version").and_then(Value::as_u64).map(|v| v as u32),
            content: get("content", "__content").cloned().context("versioned JSON content")?,
        })
    }
}

/// `ItemDescriptor::diskStore`: a versioned "Item" {name, count, parameters};
/// an empty descriptor is null (`ItemDatabase::diskStore`).
pub fn item_store(assets: &crate::assets::AssetDatabase, item: &crate::root::ItemDescriptor) -> Result<Value> {
    if item.is_empty() { return Ok(Value::Null); }
    Ok(VersionedJson::current(assets, "Item", serde_json::json!({
        "name": item.name(), "count": item.count(), "parameters": item.parameters().as_ref(),
    }))?.to_json())
}

/// `ItemDescriptor::loadStore`: versioned or plain.
pub fn item_from_store(value: &Value) -> Result<crate::root::ItemDescriptor> {
    if value.is_null() { return Ok(crate::root::ItemDescriptor::empty()); }
    if value.get("content").is_some() || value.get("__content").is_some() {
        return crate::root::ItemDescriptor::parse(&VersionedJson::from_json(value)?.content);
    }
    crate::root::ItemDescriptor::parse(value)
}

/// `WorldMetadataStore`: world size and the WorldServer's "WorldMetadata"
/// (playerStart, worldTemplate, centralStructure, worldProperties, ...).
#[derive(Debug, Clone, PartialEq)]
pub struct WorldMetadata {
    pub world_size: (u32, u32),
    pub user: VersionedJson,
}

impl WorldMetadata {
    pub fn decode(value: &[u8]) -> Result<Self> {
        let data = uncompress(value)?;
        let mut r = DataReader::stored(&data);
        let world_size = (r.read_u32()?, r.read_u32()?);
        Ok(Self { world_size, user: VersionedJson::read(&mut r)? })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        w.write_u32(self.world_size.0);
        w.write_u32(self.world_size.1);
        self.user.write(&mut w)?;
        Ok(compress(&w.into_inner()))
    }
}

/// `ServerTile` (serialization version 418).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VanillaTile {
    pub foreground: u16,
    pub foreground_hue: u8,
    pub foreground_color: u8,
    pub foreground_mod: u16,
    pub foreground_mod_hue: u8,
    pub background: u16,
    pub background_hue: u8,
    pub background_color: u8,
    pub background_mod: u16,
    pub background_mod_hue: u8,
    pub liquid: u8,
    pub liquid_level: f32,
    pub liquid_pressure: f32,
    pub liquid_source: bool,
    pub collision: u8,
    pub dungeon_id: u16,
    pub block_biome: u8,
    pub environment_biome: u8,
    pub biome_transition: bool,
    pub root_source: Option<(i32, i32)>,
}

impl VanillaTile {
    fn read(r: &mut DataReader, version: u64) -> Result<Self> {
        if !(416..=TILE_SERIALIZATION_VERSION).contains(&version) {
            bail!("Cannot read ServerTile - serialization version {version} incompatible with current version {TILE_SERIALIZATION_VERSION}");
        }
        let mut t = VanillaTile {
            foreground: r.read_u16()?,
            foreground_hue: r.read_u8()?,
            foreground_color: r.read_u8()?,
            foreground_mod: r.read_u16()?,
            foreground_mod_hue: r.read_u8()?,
            background: r.read_u16()?,
            background_hue: r.read_u8()?,
            background_color: r.read_u8()?,
            background_mod: r.read_u16()?,
            background_mod_hue: r.read_u8()?,
            liquid: r.read_u8()?,
            liquid_level: r.read_f32()?,
            liquid_pressure: r.read_f32()?,
            liquid_source: r.read_bool()?,
            collision: r.read_u8()?,
            dungeon_id: r.read_u16()?,
            block_biome: r.read_u8()?,
            environment_biome: r.read_u8()?,
            ..Default::default()
        };
        t.biome_transition = if version < 417 { false } else { r.read_bool()? };
        if version < 418 {
            r.skip(1)?;
        } else if r.read_bool()? {
            t.root_source = Some((r.read_i32()?, r.read_i32()?));
        }
        Ok(t)
    }

    fn write(&self, w: &mut DataWriter) {
        w.write_u16(self.foreground);
        w.write_u8(self.foreground_hue);
        w.write_u8(self.foreground_color);
        w.write_u16(self.foreground_mod);
        w.write_u8(self.foreground_mod_hue);
        w.write_u16(self.background);
        w.write_u8(self.background_hue);
        w.write_u8(self.background_color);
        w.write_u16(self.background_mod);
        w.write_u8(self.background_mod_hue);
        w.write_u8(self.liquid);
        w.write_f32(self.liquid_level);
        w.write_f32(self.liquid_pressure);
        w.write_bool(self.liquid_source);
        w.write_u8(self.collision);
        w.write_u16(self.dungeon_id);
        w.write_u8(self.block_biome);
        w.write_u8(self.environment_biome);
        w.write_bool(self.biome_transition);
        w.write_bool(self.root_source.is_some());
        if let Some((x, y)) = self.root_source { w.write_i32(x); w.write_i32(y); }
    }
}

/// `TileSectorStore`: generation level and 32x32 tiles, row by row from the
/// bottom (index = y * 32 + x).
#[derive(Debug, Clone, PartialEq)]
pub struct TileSector {
    pub generation_level: u64,
    pub tiles: Vec<VanillaTile>,
}

impl TileSector {
    pub fn decode(value: &[u8]) -> Result<Self> {
        let data = uncompress(value)?;
        let mut r = DataReader::new(&data);
        let generation_level = r.read_vlq_u64()?;
        let version = r.read_vlq_u64()?;
        let mut tiles = Vec::with_capacity(SECTOR_SIZE * SECTOR_SIZE);
        for _ in 0..SECTOR_SIZE * SECTOR_SIZE { tiles.push(VanillaTile::read(&mut r, version)?); }
        Ok(Self { generation_level, tiles })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.tiles.len() != SECTOR_SIZE * SECTOR_SIZE { bail!("tile sector has {} tiles", self.tiles.len()); }
        let mut w = DataWriter::new();
        w.write_vlq_u64(self.generation_level);
        w.write_vlq_u64(TILE_SERIALIZATION_VERSION);
        for tile in &self.tiles { tile.write(&mut w); }
        Ok(compress(&w.into_inner()))
    }
}

/// Flux's "fully generated" sector level. Vanilla's highest stored level is
/// Complete (4); its 5 means "still needs terraforming", so Flux's 5 is
/// written as 4 and any Vanilla level from 4 up reads back as generated.
const FLUX_GENERATED_LEVEL: u8 = 5;
const VANILLA_COMPLETE_LEVEL: u64 = 4;

impl TileSector {
    /// A Flux sector as Vanilla stores it.
    pub fn from_flux(sector: &crate::world::w2::sector::CompactSector) -> Self {
        let mut tiles = Vec::with_capacity(SECTOR_SIZE * SECTOR_SIZE);
        for (index, t) in sector.tiles.iter().enumerate() {
            let index = index as u16;
            let liquid = sector.liquid(index);
            tiles.push(VanillaTile {
                foreground: t.foreground_material,
                foreground_hue: t.foreground_hue,
                foreground_color: t.foreground_color,
                foreground_mod: t.foreground_mod,
                foreground_mod_hue: t.foreground_mod_hue,
                background: t.background_material,
                background_hue: t.background_hue,
                background_color: t.background_color,
                background_mod: t.background_mod,
                background_mod_hue: t.background_mod_hue,
                liquid: liquid.map_or(0, |l| l.liquid_id),
                liquid_level: liquid.map_or(0.0, |l| l.level),
                liquid_pressure: liquid.map_or(0.0, |l| l.pressure),
                liquid_source: liquid.is_some_and(|l| l.source),
                collision: t.collision,
                dungeon_id: t.dungeon_id,
                block_biome: t.block_biome,
                environment_biome: t.environment_biome,
                biome_transition: t.biome_transition(),
                root_source: sector.root(index).map(|r| (r.x, r.y)),
            });
        }
        let generation_level = if sector.generation_level >= FLUX_GENERATED_LEVEL { VANILLA_COMPLETE_LEVEL } else { sector.generation_level as u64 };
        Self { generation_level, tiles }
    }

    /// This Vanilla sector as a Flux sector at `position` (sector coordinates).
    pub fn to_flux(&self, position: crate::game::SectorPos) -> Result<crate::world::w2::sector::CompactSector> {
        use crate::world::w2::sector::{CompactSector, DenseTile, LiquidState, TileRoot};
        let mut sector = CompactSector::new(position);
        sector.generation_level = if self.generation_level >= VANILLA_COMPLETE_LEVEL { FLUX_GENERATED_LEVEL } else { self.generation_level as u8 };
        for (index, t) in self.tiles.iter().enumerate() {
            let index = index as u16;
            let mut dense = DenseTile {
                foreground_material: t.foreground,
                background_material: t.background,
                foreground_mod: t.foreground_mod,
                background_mod: t.background_mod,
                dungeon_id: t.dungeon_id,
                foreground_hue: t.foreground_hue,
                foreground_mod_hue: t.foreground_mod_hue,
                foreground_color: t.foreground_color,
                background_hue: t.background_hue,
                background_mod_hue: t.background_mod_hue,
                background_color: t.background_color,
                collision: t.collision,
                block_biome: t.block_biome,
                environment_biome: t.environment_biome,
                flags: 0,
            };
            dense.set_biome_transition(t.biome_transition);
            sector.set_tile(index, dense)?;
            let liquid = LiquidState { liquid_id: t.liquid, source: t.liquid_source, level: t.liquid_level, pressure: t.liquid_pressure };
            if !liquid.is_empty() { sector.set_liquid(index, Some(liquid))?; }
            if let Some((x, y)) = t.root_source { sector.set_root(index, Some(TileRoot { x, y }))?; }
        }
        sector.clear_dirty();
        Ok(sector)
    }
}

/// `EntitySectorStore`: each entity's `diskStore` as VersionedJson.
pub fn decode_entity_sector(value: &[u8]) -> Result<Vec<VersionedJson>> {
    let data = uncompress(value)?;
    let mut r = DataReader::stored(&data);
    let count = r.read_length()?;
    (0..count).map(|_| VersionedJson::read(&mut r)).collect()
}

pub fn encode_entity_sector(entities: &[VersionedJson]) -> Result<Vec<u8>> {
    let mut w = DataWriter::new();
    w.write_vlq_u64(entities.len() as u64);
    for entity in entities { entity.write(&mut w)?; }
    Ok(compress(&w.into_inner()))
}

/// `WorldStorage::getWorldChunksUpdate`: what turns `old` into `new`
/// (`None` removes a chunk).
pub fn chunks_update(old: &WorldChunks, new: &WorldChunks) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
    let mut update = BTreeMap::new();
    for key in old.keys() {
        if !new.contains_key(key) { update.insert(key.clone(), None); }
    }
    for (key, value) in new {
        if old.get(key) != Some(value) { update.insert(key.clone(), Some(value.clone())); }
    }
    update
}

/// `DataStream` of a `WorldChunks` update (`HashMap<ByteArray,
/// Maybe<ByteArray>>`), the ship chunk part of a ClientContextUpdate.
pub fn encode_chunks_update(update: &BTreeMap<Vec<u8>, Option<Vec<u8>>>) -> Vec<u8> {
    let mut w = DataWriter::new();
    w.write_vlq_u64(update.len() as u64);
    for (key, value) in update {
        w.write_bytes(key);
        match value {
            Some(value) => { w.write_bool(true); w.write_bytes(value); }
            None => w.write_bool(false),
        }
    }
    w.into_inner()
}

/// A `BTreeDB5` file (`BTreeDatabase`): a World (`.world`, `.shipworld`) or
/// the star map (`universe.chunks`). Only read; keys are searched on disk.
pub struct VanillaDatabase<F> {
    file: std::sync::Mutex<F>,
    block_size: usize,
    key_size: usize,
    blocks: usize,
    root: (u32, bool),
}

/// What an index or leaf block leads to.
enum Node {
    /// Children are leaves; `(first key, child)` after the child before them.
    Index { leaves: bool, first: u32, rest: Vec<(Vec<u8>, u32)> },
    Leaf(WorldChunks),
}

impl<F: Read + std::io::Seek> VanillaDatabase<F> {
    /// `BTreeDatabase::open` and `readRoot`.
    pub fn open(mut file: F, content: &str, key_size: usize) -> Result<Self> {
        const HEADER_SIZE: usize = 512;
        const ROOT_SELECTOR: usize = 32;
        const ROOT_INFO_START: usize = 33;
        const ROOT_INFO_SIZE: usize = 17;
        let length = file.seek(std::io::SeekFrom::End(0))? as usize;
        file.seek(std::io::SeekFrom::Start(0))?;
        let mut bytes = [0; HEADER_SIZE];
        file.read_exact(&mut bytes).context("not a BTreeDB5 database")?;
        if &bytes[..8] != b"BTreeDB5" { bail!("not a BTreeDB5 database"); }
        let mut header = DataReader::new(&bytes[8..]);
        let block_size = header.read_u32()? as usize;
        let identifier = String::from_utf8_lossy(header.read_exact(16)?).trim_end_matches('\0').to_owned();
        let stored_key_size = header.read_u32()? as usize;
        if identifier != content || stored_key_size != key_size {
            bail!("{content} database format is too old or unrecognized! ({identifier}, key size {stored_key_size})");
        }
        if block_size < 16 { bail!("bad block size {block_size}"); }
        let alt = bytes[ROOT_SELECTOR] != 0;
        let mut root = DataReader::new(&bytes[ROOT_INFO_START + if alt { ROOT_INFO_SIZE } else { 0 }..]);
        let _free_index = root.read_u32()?;
        let _device_size = root.read_i64()?;
        let root = (root.read_u32()?, root.read_bool()?);
        Ok(Self { file: std::sync::Mutex::new(file), block_size, key_size, blocks: (length - HEADER_SIZE) / block_size, root })
    }

    fn block(&self, index: u32) -> Result<Vec<u8>> {
        if index as usize >= self.blocks { bail!("block {index} past the end of the database"); }
        let mut data = vec![0; self.block_size];
        let mut file = self.file.lock().map_err(|_| anyhow::anyhow!("database lock poisoned"))?;
        file.seek(std::io::SeekFrom::Start(512 + u64::from(index) * self.block_size as u64))?;
        file.read_exact(&mut data)?;
        Ok(data)
    }

    /// `loadIndex` / `loadLeaf`.
    fn node(&self, (index, is_leaf): (u32, bool)) -> Result<Node> {
        if is_leaf { return Ok(Node::Leaf(self.leaf(index)?)); }
        let data = self.block(index)?;
        if &data[..2] != b"II" { bail!("incorrect index block signature at {index}"); }
        let mut r = DataReader::new(&data[2..]);
        let leaves = r.read_u8()? == 0;
        let count = r.read_u32()?;
        let first = r.read_u32()?;
        let rest = (0..count).map(|_| Ok((r.read_exact(self.key_size)?.to_vec(), r.read_u32()?))).collect::<Result<_>>()?;
        Ok(Node::Index { leaves, first, rest })
    }

    /// Every entry (`forAll`).
    pub fn all(&self) -> Result<WorldChunks> {
        let mut chunks = WorldChunks::new();
        let mut pending = vec![self.root];
        let mut visited = 0;
        while let Some(at) = pending.pop() {
            visited += 1;
            if visited > self.blocks + 1 { bail!("database has a cycle"); }
            match self.node(at)? {
                Node::Leaf(entries) => chunks.extend(entries),
                Node::Index { leaves, first, rest } => {
                    pending.push((first, leaves));
                    pending.extend(rest.into_iter().map(|(_, child)| (child, leaves)));
                }
            }
        }
        Ok(chunks)
    }

    pub fn find(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut at = self.root;
        // Each level of a tree this deep would need more keys than exist.
        for _ in 0..64 {
            match self.node(at)? {
                Node::Leaf(mut entries) => return Ok(entries.remove(key)),
                Node::Index { leaves, first, rest } => {
                    let after = rest.partition_point(|(start, _)| start.as_slice() <= key);
                    at = (if after == 0 { first } else { rest[after - 1].1 }, leaves);
                }
            }
        }
        bail!("database has a cycle")
    }

    /// A leaf spans blocks: each block is "LL", data, and the next block index
    /// in its last 4 bytes.
    fn leaf(&self, first: u32) -> Result<WorldChunks> {
        let payload = self.block_size - 4;
        let mut data = Vec::new();
        let mut current = first;
        for _ in 0..self.blocks {
            let b = self.block(current)?;
            if &b[..2] != b"LL" { bail!("incorrect leaf block signature at {current}"); }
            data.extend_from_slice(&b[2..payload]);
            current = u32::from_be_bytes([b[payload], b[payload + 1], b[payload + 2], b[payload + 3]]);
            // A leaf continues only while it needs bytes.
            if current == u32::MAX || leaf_complete(&data, self.key_size) { break; }
        }
        let mut r = DataReader::new(&data);
        let count = r.read_u32()?;
        (0..count).map(|_| Ok((r.read_exact(self.key_size)?.to_vec(), r.read_bytes()?))).collect()
    }
}

/// Every chunk of a World file (`.world`, `.shipworld`).
pub fn read_world_file(bytes: &[u8]) -> Result<WorldChunks> {
    VanillaDatabase::open(std::io::Cursor::new(bytes), "World4", 5)?.all()
}

/// The star map Vanilla keeps in `universe.chunks`: every part of it that has
/// been looked at, as it was generated then (`Celestial2`, a
/// `BTreeSha256Database`).
pub struct VanillaStarMap(VanillaDatabase<std::fs::File>);

impl VanillaStarMap {
    pub fn open(path: &std::path::Path) -> Result<Self> {
        Ok(Self(VanillaDatabase::open(std::fs::File::open(path)?, "Celestial2", 32)?))
    }

    /// The stored `CelestialChunk`, in its JSON form.
    pub fn chunk(&self, index: [i32; 2]) -> Result<Option<Value>> {
        use sha2::Digest;
        let mut key = DataWriter::new();
        key.write_i32(index[0]);
        key.write_i32(index[1]);
        let Some(data) = self.0.find(&sha2::Sha256::digest(key.into_inner()))? else { return Ok(None); };
        Ok(Some(VersionedJson::read(&mut DataReader::stored(&uncompress(&data)?))?.content))
    }
}

fn leaf_complete(data: &[u8], key_size: usize) -> bool {
    let mut r = DataReader::new(data);
    let Ok(count) = r.read_u32() else { return false };
    for _ in 0..count {
        if r.skip(key_size).is_err() || r.skip_bytes().is_err() { return false; }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with an index over two leaves; the second one spans blocks.
    #[test]
    fn a_database_is_read_whole_and_by_key() {
        let block = |start: &[u8], data: &[u8], next: Option<u32>| {
            let mut b = [start, data].concat();
            b.resize(64, 0);
            if let Some(next) = next { b[60..].copy_from_slice(&next.to_be_bytes()); }
            b
        };
        let leaf = |entries: &[(&[u8], &[u8])]| {
            let mut w = DataWriter::new();
            w.write_u32(entries.len() as u32);
            for (key, value) in entries { w.write_raw(key); w.write_bytes(value); }
            w.into_inner()
        };
        let long = leaf(&[(b"dd", &[7; 70]), (b"ee", b"E")]);
        let mut file = b"BTreeDB5".to_vec();
        file.extend(64u32.to_be_bytes());
        file.extend(b"Test\0\0\0\0\0\0\0\0\0\0\0\0");
        file.extend(2u32.to_be_bytes());
        file.push(0); // first root
        file.extend(u32::MAX.to_be_bytes());
        file.extend(0i64.to_be_bytes());
        file.extend([0, 0, 0, 0, 0]); // block 0, an index
        file.resize(512, 0);
        file.extend(block(b"II\0", &[&1u32.to_be_bytes()[..], &1u32.to_be_bytes(), b"dd", &2u32.to_be_bytes()].concat(), None));
        file.extend(block(b"LL", &leaf(&[(b"aa", b"A"), (b"bb", b"")]), Some(u32::MAX)));
        file.extend(block(b"LL", &long[..58], Some(3)));
        file.extend(block(b"LL", &long[58..], Some(u32::MAX)));
        let database = VanillaDatabase::open(std::io::Cursor::new(&file), "Test", 2).unwrap();
        let all = database.all().unwrap();
        assert_eq!(all.len(), 4);
        for (key, value) in &all { assert_eq!(database.find(key).unwrap().as_ref(), Some(value)); }
        assert_eq!(all[&b"dd"[..]], [7; 70]);
        for missing in [b"a0", b"cc", b"zz"] { assert_eq!(database.find(missing).unwrap(), None); }
        assert!(VanillaDatabase::open(std::io::Cursor::new(&file), "World4", 5).is_err());
    }

    #[test]
    fn keys_round_trip() {
        for key in [ChunkKey::Metadata, ChunkKey::TileSector(3, 70), ChunkKey::EntitySector(65535, 1), ChunkKey::UniqueIndex(0xdead_beef), ChunkKey::SectorUniques(2, 2)] {
            assert_eq!(ChunkKey::parse(&key.encode()).unwrap(), key);
        }
        assert_eq!(ChunkKey::TileSector(1, 2).encode(), vec![1, 0, 1, 0, 2]);
    }

    #[test]
    fn tile_sector_round_trips() {
        let mut tiles = vec![VanillaTile::default(); SECTOR_SIZE * SECTOR_SIZE];
        tiles[5] = VanillaTile { foreground: 7, background: 9, liquid: 1, liquid_level: 0.5, collision: 2, root_source: Some((3, -4)), biome_transition: true, ..Default::default() };
        let sector = TileSector { generation_level: 4, tiles };
        assert_eq!(TileSector::decode(&sector.encode().unwrap()).unwrap(), sector);
    }

    #[test]
    fn flux_sector_round_trips_through_vanilla() {
        use crate::world::w2::sector::{CompactSector, LiquidState, TileRoot};
        let mut sector = CompactSector::new(crate::game::SectorPos::new(3, 4));
        sector.generation_level = 5;
        let mut tile = *sector.tile(40).unwrap();
        tile.foreground_material = 12;
        tile.background_material = 3;
        tile.collision = 5;
        tile.set_biome_transition(true);
        sector.set_tile(40, tile).unwrap();
        sector.set_liquid(41, Some(LiquidState { liquid_id: 1, source: true, level: 0.75, pressure: 1.5 })).unwrap();
        sector.set_root(42, Some(TileRoot { x: 100, y: 200 })).unwrap();
        sector.clear_dirty();
        let vanilla = TileSector::from_flux(&sector);
        assert_eq!(vanilla.generation_level, 4, "Flux generated = Vanilla Complete");
        let decoded = TileSector::decode(&vanilla.encode().unwrap()).unwrap();
        assert_eq!(decoded.to_flux(sector.position).unwrap(), sector);
    }

    /// Every Object of a Vanilla ship, rebuilt in Flux and stored again,
    /// gives back Vanilla's diskStore. Needs FLUX_TEST_SHIPWORLD and
    /// FLUX_TEST_ASSETS.
    #[test]
    #[ignore]
    fn vanilla_ship_objects_round_trip() {
        use crate::assets::{AssetDatabase, AssetDatabaseOptions};
        use std::sync::Arc;
        let chunks = read_world_file(&std::fs::read(std::env::var("FLUX_TEST_SHIPWORLD").unwrap()).unwrap()).unwrap();
        let assets = Arc::new(AssetDatabase::discover(&[std::path::PathBuf::from(std::env::var("FLUX_TEST_ASSETS").unwrap())], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let directory = std::env::temp_dir().join(format!("flux-vanilla-objects-{}", crate::runtime::process_id()));
        std::fs::create_dir_all(&directory).unwrap();
        let objects = crate::item::ObjectService::new(root.object_database().clone(), root.treasure().clone(),
            root.gameplay().clone(), root.assets().clone(), directory.join("Objects.json")).unwrap();
        let mut count = 0;
        for (key, value) in &chunks {
            if !matches!(ChunkKey::parse(key).unwrap(), ChunkKey::EntitySector(..)) { continue; }
            for entity in decode_entity_sector(value).unwrap() {
                if entity.identifier != "ObjectEntity" { continue; }
                let id = objects.restore_vanilla_disk_store(&entity.content).unwrap();
                let back = objects.vanilla_disk_store(id).unwrap();
                assert_eq!(back, entity.content, "{}", entity.content["name"]);
                count += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&directory);
        assert!(count > 0);
    }

    /// The ship pet (MonsterEntity) maps to a Flux record and back.
    #[test]
    #[ignore]
    fn vanilla_ship_monster_round_trip() {
        use crate::world::runtime::entity_store::vanilla;
        let chunks = read_world_file(&std::fs::read(std::env::var("FLUX_TEST_SHIPWORLD").unwrap()).unwrap()).unwrap();
        let mut count = 0;
        for (key, value) in &chunks {
            if !matches!(ChunkKey::parse(key).unwrap(), ChunkKey::EntitySector(..)) { continue; }
            for entity in decode_entity_sector(value).unwrap() {
                if entity.identifier != "MonsterEntity" { continue; }
                let record = vanilla::flux_record(&entity).unwrap().unwrap();
                let back = vanilla::monster_store(&record);
                for (k, v) in entity.content.as_object().unwrap() {
                    if back.get(k) != Some(v) { println!("DIFF {k}: vanilla {v} flux {}", back.get(k).unwrap_or(&Value::Null)); }
                }
                count += 1;
            }
        }
        assert!(count > 0);
    }

    /// A ship a Vanilla client stored (`<uuid>.shipworld`). Set
    /// FLUX_TEST_SHIPWORLD to the file.
    #[test]
    #[ignore]
    fn reads_a_vanilla_shipworld() {
        let path = std::env::var("FLUX_TEST_SHIPWORLD").expect("FLUX_TEST_SHIPWORLD");
        let chunks = read_world_file(&std::fs::read(path).unwrap()).unwrap();
        let metadata = WorldMetadata::decode(&chunks[&ChunkKey::Metadata.encode()]).unwrap();
        assert_eq!(metadata.user.identifier, "WorldMetadata");
        assert!(metadata.user.content.get("worldTemplate").is_some());
        if std::env::var("FLUX_PRINT_METADATA").is_ok() {
            let mut m = metadata.user.content.clone();
            let template = m["worldTemplate"].take();
            let structure = m["centralStructure"].take();
            eprintln!("METADATA v{:?} {}", metadata.user.version, m);
            eprintln!("TEMPLATE {}", serde_json::to_string(&template).unwrap().chars().take(1500).collect::<String>());
            eprintln!("STRUCTURE keys {:?}", structure.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
        }
        let mut tile_sectors = 0;
        let mut entities = 0;
        for (key, value) in &chunks {
            match ChunkKey::parse(key).unwrap() {
                ChunkKey::TileSector(..) => {
                    let sector = TileSector::decode(value).unwrap();
                    assert_eq!(TileSector::decode(&sector.encode().unwrap()).unwrap(), sector);
                    // Through a Flux sector and back: every tile field survives.
                    let ChunkKey::TileSector(x, y) = ChunkKey::parse(key).unwrap() else { unreachable!() };
                    let back = TileSector::from_flux(&sector.to_flux(crate::game::SectorPos::new(x as i32, y as i32)).unwrap());
                    assert_eq!(back.tiles, sector.tiles, "sector {x},{y}");
                    tile_sectors += 1;
                }
                ChunkKey::EntitySector(..) => for entity in decode_entity_sector(value).unwrap() {
                    entities += 1;
                    let keys: Vec<&String> = entity.content.as_object().map(|o| o.keys().collect()).unwrap_or_default();
                    eprintln!("{} v{:?} {} {:?}", entity.identifier, entity.version, entity.content.get("name").and_then(Value::as_str).unwrap_or(""), keys);
                },
                _ => {}
            }
        }
        eprintln!("size {:?}, {} chunks, {tile_sectors} tile sectors, {entities} entities", metadata.world_size, chunks.len());
        assert!(tile_sectors > 0 && entities > 0);
    }
}
