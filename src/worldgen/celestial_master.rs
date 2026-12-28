//! Vanilla `CelestialMasterDatabase` generation (CelestialDatabase,
//! CelestialParameters, CelestialTypes) and the DataStream
//! forms the stock client reads from `CelestialResponsePacket`.
//!
//! Every random draw follows Vanilla's order so the same coordinates hold
//! the same systems, planets, names and constellations as on a Vanilla
//! server. Visitable world parameters come from the same planners Flux uses
//! to generate the World later, so a body's map entry and its World agree.

use crate::world::packed;
use super::perlin_d::PerlinD;
use super::random::{self, RandomSource, StaticPart};
use crate::network::protocol::data_stream::DataWriter;
use crate::root::RustRoot;
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

/// `CelestialCoordinate`: location plus planet / satellite orbit (0 = none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CelestialCoord {
    pub location: [i32; 3],
    pub planet: i32,
    pub satellite: i32,
}

impl CelestialCoord {
    pub fn system(location: [i32; 3]) -> Self { Self { location, planet: 0, satellite: 0 } }
    pub fn to_json(self) -> JsonValue {
        json!({"location": self.location, "planet": self.planet, "satellite": self.satellite})
    }
    /// `CelestialCoordinate(String)`: "x:y:z[:planet[:satellite]]".
    pub fn parse(text: &str) -> Result<Self> {
        let parts = text.split(':').map(|p| p.trim().parse::<i32>().with_context(|| format!("invalid celestial coordinate '{text}'")))
            .collect::<Result<Vec<_>>>()?;
        if !(3..=5).contains(&parts.len()) { bail!("invalid celestial coordinate '{text}'"); }
        Ok(Self { location: [parts[0], parts[1], parts[2]], planet: parts.get(3).copied().unwrap_or(0), satellite: parts.get(4).copied().unwrap_or(0) })
    }
    pub fn is_null(self) -> bool { self == Self::default() }
    /// `CelestialCoordinate::fromJson` (null / string / object forms).
    pub fn from_json(v: &JsonValue) -> Result<Self> {
        match v {
            JsonValue::Null => Ok(Self::default()),
            JsonValue::String(s) => Self::parse(s),
            JsonValue::Object(_) => {
                let l = v.get("location").and_then(JsonValue::as_array).filter(|a| a.len() == 3).context("celestial coordinate location")?;
                let i = |x: &JsonValue| x.as_i64().unwrap_or(0) as i32;
                Ok(Self { location: [i(&l[0]), i(&l[1]), i(&l[2])],
                    planet: v.get("planet").map_or(0, i), satellite: v.get("satellite").map_or(0, i) })
            }
            _ => bail!("invalid celestial coordinate json {v}"),
        }
    }
    /// `CelestialCoordinate::toJson` (null for the null coordinate).
    pub fn to_store(self) -> JsonValue { if self.is_null() { JsonValue::Null } else { self.to_json() } }
    pub fn write(self, w: &mut DataWriter) {
        for v in self.location { w.write_i32(v); }
        w.write_i32(self.planet);
        w.write_i32(self.satellite);
    }
}

impl std::fmt::Display for CelestialCoord {
    /// `operator<<(ostream&, CelestialCoordinate)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_null() { return write!(f, "null"); }
        let [x, y, z] = self.location;
        write!(f, "{x}:{y}:{z}")?;
        if self.planet != 0 { write!(f, ":{}", self.planet)?; if self.satellite != 0 { write!(f, ":{}", self.satellite)?; } }
        Ok(())
    }
}

/// `CelestialParameters`.
#[derive(Debug, Clone, PartialEq)]
pub struct CelestialParameters {
    pub coordinate: CelestialCoord,
    pub seed: u64,
    pub name: String,
    pub parameters: JsonValue,
    /// `diskStoreVisitableWorldParameters` (JSON with "type"), or None.
    pub visitable: Option<JsonValue>,
}

impl CelestialParameters {
    /// `CelestialParameters(coordinate, seed, name, parameters)`.
    pub fn new(root: &Arc<RustRoot>, coordinate: CelestialCoord, seed: u64, name: String, parameters: JsonValue) -> Result<Self> {
        let mut result = Self { coordinate, seed, name, parameters, visitable: None };
        result.fill_visitable(root)?;
        Ok(result)
    }

    fn deferred(coordinate: CelestialCoord, seed: u64, name: String, parameters: JsonValue) -> Result<Self> {
        Ok(Self { coordinate, seed, name, parameters, visitable: None })
    }

    /// The visitable parameters depend only on this body's own parameters
    /// and seed (no shared RNG), so chunks compute them after the
    /// sequential RNG walk.
    fn fill_visitable(&mut self, root: &Arc<RustRoot>) -> Result<()> {
        let result = self;
        let (coordinate, seed) = (result.coordinate, result.seed);
        if let Some(world_type) = result.parameters.get("worldType").and_then(JsonValue::as_str) {
            if world_type.eq_ignore_ascii_case("Terrestrial") {
                let size = result.parameters.get("worldSize").and_then(JsonValue::as_str).unwrap_or_default().to_owned();
                let kind = result.randomize_parameter_list("terrestrialType", 0)
                    .and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
                result.visitable = Some(super::planet::terrestrial_world_parameters(root, &kind, &size, seed, coordinate.location, coordinate.planet)
                    .with_context(|| format!("terrestrial parameters for {kind}/{size} at {coordinate:?}"))?);
            } else if world_type.eq_ignore_ascii_case("Asteroids") {
                result.visitable = Some(asteroids_world_parameters(root, seed)?);
            } else if world_type.eq_ignore_ascii_case("FloatingDungeon") {
                let dungeon = result.parameters.get("dungeonWorld").and_then(JsonValue::as_str).unwrap_or_default();
                result.visitable = Some(super::planet::floating::floating_dungeon_world_parameters(root, dungeon)?);
            }
        }
        Ok(())
    }

    /// `randomizeParameterList`: staticRandomFrom(list, mix, seed, name).
    pub fn randomize_parameter_list(&self, name: &str, mix: i32) -> Option<JsonValue> {
        let list = self.parameters.get(name)?.as_array()?;
        if list.is_empty() { return None; }
        let index = random::static_i32_range(0, list.len() as i32 - 1, &[StaticPart::I32(mix), StaticPart::U64(self.seed), StaticPart::Str(name)]);
        list.get(index as usize).cloned()
    }

    /// `CelestialParameters::diskStore`.
    pub fn disk_store(&self) -> JsonValue {
        json!({"coordinate": self.coordinate.to_json(), "seed": self.seed, "name": self.name,
            "parameters": self.parameters, "visitableParameters": self.visitable.clone().unwrap_or(JsonValue::Null)})
    }

    /// `CelestialParameters(Json diskStore)` (stored visitable parameters
    /// are kept as they are, like Vanilla).
    pub fn from_disk(store: &JsonValue) -> Result<Self> {
        Ok(Self {
            coordinate: CelestialCoord::from_json(store.get("coordinate").unwrap_or(&JsonValue::Null))?,
            // Json::toUInt: Vanilla writes a u64 as a signed number.
            seed: store.get("seed").and_then(|seed| seed.as_u64().or_else(|| seed.as_i64().map(|seed| seed as u64))).context("celestial parameters seed")?,
            name: store.get("name").and_then(JsonValue::as_str).unwrap_or("").to_owned(),
            parameters: store.get("parameters").cloned().unwrap_or_else(|| json!({})),
            visitable: store.get("visitableParameters").filter(|v| !v.is_null()).cloned(),
        })
    }

    /// `CelestialParameters::netStore`.
    pub fn net_store(&self) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        self.coordinate.write(&mut w);
        w.write_u64(self.seed);
        w.write_string(&self.name);
        w.write_json(&self.parameters)?;
        let visitable = match &self.visitable { Some(v) => net_store_visitable(v)?, None => Vec::new() };
        w.write_bytes(&visitable);
        Ok(w.into_inner())
    }
}

/// `CelestialPlanet`.
#[derive(Debug, Clone, PartialEq)]
pub struct CelestialPlanet {
    pub parameters: CelestialParameters,
    pub satellites: BTreeMap<i32, CelestialParameters>,
}

impl CelestialPlanet {
    fn write(&self, w: &mut DataWriter) -> Result<()> {
        w.write_bytes(&self.parameters.net_store()?);
        w.write_vlq_u64(self.satellites.len() as u64);
        for (orbit, satellite) in &self.satellites {
            w.write_i32(*orbit);
            w.write_bytes(&satellite.net_store()?);
        }
        Ok(())
    }
}

pub type Constellation = Vec<([i32; 2], [i32; 2])>;

/// `CelestialChunk`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CelestialChunk {
    pub chunk_index: [i32; 2],
    pub constellations: Vec<Constellation>,
    pub system_parameters: BTreeMap<[i32; 3], CelestialParameters>,
    pub system_objects: BTreeMap<[i32; 3], BTreeMap<i32, CelestialPlanet>>,
}

impl CelestialChunk {
    /// `coordinateValid` for a coordinate of this chunk.
    fn contains(&self, c: CelestialCoord) -> bool {
        let Some(planets) = self.system_objects.get(&c.location) else { return false; };
        if c.planet == 0 { return true; }
        planets.get(&c.planet).is_some_and(|planet| c.satellite == 0 || planet.satellites.contains_key(&c.satellite))
    }

