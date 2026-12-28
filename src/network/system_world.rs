//! Vanilla `SystemWorldServer` client ships and the `UniverseServer` flight
//! loop (`clientFlyShip`, `flyShips`, `arriveShips`, `nextStarterWorld`,
//! `clientConnect` / `doDisconnection` system membership).
//!
//! One universe thread ticks at `SystemWorldTimestep` (1/20 s): ships move
//! through their systems, `SystemWorldUpdate` carries their net state to
//! every client in the same system, flights start (ship Sky `startFlying`)
//! and ships arrive (CelestialWorld created first, Sky `stopFlyingAt`, ship
//! coordinate / location and orbit warp action in the ClientContext).
//!
//! System objects (stations, anomalies) are the SystemWorld object stage.

use crate::network::protocol::data_stream::{DataReader, DataWriter};
use crate::network::protocol::{PacketGroup, PacketType};
use crate::network::warp::OrbitWarp;
use crate::session::{ConnectionId, SessionHub};
use crate::universe::system_world::{ClientShip, SystemConfig, SystemGeometry, SystemLocation, SystemObject, SystemObjectConfig, CelestialOrbit};
use crate::worldgen::random::{RandomSource, process_u64};
use crate::world::w2::service::W2Services;
use crate::worldgen::celestial_master::{CelestialCoord, CelestialMasterDatabase};
use anyhow::{Context, Result};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SYSTEM_WORLD_TIMESTEP: f32 = 1.0 / 20.0;

fn uuid_bytes(hex: &str) -> Result<[u8; 16]> {
    let mut out = [0u8; 16];
    anyhow::ensure!(hex.len() == 32, "invalid uuid '{hex}'");
    for (i, byte) in out.iter_mut().enumerate() { *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)?; }
    Ok(out)
}

/// `SystemWorldStartPacket(location, objectStores, shipStores, clientShip)`.
pub fn system_world_start(location: [i32; 3], objects: &[Vec<u8>], ships: &[Vec<u8>], uuid: &[u8; 16], ship_location: &SystemLocation) -> PacketGroup {
    let mut w = DataWriter::new();
    for v in location { w.write_i32(v); }
    w.write_vlq_u64(objects.len() as u64);
    for object in objects { w.write_bytes(object); }
    w.write_vlq_u64(ships.len() as u64);
    for ship in ships { w.write_bytes(ship); }
    w.write_raw(uuid);
    ship_location.write(&mut w);
    PacketGroup { packet_type: PacketType::SystemWorldStart, payload: w.into_inner() }
}

fn ship_create(store: &[u8]) -> PacketGroup {
    let mut w = DataWriter::new();
    w.write_bytes(store);
    PacketGroup { packet_type: PacketType::SystemShipCreate, payload: w.into_inner() }
}

fn ship_destroy(uuid: &[u8; 16]) -> PacketGroup {
    let mut w = DataWriter::new();
    w.write_raw(uuid);
    PacketGroup { packet_type: PacketType::SystemShipDestroy, payload: w.into_inner() }
}

/// `FlyShipPacket`: Vec3I system + SystemLocation.
pub fn decode_fly_ship(payload: &[u8]) -> Result<([i32; 3], SystemLocation)> {
    let mut r = DataReader::new(payload);
    let system = [r.read_i32()?, r.read_i32()?, r.read_i32()?];
    Ok((system, SystemLocation::read(&mut r)?))
}

/// The ship net elements last sent (systemLocation, destination, x, y).
#[derive(Clone, Copy, PartialEq)]
struct SentShip { location: SystemLocation, destination: SystemLocation, x: f32, y: f32 }

/// `SystemClientShip::writeNetState`: a full store the first time, then
/// the changed elements (1 systemLocation, 2 destination, 3 x, 4 y).
fn ship_net_update(ship: &ClientShip, sent: Option<SentShip>) -> Option<(Vec<u8>, SentShip)> {
    let now = SentShip { location: ship.location, destination: ship.destination, x: ship.position[0], y: ship.position[1] };
    let mut w = DataWriter::new();
    match sent {
        None => {
            w.write_bool(true);
            now.location.write(&mut w);
            now.destination.write(&mut w);
            w.write_f32(now.x);
            w.write_f32(now.y);
        }
        Some(previous) if previous == now => return None,
        Some(previous) => {
            w.write_bool(false);
            if previous.location != now.location { w.write_vlq_u64(1); now.location.write(&mut w); }
            if previous.destination != now.destination { w.write_vlq_u64(2); now.destination.write(&mut w); }
            if previous.x != now.x { w.write_vlq_u64(3); w.write_f32(now.x); }
            if previous.y != now.y { w.write_vlq_u64(4); w.write_f32(now.y); }
            w.write_vlq_u64(0);
        }
    }
    Some((w.into_inner(), now))
}

/// The object net elements last sent (x, y, orbit).
#[derive(Clone, Copy, PartialEq)]
struct SentObject { x: f32, y: f32, orbit: Option<CelestialOrbit> }

fn write_maybe_orbit(w: &mut DataWriter, orbit: &Option<CelestialOrbit>) {
    match orbit {
        None => w.write_bool(false),
        Some(o) => {
            w.write_bool(true);
            let mut body = DataWriter::new();
            SystemLocation::Orbit(*o).write(&mut body);
            w.write_raw(&body.into_inner()[1..]); // CelestialOrbit without the variant byte
        }
    }
}