    /// `parameters` (None for an invalid coordinate).
    fn body(&self, c: CelestialCoord) -> Option<&CelestialParameters> {
        if c.planet == 0 { return self.system_parameters.get(&c.location); }
        let planet = self.system_objects.get(&c.location)?.get(&c.planet)?;
        if c.satellite == 0 { Some(&planet.parameters) } else { planet.satellites.get(&c.satellite) }
    }

    /// `children` (empty for satellites and invalid coordinates).
    fn children(&self, c: CelestialCoord) -> Vec<CelestialCoord> {
        if !self.contains(c) || c.satellite != 0 { return Vec::new(); }
        let planets = &self.system_objects[&c.location];
        if c.planet == 0 {
            planets.keys().map(|&planet| CelestialCoord { location: c.location, planet, satellite: 0 }).collect()
        } else {
            planets[&c.planet].satellites.keys().map(|&satellite| CelestialCoord { satellite, ..c }).collect()
        }
    }
}

fn write_planets(w: &mut DataWriter, planets: &BTreeMap<i32, CelestialPlanet>) -> Result<()> {
    w.write_vlq_u64(planets.len() as u64);
    for (orbit, planet) in planets {
        w.write_i32(*orbit);
        planet.write(w)?;
    }
    Ok(())
}

impl CelestialChunk {
    /// `CelestialChunk::toJson` (the `universe.chunks` store).
    pub fn to_json(&self) -> JsonValue {
        json!({
            "chunkIndex": self.chunk_index,
            "constellations": self.constellations.iter().map(|lines| lines.iter().map(|(a, b)| json!([a, b])).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "systemParameters": self.system_parameters.iter().map(|(l, p)| json!([l, p.disk_store()])).collect::<Vec<_>>(),
            "systemObjects": self.system_objects.iter().map(|(l, planets)| json!([l, planets.iter().map(|(orbit, planet)| json!([orbit, {
                "parameters": planet.parameters.disk_store(),
                "satellites": planet.satellites.iter().map(|(o, s)| json!([o, s.disk_store()])).collect::<Vec<_>>(),
            }])).collect::<Vec<_>>()])).collect::<Vec<_>>(),
        })
    }

    /// `CelestialChunk(Json store)`.
    pub fn from_json(store: &JsonValue) -> Result<Self> {
        let v2 = |v: &JsonValue| -> Result<[i32; 2]> {
            let a = v.as_array().filter(|a| a.len() == 2).context("Vec2I")?;
            Ok([a[0].as_i64().context("Vec2I")? as i32, a[1].as_i64().context("Vec2I")? as i32])
        };
        let v3 = |v: &JsonValue| -> Result<[i32; 3]> {
            let a = v.as_array().filter(|a| a.len() == 3).context("Vec3I")?;
            Ok([a[0].as_i64().context("Vec3I")? as i32, a[1].as_i64().context("Vec3I")? as i32, a[2].as_i64().context("Vec3I")? as i32])
        };
        let list = |k: &str| store.get(k).and_then(JsonValue::as_array).cloned().unwrap_or_default();
        let mut chunk = CelestialChunk { chunk_index: v2(store.get("chunkIndex").context("chunkIndex")?)?, ..Default::default() };
        for lines in list("constellations") {
            let mut constellation = Vec::new();
            for line in lines.as_array().cloned().unwrap_or_default() {
                constellation.push((v2(line.get(0).context("constellation line")?)?, v2(line.get(1).context("constellation line")?)?));
            }
            chunk.constellations.push(constellation);
        }
        for p in list("systemParameters") {
            chunk.system_parameters.insert(v3(p.get(0).context("system location")?)?, CelestialParameters::from_disk(p.get(1).context("system parameters")?)?);
        }
        for p in list("systemObjects") {
            let mut planets = BTreeMap::new();
            for planet in p.get(1).and_then(JsonValue::as_array).cloned().unwrap_or_default() {
                let orbit = planet.get(0).and_then(JsonValue::as_i64).context("planet orbit")? as i32;
                let body = planet.get(1).context("planet")?;
                let mut satellites = BTreeMap::new();
                for s in body.get("satellites").and_then(JsonValue::as_array).cloned().unwrap_or_default() {
                    satellites.insert(s.get(0).and_then(JsonValue::as_i64).context("satellite orbit")? as i32,
                        CelestialParameters::from_disk(s.get(1).context("satellite")?)?);
                }
                planets.insert(orbit, CelestialPlanet { parameters: CelestialParameters::from_disk(body.get("parameters").context("planet parameters")?)?, satellites });
            }
            chunk.system_objects.insert(v3(p.get(0).context("system location")?)?, planets);
        }
        Ok(chunk)
    }

    /// `operator<<(DataStream&, CelestialChunk)`; `with_objects` false is
    /// `respondToRequest` (system objects travel in system requests).
    pub fn write(&self, w: &mut DataWriter, with_objects: bool) -> Result<()> {
        w.write_i32(self.chunk_index[0]);
        w.write_i32(self.chunk_index[1]);
        w.write_vlq_u64(self.constellations.len() as u64);
        for constellation in &self.constellations {
            w.write_vlq_u64(constellation.len() as u64);
            for (a, b) in constellation {
                w.write_i32(a[0]); w.write_i32(a[1]);
                w.write_i32(b[0]); w.write_i32(b[1]);
            }
        }
        w.write_vlq_u64(self.system_parameters.len() as u64);
        for (location, parameters) in &self.system_parameters {
            for v in location { w.write_i32(*v); }
            w.write_bytes(&parameters.net_store()?);
        }
        if with_objects {
            w.write_vlq_u64(self.system_objects.len() as u64);
            for (location, planets) in &self.system_objects {
                for v in location { w.write_i32(*v); }
                write_planets(w, planets)?;
            }
        } else {
            w.write_vlq_u64(0);
        }
        Ok(())
    }
}

/// `CelestialSystemObjects` DataStream form.
pub fn write_system_objects(w: &mut DataWriter, location: [i32; 3], planets: Option<&BTreeMap<i32, CelestialPlanet>>) -> Result<()> {
    for v in location { w.write_i32(v); }
    match planets { Some(p) => write_planets(w, p), None => { w.write_vlq_u64(0); Ok(()) } }
}

/// `CelestialRequest`: Either<Vec2I chunk, Vec3I system>.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CelestialRequest {
    Chunk([i32; 2]),
    System([i32; 3]),
}

impl CelestialMasterDatabase {
    /// `CelestialMasterDatabase::respondToRequest`, written as one
    /// `CelestialResponse` (Either: 1 = chunk without system objects,
    /// 2 = CelestialSystemObjects).
    pub fn write_response(&self, w: &mut DataWriter, request: CelestialRequest) -> Result<()> {
        match request {
            CelestialRequest::Chunk(index) => {
                w.write_u8(1);
                self.chunk(index)?.write(w, false)
            }
            CelestialRequest::System(location) => {
                let chunk = self.chunk(self.chunk_index_for([location[0], location[1]]))?;
                w.write_u8(2);
                write_system_objects(w, location, chunk.system_objects.get(&location))
            }
        }
    }

    /// `CelestialResponsePacket(List<CelestialResponse>)`.
    pub fn response_packet(&self, requests: &[CelestialRequest]) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        w.write_vlq_u64(requests.len() as u64);
        for request in requests { self.write_response(&mut w, *request)?; }
        Ok(w.into_inner())
    }
}

/// `CelestialRequestPacket`: List<Either<Vec2I, Vec3I>>.
pub fn decode_requests(payload: &[u8]) -> Result<Vec<CelestialRequest>> {
    let mut r = crate::network::protocol::data_stream::DataReader::new(payload);
    let count = r.read_length()?;
    if count > 4096 { bail!("CelestialRequest carries too many requests ({count})"); }
    let mut requests = Vec::with_capacity(count);
    for _ in 0..count {
        requests.push(match r.read_u8()? {
            1 => CelestialRequest::Chunk([r.read_i32()?, r.read_i32()?]),
            2 => CelestialRequest::System([r.read_i32()?, r.read_i32()?, r.read_i32()?]),
            other => bail!("CelestialRequest Either tag {other}"),
        });
    }
    if !r.is_empty() { bail!("trailing bytes after CelestialRequest"); }
    Ok(requests)
}

struct OrbitRegion {
    name: String,
    orbit_range: [i32; 2],
    body_probability: f32,
    planetary_types: Vec<(f64, String)>,
    satellite_types: Vec<(f64, String)>,
}

struct SystemType {
    base: JsonValue,
    variations: Vec<JsonValue>,
    orbit_regions: Vec<OrbitRegion>,
}

struct PlanetaryType {
    satellite_probability: f32,
    max_satellite_count: u64,
    base: JsonValue,
    variations: Vec<JsonValue>,
}

struct SatelliteType {
    base: JsonValue,
    variations: Vec<JsonValue>,
    orbit_parameters: JsonValue,
}

/// `jsonToWeightedPool<String>`: weight <= 0 entries are dropped.
pub(crate) fn weighted_pool(value: Option<&JsonValue>) -> Vec<(f64, String)> {
    value.and_then(JsonValue::as_array).map(|a| a.iter().filter_map(|e| {
        let (w, item) = if e.is_array() { (e.get(0)?.as_f64()?, e.get(1)?) } else { (e.get("weight")?.as_f64()?, e.get("item")?) };
        let item = item.as_str()?.to_owned();
        (w > 0.0).then_some((w, item))
    }).collect()).unwrap_or_default()
}

/// `WeightedPool::select(RandomSource&)` (Item() when empty).
pub(crate) fn pool_select(pool: &[(f64, String)], rng: &mut RandomSource) -> String {
    if pool.is_empty() { return String::new(); }
    let target = rng.f64();
    let total: f64 = pool.iter().map(|(w, _)| *w).sum();
    let mut accumulated = 0.0f64;
    for (w, item) in pool {
        accumulated += w / total;
        if target <= accumulated { return item.clone(); }
    }
    pool[pool.len() - 1].1.clone()
}

/// `RandomSource::randValueFrom` (default value when empty).
fn rand_value_from<T: Clone + Default>(rng: &mut RandomSource, list: &[T]) -> T {
    if list.is_empty() { return T::default(); }
    list[rng.u64_range(0, list.len() as u64 - 1) as usize].clone()
}

fn json_merge(base: JsonValue, overlay: JsonValue) -> JsonValue { crate::item::json_merge(base, overlay) }

fn sorted_object(value: Option<&JsonValue>) -> Vec<(String, JsonValue)> {
    let mut entries: Vec<(String, JsonValue)> = value.and_then(JsonValue::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    entries
}

/// Vanilla `TtlCacheBase` default time to live (10000 ms), which
/// CelestialMasterDatabase's chunk cache keeps.
const CHUNK_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// `CelestialBaseInformation` + `CelestialGenerationInformation`.
pub struct CelestialMasterDatabase {
    root: Arc<RustRoot>,
    pub planet_orbital_levels: i32,
    pub satellite_orbital_levels: i32,
    pub chunk_size: i32,
    pub xy_coord_range: [i32; 2],
    pub z_coord_range: [i32; 2],
    system_probability: f32,
    constellation_probability: f32,
    constellation_line_count_range: [u64; 2],
    constellation_max_tries: u64,
    maximum_constellation_line_length: f32,
    minimum_constellation_line_length: f32,
    minimum_constellation_magnitude: f32,
    minimum_constellation_line_closeness: f32,
    system_types: BTreeMap<String, SystemType>,
    system_type_perlin: PerlinD,
    system_type_bins: JsonValue,
    planetary_types: BTreeMap<String, PlanetaryType>,
    satellite_types: BTreeMap<String, SatelliteType>,
    planetary_suffixes: Vec<String>,
    satellite_suffixes: Vec<String>,
    system_prefix_names: Vec<(f64, String)>,
    system_names: Vec<(f64, String)>,
    system_suffix_names: Vec<(f64, String)>,
    /// Vanilla `HashTtlCache<Vec2I, CelestialChunk>`: each chunk with the
    /// time it was last used; `cleanup` drops the ones unused for
    /// `CHUNK_CACHE_TTL` (stored chunks load back from `storage`).
    chunks: Mutex<BTreeMap<[i32; 2], (Arc<CelestialChunk>, std::time::Instant)>>,
    /// Where generated chunks are kept (Vanilla `universe.chunks`); None
    /// keeps them in memory only.
    storage: Option<std::path::PathBuf>,
    /// The map of a universe that Vanilla has played, when its file lies in
    /// the universe directory. What it holds stays as it is, also when other
    /// mods would generate it differently now.
    vanilla: Option<crate::world::vanilla_storage::VanillaStarMap>,
}

/// The folder of the stored chunks.
pub fn stored_chunks() -> Option<&'static std::path::Path> { STORAGE.get().map(|dir| dir.as_path()) }
static STORAGE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// The universe directory the server's CelestialDatabase stores chunks in.
pub fn set_storage_directory(universe: &std::path::Path) {
    let _ = STORAGE.set(universe.join("celestial"));
}

impl CelestialMasterDatabase {
    /// The server's `CelestialMasterDatabase` (one per process, chunks
    /// cached in memory).
    pub fn shared(root: &Arc<RustRoot>) -> Result<Arc<Self>> {
        static DATABASE: std::sync::OnceLock<Arc<CelestialMasterDatabase>> = std::sync::OnceLock::new();
        if let Some(database) = DATABASE.get() { return Ok(database.clone()); }
        let mut database = Self::new(root.clone())?;
        database.storage = STORAGE.get().cloned();
        if let Some(path) = STORAGE.get().and_then(|dir| dir.parent()).map(|universe| universe.join("universe.chunks")).filter(|path| path.is_file()) {
            // Without it planets would vanish from the map: do not go on.
            database.vanilla = Some(crate::world::vanilla_storage::VanillaStarMap::open(&path)
                .with_context(|| format!("star map {}", path.display()))?);
            tracing::info!(path = %path.display(), "Vanilla star map in use");
        }
        let database = Arc::new(database);
        Ok(DATABASE.get_or_init(|| database).clone())
    }

    pub fn new(root: Arc<RustRoot>) -> Result<Self> {
        let assets = root.assets();
        let config = assets.read_json("/celestial.config")?;
        let int = |k: &str| config.get(k).and_then(JsonValue::as_i64).with_context(|| format!("celestial.config {k}")).map(|v| v as i32);
        let float = |k: &str| config.get(k).and_then(JsonValue::as_f64).with_context(|| format!("celestial.config {k}")).map(|v| v as f32);
        let pair = |k: &str| -> Result<[i64; 2]> {
            let a = config.get(k).and_then(JsonValue::as_array).filter(|a| a.len() == 2).with_context(|| format!("celestial.config {k}"))?;
            Ok([a[0].as_i64().unwrap_or(0), a[1].as_i64().unwrap_or(0)])
        };
        let satellite_orbital_levels = int("satelliteOrbitalLevels")?;
        let mut system_types = BTreeMap::new();
        for (name, value) in sorted_object(config.get("systemTypes")) {
            let orbit_regions = value.get("orbitRegions").and_then(JsonValue::as_array).cloned().unwrap_or_default().iter().map(|r| {
                let range = r.get("orbitRange").and_then(JsonValue::as_array).context("orbitRange")?;
                Ok(OrbitRegion {
                    name: r.get("regionName").and_then(JsonValue::as_str).context("regionName")?.to_owned(),
                    orbit_range: [range[0].as_i64().unwrap_or(0) as i32, range[1].as_i64().unwrap_or(0) as i32],
                    body_probability: r.get("bodyProbability").and_then(JsonValue::as_f64).context("bodyProbability")? as f32,
                    planetary_types: weighted_pool(r.get("planetaryTypes")),
                    satellite_types: weighted_pool(r.get("satelliteTypes")),
                })
            }).collect::<Result<Vec<_>>>()?;
            system_types.insert(name, SystemType {
                base: value.get("baseParameters").cloned().unwrap_or(JsonValue::Null),
                variations: value.get("variationParameters").and_then(JsonValue::as_array).cloned().unwrap_or_default(),
                orbit_regions,
            });
        }
        let perlin_seed = random::static_u64(&[StaticPart::Str("SystemTypePerlin")]);
        let system_type_perlin = PerlinD::from_json(config.get("systemTypePerlin").context("systemTypePerlin")?, perlin_seed, "/celestial.config:systemTypePerlin")?;
        let mut planetary_types = BTreeMap::new();
        for (name, value) in sorted_object(config.get("planetaryTypes")) {
            planetary_types.insert(name, PlanetaryType {
                satellite_probability: value.get("satelliteProbability").and_then(JsonValue::as_f64).context("satelliteProbability")? as f32,
                max_satellite_count: value.get("maxSatelliteCount").and_then(JsonValue::as_u64).unwrap_or(satellite_orbital_levels as u64),
                base: value.get("baseParameters").cloned().unwrap_or(JsonValue::Null),
                variations: value.get("variationParameters").and_then(JsonValue::as_array).cloned().unwrap_or_default(),
            });
        }
        let mut satellite_types = BTreeMap::new();
        for (name, value) in sorted_object(config.get("satelliteTypes")) {
            satellite_types.insert(name, SatelliteType {
                base: value.get("baseParameters").cloned().unwrap_or(JsonValue::Null),
                variations: value.get("variationParameters").and_then(JsonValue::as_array).cloned().unwrap_or_default(),
                orbit_parameters: value.get("orbitParameters").cloned().unwrap_or_else(|| json!({})),
            });
        }
        let names = assets.read_json("/celestial/names.config")?;
        let strings = |k: &str| names.get(k).and_then(JsonValue::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        // WeightedPool::add skips weight <= 0, like jsonToWeightedPool.
        let name_pool = |k: &str| weighted_pool(names.get(k));
        let line_count = pair("constellationLineCountRange")?;
        Ok(Self {
            planet_orbital_levels: int("planetOrbitalLevels")?,
            satellite_orbital_levels,
            chunk_size: int("chunkSize")?,
            xy_coord_range: { let p = pair("xyCoordRange")?; [p[0] as i32, p[1] as i32] },
            z_coord_range: { let p = pair("zCoordRange")?; [p[0] as i32, p[1] as i32] },
            system_probability: float("systemProbability")?,
            constellation_probability: float("constellationProbability")?,
            constellation_line_count_range: [line_count[0] as u64, line_count[1] as u64],
            constellation_max_tries: config.get("constellationMaxTries").and_then(JsonValue::as_u64).context("constellationMaxTries")?,
            maximum_constellation_line_length: float("maximumConstellationLineLength")?,
            minimum_constellation_line_length: float("minimumConstellationLineLength")?,
            minimum_constellation_magnitude: float("minimumConstellationMagnitude")?,
            minimum_constellation_line_closeness: float("minimumConstellationLineCloseness")?,
            system_types,
            system_type_perlin,
            system_type_bins: config.get("systemTypeBins").cloned().unwrap_or(JsonValue::Null),
            planetary_types,
            satellite_types,
            planetary_suffixes: strings("planetarySuffixes"),
            satellite_suffixes: strings("satelliteSuffixes"),
            system_prefix_names: name_pool("systemPrefixNames"),
            system_names: name_pool("systemNames"),
            system_suffix_names: name_pool("systemSuffixNames"),
            chunks: Mutex::new(BTreeMap::new()),
            storage: None,
            vanilla: None,
            root,
        })
    }

    /// `chunkIndexFor(systemXY)`.
    pub fn chunk_index_for(&self, xy: [i32; 2]) -> [i32; 2] {
        let c = self.chunk_size;
        [(xy[0] - xy[0].rem_euclid(c)) / c, (xy[1] - xy[1].rem_euclid(c)) / c]
    }

    /// `getChunk`: cached, else stored, else produced (and stored).
    pub fn chunk(&self, index: [i32; 2]) -> Result<Arc<CelestialChunk>> {
        if let Some((chunk, used)) = self.chunks.lock().map_err(|_| anyhow::anyhow!("celestial cache poisoned"))?.get_mut(&index) {
            *used = std::time::Instant::now();
            return Ok(chunk.clone());
        }
        let file = self.chunk_file(index);
        let chunk = match self.stored_chunk(index) {
            Some(chunk) => Arc::new(chunk),
            None => {
                let chunk = self.produce_chunk(index)?;
                if let Some(file) = &file {
                    // No fsync: a chunk lost in a power cut is produced again.
                    let written = serde_json::to_vec(&chunk.to_json()).map_err(anyhow::Error::from)
                        .and_then(|text| packed::write_json(file, &text, crate::world::writeback::Durability::Os));
                    if let Err(error) = written { tracing::warn!(?index, error = %format!("{error:#}"), "celestial chunk could not be stored"); }
                }
                Arc::new(chunk)
            }
        };
        let mut cache = self.chunks.lock().map_err(|_| anyhow::anyhow!("celestial cache poisoned"))?;
        Ok(cache.entry(index).or_insert((chunk, std::time::Instant::now())).0.clone())
    }

    fn chunk_file(&self, index: [i32; 2]) -> Option<std::path::PathBuf> {
        self.storage.as_ref().map(|dir| dir.join(format!("{}_{}.chunk.json", index[0], index[1])))
    }

    fn stored_chunk(&self, index: [i32; 2]) -> Option<CelestialChunk> {
        let file = self.chunk_file(index)?;
        let store = match packed::json_exists(&file) {
            true => packed::read_json(&file).and_then(|text| Ok(serde_json::from_slice::<JsonValue>(&text)?)),
            false => self.vanilla.as_ref()?.chunk(index).transpose()?,
        };
        store.and_then(|v| CelestialChunk::from_json(&v))
            .map_err(|error| tracing::error!(?index, error = %format!("{error:#}"), "CelestialMasterDatabase: stored chunk unreadable, regenerating"))
            .ok()
    }

    /// `CelestialMasterDatabase::cleanupAndCommit` (cache part): forget
    /// chunks nobody asked for in the last `CHUNK_CACHE_TTL`.
    pub fn cleanup(&self) {
        if let Ok(mut cache) = self.chunks.lock() {
            cache.retain(|_, (_, used)| used.elapsed() < CHUNK_CACHE_TTL);
        }
    }

    /// `coordinateValid`.
    pub fn coordinate_valid(&self, c: CelestialCoord) -> Result<bool> {
        if c == CelestialCoord::default() { return Ok(false); }
        Ok(self.chunk(self.chunk_index_for([c.location[0], c.location[1]]))?.contains(c))
    }

    /// `CelestialMasterDatabase::parameters` (None for an invalid coordinate).
    pub fn parameters(&self, c: CelestialCoord) -> Result<Option<CelestialParameters>> {
        if c == CelestialCoord::default() { return Ok(None); }
        let chunk = self.chunk(self.chunk_index_for([c.location[0], c.location[1]]))?;
        Ok(if chunk.contains(c) { chunk.body(c).cloned() } else { None })
    }

    /// `children` (empty for satellites and invalid coordinates).
    pub fn children(&self, c: CelestialCoord) -> Result<Vec<CelestialCoord>> {
        if c == CelestialCoord::default() { return Ok(Vec::new()); }
        Ok(self.chunk(self.chunk_index_for([c.location[0], c.location[1]]))?.children(c))
    }

    /// A chunk to look through once: cached or stored if there is one, else
    /// produced without the visitable parameters, which take nearly all the
    /// time and memory. `visitable` gives those of a single body.
    fn draft_chunk(&self, index: [i32; 2]) -> Result<Arc<CelestialChunk>> {
        let cached = self.chunks.lock().map_err(|_| anyhow::anyhow!("celestial cache poisoned"))?.get(&index).map(|(chunk, _)| chunk.clone());
        if let Some(chunk) = cached.or_else(|| self.stored_chunk(index).map(Arc::new)) { return Ok(chunk); }
        self.outline_chunk(index).map(Arc::new)
    }

    /// The visitable parameters of a body of a `draft_chunk`.
    fn visitable(&self, chunk: &CelestialChunk, c: CelestialCoord) -> Result<Option<JsonValue>> {
        let Some(body) = chunk.body(c) else { return Ok(None); };
        if body.visitable.is_some() { return Ok(body.visitable.clone()); }
        let mut body = body.clone();
        body.fill_visitable(&self.root)?;
        Ok(body.visitable)
    }

    /// Looks through `scanSystems([min, max))` (systems in chunks overlapping
    /// the region whose xy it contains, edges included) in Vanilla's order.
    /// `pick` names the bodies of a system to test, one system after
    /// another; `accept` tests them on several threads. The first accepted
    /// body ends the search.
    fn search_systems<T: Send + Sync>(&self, min: [i32; 2], max: [i32; 2], mut pick: impl FnMut(&CelestialChunk, CelestialCoord) -> Option<T>,
        accept: impl Fn(&CelestialChunk, &T) -> Result<Option<CelestialCoord>> + Sync) -> Result<Option<CelestialCoord>> {
        /// Chunks held at a time.
        const BATCH: usize = 16;
        if max[0] <= min[0] || max[1] <= min[1] { return Ok(None); }
        let lo = self.chunk_index_for(min);
        let hi = self.chunk_index_for([max[0] - 1, max[1] - 1]);
        let indexes: Vec<[i32; 2]> = (lo[0]..=hi[0]).flat_map(|x| (lo[1]..=hi[1]).map(move |y| [x, y])).collect();
        for batch in indexes.chunks(BATCH) {
            let chunks = super::parallel::map(batch.len(), 1, |i| self.draft_chunk(batch[i])).into_iter().collect::<Result<Vec<_>>>()?;
            let mut candidates = Vec::new();
            for chunk in &chunks {
                for location in chunk.system_parameters.keys() {
                    if !(min[0]..=max[0]).contains(&location[0]) || !(min[1]..=max[1]).contains(&location[1]) { continue; }
                    if let Some(candidate) = pick(chunk, CelestialCoord::system(*location)) { candidates.push((chunk, candidate)); }
                }
            }
            for accepted in super::parallel::map(candidates.len(), 1, |i| accept(candidates[i].0, &candidates[i].1)) {
                if let Some(found) = accepted? { return Ok(Some(found)); }
            }
        }
        Ok(None)
    }

    /// `scanSystems`, whole chunks.
    #[cfg(test)]
    pub fn scan_systems(&self, min: [i32; 2], max: [i32; 2]) -> Result<Vec<CelestialCoord>> {
        let mut systems = Vec::new();
        self.search_systems(min, max, |_, system| { systems.push(system); None::<()> }, |_, _| Ok(None))?;
        Ok(systems)
    }

    /// `findRandomWorld(tries, trySpatialRange, filter, seed)`.
    fn find_random_world(&self, tries: u32, range: i32, seed: Option<u64>,
        filter: impl Fn(&CelestialChunk, CelestialCoord) -> Result<bool> + Sync) -> Result<Option<CelestialCoord>> {
        let mut rng = RandomSource::new(seed.unwrap_or_else(random::process_u64));
        let [lo, hi] = self.xy_coord_range;
        for _ in 0..tries {
            // `Vec2I(randInt(x...), randInt(y...))`: Vanilla (MSVC) evaluates call arguments right to left, so the last argument draws first.
            let y = rng.i64_range(lo as i64, hi as i64) as i32;
            let x = rng.i64_range(lo as i64, hi as i64) as i32;
            let min = [x - range / 2, y - range / 2];
            let max = [x + range / 2, y + range / 2];
            let found = self.search_systems(min, max, |chunk, system| {
                let children = chunk.children(system);
                if children.is_empty() { return None; }
                let mut world = children[rng.u64_range(0, children.len() as u64 - 1) as usize];
                let satellites = chunk.children(world);
                if !satellites.is_empty() && rng.bool() {
                    world = satellites[rng.u64_range(0, satellites.len() as u64 - 1) as usize];
                }
                Some(world)
            }, |chunk, &world| Ok(filter(chunk, world)?.then_some(world)))?;
            if found.is_some() { return Ok(found); }
        }
        Ok(None)
    }

    /// `CommandProcessor::warpRandom`: a planet or moon whose visitable
    /// typeName matches, searched in random 2x2 regions that double in size
    /// until the size passes 1024.
    pub fn random_world_of_type(&self, type_name: &str) -> Result<Option<CelestialCoord>> {
        let mut rng = RandomSource::new(random::process_u64());
        let mut size = [2i64, 2i64];
        loop {
            let min = [rng.i32(), rng.i32()];
            let max = [(min[0] as i64 + size[0]).min(i32::MAX as i64) as i32, (min[1] as i64 + size[1]).min(i32::MAX as i64) as i32];
            let target = self.search_systems(min, max, |_, system| Some(system), |chunk, &system| {
                for planet in chunk.children(system) {
                    for body in std::iter::once(planet).chain(chunk.children(planet)) {
                        if self.visitable(chunk, body)?.is_some_and(|v| v["typeName"].as_str() == Some(type_name)) { return Ok(Some(body)); }
                    }
                }
                Ok(None)
            })?;
            if target.is_some() { return Ok(target); }
            if ((size[0] * size[0] + size[1] * size[1]) as f64).sqrt() > 1024.0 { return Ok(None); }
            size = [size[0] * 2, size[1] * 2];
        }
    }

    /// `UniverseServer::nextStarterWorld`: `defaultWorldCoordinate`, else
    /// `findRandomWorld` with `findStarterWorldParameters` (starterWorld
    /// filter plus every requiredSystemWorlds filter met by some body of the
    /// same system).
    pub fn find_starter_world(&self, seed: Option<u64>) -> Result<Option<CelestialCoord>> {
        let config = self.root.assets().read_json("/universe_server.config")?;
        if let Some(coordinate) = config.get("defaultWorldCoordinate").and_then(JsonValue::as_str).filter(|s| !s.is_empty()) {
            return CelestialCoord::parse(coordinate).map(Some);
        }
        let find = config.get("findStarterWorldParameters").context("universe_server.config findStarterWorldParameters")?;
        let tries = find.get("tries").and_then(JsonValue::as_u64).unwrap_or(0) as u32;
        let range = find.get("range").and_then(JsonValue::as_i64).unwrap_or(0) as i32;
        let starter = find.get("starterWorld").cloned().unwrap_or(JsonValue::Null);
        let required = find.get("requiredSystemWorlds").and_then(JsonValue::as_array).cloned().unwrap_or_default();
        let filter_world = |chunk: &CelestialChunk, c: CelestialCoord, filter: &JsonValue| -> Result<bool> {
            let Some(visitable) = self.visitable(chunk, c)? else { return Ok(false); };
            let kind = str_of(&visitable, "type");
            for (key, field, want) in [("terrestrialBiome", "primaryBiome", "TerrestrialWorldParameters"),
                ("terrestrialSize", "sizeName", "TerrestrialWorldParameters"),
                ("floatingDungeon", "primaryDungeon", "FloatingDungeonWorldParameters")] {
                if let Some(value) = filter.get(key).and_then(JsonValue::as_str) {
                    if kind != want || str_of(&visitable, field) != value { return Ok(false); }
                }
            }
            Ok(true)
        };
        tracing::info!("Searching for new randomized starter world");
        let found = self.find_random_world(tries, range, seed, |chunk, c| {
            if !filter_world(chunk, c, &starter)? { return Ok(false); }
            let mut all = Vec::new();
            for planet in chunk.children(CelestialCoord::system(c.location)) {
                all.push(planet);
                all.extend(chunk.children(planet));
            }
            for requirement in &required {
                let mut found = false;
                for &world in &all { if filter_world(chunk, world, requirement)? { found = true; break; } }
                if !found { return Ok(false); }
            }
            Ok(true)
        })?;
        match found {
            Some(c) => tracing::info!(coordinate = %c, "UniverseServer: Found randomized starter world"),
            None => tracing::error!("UniverseServer: Could not find randomized starter world!"),
        }
        Ok(found)
    }

    /// `CelestialMasterDatabase::produceChunk`.
    pub fn produce_chunk(&self, index: [i32; 2]) -> Result<CelestialChunk> {
        let mut chunk = self.outline_chunk(index)?;
        self.fill_visitables(&mut chunk)?;
        Ok(chunk)
    }

    /// `produceChunk` without the bodies' visitable parameters.
    fn outline_chunk(&self, index: [i32; 2]) -> Result<CelestialChunk> {
        let mut chunk = CelestialChunk { chunk_index: index, ..Default::default() };
        let mut rng = RandomSource::new(random::static_u64(&[StaticPart::I32(index[0]), StaticPart::I32(index[1]), StaticPart::Str("ChunkIndexMix")]));
        let c = self.chunk_size;
        let mut locations = Vec::new();
        for x in index[0] * c..(index[0] + 1) * c {
            for y in index[1] * c..(index[1] + 1) * c {
                if rng.f32() < self.system_probability {
                    let z = rng.i32().wrapping_rem(self.z_coord_range[1] - self.z_coord_range[0]) + self.z_coord_range[0];
                    locations.push([x, y, z]);
                }
            }
        }
        let mut candidates = Vec::new();
        for location in locations {
            if let Some((parameters, planets)) = self.produce_system(&mut rng, location)? {
                let magnitude = parameters.parameters.get("magnitude").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                chunk.system_parameters.insert(location, parameters);
                chunk.system_objects.insert(location, planets);
                if magnitude >= self.minimum_constellation_magnitude { candidates.push([location[0], location[1]]); }
            }
        }
        chunk.constellations = self.produce_constellations(&mut rng, &candidates);
        Ok(chunk)
    }

    fn fill_visitables(&self, chunk: &mut CelestialChunk) -> Result<()> {
        let mut bodies: Vec<&mut CelestialParameters> = chunk.system_parameters.values_mut().collect();
        for planets in chunk.system_objects.values_mut() {
            for planet in planets.values_mut() {
                bodies.push(&mut planet.parameters);
                bodies.extend(planet.satellites.values_mut());
            }
        }
        super::parallel::try_for_each(bodies, |body| body.fill_visitable(&self.root))
    }

    fn orbit_region<'a>(regions: &'a [OrbitRegion], orbit: i32) -> Option<&'a OrbitRegion> {
        regions.iter().find(|r| orbit >= r.orbit_range[0] && orbit <= r.orbit_range[1])
    }

    /// `CelestialMasterDatabase::produceSystem`.
    fn produce_system(&self, rng: &mut RandomSource, location: [i32; 3]) -> Result<Option<(CelestialParameters, BTreeMap<i32, CelestialPlanet>)>> {
        let selector = self.system_type_perlin.get2(location[0] as f64, location[1] as f64) as f32;
        let type_name = binned_choice(&self.system_type_bins, selector);
        if type_name.is_empty() { return Ok(None); }
        let system_type = self.system_types.get(&type_name).with_context(|| format!("unknown systemType '{type_name}'"))?;
        let system_seed = rng.u64();
        let prefix = pool_select(&self.system_prefix_names, rng);
        let mid = pool_select(&self.system_names, rng);
        let suffix = pool_select(&self.system_suffix_names, rng);
        let mut system_name = format!("{prefix} {mid} {suffix}").trim().to_owned();
        system_name = system_name.replace("<onedigit>", &format!("{:01}", rng.u32() % 10));
        system_name = system_name.replace("<twodigit>", &format!("{:02}", rng.u32() % 100));
        system_name = system_name.replace("<threedigit>", &format!("{:03}", rng.u32() % 1000));
        system_name = system_name.replace("<fourdigit>", &format!("{:04}", rng.u32() % 10000));
        let variation = rand_value_from(rng, &system_type.variations);
        let system_parameters = CelestialParameters::deferred(CelestialCoord::system(location), system_seed, system_name.clone(),
            json_merge(system_type.base.clone(), variation))?;

        let mut planetary_orbits = Vec::new();
        for orbit in 1..=self.planet_orbital_levels {
            if let Some(region) = Self::orbit_region(&system_type.orbit_regions, orbit) {
                if rng.f32() <= region.body_probability { planetary_orbits.push(orbit); }
            }
        }
        let mut planets = BTreeMap::new();
        for (index, orbit) in planetary_orbits.iter().copied().enumerate() {
            let region = Self::orbit_region(&system_type.orbit_regions, orbit).context("orbit region disappeared")?;
            let planetary_type_name = pool_select(&region.planetary_types, rng);
            let Some(planetary_type) = self.planetary_types.get(&planetary_type_name) else { continue };
            let variation = rand_value_from(rng, &planetary_type.variations);
            let planetary_parameters = json_merge(planetary_type.base.clone(), variation);
            let planet_coordinate = CelestialCoord { location, planet: orbit, satellite: 0 };
            let planetary_seed = rng.u64();
            let planetary_name = format!("{system_name} {}", self.planetary_suffixes.get(index).context("planetarySuffixes too short")?);
            let planet_parameters = CelestialParameters::deferred(planet_coordinate, planetary_seed, planetary_name.clone(), planetary_parameters)?;

            let mut satellite_orbits = Vec::new();
            for satellite_orbit in 1..=self.satellite_orbital_levels {
                if (satellite_orbits.len() as u64) < planetary_type.max_satellite_count && rng.f32() < planetary_type.satellite_probability {
                    satellite_orbits.push(satellite_orbit);
                }
            }
            let mut satellites = BTreeMap::new();
            for (satellite_index, satellite_orbit) in satellite_orbits.into_iter().enumerate() {
                let satellite_type_name = pool_select(&region.satellite_types, rng);
                let Some(satellite_type) = self.satellite_types.get(&satellite_type_name) else { continue };
                let variation = rand_value_from(rng, &satellite_type.variations);
                let orbit_list = satellite_type.orbit_parameters.get(&region.name).and_then(JsonValue::as_array).cloned().unwrap_or_default();
                let orbit_variation = rand_value_from(rng, &orbit_list);
                let satellite_parameters = json_merge(json_merge(satellite_type.base.clone(), variation), orbit_variation);
                let satellite_coordinate = CelestialCoord { location, planet: orbit, satellite: satellite_orbit };
                let satellite_seed = rng.u64();
                let satellite_name = format!("{planetary_name} {}", self.satellite_suffixes.get(satellite_index).context("satelliteSuffixes too short")?);
                satellites.insert(satellite_orbit, CelestialParameters::deferred(satellite_coordinate, satellite_seed, satellite_name, satellite_parameters)?);
            }
            planets.insert(orbit, CelestialPlanet { parameters: planet_parameters, satellites });
        }
        Ok(Some((system_parameters, planets)))
    }

    /// `CelestialMasterDatabase::produceConstellations`.
    fn produce_constellations(&self, rng: &mut RandomSource, candidates: &[[i32; 2]]) -> Vec<Constellation> {
        let mut constellations = Vec::new();
        if !(rng.f32() < self.constellation_probability && candidates.len() > 2) { return constellations; }
        let [lo, hi] = self.constellation_line_count_range;
        let target = rng.u64_range(lo, hi.max(lo)) as usize;
        let mut points: BTreeSet<[i32; 2]> = BTreeSet::new();
        let mut lines: BTreeSet<([i32; 2], [i32; 2])> = BTreeSet::new();
        let mut tries = 0u64;
        while lines.len() < target {
            tries += 1;
            if tries > self.constellation_max_tries { break; }
            let start = if points.is_empty() { rand_value_from(rng, candidates) } else {
                let list: Vec<[i32; 2]> = points.iter().copied().collect();
                rand_value_from(rng, &list)
            };
            let end = rand_value_from(rng, candidates);
            if start == end { continue; }
            if lines.contains(&(start, end)) || lines.contains(&(end, start)) { continue; }
            let proposed = LineD::from((start, end));
            let length = proposed.length();
            if length > self.maximum_constellation_line_length as f64 { continue; }
            if length < self.minimum_constellation_line_length as f64 { continue; }
            let closeness = self.minimum_constellation_line_closeness as f64;
            let mut valid = true;
            for line in &lines {
                let existing = LineD::from(*line);
                if let Some(point) = proposed.intersection(&existing) {
                    let rounded = [point[0].round() as i32, point[1].round() as i32];
                    if rounded != start && rounded != end { valid = false; break; }
                }
                if start != line.0 && start != line.1 && existing.distance_to(proposed.a) < closeness { valid = false; break; }
                if end != line.0 && end != line.1 && existing.distance_to(proposed.b) < closeness { valid = false; break; }
            }
            if valid {
                lines.insert((start, end));
                points.insert(start);
                points.insert(end);
            }
        }
        if lines.len() > 1 { constellations.push(lines.into_iter().collect()); }
        constellations
    }
}