/// `SystemObject::writeNetState` (1 x, 2 y, 3 orbit).
fn object_net_update(object: &SystemObject, sent: Option<SentObject>) -> Option<(Vec<u8>, SentObject)> {
    let now = SentObject { x: object.position[0], y: object.position[1], orbit: object.orbit };
    let mut w = DataWriter::new();
    match sent {
        None => {
            w.write_bool(true);
            w.write_f32(now.x);
            w.write_f32(now.y);
            write_maybe_orbit(&mut w, &now.orbit);
        }
        Some(previous) if previous == now => return None,
        Some(previous) => {
            w.write_bool(false);
            if previous.x != now.x { w.write_vlq_u64(1); w.write_f32(now.x); }
            if previous.y != now.y { w.write_vlq_u64(2); w.write_f32(now.y); }
            if previous.orbit != now.orbit { w.write_vlq_u64(3); write_maybe_orbit(&mut w, &now.orbit); }
            w.write_vlq_u64(0);
        }
    }
    Some((w.into_inner(), now))
}

fn object_create(store: &[u8]) -> PacketGroup {
    let mut w = DataWriter::new();
    w.write_bytes(store);
    PacketGroup { packet_type: PacketType::SystemObjectCreate, payload: w.into_inner() }
}

fn object_destroy(uuid: &[u8; 16]) -> PacketGroup {
    let mut w = DataWriter::new();
    w.write_raw(uuid);
    PacketGroup { packet_type: PacketType::SystemObjectDestroy, payload: w.into_inner() }
}

/// `SystemObjectSpawnPacket`: typeName, uuid, Maybe<Vec2F> position,
/// JsonObject parameters.
pub fn decode_object_spawn(payload: &[u8]) -> Result<(String, [u8; 16], Option<[f32; 2]>, serde_json::Map<String, JsonValue>)> {
    let mut r = DataReader::new(payload);
    let name = r.read_string()?;
    let uuid = r.read_uuid()?;
    let position = if r.read_bool()? { Some([r.read_f32()?, r.read_f32()?]) } else { None };
    let count = r.read_vlq_u64()?;
    let mut parameters = serde_json::Map::new();
    for _ in 0..count {
        let key = r.read_string()?;
        parameters.insert(key, r.read_json()?);
    }
    Ok((name, uuid, position, parameters))
}

struct System {
    geometry: SystemGeometry,
    ships: BTreeMap<ConnectionId, (ClientShip, Option<SentShip>)>,
    objects: BTreeMap<[u8; 16], (SystemObject, Option<SentObject>)>,
    last_spawn: f64,
    object_spawn_time: f64,
    /// `m_triggerStorage`.
    dirty: bool,
}

#[derive(Default)]
struct State {
    systems: BTreeMap<[i32; 3], System>,
    client_system: BTreeMap<ConnectionId, [i32; 3]>,
    pending_flights: BTreeMap<ConnectionId, ([i32; 3], SystemLocation)>,
    queued_flights: BTreeMap<ConnectionId, (([i32; 3], SystemLocation), Option<f64>)>,
    pending_arrivals: BTreeMap<ConnectionId, CelestialCoord>,
    creating: BTreeMap<String, JoinHandle<Result<bool>>>,
    starter: Option<JoinHandle<Result<Option<CelestialCoord>>>>,
}

pub struct Universe {
    sessions: SessionHub,
    world_w2: W2Services,
    config: Arc<SystemConfig>,
    database: Arc<CelestialMasterDatabase>,
    queued_flight_wait_time: f64,
    objects_config: Arc<JsonValue>,
    names: Arc<crate::starbound_lua::name_generator::PatternedNameGenerator>,
    storage: std::path::PathBuf,
    state: Mutex<State>,
}

static UNIVERSE: OnceLock<Arc<Universe>> = OnceLock::new();

fn now() -> f64 { crate::universe::settings::UniverseSettings::global_time().unwrap_or(0.0) }

impl Universe {
    /// The universe flight service (started with the first client).
    pub fn get_or_start(sessions: &SessionHub, world_w2: &W2Services) -> Result<Arc<Universe>> {
        if let Some(universe) = UNIVERSE.get() { return Ok(universe.clone()); }
        let root = world_w2.root().clone();
        let config = Arc::new(SystemConfig::from_json(&*root.assets().read_json("/systemworld.config")?)?);
        let wait = root.assets().read_json("/universe_server.config")?.get("queuedFlightWaitTime").and_then(JsonValue::as_f64).unwrap_or(0.0);
        let universe = Arc::new(Universe {
            sessions: sessions.clone(), world_w2: world_w2.clone(), config,
            database: CelestialMasterDatabase::shared(&root)?, queued_flight_wait_time: wait,
            objects_config: root.assets().read_json("/system_objects.config")?,
            names: Arc::new(crate::starbound_lua::name_generator::PatternedNameGenerator::compile(root.assets().as_ref())?),
            storage: world_w2.universe_directory().join("systems"),
            state: Mutex::new(State::default()),
        });
        let mut started = false;
        let universe = UNIVERSE.get_or_init(|| { started = true; universe }).clone();
        if started {
            let ticking = universe.clone();
            std::thread::Builder::new().name("flux-universe-systems".into()).spawn(move || loop {
                let begin = Instant::now();
                if let Err(error) = ticking.tick() {
                    tracing::error!(error = %format!("{error:#}"), "UniverseServer: system world update failed");
                }
                std::thread::sleep(Duration::from_secs_f32(SYSTEM_WORLD_TIMESTEP).saturating_sub(begin.elapsed()));
            })?;
        }
        Ok(universe)
    }

    pub fn get() -> Option<Arc<Universe>> { UNIVERSE.get().cloned() }