/// `binnedChoiceFromJson(bins, target, "")`.
fn binned_choice(bins: &JsonValue, target: f32) -> String {
    let mut entries: Vec<(f32, &JsonValue)> = bins.as_array().map(|a| a.iter().filter_map(|p| Some((p.get(0)?.as_f64()? as f32, p.get(1)?))).collect()).unwrap_or_default();
    entries.sort_by(|a, b| b.0.total_cmp(&a.0));
    entries.into_iter().find(|(t, _)| *t <= target).and_then(|(_, v)| v.as_str().map(str::to_owned)).unwrap_or_default()
}

/// `Line2D` subset used by constellations.
#[derive(Clone, Copy)]
struct LineD { a: [f64; 2], b: [f64; 2] }

impl From<([i32; 2], [i32; 2])> for LineD {
    fn from((a, b): ([i32; 2], [i32; 2])) -> Self { Self { a: [a[0] as f64, a[1] as f64], b: [b[0] as f64, b[1] as f64] } }
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 { a[0] * b[1] - a[1] * b[0] }
fn near_zero(x: f64) -> bool { x.abs() <= f64::MIN_POSITIVE * 2.0 }
fn lex_ge(a: [f64; 2], b: [f64; 2]) -> bool { a.partial_cmp(&b).is_some_and(|o| o != std::cmp::Ordering::Less) }
fn lex_le(a: [f64; 2], b: [f64; 2]) -> bool { a.partial_cmp(&b).is_some_and(|o| o != std::cmp::Ordering::Greater) }

impl LineD {
    fn diff(&self) -> [f64; 2] { [self.b[0] - self.a[0], self.b[1] - self.a[1]] }
    fn length(&self) -> f64 { let d = self.diff(); (d[0] * d[0] + d[1] * d[1]).sqrt() }

    /// `Line::intersection(line2, false)`: the intersection point when the
    /// finite segments meet.
    fn intersection(&self, other: &LineD) -> Option<[f64; 2]> {
        let (a, b, c, d) = (self.a, self.b, other.a, other.b);
        let ab = self.diff();
        let cd = other.diff();
        let denom = cross(ab, cd);
        let x_numer = cross(a, b) * cd[0] - cross(c, d) * ab[0];
        let y_numer = cross(a, b) * cd[1] - cross(c, d) * ab[1];
        if near_zero(denom) {
            if near_zero(x_numer) && near_zero(y_numer) {
                let intersects = (lex_ge(a, c) && lex_le(a, d)) || (lex_ge(c, a) && lex_le(c, b));
                return intersects.then(|| if a.partial_cmp(&c) == Some(std::cmp::Ordering::Less) { c } else { a });
            }
            return None;
        }
        let ca = [c[0] - a[0], c[1] - a[1]];
        let ta = cross(ca, cd) / denom;
        let tb = cross(ca, ab) / denom;
        ((0.0..=1.0).contains(&ta) && (0.0..=1.0).contains(&tb)).then(|| [ta * (b[0] - a[0]) + a[0], ta * (b[1] - a[1]) + a[1]])
    }

    /// `Line::distanceTo(point)` (projection clamped to the segment).
    fn distance_to(&self, p: [f64; 2]) -> f64 {
        let d = self.diff();
        let t = (((p[0] - self.a[0]) * d[0] + (p[1] - self.a[1]) * d[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0.0, 1.0);
        let e = [self.a[0] + d[0] * t, self.a[1] + d[1] * t];
        ((p[0] - e[0]).powi(2) + (p[1] - e[1]).powi(2)).sqrt()
    }
}

/// Vanilla `generateAsteroidsWorldParameters(seed)` as its diskStore.
pub fn asteroids_world_parameters(root: &RustRoot, seed: u64) -> Result<JsonValue> {
    let config = root.assets().read_json("/asteroids_worlds.config")?;
    let pair = |k: &str| -> Result<[f32; 2]> {
        let a = config.get(k).and_then(JsonValue::as_array).filter(|a| a.len() == 2).with_context(|| format!("asteroids_worlds.config {k}"))?;
        Ok([a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32])
    };
    let threat = pair("threatRange")?;
    let gravity = pair("gravityRange")?;
    let s = |k: &str| config.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    Ok(json!({
        "type": "AsteroidsWorldParameters",
        "typeName": "asteroids",
        "threatLevel": (random::static_f64(&[StaticPart::U64(seed), StaticPart::Str("ThreatLevel")]) * (threat[1] - threat[0]) as f64 + threat[0] as f64) as f32,
        "worldSize": config.get("worldSize").cloned().context("asteroids worldSize")?,
        "gravity": random::static_f32_range(gravity[0], gravity[1], &[StaticPart::U64(seed), StaticPart::Str("WorldGravity")]),
        "airless": true,
        "weatherPool": [],
        "environmentStatusEffects": config.get("environmentStatusEffects").cloned().unwrap_or_else(|| json!([])),
        "overrideTech": config.get("overrideTech").cloned().unwrap_or(JsonValue::Null),
        "globalDirectives": config.get("globalDirectives").cloned().unwrap_or(JsonValue::Null),
        "beamUpRule": s("beamUpRule").unwrap_or_else(|| "Surface".to_owned()),
        "disableDeathDrops": config.get("disableDeathDrops").and_then(JsonValue::as_bool).unwrap_or(false),
        "terraformed": false,
        "worldEdgeForceRegions": s("worldEdgeForceRegions").unwrap_or_else(|| "TopAndBottom".to_owned()),
        "asteroidTopLevel": config.get("asteroidsTop").and_then(JsonValue::as_i64).context("asteroidsTop")?,
        "asteroidBottomLevel": config.get("asteroidsBottom").and_then(JsonValue::as_i64).context("asteroidsBottom")?,
        "blendSize": config.get("blendSize").and_then(JsonValue::as_f64).context("blendSize")?,
        "asteroidBiome": s("biome").context("asteroids biome")?,
        "ambientLightLevel": config.get("ambientLightLevel").cloned().context("ambientLightLevel")?,
    }))
}

// --- netStoreVisitableWorldParameters from the diskStore JSON ---

fn get<'a>(v: &'a JsonValue, k: &str) -> &'a JsonValue { v.get(k).unwrap_or(&JsonValue::Null) }
fn f32_of(v: &JsonValue, k: &str) -> f32 { get(v, k).as_f64().unwrap_or(0.0) as f32 }
fn i32_of(v: &JsonValue, k: &str) -> i32 { get(v, k).as_f64().unwrap_or(0.0) as i32 }
fn str_of<'a>(v: &'a JsonValue, k: &str) -> &'a str { get(v, k).as_str().unwrap_or("") }

fn write_string_list(w: &mut DataWriter, v: &JsonValue) {
    let list: Vec<&str> = v.as_array().map(|a| a.iter().filter_map(JsonValue::as_str).collect()).unwrap_or_default();
    w.write_vlq_u64(list.len() as u64);
    for s in list { w.write_string(s); }
}

fn write_maybe_string_list(w: &mut DataWriter, v: &JsonValue) {
    w.write_bool(!v.is_null());
    if !v.is_null() { write_string_list(w, v); }
}

fn write_maybe_string(w: &mut DataWriter, v: &JsonValue) {
    match v.as_str() { Some(s) => { w.write_bool(true); w.write_string(s); } None => w.write_bool(false) }
}

/// `Color` DataStream form: `toRgbaF()` (Vec4F) of `jsonToColor`.
fn write_color(w: &mut DataWriter, v: &JsonValue) -> Result<()> {
    let rgba: [u8; 4] = match v {
        JsonValue::Array(a) if a.len() == 3 || a.len() == 4 => {
            let c = |i: usize| a.get(i).and_then(JsonValue::as_f64).unwrap_or(255.0).clamp(0.0, 255.0) as u8;
            [c(0), c(1), c(2), if a.len() == 4 { c(3) } else { 255 }]
        }
        JsonValue::String(hex) => {
            let h = hex.trim_start_matches('#');
            let byte = |i: usize| u8::from_str_radix(h.get(i * 2..i * 2 + 2).unwrap_or("ff"), 16).unwrap_or(255);
            if h.len() != 6 && h.len() != 8 { bail!("unsupported color string '{hex}'"); }
            [byte(0), byte(1), byte(2), if h.len() == 8 { byte(3) } else { 255 }]
        }
        other => bail!("Json of type {other} cannot be converted to color"),
    };
    for c in rgba { w.write_f32(c as f32 / 255.0); }
    Ok(())
}

fn beam_up_rule(name: &str) -> Result<u8> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "nowhere" => 0, "surface" => 1, "anywhere" => 2, "anywherewithwarning" => 3,
        other => bail!("unknown BeamUpRule '{other}'"),
    })
}