    fn state(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| anyhow::anyhow!("universe state poisoned"))
    }

    fn player(&self, id: ConnectionId) -> Option<([u8; 16], String)> {
        let hex = self.sessions.snapshot(id)?.player_uuid?.to_ascii_lowercase();
        Some((uuid_bytes(&hex).ok()?, hex))
    }

    fn ship_speed(&self, id: ConnectionId) -> f32 {
        self.sessions.ship_upgrades(id).map_or(self.config.ship_speed, |u| u.ship_speed)
    }

    /// `SystemWorldServer::clientWarpAction` for a ship location.
    fn client_warp_action(&self, system: &System, location: &SystemLocation) -> Result<Option<OrbitWarp>> {
        Ok(match location {
            SystemLocation::Object(uuid) => match system.objects.get(uuid) {
                Some((object, _)) => {
                    let threat = self.database.parameters(system.geometry.system())?
                        .and_then(|p| p.parameters.get("spaceThreatLevel").and_then(JsonValue::as_f64)).map(|v| v as f32);
                    object.warp_world(threat).map(|world| OrbitWarp { world, x: None, mode: 2 })
                }
                None => None,
            },
            SystemLocation::Coordinate(c) => Some(OrbitWarp::orbiting(*c)),
            SystemLocation::Position(p) => system.geometry.asteroid_field_near(*p, now())?
                .map(|(planet, x)| OrbitWarp { world: format!("CelestialWorld:{planet}"), x: Some(x), mode: 2 }),
            _ => None,
        })
    }

    /// `SystemWorldServer::locationSkyParameters`.
    fn location_sky_parameters(&self, system: &System, location: &SystemLocation) -> Result<JsonValue> {
        let root = self.world_w2.root();
        let geometry = &system.geometry;
        let (mut sky, target) = match location {
            SystemLocation::Coordinate(c) => return crate::worldgen::celestial_sky::celestial_sky_parameters(root, &self.database, *c),
            SystemLocation::Position(p) => return Ok(match geometry.asteroid_field_near(*p, now())? {
                Some((planet, _)) => crate::worldgen::celestial_sky::celestial_sky_parameters(root, &self.database, planet)?,
                None => self.config.empty_sky_parameters.clone(),
            }),
            SystemLocation::None => return Ok(self.config.empty_sky_parameters.clone()),
            SystemLocation::Object(uuid) => match system.objects.get(uuid) {
                Some((object, _)) => (object.config.sky_parameters.clone(), object.orbit_target()),
                None => return Ok(self.config.empty_sky_parameters.clone()),
            },
            SystemLocation::Orbit(o) => (self.config.empty_sky_parameters.clone(), Some(o.target)),
        };
        // The orbited planet (and its moons) or its horizon behind the
        // object's own sky.
        if let Some(target) = target.filter(|t| t.planet != 0) {
            if let Some(parameters) = self.database.parameters(target)? {
                if let Some(visitable) = parameters.visitable.as_ref() {
                    if !sky.is_object() { sky = serde_json::json!({}); }
                    if visitable["type"] == "TerrestrialWorldParameters" {
                        use crate::worldgen::random::{static_f32, static_u64, StaticPart};
                        let seed = static_u64(&[StaticPart::Str(&format!("({}, {}, {})", geometry.location[0], geometry.location[1], geometry.location[2]))]);
                        let mut worlds = vec![parameters.clone()];
                        for child in self.database.children(target)? {
                            if let Some(satellite) = self.database.parameters(child)? { worlds.push(satellite); }
                        }
                        let mut moons = sky.get("satellites").and_then(JsonValue::as_array).cloned().unwrap_or_default();
                        for (i, world) in worlds.iter().enumerate() {
                            let pos = [static_f32(&[StaticPart::U64(seed), StaticPart::U64(world.seed), StaticPart::Str("x")]),
                                       static_f32(&[StaticPart::U64(seed), StaticPart::U64(world.seed), StaticPart::Str("y")])];
                            let parent = (i > 0).then(|| worlds[0].clone());
                            let layers = crate::worldgen::celestial_sky::draw_world(root, world, parent.as_ref())?;
                            moons.push(serde_json::json!({"layers": layers.iter().map(|(image, scale)| serde_json::json!({"image": image, "scale": scale})).collect::<Vec<_>>(), "pos": pos}));
                        }
                        sky["satellites"] = JsonValue::Array(moons);
                    } else {
                        let mut horizons: Vec<JsonValue> = crate::worldgen::celestial_sky::world_horizon_images(root, &parameters)?.into_iter()
                            .map(|(left, right)| serde_json::json!({"left": left, "right": right})).collect();
                        horizons.extend(sky.get("horizonImages").and_then(JsonValue::as_array).cloned().unwrap_or_default());
                        sky["horizonImages"] = JsonValue::Array(horizons);
                    }
                }
            }
        }
        Ok(sky)
    }

    /// A new SystemObject (`systemObjectConfig` + generatedParameters names).
    fn new_object(&self, name: &str, uuid: [u8; 16], position: [f32; 2], spawn_time: f64, mut parameters: serde_json::Map<String, JsonValue>) -> Result<SystemObject> {
        let config = SystemObjectConfig::load(&self.objects_config, name)?;
        for (key, rules) in &config.generated_parameters {
            if !parameters.contains_key(key) {
                let name = self.names.generate_name(self.world_w2.root().assets().as_ref(), rules, process_u64())?;
                parameters.insert(key.clone(), JsonValue::String(name));
            }
        }
        Ok(SystemObject::new(config, uuid, position, spawn_time, parameters))
    }

    fn storage_file(&self, location: [i32; 3]) -> std::path::PathBuf {
        self.storage.join(format!("{}_{}_{}.system.json", location[0], location[1], location[2]))
    }

    /// `SystemWorldServer::diskStore`, written when objects changed.
    fn store_system(&self, system: &mut System) {
        if !system.dirty { return; }
        system.dirty = false;
        let store = serde_json::json!({
            "location": system.geometry.location,
            "objects": system.objects.values().map(|(o, _)| o.disk_store()).collect::<Vec<_>>(),
            "lastSpawn": system.last_spawn,
            "objectSpawnTime": system.object_spawn_time,
        });
        let path = self.storage_file(system.geometry.location);
        let result = std::fs::create_dir_all(&self.storage).map_err(anyhow::Error::from)
            .and_then(|_| crate::world::writeback::atomic_write(&path, &serde_json::to_vec_pretty(&store)?));
        if let Err(error) = result { tracing::warn!(path = %path.display(), error = %format!("{error:#}"), "system world could not be stored"); }
    }

    /// `SystemWorldServer(location)`: placeInitialObjects (seeded by the
    /// location) and the first spawnObjects, or the stored system.
    fn create_system(&self, location: [i32; 3]) -> Result<System> {
        let mut system = System {
            geometry: SystemGeometry::new(location, self.config.clone(), self.database.clone()),
            ships: BTreeMap::new(), objects: BTreeMap::new(), last_spawn: 0.0, object_spawn_time: 0.0, dirty: false,
        };
        let path = self.storage_file(location);
        if let Ok(bytes) = std::fs::read(&path) {
            tracing::info!(?location, "UniverseServer: Loading system world from disk storage");
            match serde_json::from_slice::<JsonValue>(&bytes) {
                Ok(store) => {
                    for object in store.get("objects").and_then(JsonValue::as_array).cloned().unwrap_or_default() {
                        match SystemObject::from_disk(&self.objects_config, &object) {
                            Ok(object) => { system.objects.insert(object.uuid, (object, None)); }
                            Err(error) => tracing::warn!(error = %format!("{error:#}"), "stored system object skipped"),
                        }
                    }
                    system.last_spawn = store.get("lastSpawn").and_then(JsonValue::as_f64).unwrap_or(0.0);
                    system.object_spawn_time = store.get("objectSpawnTime").and_then(JsonValue::as_f64).unwrap_or(0.0);
                    self.spawn_objects(&mut system)?;
                    return Ok(system);
                }
                Err(error) => tracing::error!(?location, %error, "UniverseServer: Failed to load system from disk storage, re-creating"),
            }
        }
        tracing::info!(?location, "UniverseServer: Creating new system world");
        let time = now();
        // placeInitialObjects.
        use crate::worldgen::random::{static_u64, StaticPart};
        let mut rand = RandomSource::new(static_u64(&[StaticPart::Str("SystemWorldGeneration"),
            StaticPart::Str(&format!("({}, {}, {})", location[0], location[1], location[2]))]));
        let pools: Vec<(f64, JsonValue)> = self.config.initial_object_pools.as_array().cloned().unwrap_or_default().iter()
            .filter_map(|e| Some((e.get(0)?.as_f64()?, e.get(1)?.clone()))).filter(|(w, _)| *w > 0.0).collect();
        if !pools.is_empty() {
            let target = rand.f64();
            let total: f64 = pools.iter().map(|(w, _)| w).sum();
            let mut accumulated = 0.0;
            let mut spawn = pools[pools.len() - 1].1.clone();
            for (w, item) in &pools { accumulated += w / total; if target <= accumulated { spawn = item.clone(); break; } }
            let count = spawn.get(0).and_then(JsonValue::as_i64).unwrap_or(0);
            let pool = crate::worldgen::celestial_master::weighted_pool(spawn.get(1));
            for _ in 0..count {
                let name = crate::worldgen::celestial_master::pool_select(&pool, &mut rand);
                let uuid = crate::universe::system_world::random_uuid();
                let position = system.geometry.random_object_spawn_position(&mut rand)?;
                let mut object = self.new_object(&name, uuid, position, time, Default::default())?;
                object.enter_orbit(system.geometry.system(), [0.0, 0.0], time);
                system.objects.insert(uuid, (object, None));
            }
        }
        system.last_spawn = time - self.config.object_spawn_cycle;
        let [lo, hi] = self.config.object_spawn_interval;
        system.object_spawn_time = RandomSource::new(process_u64()).f32_range(lo, hi) as f64;
        self.spawn_objects(&mut system)?;
        system.dirty = true;
        Ok(system)
    }

    /// `SystemWorldServer::spawnObjects`.
    fn spawn_objects(&self, system: &mut System) -> Result<()> {
        let time = now();
        let mut diff = self.config.object_spawn_cycle.min(time - system.last_spawn);
        system.last_spawn = time - diff;
        let pool = crate::worldgen::celestial_master::weighted_pool(Some(&self.config.object_spawn_pool));
        let [lo, hi] = self.config.object_spawn_interval;
        while diff > system.object_spawn_time {
            system.last_spawn += system.object_spawn_time;
            let mut global = RandomSource::new(process_u64());
            system.object_spawn_time = global.f32_range(lo, hi) as f64;
            diff = time - system.last_spawn;
            let name = crate::worldgen::celestial_master::pool_select(&pool, &mut global);
            let uuid = crate::universe::system_world::random_uuid();
            let mut rand = RandomSource::new(process_u64());
            let position = system.geometry.random_object_spawn_position(&mut rand)?;
            let mut object = self.new_object(&name, uuid, position, system.last_spawn, Default::default())?;
            if time > system.last_spawn + system.object_spawn_time && object.config.moving {
                // Not the last object spawned and moving: put it straight into
                // orbit around a planet nothing orbits yet.
                let taken: Vec<_> = system.objects.values().filter_map(|(o, _)| o.orbit_target()).collect();
                let targets: Vec<_> = system.geometry.planets()?.into_iter().filter(|p| !taken.contains(p)).collect();
                if !targets.is_empty() {
                    let target = targets[global.u64_range(0, targets.len() as u64 - 1) as usize];
                    let target_position = system.geometry.planet_position(target, time)?;
                    let to = [position[0] - target_position[0], position[1] - target_position[1]];
                    let m = (to[0] * to[0] + to[1] * to[1]).sqrt();
                    let distance = system.geometry.cluster_size(target)? / 2.0 + object.config.orbit_distance;
                    object.position = [target_position[0] + to[0] / m * distance, target_position[1] + to[1] / m * distance];
                    object.enter_orbit(target, target_position, system.last_spawn);
                }
            }
            self.add_object(system, object, false)?;
        }
        Ok(())
    }

    /// `SystemWorldServer::addObject` (SystemObjectCreate to every client).
    fn add_object(&self, system: &mut System, object: SystemObject, range_check: bool) -> Result<bool> {
        if range_check {
            let radii: Vec<f32> = system.objects.values().filter(|(o, _)| o.permanent())
                .map(|(o, _)| (o.position[0] * o.position[0] + o.position[1] * o.position[1]).sqrt()).collect();
            if !system.geometry.object_position_allowed(object.position, &radii)? { return Ok(false); }
        }
        let store = object.net_store()?;
        for client in system.ships.keys() { let _ = self.sessions.send_packet(*client, object_create(&store)); }
        system.objects.insert(object.uuid, (object, None));
        system.dirty = true;
        Ok(true)
    }

    /// `SystemObjectSpawnPacket` from a client in a system.
    pub fn spawn_object(&self, id: ConnectionId, name: String, uuid: [u8; 16], position: Option<[f32; 2]>, parameters: serde_json::Map<String, JsonValue>) -> Result<()> {
        let mut state = self.state()?;
        let Some(location) = state.client_system.get(&id).copied() else { return Ok(()); };
        let Some(system) = state.systems.get_mut(&location) else { return Ok(()); };
        let at = match position { Some(p) => p, None => system.geometry.random_object_spawn_position(&mut RandomSource::new(process_u64()))? };
        let object = self.new_object(&name, uuid, at, now(), parameters)?;
        self.add_object(system, object, position.is_some())?;
        self.store_system(system);
        Ok(())
    }

    fn system_mut<'a>(&self, state: &'a mut State, location: [i32; 3]) -> Result<&'a mut System> {
        if !state.systems.contains_key(&location) {
            let mut system = self.create_system(location)?;
            self.store_system(&mut system);
            state.systems.insert(location, system);
        }
        Ok(state.systems.get_mut(&location).expect("system present"))
    }

    /// `SystemWorldServer::addClientShip`: SystemWorldStart to the client,
    /// SystemShipCreate to the others. Returns the ship's location.
    fn add_client_ship(&self, state: &mut State, id: ConnectionId, location: [i32; 3], ship_location: SystemLocation) -> Result<SystemLocation> {
        let (uuid, _) = self.player(id).context("Player has no UUID yet")?;
        let speed = self.ship_speed(id);
        let time = now();
        let mut ship_location = ship_location;
        if let SystemLocation::Coordinate(c) = ship_location {
            if !self.database.coordinate_valid(c)? { ship_location = SystemLocation::None; }
        }
        let system = self.system_mut(state, location)?;
        if let SystemLocation::Object(object) = ship_location {
            if !system.objects.contains_key(&object) { ship_location = SystemLocation::None; }
        }
        if ship_location.is_none() { ship_location = SystemLocation::Position(system.geometry.random_arrival_position()); }
        system.geometry.object_positions = system.objects.iter().map(|(u, (o, _))| (*u, o.position)).collect();
        let ship = ClientShip::new(&system.geometry, uuid, speed, ship_location, time)?;
        let others: Vec<_> = system.ships.iter().map(|(other, (s, _))| (*other, s.net_store())).collect();
        let object_stores = system.objects.values().map(|(o, _)| o.net_store()).collect::<Result<Vec<_>>>()?;
        let store = ship.net_store();
        system.ships.insert(id, (ship, None));
        state.client_system.insert(id, location);
        let stores: Vec<Vec<u8>> = others.iter().map(|(_, s)| s.clone()).collect();
        self.sessions.send_packet(id, system_world_start(location, &object_stores, &stores, &uuid, &ship_location))?;
        for (other, _) in others { self.sessions.send_packet(other, ship_create(&store))?; }
        Ok(ship_location)
    }

    /// `SystemWorldServer::removeClientShip` (SystemShipDestroy to the others).
    fn remove_client_ship(&self, state: &mut State, id: ConnectionId) -> Result<()> {
        let Some(location) = state.client_system.remove(&id) else { return Ok(()); };
        let Some(system) = state.systems.get_mut(&location) else { return Ok(()); };
        if let Some((ship, _)) = system.ships.remove(&id) {
            for other in system.ships.keys() { let _ = self.sessions.send_packet(*other, ship_destroy(&ship.uuid)); }
        }
        if system.ships.is_empty() {
            self.store_system(system);
            state.systems.remove(&location);
        }
        Ok(())
    }

    /// `clientConnect`: the ship rejoins its stored system, then
    /// `clientFlyShip(shipCoordinate.location, shipLocation)` (a null
    /// coordinate flies to a new starter world).
    pub fn client_connected(&self, id: ConnectionId) -> Result<()> {
        let (coordinate, location) = self.sessions.ship_location(id).context("unknown connection")?;
        let mut state = self.state()?;
        let mut location_now = location;
        if !coordinate.is_null() {
            location_now = self.add_client_ship(&mut state, id, coordinate.location, location)?;
            let warp = self.client_warp_action(&state.systems[&coordinate.location], &location_now)?;
            self.sessions.set_ship_location(id, coordinate, Some(location_now), warp)?;
        }
        self.client_fly_ship(&mut state, id, if coordinate.is_null() { [0, 0, 0] } else { coordinate.location }, location_now);
        Ok(())
    }

    /// `doDisconnection`: the ship leaves its system; pending flights drop.
    pub fn client_disconnected(&self, id: ConnectionId) -> Result<()> {
        let mut state = self.state()?;
        state.pending_flights.remove(&id);
        state.queued_flights.remove(&id);
        state.pending_arrivals.remove(&id);
        self.remove_client_ship(&mut state, id)
    }

    /// `updateShips`: the client ship flies at the new shipSpeed.
    pub fn set_ship_speed(&self, id: ConnectionId, speed: f32) -> Result<()> {
        let mut state = self.state()?;
        let Some(location) = state.client_system.get(&id).copied() else { return Ok(()); };
        if let Some((ship, _)) = state.systems.get_mut(&location).and_then(|s| s.ships.get_mut(&id)) { ship.speed = speed; }
        Ok(())
    }

    /// `FlyShipPacket` → `clientFlyShip`.
    pub fn fly_ship(&self, id: ConnectionId, system: [i32; 3], location: SystemLocation) -> Result<()> {
        let mut state = self.state()?;
        self.client_fly_ship(&mut state, id, system, location);
        Ok(())
    }

    /// `UniverseServer::clientFlyShip`.
    fn client_fly_ship(&self, state: &mut State, id: ConnectionId, system: [i32; 3], location: SystemLocation) {
        if state.pending_flights.contains_key(&id) || state.queued_flights.contains_key(&id) { return; }
        if system == [0, 0, 0] {
            state.pending_flights.insert(id, ([0, 0, 0], SystemLocation::None)); // find starter world
            return;
        }
        let client_system = state.client_system.get(&id).copied();
        let same_system = client_system == Some(system);
        let ship_location = client_system.and_then(|s| state.systems.get(&s)).and_then(|s| s.ships.get(&id)).map(|(ship, _)| ship.location);
        let same_location = ship_location == Some(location);
        if state.pending_arrivals.contains_key(&id) && same_system && !location.is_none() && !same_location {
            // Continuing flight within a system: the new destination applies now.
            if let Some(system) = state.systems.get_mut(&system) {
                let geometry = &system.geometry;
                if let Some((ship, _)) = system.ships.get_mut(&id) { ship.set_destination(geometry, location); }
            }
            return;
        }
        // Don't switch systems while already flying.
        if !state.pending_arrivals.contains_key(&id) || same_system {
            state.pending_flights.insert(id, (system, location));
        }
    }

    fn send_context(&self, ids: impl IntoIterator<Item = ConnectionId>) {
        for id in ids {
            if let Err(error) = self.sessions.send_client_context(id, None, None) {
                tracing::debug!(connection_id = id, %error, "client context update not sent");
            }
        }
    }

    /// `UniverseServer::flyShips`.
    fn fly_ships(&self, state: &mut State) -> Result<()> {
        let time = now();
        let mut ready = Vec::new();
        for (id, (flight, started)) in state.queued_flights.iter_mut() {
            if state.pending_flights.contains_key(id) || state.pending_arrivals.contains_key(id) { continue; }
            match started {
                None => *started = Some(time + self.queued_flight_wait_time),
                Some(at) if time > *at => ready.push((*id, *flight)),
                _ => {}
            }
        }
        for (id, flight) in ready { state.queued_flights.remove(&id); state.pending_flights.insert(id, flight); }

        let flights: Vec<_> = std::mem::take(&mut state.pending_flights).into_iter().collect();
        for (id, (mut system, location)) in flights {
            let Some((_, uuid_hex)) = self.player(id) else { continue; };
            let Some((coordinate, ship_location)) = self.sessions.ship_location(id) else { continue; };
            let client_system = state.client_system.get(&id).copied();
            if client_system.is_none() { system = [0, 0, 0]; }
            let current_location = client_system.and_then(|s| state.systems.get(&s)).and_then(|s| s.ships.get(&id))
                .map_or(ship_location, |(ship, _)| ship.location);
            if system != [0, 0, 0] && coordinate.location == system && current_location == location { continue; }
            // Flying to another system: nothing until it arrives.
            if state.pending_arrivals.contains_key(&id) { continue; }

            let mut destination = match location { SystemLocation::Coordinate(c) => c, _ => CelestialCoord::system(system) };
            if system == [0, 0, 0] { destination = CelestialCoord::default(); }
            let interstellar = client_system.map_or(true, |s| s != system);
            if !interstellar {
                if location.is_none() { continue; } // don't fly to null locations in the same system
                if let Some(system) = state.systems.get_mut(&system) {
                    let geometry = &system.geometry;
                    if let Some((ship, _)) = system.ships.get_mut(&id) { ship.set_destination(geometry, location); }
                }
            } else if system != [0, 0, 0] {
                // Changing systems.
                self.remove_client_ship(state, id)?;
                if !location.is_none() { state.queued_flights.insert(id, ((system, location), None)); }
                destination = CelestialCoord::system(system);
            }
            if destination.is_null() {
                tracing::info!(connection_id = id, "Flying ship for player to new starter world");
            } else {
                tracing::info!(connection_id = id, %destination, "Flying ship for player");
            }
            let start_in_warp = system == [0, 0, 0];
            let ship_world = crate::world::w2::ships::ship_world_key(&uuid_hex);
            if self.world_w2.world_exists(&ship_world) {
                if let Err(error) = self.world_w2.execute_on_world(&ship_world, move |runtime| {
                    runtime.flight_sky_mut()?.start_flying(interstellar, start_in_warp);
                    Ok(())
                }) { tracing::warn!(connection_id = id, error = %format!("{error:#}"), "ship Sky could not start flying"); }
            }
            let ship_coordinate = if system == [0, 0, 0] { CelestialCoord::default() } else { CelestialCoord::system(system) };
            let aboard = self.sessions.set_ship_location(id, ship_coordinate, None, None)?;
            self.send_context(std::iter::once(id).chain(aboard));
            state.pending_arrivals.insert(id, destination);
        }
        Ok(())
    }

    /// `nextStarterWorld` (asynchronous search; None while searching).
    fn next_starter_world(&self, state: &mut State) -> Result<Option<CelestialCoord>> {
        let spawn = |database: Arc<CelestialMasterDatabase>| std::thread::spawn(move || database.find_starter_world(None));
        let search = state.starter.get_or_insert_with(|| spawn(self.database.clone()));
        if !search.is_finished() { return Ok(None); }
        let search = state.starter.take().expect("search present");
        let found = search.join().map_err(|_| anyhow::anyhow!("starter world search panicked"))??;
        state.starter = Some(spawn(self.database.clone()));
        Ok(found)
    }

    /// `triggerWorldCreation(CelestialWorldId)`: None while generating;
    /// Some(false) when the World could not be created.
    fn trigger_world_creation(&self, state: &mut State, world: &str) -> Option<bool> {
        if self.world_w2.world_exists(world) { return Some(true); }
        let creating = state.creating.entry(world.to_owned()).or_insert_with(|| {
            let (w2, key) = (self.world_w2.clone(), world.to_owned());
            std::thread::spawn(move || w2.ensure_world(&key))
        });
        if !creating.is_finished() { return None; }
        let handle = state.creating.remove(world).expect("creation present");
        Some(match handle.join() {
            Ok(Ok(created)) => created,
            Ok(Err(error)) => { tracing::error!(%world, error = %format!("{error:#}"), "UniverseServer: error during world create"); false }
            Err(_) => false,
        })
    }

    /// `UniverseServer::arriveShips`.
    fn arrive_ships(&self, state: &mut State) -> Result<()> {
        let arrivals: Vec<_> = state.pending_arrivals.iter().map(|(id, c)| (*id, *c)).collect();
        for (id, mut coordinate) in arrivals {
            if coordinate.is_null() {
                match self.next_starter_world(state)? {
                    Some(found) => { coordinate = found; state.pending_arrivals.insert(id, found); }
                    None => continue,
                }
            }
            let Some((_, uuid_hex)) = self.player(id) else { state.pending_arrivals.remove(&id); continue; };
            if !state.client_system.contains_key(&id) {
                let location = if coordinate.planet == 0 { SystemLocation::None } else { SystemLocation::Coordinate(coordinate) };
                self.add_client_ship(state, id, coordinate.location, location)?;
            }
            let system = state.systems.get(&coordinate.location).context("arrival system")?;
            let Some(location) = system.ships.get(&id).map(|(ship, _)| ship.location).filter(|l| !l.is_none()) else { continue; };
            if coordinate.planet != 0 && self.trigger_world_creation(state, &format!("CelestialWorld:{coordinate}")).is_none() { continue; }
            let system = state.systems.get(&coordinate.location).context("arrival system")?;
            tracing::info!(connection_id = id, %coordinate, "UniverseServer: Arriving ship for player");
            let warp = self.client_warp_action(system, &location)?;
            let sky = self.location_sky_parameters(system, &location)?;
            let aboard = self.sessions.set_ship_location(id, coordinate, Some(location), warp)?;
            let ship_world = crate::world::w2::ships::ship_world_key(&uuid_hex);
            if self.world_w2.world_exists(&ship_world) {
                let destination = sky.clone();
                if let Err(error) = self.world_w2.execute_on_world(&ship_world, move |runtime| {
                    runtime.flight_sky_mut()?.stop_flying_at(destination);
                    Ok(())
                }) { tracing::warn!(connection_id = id, error = %format!("{error:#}"), "ship Sky could not stop flying"); }
                if let Err(error) = self.world_w2.store_ship_sky(&ship_world, sky) {
                    tracing::warn!(connection_id = id, error = %format!("{error:#}"), "ship sky could not be stored");
                }
            }
            self.send_context(std::iter::once(id).chain(aboard));
            state.pending_arrivals.remove(&id);
        }
        Ok(())
    }

    /// One `SystemWorldServer::update` for every system, then flights.
    fn tick(&self) -> Result<()> {
        // UniverseServer::run: m_celestialDatabase->cleanupAndCommit().
        self.database.cleanup();
        let mut state = self.state()?;
        let time = now();
        let locations: Vec<[i32; 3]> = state.systems.keys().copied().collect();
        for location in locations {
            let system = state.systems.get_mut(&location).expect("system present");
            system.geometry.object_positions = system.objects.iter().map(|(u, (o, _))| (*u, o.position)).collect();
            let mut ship_updates = Vec::new();
            for (ship, sent) in system.ships.values_mut() {
                ship.server_update(&system.geometry, time, SYSTEM_WORLD_TIMESTEP)?;
                if let Some((bytes, now)) = ship_net_update(ship, *sent) {
                    *sent = Some(now);
                    ship_updates.push((ship.uuid, bytes));
                }
            }
            let taken: Vec<CelestialCoord> = system.objects.values().filter_map(|(o, _)| o.orbit_target()).collect();
            let at_object = |uuid: &[u8; 16], ships: &BTreeMap<ConnectionId, (ClientShip, Option<SentShip>)>| ships.values()
                .any(|(s, _)| s.location == SystemLocation::Object(*uuid));
            let mut destroy = Vec::new();
            let mut object_updates = Vec::new();
            for (uuid, (object, sent)) in system.objects.iter_mut() {
                let ships_here = at_object(uuid, &system.ships);
                object.server_update(&system.geometry, time, SYSTEM_WORLD_TIMESTEP, &taken, ships_here)?;
                // Objects with Players still at them are not destroyed.
                if object.should_destroy && !ships_here { destroy.push(*uuid); }
                if let Some((bytes, now)) = object_net_update(object, *sent) {
                    *sent = Some(now);
                    object_updates.push((*uuid, bytes));
                }
            }
            self.spawn_objects(system)?;
            if !ship_updates.is_empty() || !object_updates.is_empty() {
                let mut w = DataWriter::new();
                w.write_vlq_u64(object_updates.len() as u64);
                for (uuid, bytes) in &object_updates { w.write_raw(uuid); w.write_bytes(bytes); }
                w.write_vlq_u64(ship_updates.len() as u64);
                for (uuid, bytes) in &ship_updates { w.write_raw(uuid); w.write_bytes(bytes); }
                let packet = PacketGroup { packet_type: PacketType::SystemWorldUpdate, payload: w.into_inner() };
                for client in system.ships.keys() { let _ = self.sessions.send_packet(*client, packet.clone()); }
            }
            // removeObject: ships at or flying to it fly off to where it was.
            for uuid in destroy {
                let Some((object, _)) = system.objects.remove(&uuid) else { continue; };
                for (ship, _) in system.ships.values_mut() {
                    if ship.location == SystemLocation::Object(uuid) || ship.destination == SystemLocation::Object(uuid) {
                        ship.set_destination(&system.geometry, SystemLocation::Position(object.position));
                    }
                }
                for client in system.ships.keys() { let _ = self.sessions.send_packet(*client, object_destroy(&uuid)); }
                system.dirty = true;
            }
            self.store_system(system);
        }
        self.fly_ships(&mut state)?;
        self.arrive_ships(&mut state)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::rust_world::{client_context_update_nav, ContextNavigation};

    #[test]
    fn system_world_start_matches_vanilla_layout() {
        let orbit = CelestialCoord { location: [1, -2, 3], planet: 4, satellite: 0 };
        let packet = system_world_start([1, -2, 3], &[], &[], &[0x11; 16], &SystemLocation::Coordinate(orbit));
        let mut r = DataReader::new(&packet.payload);
        assert_eq!([r.read_i32().unwrap(), r.read_i32().unwrap(), r.read_i32().unwrap()], [1, -2, 3]);
        assert_eq!(r.read_vlq_u64().unwrap(), 0);
        assert_eq!(r.read_vlq_u64().unwrap(), 0);
        assert_eq!(r.read_uuid().unwrap(), [0x11; 16]);
        assert_eq!(SystemLocation::read(&mut r).unwrap(), SystemLocation::Coordinate(orbit));
        assert!(r.is_empty());
    }

    #[test]
    fn ship_updates_are_full_then_deltas() {
        let mut ship = ClientShip::test_ship([1; 16], SystemLocation::Position([1.0, 2.0]));
        let (full, sent) = ship_net_update(&ship, None).unwrap();
        assert_eq!(full[0], 1, "full store first");
        assert!(ship_net_update(&ship, Some(sent)).is_none(), "nothing changed");
        ship.position = [5.0, 2.0];
        let (delta, _) = ship_net_update(&ship, Some(sent)).unwrap();
        let mut r = DataReader::new(&delta);
        assert!(!r.read_bool().unwrap());
        assert_eq!(r.read_vlq_u64().unwrap(), 3);
        assert_eq!(r.read_f32().unwrap(), 5.0);
        assert_eq!(r.read_vlq_u64().unwrap(), 0);
        assert!(r.is_empty());
    }

    /// ClientContext elements 1 (orbitWarpAction), 2 (playerWorldId) and 6
    /// (shipCoordinate) in the ServerClientContext net group layout.
    #[test]
    fn navigation_elements_match_client_context_layout() {
        let orbit = CelestialCoord { location: [5, 6, 7], planet: 2, satellite: 1 };
        let navigation = ContextNavigation { orbit: Some(OrbitWarp { world: format!("CelestialWorld:{orbit}"), x: Some(12.5), mode: 2 }),
            player_world: "ClientShipWorld:00112233445566778899aabbccddeeff".into(),
            ship_coordinate: CelestialCoord { satellite: 0, ..orbit } };
        let packet = client_context_update_nav(None, None, None, Some(&navigation), &[]);
        let mut r = DataReader::new(&packet.payload);
        let update = r.read_bytes().unwrap();
        let mut r = DataReader::new(&update);
        assert!(r.read_bytes().unwrap().is_empty(), "rpc");
        assert!(r.read_bytes().unwrap().is_empty(), "ship chunks");
        let group = r.read_bytes().unwrap();
        let mut g = DataReader::new(&group);
        assert!(!g.read_bool().unwrap());
        assert_eq!(g.read_vlq_u64().unwrap(), 1);
        assert!(g.read_bool().unwrap(), "Maybe present");
        assert_eq!((g.read_u8().unwrap(), g.read_u8().unwrap()), (1, 1), "WarpToWorld(CelestialWorldId)");
        let c: Vec<i32> = (0..5).map(|_| g.read_i32().unwrap()).collect();
        assert_eq!(c, [5, 6, 7, 2, 1]);
        assert_eq!(g.read_u8().unwrap(), 3, "SpawnTargetX");
        assert_eq!(g.read_f32().unwrap(), 12.5);
        assert_eq!(g.read_u8().unwrap(), 2, "DeployOnly");
        assert_eq!(g.read_vlq_u64().unwrap(), 2);
        assert_eq!(g.read_u8().unwrap(), 2, "ClientShipWorldId");
        assert_eq!(g.read_uuid().unwrap()[15], 0xff);
        assert_eq!(g.read_vlq_u64().unwrap(), 6);
        let c: Vec<i32> = (0..5).map(|_| g.read_i32().unwrap()).collect();
        assert_eq!(c, [5, 6, 7, 2, 0]);
        assert_eq!(g.read_vlq_u64().unwrap(), 0);
        assert!(g.is_empty());
    }
}