fn edge_force_regions(name: &str) -> Result<u8> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "none" => 0, "top" => 1, "bottom" => 2, "topandbottom" => 3,
        other => bail!("unknown WorldEdgeForceRegionType '{other}'"),
    })
}

/// `WeightedPool<String>::items()` (accepts `[w, item]` or `{weight, item}`).
fn write_weather_pool(w: &mut DataWriter, v: &JsonValue) {
    let items: Vec<(f64, &str)> = v.as_array().map(|a| a.iter().filter_map(|e| {
        if let Some(pair) = e.as_array() { Some((pair.first()?.as_f64()?, pair.get(1)?.as_str()?)) }
        else { Some((e.get("weight")?.as_f64()?, e.get("item")?.as_str()?)) }
    }).collect()).unwrap_or_default();
    w.write_vlq_u64(items.len() as u64);
    for (weight, item) in items { w.write_f64(weight); w.write_string(item); }
}

fn write_vec2u(w: &mut DataWriter, v: &JsonValue) {
    let a = v.as_array();
    for i in 0..2 { w.write_u32(a.and_then(|a| a.get(i)).and_then(JsonValue::as_u64).unwrap_or(0) as u32); }
}

fn write_visitable_base(w: &mut DataWriter, v: &JsonValue) -> Result<()> {
    w.write_string(str_of(v, "typeName"));
    w.write_f32(f32_of(v, "threatLevel"));
    write_vec2u(w, get(v, "worldSize"));
    w.write_f32(f32_of(v, "gravity"));
    w.write_bool(get(v, "airless").as_bool().unwrap_or(false));
    write_weather_pool(w, get(v, "weatherPool"));
    write_string_list(w, get(v, "environmentStatusEffects"));
    write_maybe_string_list(w, get(v, "overrideTech"));
    write_maybe_string_list(w, get(v, "globalDirectives"));
    w.write_u8(beam_up_rule(v.get("beamUpRule").and_then(JsonValue::as_str).unwrap_or("Surface"))?);
    w.write_bool(get(v, "disableDeathDrops").as_bool().unwrap_or(false));
    w.write_bool(get(v, "terraformed").as_bool().unwrap_or(false));
    w.write_u8(edge_force_regions(v.get("worldEdgeForceRegions").and_then(JsonValue::as_str).unwrap_or("None"))?);
    Ok(())
}

fn write_region(w: &mut DataWriter, r: &JsonValue) {
    for k in ["biome", "blockSelector", "fgCaveSelector", "bgCaveSelector", "fgOreSelector", "bgOreSelector", "subBlockSelector"] {
        w.write_string(str_of(r, k));
    }
    w.write_u8(get(r, "caveLiquid").as_u64().unwrap_or(0) as u8);
    w.write_f32(f32_of(r, "caveLiquidSeedDensity"));
    w.write_u8(get(r, "oceanLiquid").as_u64().unwrap_or(0) as u8);
    w.write_i32(i32_of(r, "oceanLiquidLevel"));
    w.write_bool(get(r, "encloseLiquids").as_bool().unwrap_or(false));
    w.write_bool(get(r, "fillMicrodungeons").as_bool().unwrap_or(false));
}

fn write_regions(w: &mut DataWriter, v: &JsonValue) {
    let list = v.as_array().cloned().unwrap_or_default();
    w.write_vlq_u64(list.len() as u64);
    for r in &list { write_region(w, r); }
}

fn write_vec2f(w: &mut DataWriter, v: &JsonValue) {
    let a = v.as_array();
    for i in 0..2 { w.write_f32(a.and_then(|a| a.get(i)).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32); }
}

/// A missing layer is a default-constructed `TerrestrialLayer`.
fn write_layer(w: &mut DataWriter, l: &JsonValue) {
    w.write_i32(i32_of(l, "layerMinHeight"));
    w.write_i32(i32_of(l, "layerBaseHeight"));
    write_string_list(w, get(l, "dungeons"));
    w.write_i32(i32_of(l, "dungeonXVariance"));
    write_region(w, get(l, "primaryRegion"));
    write_region(w, get(l, "primarySubRegion"));
    write_regions(w, get(l, "secondaryRegions"));
    write_regions(w, get(l, "secondarySubRegions"));
    write_vec2f(w, get(l, "secondaryRegionSizeRange"));
    write_vec2f(w, get(l, "subRegionSizeRange"));
}

/// `SkyColoring` DataStream form.
fn write_sky_coloring(w: &mut DataWriter, v: &JsonValue) -> Result<()> {
    let color = |w: &mut DataWriter, k: &str| -> Result<()> {
        let c = get(v, k);
        if c.is_null() { for _ in 0..4 { w.write_f32(0.0); } Ok(()) } else { write_color(w, c) }
    };
    color(w, "mainColor")?;
    for k in ["morningColors", "dayColors", "eveningColors", "nightColors"] {
        let pair = get(v, k).as_array().cloned().unwrap_or_default();
        for i in 0..2 {
            match pair.get(i) { Some(c) => write_color(w, c)?, None => for _ in 0..4 { w.write_f32(0.0); } }
        }
    }
    for k in ["morningLightColor", "dayLightColor", "eveningLightColor", "nightLightColor"] { color(w, k)?; }
    Ok(())
}

/// `netStoreVisitableWorldParameters` from `diskStoreVisitableWorldParameters`.
pub fn net_store_visitable(v: &JsonValue) -> Result<Vec<u8>> {
    let mut w = DataWriter::new();
    match str_of(v, "type") {
        "TerrestrialWorldParameters" => {
            w.write_u8(0);
            write_visitable_base(&mut w, v)?;
            w.write_string(str_of(v, "primaryBiome"));
            w.write_u8(get(v, "surfaceLiquid").as_u64().unwrap_or(0) as u8);
            w.write_string(str_of(v, "sizeName"));
            w.write_f32(f32_of(v, "hueShift"));
            write_sky_coloring(&mut w, get(v, "skyColoring"))?;
            w.write_f32(f32_of(v, "dayLength"));
            w.write_f32(f32_of(v, "blendSize"));
            w.write_json(get(v, "blockNoise"))?;
            w.write_json(get(v, "blendNoise"))?;
            for k in ["spaceLayer", "atmosphereLayer", "surfaceLayer", "subsurfaceLayer"] { write_layer(&mut w, get(v, k)); }
            let underground = get(v, "undergroundLayers").as_array().cloned().unwrap_or_default();
            w.write_vlq_u64(underground.len() as u64);
            for l in &underground { write_layer(&mut w, l); }
            write_layer(&mut w, get(v, "coreLayer"));
        }
        "AsteroidsWorldParameters" => {
            w.write_u8(1);
            write_visitable_base(&mut w, v)?;
            w.write_i32(i32_of(v, "asteroidTopLevel"));
            w.write_i32(i32_of(v, "asteroidBottomLevel"));
            w.write_f32(f32_of(v, "blendSize"));
            w.write_string(str_of(v, "asteroidBiome"));
            write_color(&mut w, get(v, "ambientLightLevel"))?;
        }
        "FloatingDungeonWorldParameters" => {
            w.write_u8(2);
            write_visitable_base(&mut w, v)?;
            w.write_i32(i32_of(v, "dungeonBaseHeight"));
            w.write_i32(i32_of(v, "dungeonSurfaceHeight"));
            w.write_i32(i32_of(v, "dungeonUndergroundLevel"));
            w.write_string(str_of(v, "primaryDungeon"));
            write_maybe_string(&mut w, get(v, "biome"));
            write_color(&mut w, get(v, "ambientLightLevel"))?;
            for k in ["dayMusicTrack", "nightMusicTrack", "dayAmbientNoises", "nightAmbientNoises"] { write_maybe_string(&mut w, get(v, k)); }
        }
        other => bail!("unknown VisitableWorldParameters type '{other}'"),
    }
    Ok(w.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    fn root() -> Arc<RustRoot> {
        let path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[path], AssetDatabaseOptions::default()).unwrap());
        Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap())
    }

    /// A produced chunk is deterministic, has visitable planets, encodes, and
    /// answers chunk and system requests.
    /// `/warprandom garden` finds a garden body.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn random_world_of_type_finds_a_garden() {
        let db = CelestialMasterDatabase::new(root()).unwrap();
        let started = std::time::Instant::now();
        let found = db.random_world_of_type("garden").unwrap().expect("a garden world");
        let v = db.parameters(found).unwrap().unwrap().visitable.unwrap();
        eprintln!("garden at {found} in {:?}", started.elapsed());
        assert_eq!(v["typeName"], "garden");
    }

    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn produce_chunk_is_deterministic_and_encodes() {
        let db = CelestialMasterDatabase::new(root()).unwrap();
        let started = std::time::Instant::now();
        let chunk = db.chunk(db.chunk_index_for([17, 29])).unwrap();
        eprintln!("chunk {:?}: {} systems in {:?}", chunk.chunk_index, chunk.system_parameters.len(), started.elapsed());
        for (location, system) in &chunk.system_parameters {
            let planets = &chunk.system_objects[location];
            eprintln!("  {location:?} {:?} type={} planets={:?}", system.name, system.parameters["typeName"], planets.keys().collect::<Vec<_>>());
        }
        let terrestrial = chunk.system_objects.values().flat_map(|p| p.values()).filter(|p| p.parameters.visitable.is_some()).count();
        assert!(terrestrial > 0, "visitable planets generated");
        let again = db.produce_chunk(chunk.chunk_index).unwrap();
        assert_eq!(*chunk, again, "deterministic");
        // universe.chunks store round trip (CelestialChunk toJson / Json ctor).
        let json = serde_json::to_vec(&chunk.to_json()).unwrap();
        let restored = CelestialChunk::from_json(&serde_json::from_slice(&json).unwrap()).unwrap();
        assert_eq!(restored, *chunk, "stored chunk loads back unchanged ({} bytes)", json.len());
        let mut w = DataWriter::new();
        chunk.write(&mut w, false).unwrap();
        eprintln!("chunk wire {} bytes", w.into_inner().len());
        // Request/response round: one chunk, one system, one empty location.
        let system = *chunk.system_parameters.keys().next().unwrap();
        let mut request = DataWriter::new();
        request.write_vlq_u64(3);
        request.write_u8(1); request.write_i32(chunk.chunk_index[0]); request.write_i32(chunk.chunk_index[1]);
        request.write_u8(2); for v in system { request.write_i32(v); }
        request.write_u8(2); for v in [1, 1, 1] { request.write_i32(v); }
        let requests = decode_requests(&request.into_inner()).unwrap();
        assert_eq!(requests[1], CelestialRequest::System(system));
        let response = db.response_packet(&requests).unwrap();
        let mut r = crate::network::protocol::data_stream::DataReader::new(&response);
        assert_eq!(r.read_length().unwrap(), 3);
        assert_eq!(r.read_u8().unwrap(), 1);
        assert_eq!([r.read_i32().unwrap(), r.read_i32().unwrap()], chunk.chunk_index);
        eprintln!("response {} bytes", response.len());
        // Every visitable body encodes.
        for planet in chunk.system_objects.values().flat_map(|p| p.values()) {
            for body in std::iter::once(&planet.parameters).chain(planet.satellites.values()) {
                if let Some(v) = &body.visitable { net_store_visitable(v).unwrap_or_else(|e| panic!("{}: {e:#}", body.name)); }
            }
        }
    }
    /// Speed and result of the starter World search for fixed seeds. The
    /// found bodies must not change with optimisations.
    #[test]
    #[ignore = "benchmark; requires FLUX_TEST_ASSETS"]
    fn starter_search_benchmark() {
        let root = root();
        for seed in 1u64..=12 {
            let mut db = CelestialMasterDatabase::new(root.clone()).unwrap();
            let directory = std::env::temp_dir().join(format!("flux-starter-bench-{}-{seed}", crate::runtime::process_id()));
            db.storage = std::env::var_os("FLUX_BENCH_STORE").map(|_| directory.clone());
            let started = std::time::Instant::now();
            let found = db.find_starter_world(Some(seed)).unwrap();
            let elapsed = started.elapsed();
            let _ = std::fs::remove_dir_all(&directory);
            eprintln!("BENCH seed {seed}: {} in {elapsed:?}", found.unwrap());
        }
    }
}

#[cfg(test)]
mod vanilla_reference_tests {
    use super::*;

    /// Coordinates taken from Vanilla server saves (`<x>_<y>_<z>_<planet>[_<sat>].world`):
    /// the generated universe must hold these exact systems and bodies.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn vanilla_saved_coordinates_exist() {
        let path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(crate::assets::AssetDatabase::discover(&[path], crate::assets::AssetDatabaseOptions::default()).unwrap());
        let db = CelestialMasterDatabase::new(Arc::new(RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap())).unwrap();
        // (location, planet, satellite, name, seed, dayLength, hueShift) from the saved Vanilla World metadata.
        for (location, planet, satellite, name, seed, day_length, hue_shift) in [
            ([355568916, 866549631, -214591925], 6, 2, "Graros Beta ^green;III^white; ^white;- ^yellow;a^white;", 13_619_213_291_486_911_840u64, 754.6744995117188f64, -5.0f64),
            ([370321524, -427688776, -216844235], 10, 0, "Korvin Prime ^green;VI^white;", 635_665_404_786_401_972, 868.564697265625, -20.0),
        ] {
            let chunk = db.chunk(db.chunk_index_for([location[0], location[1]])).unwrap();
            let near: Vec<_> = chunk.system_parameters.keys().filter(|l| l[0] == location[0] && l[1] == location[1]).collect();
            eprintln!("chunk {:?}: systems at that xy {near:?}", chunk.chunk_index);
            let system = chunk.system_parameters.get(&location).unwrap_or_else(|| panic!("system {location:?} missing"));
            let planets = &chunk.system_objects[&location];
            eprintln!("  {} planets {:?}", system.name, planets.iter().map(|(o, p)| (o, p.parameters.name.clone(), p.satellites.keys().copied().collect::<Vec<_>>())).collect::<Vec<_>>());
            let body = planets.get(&planet).unwrap_or_else(|| panic!("planet {planet} missing"));
            let body = if satellite == 0 { &body.parameters } else { body.satellites.get(&satellite).unwrap_or_else(|| panic!("satellite {satellite} missing")) };
            let v = body.visitable.as_ref().expect("visitable");
            eprintln!("  body {} seed {} primary {} day {} hue {} liquid {} threat {} gravity {}", body.name, body.seed, v["primaryBiome"], v["dayLength"], v["hueShift"], v["surfaceLiquid"], v["threatLevel"], v["gravity"]);
            assert_eq!(body.name, name);
            assert_eq!(body.seed, seed);
            assert_eq!(v["primaryBiome"], "garden");
            assert_eq!(v["sizeName"], "small");
            assert_eq!(v["surfaceLiquid"], 1);
            assert!((v["dayLength"].as_f64().unwrap() - day_length).abs() < 1e-3, "dayLength {} vs Vanilla {day_length}", v["dayLength"]);
            assert!((v["hueShift"].as_f64().unwrap() - hue_shift).abs() < 1e-6, "hueShift {} vs Vanilla {hue_shift}", v["hueShift"]);
            assert!((v["threatLevel"].as_f64().unwrap() - 1.0).abs() < 1e-6 && (v["gravity"].as_f64().unwrap() - 80.0).abs() < 1e-3);
        }
    }
}
