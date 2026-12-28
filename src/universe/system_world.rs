//! Vanilla `SystemWorld` geometry and the server side
//! of `SystemClientShip`: where planets are at a universe time, orbits, and
//! how a client ship flies between locations inside a system.
//!
//! System objects (stations, anomalies) are the SystemWorld object stage.

use crate::network::protocol::data_stream::{DataReader, DataWriter};
use crate::worldgen::celestial_master::{CelestialCoord, CelestialMasterDatabase};
use crate::worldgen::random::{RandomSource, StaticPart, static_u64, process_u64};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value as JsonValue};
use std::f64::consts::PI;
use std::sync::Arc;

/// `CelestialOrbit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CelestialOrbit {
    pub target: CelestialCoord,
    pub direction: i32,
    pub enter_time: f64,
    pub enter_position: [f32; 2],
}

/// `SystemLocation`: MVariant<CelestialCoordinate, CelestialOrbit, Uuid, Vec2F>.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SystemLocation {
    #[default]
    None,
    Coordinate(CelestialCoord),
    Orbit(CelestialOrbit),
    Object([u8; 16]),
    Position([f32; 2]),
}

fn read_coord(r: &mut DataReader<'_>) -> Result<CelestialCoord> {
    Ok(CelestialCoord { location: [r.read_i32()?, r.read_i32()?, r.read_i32()?], planet: r.read_i32()?, satellite: r.read_i32()? })
}

impl SystemLocation {
    pub fn is_none(&self) -> bool { matches!(self, Self::None) }

    pub fn write(&self, w: &mut DataWriter) {
        match self {
            Self::None => w.write_u8(0),
            Self::Coordinate(c) => { w.write_u8(1); c.write(w); }
            Self::Orbit(o) => {
                w.write_u8(2);
                o.target.write(w);
                w.write_i32(o.direction);
                w.write_f64(o.enter_time);
                w.write_f32(o.enter_position[0]);
                w.write_f32(o.enter_position[1]);
            }
            Self::Object(uuid) => { w.write_u8(3); w.write_raw(uuid); }
            Self::Position(p) => { w.write_u8(4); w.write_f32(p[0]); w.write_f32(p[1]); }
        }
    }

    pub fn read(r: &mut DataReader<'_>) -> Result<Self> {
        Ok(match r.read_u8()? {
            0 => Self::None,
            1 => Self::Coordinate(read_coord(r)?),
            2 => Self::Orbit(CelestialOrbit { target: read_coord(r)?, direction: r.read_i32()?, enter_time: r.read_f64()?,
                enter_position: [r.read_f32()?, r.read_f32()?] }),
            3 => Self::Object(r.read_uuid()?),
            4 => Self::Position([r.read_f32()?, r.read_f32()?]),
            other => bail!("invalid SystemLocation variant {other}"),
        })
    }

    /// `jsonFromSystemLocation`.
    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::None => JsonValue::Null,
            Self::Coordinate(c) => json!(["coordinate", c.to_json()]),
            Self::Orbit(o) => json!(["orbit", {"target": o.target.to_json(), "direction": o.direction,
                "enterTime": o.enter_time, "enterPosition": o.enter_position}]),
            Self::Object(uuid) => json!(["object", uuid.iter().map(|b| format!("{b:02x}")).collect::<String>()]),
            Self::Position(p) => json!(p),
        }
    }

    /// `jsonToSystemLocation`.
    pub fn from_json(v: &JsonValue) -> Self {
        let Some(a) = v.as_array() else { return Self::None; };
        let f = |x: &JsonValue| x.as_f64().unwrap_or(0.0) as f32;
        match a.first().and_then(JsonValue::as_str) {
            Some("coordinate") => a.get(1).and_then(|c| CelestialCoord::from_json(c).ok()).filter(|c| !c.is_null()).map_or(Self::None, Self::Coordinate),
            Some("orbit") => a.get(1).and_then(|o| Some(Self::Orbit(CelestialOrbit {
                target: CelestialCoord::from_json(o.get("target")?).ok()?,
                direction: o.get("direction")?.as_i64()? as i32,
                enter_time: o.get("enterTime")?.as_f64()?,
                enter_position: [f(o.get("enterPosition")?.get(0)?), f(o.get("enterPosition")?.get(1)?)],
            }))).unwrap_or(Self::None),
            Some("object") => a.get(1).and_then(JsonValue::as_str).and_then(|h| {
                let mut out = [0u8; 16];
                (h.len() == 32).then_some(())?;
                for (i, b) in out.iter_mut().enumerate() { *b = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok()?; }
                Some(Self::Object(out))
            }).unwrap_or(Self::None),
            None if a.len() == 2 && a.iter().all(JsonValue::is_number) => Self::Position([f(&a[0]), f(&a[1])]),
            _ => Self::None,
        }
    }
}

/// `SystemWorldConfig` (the parts ships use) plus `clientShip`.
#[derive(Debug, Clone)]
pub struct SystemConfig {
    star_gravitational_constant: f32,
    planet_gravitational_constant: f32,
    planet_sizes: Vec<(u32, f32)>,
    empty_orbit_size: f32,
    unvisitable_planet_size: f32,
    floating_dungeon_world_sizes: Vec<(String, f32)>,
    star_size: f32,
    planetary_orbit_padding: [f32; 2],
    satellite_orbit_padding: [f32; 2],
    arrival_range: [f32; 2],
    pub object_spawn_padding: f32,
    pub client_object_spawn_padding: f32,
    pub object_spawn_interval: [f32; 2],
    pub object_spawn_cycle: f64,
    pub initial_object_pools: JsonValue,
    pub object_spawn_pool: JsonValue,
    pub asteroid_beam_distance: f32,
    pub empty_sky_parameters: JsonValue,
    pub ship_speed: f32,
    ship_orbit_distance: f32,
    ship_depart_time: f32,
    ship_space_depart_time: f32,
}

impl SystemConfig {
    pub fn from_json(v: &JsonValue) -> Result<Self> {
        let f = |k: &str| v.get(k).and_then(JsonValue::as_f64).map(|x| x as f32).with_context(|| format!("systemworld.config {k}"));
        let pair = |k: &str| -> Result<[f32; 2]> {
            let a = v.get(k).and_then(JsonValue::as_array).filter(|a| a.len() == 2).with_context(|| format!("systemworld.config {k}"))?;
            Ok([a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32])
        };
        let mut planet_sizes: Vec<(u32, f32)> = v.get("planetSizes").and_then(JsonValue::as_array).cloned().unwrap_or_default().iter()
            .filter_map(|s| Some((s.get(0)?.as_u64()? as u32, s.get(1)?.as_f64()? as f32))).collect();
        planet_sizes.sort_by_key(|s| s.0); // Map<unsigned, float> iterates in key order
        let ship = v.get("clientShip").cloned().unwrap_or_default();
        let sf = |k: &str| ship.get(k).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
        Ok(Self {
            star_gravitational_constant: f("starGravitationalConstant")?,
            planet_gravitational_constant: f("planetGravitationalConstant")?,
            planet_sizes,
            empty_orbit_size: f("emptyOrbitSize")?,
            unvisitable_planet_size: f("unvisitablePlanetSize")?,
            floating_dungeon_world_sizes: v.get("floatingDungeonWorldSizes").and_then(JsonValue::as_object)
                .map(|o| o.iter().map(|(k, x)| (k.clone(), x.as_f64().unwrap_or(0.0) as f32)).collect()).unwrap_or_default(),
            star_size: f("starSize")?,
            planetary_orbit_padding: pair("planetaryOrbitPadding")?,
            satellite_orbit_padding: pair("satelliteOrbitPadding")?,
            arrival_range: pair("arrivalRange")?,
            object_spawn_padding: f("objectSpawnPadding")?,
            client_object_spawn_padding: f("clientObjectSpawnPadding")?,
            object_spawn_interval: pair("objectSpawnInterval")?,
            object_spawn_cycle: v.get("objectSpawnCycle").and_then(JsonValue::as_f64).context("systemworld.config objectSpawnCycle")?,
            initial_object_pools: v.get("initialObjectPools").cloned().unwrap_or(JsonValue::Null),
            object_spawn_pool: v.get("objectSpawnPool").cloned().unwrap_or(JsonValue::Null),
            asteroid_beam_distance: f("asteroidBeamDistance")?,
            empty_sky_parameters: v.get("emptySkyParameters").cloned().unwrap_or(JsonValue::Null),
            ship_speed: sf("speed"),
            ship_orbit_distance: sf("orbitDistance"),
            ship_depart_time: sf("departTime"),
            ship_space_depart_time: sf("spaceDepartTime"),
        })
    }
}

fn with_angle(angle: f32, magnitude: f32) -> [f32; 2] { [angle.cos() * magnitude, angle.sin() * magnitude] }
fn magnitude(v: [f32; 2]) -> f32 { (v[0] * v[0] + v[1] * v[1]).sqrt() }
fn normalized(v: [f32; 2]) -> [f32; 2] { let m = magnitude(v); [v[0] / m, v[1] / m] }
fn sub(a: [f32; 2], b: [f32; 2]) -> [f32; 2] { [a[0] - b[0], a[1] - b[1]] }

/// `SystemWorld` geometry for one system location.
pub struct SystemGeometry {
    pub location: [i32; 3],
    /// Current system object positions (`systemLocationPosition(uuid)`).
    pub object_positions: std::collections::BTreeMap<[u8; 16], [f32; 2]>,
    pub config: Arc<SystemConfig>,
    database: Arc<CelestialMasterDatabase>,
}

impl SystemGeometry {
    pub fn new(location: [i32; 3], config: Arc<SystemConfig>, database: Arc<CelestialMasterDatabase>) -> Self {
        Self { location, config, database, object_positions: Default::default() }
    }

    pub fn system(&self) -> CelestialCoord { CelestialCoord::system(self.location) }

    /// `planets()`.
    pub fn planets(&self) -> Result<Vec<CelestialCoord>> { self.database.children(self.system()) }

    pub fn child_orbits(&self, c: CelestialCoord) -> Result<Vec<i32>> {
        Ok(self.database.children(c)?.into_iter().map(|x| if c.planet == 0 { x.planet } else { x.satellite }).collect())
    }

    fn parent(c: CelestialCoord) -> CelestialCoord {
        if c.satellite != 0 { CelestialCoord { satellite: 0, ..c } } else { CelestialCoord::system(c.location) }
    }
    fn orbit_number(c: CelestialCoord) -> i32 { if c.satellite != 0 { c.satellite } else { c.planet } }
    pub fn child(c: CelestialCoord, orbit: i32) -> CelestialCoord {
        if c.planet == 0 { CelestialCoord { planet: orbit, ..c } } else { CelestialCoord { satellite: orbit, ..c } }
    }

    /// `coordinateSeed` (keeping Vanilla's `isPlanetaryBody() && orbitNumber() || 0`,
    /// which is 1 for every planet).
    fn coordinate_seed(c: CelestialCoord, mix: &str) -> u64 {
        let (planet, satellite) = if c.satellite != 0 { (c.planet, c.satellite) } else if c.planet != 0 { (1, 0) } else { (0, 0) };
        static_u64(&[StaticPart::I32(c.location[0]), StaticPart::I32(c.location[1]), StaticPart::I32(c.location[2]),
            StaticPart::I32(planet), StaticPart::I32(satellite), StaticPart::Str(mix)])
    }

    /// `planetOrbitDistance`.
    pub fn planet_orbit_distance(&self, c: CelestialCoord) -> Result<f32> {
        if c.planet == 0 { return Ok(0.0); }
        let mut random = RandomSource::new(Self::coordinate_seed(c, "PlanetOrbitDistance"));
        let parent = Self::parent(c);
        let mut distance = self.planet_size(parent)? / 2.0;
        let orbit = Self::orbit_number(c);
        for i in 0..orbit {
            if i > 0 && i < orbit { distance += self.cluster_size(Self::child(parent, i))?; }
            let padding = if c.satellite == 0 { self.config.planetary_orbit_padding } else { self.config.satellite_orbit_padding };
            distance += random.f32_range(padding[0], padding[1]);
        }
        Ok(distance + self.cluster_size(c)? / 2.0)
    }

    /// `orbitInterval`.
    pub fn orbit_interval(&self, distance: f32, moon: bool) -> f32 {
        let g = if moon { self.config.planet_gravitational_constant } else { self.config.star_gravitational_constant };
        let speed = (g / distance).sqrt();
        (distance * 2.0 * std::f32::consts::PI) / speed
    }

    /// `orbitPosition`.
    pub fn orbit_position(&self, orbit: &CelestialOrbit, time: f64) -> Result<[f32; 2]> {
        let target = if orbit.target.planet != 0 { self.planet_position(orbit.target, time)? } else { [0.0, 0.0] };
        let distance = magnitude(orbit.enter_position);
        let interval = self.orbit_interval(distance, false);
        let offset = ((time - orbit.enter_time) % interval as f64) as f32 / interval;
        let back = [-orbit.enter_position[0], -orbit.enter_position[1]];
        let angle = back[1].atan2(back[0]) + (orbit.direction as f32 * offset * (std::f32::consts::PI * 2.0));
        let p = with_angle(angle, distance);
        Ok([target[0] + p[0], target[1] + p[1]])
    }

    /// `clusterSize`.
    pub fn cluster_size(&self, c: CelestialCoord) -> Result<f32> {
        if c.planet != 0 && c.satellite == 0 && self.child_orbits(Self::parent(c))?.contains(&c.planet) {
            let mut orbits = self.child_orbits(c)?;
            orbits.sort_unstable();
            if let Some(&last) = orbits.last() {
                let outer = Self::child(c, last);
                return Ok(self.planet_orbit_distance(outer)? * 2.0 + self.planet_size(outer)?);
            }
        }
        self.planet_size(c)
    }

    /// `planetSize`.
    pub fn planet_size(&self, c: CelestialCoord) -> Result<f32> {
        if c.is_null() { return Ok(0.0); }
        if c.planet == 0 { return Ok(self.config.star_size); }
        if !self.child_orbits(Self::parent(c))?.contains(&Self::orbit_number(c)) { return Ok(self.config.empty_orbit_size); }
        if let Some(visitable) = self.database.parameters(c)?.and_then(|p| p.visitable) {
            if visitable["type"] == "FloatingDungeonWorldParameters" {
                let name = visitable["typeName"].as_str().unwrap_or("");
                if let Some((_, s)) = self.config.floating_dungeon_world_sizes.iter().find(|(k, _)| k == name) { return Ok(*s); }
            }
            let width = visitable["worldSize"].get(0).and_then(JsonValue::as_u64).unwrap_or(0) as u32;
            let mut size = 0.0;
            for &(min, s) in &self.config.planet_sizes {
                if width >= min { size = s; } else { break; }
            }
            return Ok(size);
        }
        Ok(self.config.unvisitable_planet_size)
    }

    /// `planetPosition` at universe time `time`.
    pub fn planet_position(&self, c: CelestialCoord, time: f64) -> Result<[f32; 2]> {
        if c.planet == 0 { return Ok([0.0, 0.0]); }
        let mut random = RandomSource::new(Self::coordinate_seed(c, "PlanetSystemPosition"));
        let parent = self.planet_position(Self::parent(c), time)?;
        let distance = self.planet_orbit_distance(c)?;
        let interval = self.orbit_interval(distance, c.satellite != 0);
        let start = random.f32() as f64;
        let offset = (time % interval as f64) / interval as f64;
        let direction = if random.f32() > 0.5 { 1.0 } else { -1.0 };
        let angle = ((start + direction * offset) * (PI * 2.0)) as f32;
        Ok([parent[0] + angle.cos() * distance, parent[1] + angle.sin() * distance])
    }

    /// `systemLocationPosition` (system objects are not tracked yet).
    pub fn location_position(&self, location: &SystemLocation, time: f64) -> Result<Option<[f32; 2]>> {
        Ok(match location {
            SystemLocation::Coordinate(c) => Some(self.planet_position(*c, time)?),
            SystemLocation::Orbit(o) => Some(self.orbit_position(o, time)?),
            SystemLocation::Position(p) => Some(*p),
            SystemLocation::Object(uuid) => self.object_positions.get(uuid).copied(),
            SystemLocation::None => None,
        })
    }

    /// `randomArrivalPosition` (an unseeded RandomSource).
    pub fn random_arrival_position(&self) -> [f32; 2] {
        let mut rand = RandomSource::new(process_u64());
        let [lo, hi] = self.config.arrival_range;
        let range = lo + rand.f32() * (hi - lo);
        with_angle(rand.f32() * std::f32::consts::PI * 2.0, range)
    }

    /// The asteroid field a free-space position is within beam distance of
    /// (`clientWarpAction` / `locationSkyParameters`), with its x target.
    pub fn asteroid_field_near(&self, position: [f32; 2], time: f64) -> Result<Option<(CelestialCoord, f32)>> {
        for planet in self.planets()? {
            if (magnitude(position) - magnitude(self.planet_position(planet, time)?)).abs() > self.config.asteroid_beam_distance { continue; }
            if let Some(v) = self.database.parameters(planet)?.and_then(|p| p.visitable) {
                if v["type"] == "AsteroidsWorldParameters" {
                    let width = v["worldSize"].get(0).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
                    let angle = position[1].atan2(position[0]);
                    return Ok(Some((planet, (angle / (2.0 * std::f32::consts::PI)) * width)));
                }
            }
        }
        Ok(None)
    }
}

/// The server's `SystemClientShip`.
#[derive(Debug, Clone)]
pub struct ClientShip {
    pub uuid: [u8; 16],
    pub location: SystemLocation,
    pub destination: SystemLocation,
    pub position: [f32; 2],
    pub speed: f32,
    orbit: Option<CelestialOrbit>,
    depart_timer: f32,
}

impl ClientShip {
    pub fn new(geometry: &SystemGeometry, uuid: [u8; 16], speed: f32, location: SystemLocation, time: f64) -> Result<Self> {
        let position = geometry.location_position(&location, time)?.unwrap_or_default();
        Ok(Self { uuid, location, destination: SystemLocation::None, position, speed, orbit: None, depart_timer: 0.0 })
    }

    pub fn flying(&self) -> bool { self.location.is_none() }

    #[cfg(test)]
    pub fn test_ship(uuid: [u8; 16], location: SystemLocation) -> Self {
        let position = match location { SystemLocation::Position(p) => p, _ => [0.0, 0.0] };
        Self { uuid, location, destination: SystemLocation::None, position, speed: 30.0, orbit: None, depart_timer: 0.0 }
    }

    /// `setDestination`.
    pub fn set_destination(&mut self, geometry: &SystemGeometry, destination: SystemLocation) {
        match self.location {
            SystemLocation::Coordinate(_) | SystemLocation::Object(_) => self.depart_timer = geometry.config.ship_depart_time,
            _ if self.destination.is_none() => self.depart_timer = geometry.config.ship_space_depart_time,
            _ => {}
        }
        self.destination = destination;
        self.location = SystemLocation::None;
    }

    /// `SystemClientShip::serverUpdate`.
    pub fn server_update(&mut self, geometry: &SystemGeometry, time: f64, dt: f32) -> Result<()> {
        if let SystemLocation::Orbit(orbit) = &mut self.destination { orbit.enter_time = time; }
        let position = self.position;
        let near_orbit = |planet: CelestialCoord| -> Result<CelestialOrbit> {
            let to_ship = sub(geometry.planet_position(planet, time)?, position);
            Ok(CelestialOrbit { target: planet, direction: 1, enter_time: time,
                enter_position: with_angle(to_ship[1].atan2(to_ship[0]), geometry.planet_size(planet)? / 2.0 + geometry.config.ship_orbit_distance) })
        };
        match self.location {
            SystemLocation::Coordinate(c) => {
                if self.orbit.map_or(true, |o| o.target != c) { self.orbit = Some(near_orbit(c)?); }
            }
            SystemLocation::None => {
                self.depart_timer = (self.depart_timer - dt).max(0.0);
                if self.depart_timer > 0.0 { return Ok(()); }
                if let SystemLocation::Coordinate(c) = self.destination {
                    if self.orbit.map_or(true, |o| o.target != c) { self.orbit = Some(near_orbit(c)?); }
                } else {
                    self.orbit = None;
                }
                let pos = self.position;
                let destination = match &mut self.orbit {
                    Some(orbit) => { orbit.enter_time = time; geometry.orbit_position(orbit, time)? }
                    None => geometry.location_position(&self.destination, time)?.unwrap_or(pos),
                };
                let to_target = sub(destination, pos);
                let arrived = if magnitude(to_target) == 0.0 { true } else {
                    let step = normalized(to_target);
                    let next = [pos[0] + step[0] * self.speed * dt, pos[1] + step[1] * self.speed * dt];
                    let remaining = sub(destination, next);
                    let overshoot = magnitude(remaining) == 0.0 || {
                        let r = normalized(remaining);
                        r[0] * step[0] + r[1] * step[1] < 0.0
                    };
                    if !overshoot { self.position = next; return Ok(()); }
                    true
                };
                if arrived {
                    self.location = self.destination;
                    self.destination = SystemLocation::None;
                }
            }
            _ => {}
        }
        if let Some(orbit) = &self.orbit {
            self.position = geometry.orbit_position(orbit, time)?;
        } else if let Some(p) = geometry.location_position(&self.location, time)? {
            self.position = p;
        }
        Ok(())
    }

    /// `netStore`: uuid + systemLocation.
    pub fn net_store(&self) -> Vec<u8> {
        let mut w = DataWriter::new();
        w.write_raw(&self.uuid);
        self.location.write(&mut w);
        w.into_inner()
    }
}

/// `SystemObjectConfig` (`systemObjectConfig(name, uuid)`; orbitDistance
/// and lifeTime come from the global Random like Vanilla).
#[derive(Debug, Clone)]
pub struct SystemObjectConfig {
    pub name: String,
    pub moving: bool,
    pub speed: f32,
    pub orbit_distance: f32,
    pub life_time: f32,
    pub permanent: bool,
    /// `warpAction` (printed WorldId of a WarpToWorld, e.g. "InstanceWorld:pirateship").
    pub warp_action: String,
    pub threat_level: Option<f32>,
    pub sky_parameters: JsonValue,
    pub parameters: JsonValue,
    pub generated_parameters: Vec<(String, String)>,
}

impl SystemObjectConfig {
    pub fn load(config: &JsonValue, name: &str) -> Result<Self> {
        let c = config.get(name).with_context(|| format!("unknown system object '{name}'"))?;
        let pair = |k: &str| -> [f32; 2] {
            c.get(k).and_then(JsonValue::as_array).map_or([0.0, 0.0], |a| [
                a.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32,
                a.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32])
        };
        let mut rand = RandomSource::new(process_u64());
        let orbit = pair("orbitRange");
        let life = pair("lifeTime");
        Ok(Self {
            name: name.to_owned(),
            moving: c.get("moving").and_then(JsonValue::as_bool).context("system object moving")?,
            speed: c.get("speed").and_then(JsonValue::as_f64).context("system object speed")? as f32,
            orbit_distance: rand.f32_range(orbit[0], orbit[1]),
            life_time: rand.f32_range(life[0], life[1]),
            permanent: c.get("permanent").and_then(JsonValue::as_bool).unwrap_or(false),
            warp_action: c.get("warpAction").and_then(JsonValue::as_str).unwrap_or("").to_owned(),
            threat_level: c.get("threatLevel").and_then(JsonValue::as_f64).map(|v| v as f32),
            sky_parameters: c.get("skyParameters").cloned().unwrap_or(JsonValue::Null),
            parameters: c.get("parameters").cloned().unwrap_or_else(|| json!({})),
            generated_parameters: c.get("generatedParameters").and_then(JsonValue::as_object)
                .map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned())).collect()).unwrap_or_default(),
        })
    }
}

/// The server's `SystemObject`.
#[derive(Debug, Clone)]
pub struct SystemObject {
    pub uuid: [u8; 16],
    pub config: SystemObjectConfig,
    pub spawn_time: f64,
    pub position: [f32; 2],
    pub orbit: Option<CelestialOrbit>,
    approach: Option<CelestialCoord>,
    /// Instance parameters (generated names etc.), merged over the config's.
    pub parameters: serde_json::Map<String, JsonValue>,
    pub should_destroy: bool,
}

impl SystemObject {
    pub fn new(config: SystemObjectConfig, uuid: [u8; 16], position: [f32; 2], spawn_time: f64, parameters: serde_json::Map<String, JsonValue>) -> Self {
        Self { uuid, config, spawn_time, position, orbit: None, approach: None, parameters, should_destroy: false }
    }

    pub fn permanent(&self) -> bool { self.config.permanent }

    /// `enterOrbit(target, targetPosition, time)` (random direction).
    pub fn enter_orbit(&mut self, target: CelestialCoord, target_position: [f32; 2], time: f64) {
        let direction = if RandomSource::new(process_u64()).f32() > 0.5 { 1 } else { -1 };
        self.orbit = Some(CelestialOrbit { target, direction, enter_time: time, enter_position: sub(target_position, self.position) });
        self.approach = None;
    }

    pub fn orbit_target(&self) -> Option<CelestialCoord> { self.orbit.map(|o| o.target) }

    /// `SystemObject::serverUpdate`. `taken`: planets other objects orbit;
    /// `ships_here`: whether a ship is at this object.
    pub fn server_update(&mut self, geometry: &SystemGeometry, time: f64, dt: f32, taken: &[CelestialCoord], ships_here: bool) -> Result<()> {
        if !self.config.permanent && self.spawn_time > 0.0 && time > self.spawn_time + self.config.life_time as f64 { self.should_destroy = true; }
        if let Some(orbit) = &self.orbit {
            self.position = geometry.orbit_position(orbit, time)?;
        } else if self.config.permanent || !self.config.moving {
            self.enter_orbit(CelestialCoord::system(geometry.location), [0.0, 0.0], time);
        } else if let Some(approach) = self.approach.filter(|a| !a.is_null()) {
            if ships_here { return Ok(()); }
            if approach.planet != 0 {
                let target = geometry.planet_position(approach, time)?;
                let to = sub(target, self.position);
                let step = if magnitude(to) == 0.0 { [0.0, 0.0] } else { normalized(to) };
                self.position = [self.position[0] + step[0] * self.config.speed * dt, self.position[1] + step[1] * self.config.speed * dt];
                if magnitude(sub(target, self.position)) < geometry.planet_size(approach)? + self.config.orbit_distance {
                    self.enter_orbit(approach, target, time);
                }
            } else {
                self.enter_orbit(approach, [0.0, 0.0], time);
            }
        } else {
            let free: Vec<_> = geometry.planets()?.into_iter().filter(|p| !taken.contains(p)).collect();
            if !free.is_empty() {
                let mut rand = RandomSource::new(process_u64());
                self.approach = Some(free[rand.u64_range(0, free.len() as u64 - 1) as usize]);
            }
        }
        Ok(())
    }

    /// `netStore`: uuid, name, position, instance parameters.
    pub fn net_store(&self) -> Result<Vec<u8>> {
        let mut w = DataWriter::new();
        w.write_raw(&self.uuid);
        w.write_string(&self.config.name);
        w.write_f32(self.position[0]);
        w.write_f32(self.position[1]);
        w.write_vlq_u64(self.parameters.len() as u64);
        for (k, v) in &self.parameters { w.write_string(k); w.write_json(v)?; }
        Ok(w.into_inner())
    }

    /// `diskStore`.
    pub fn disk_store(&self) -> JsonValue {
        let orbit = self.orbit.map_or(JsonValue::Null, |o| SystemLocation::Orbit(o).to_json()[1].clone());
        json!({"uuid": hex(&self.uuid), "name": self.config.name, "orbit": orbit,
            "spawnTime": self.spawn_time, "position": self.position, "parameters": self.parameters})
    }

    /// `SystemObject(system, diskStore)`.
    pub fn from_disk(objects_config: &JsonValue, store: &JsonValue) -> Result<Self> {
        let uuid = parse_uuid(store.get("uuid").and_then(JsonValue::as_str).context("system object uuid")?).context("system object uuid")?;
        let name = store.get("name").and_then(JsonValue::as_str).context("system object name")?;
        let config = SystemObjectConfig::load(objects_config, name)?;
        let orbit = match SystemLocation::from_json(&json!(["orbit", store.get("orbit").cloned().unwrap_or(JsonValue::Null)])) {
            SystemLocation::Orbit(o) => Some(o),
            _ => None,
        };
        let p = store.get("position").and_then(JsonValue::as_array);
        let position = p.map_or([0.0, 0.0], |a| [
            a.first().and_then(JsonValue::as_f64).unwrap_or(0.0) as f32,
            a.get(1).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32]);
        let parameters = store.get("parameters").and_then(JsonValue::as_object).cloned().unwrap_or_default();
        let mut object = Self::new(config, uuid, position, store.get("spawnTime").and_then(JsonValue::as_f64).unwrap_or(0.0), parameters);
        object.orbit = orbit;
        Ok(object)
    }

    /// `objectWarpAction`: the instance World gets this object's uuid and
    /// its threat level (or the system's spaceThreatLevel).
    pub fn warp_world(&self, system_threat: Option<f32>) -> Option<String> {
        let instance = self.config.warp_action.strip_prefix("InstanceWorld:")?;
        let instance = instance.split(':').next().unwrap_or(instance);
        let level = self.config.threat_level.or(system_threat);
        let level = level.map_or("-".to_owned(), |l| crate::worldgen::celestial_sky::cpp_float(l as f64));
        Some(format!("InstanceWorld:{instance}:{}:{level}", hex(&self.uuid)))
    }
}

pub fn hex(uuid: &[u8; 16]) -> String { uuid.iter().map(|b| format!("{b:02x}")).collect() }

pub fn parse_uuid(h: &str) -> Option<[u8; 16]> {
    let mut out = [0u8; 16];
    if h.len() != 32 { return None; }
    for (i, b) in out.iter_mut().enumerate() { *b = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok()?; }
    Some(out)
}

pub fn random_uuid() -> [u8; 16] {
    let mut rand = RandomSource::new(process_u64());
    let (a, b) = (rand.u64(), rand.u64());
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a.to_be_bytes());
    out[8..].copy_from_slice(&b.to_be_bytes());
    out
}

impl SystemGeometry {
    /// `randomObjectSpawnPosition(rand)`.
    pub fn random_object_spawn_position(&self, rand: &mut RandomSource) -> Result<[f32; 2]> {
        let system = self.system();
        let mut orbits = self.child_orbits(system)?;
        orbits.sort_unstable();
        let padding = self.config.object_spawn_padding;
        let Some(&first) = orbits.first() else {
            return Ok(with_angle(rand.f32() * std::f32::consts::PI * 2.0, self.config.star_size));
        };
        let mut ranges = Vec::new();
        let span = |inner: CelestialCoord, outer: CelestialCoord| -> Result<[f32; 2]> {
            let min = self.planet_orbit_distance(inner)? + self.cluster_size(inner)? / 2.0 + padding;
            let max = self.planet_orbit_distance(outer)? - self.cluster_size(outer)? / 2.0 - padding;
            Ok([min, max])
        };
        ranges.push(span(system, Self::child(system, first))?);
        for pair in orbits.windows(2) { ranges.push(span(Self::child(system, pair[0]), Self::child(system, pair[1]))?); }
        let outer = Self::child(system, *orbits.last().expect("orbits"));
        let rim = self.planet_orbit_distance(outer)? + self.cluster_size(outer)? / 2.0 + padding;
        ranges.push([rim, rim + padding]);
        let range = ranges[rand.u64_range(0, ranges.len() as u64 - 1) as usize];
        // `withAngle(randf() * 2pi, min + randf() * span)`: Vanilla (MSVC) evaluates call arguments right to left, so the last argument draws first.
        let distance = range[0] + rand.f32() * (range[1] - range[0]);
        Ok(with_angle(rand.f32() * std::f32::consts::PI * 2.0, distance))
    }

    /// `addObject(object, doRangeCheck)`'s range check: outside the star,
    /// inside the outer rim, clear of planet clusters and permanent objects.
    pub fn object_position_allowed(&self, position: [f32; 2], permanent_radii: &[f32]) -> Result<bool> {
        let system = self.system();
        let mut orbits = self.child_orbits(system)?;
        orbits.sort_unstable();
        let Some(&last) = orbits.last() else { return Ok(true); };
        let padding = self.config.client_object_spawn_padding;
        let outer = Self::child(system, last);
        let max = self.planet_orbit_distance(outer)? + self.cluster_size(outer)? / 2.0 + padding + padding;
        let min = self.planet_size(system)? / 2.0 + padding;
        let radius = magnitude(position);
        if radius > max || radius < min { return Ok(false); }
        for planet in self.planets()? {
            if (radius - self.planet_orbit_distance(planet)?).abs() < self.cluster_size(planet)? / 2.0 + padding { return Ok(false); }
        }
        Ok(!permanent_radii.iter().any(|r| (radius - r).abs() < padding))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_location_round_trips() {
        let orbit = CelestialOrbit { target: CelestialCoord { location: [1, 2, 3], planet: 4, satellite: 0 }, direction: 1, enter_time: 12.5, enter_position: [1.5, -2.0] };
        for location in [SystemLocation::None, SystemLocation::Coordinate(orbit.target), SystemLocation::Orbit(orbit),
            SystemLocation::Object([7; 16]), SystemLocation::Position([3.0, 4.0])] {
            let mut w = DataWriter::new();
            location.write(&mut w);
            let bytes = w.into_inner();
            assert_eq!(SystemLocation::read(&mut DataReader::new(&bytes)).unwrap(), location);
            assert_eq!(SystemLocation::from_json(&location.to_json()), location);
        }
    }
}

#[cfg(test)]
mod real_asset_tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    /// A ship orbiting one planet of a real system flies to another: it
    /// waits departTime, travels at its speed, and arrives (location = the
    /// destination coordinate, destination cleared) after distance / speed.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn ship_flies_between_planets_of_a_system() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = Arc::new(CelestialMasterDatabase::new(root.clone()).unwrap());
        let config = Arc::new(SystemConfig::from_json(&root.assets().read_json("/systemworld.config").unwrap()).unwrap());
        let location = [370321524, -427688776, -216844235];
        let geometry = SystemGeometry::new(location, config.clone(), database);
        let planets = geometry.planets().unwrap();
        assert!(planets.len() >= 2, "system has planets: {planets:?}");
        let (from, to) = (planets[0], planets[planets.len() - 1]);
        let mut time = 1000.0f64;
        let mut ship = ClientShip::new(&geometry, [3; 16], config.ship_speed, SystemLocation::Coordinate(from), time).unwrap();
        ship.server_update(&geometry, time, 0.05).unwrap();
        ship.set_destination(&geometry, SystemLocation::Coordinate(to));
        assert!(ship.flying());
        let start = ship.position;
        let mut ticks = 0;
        while ship.flying() {
            time += 0.05;
            ship.server_update(&geometry, time, 0.05).unwrap();
            ticks += 1;
            assert!(ticks < 20 * 600, "arrives within ten minutes");
            if ticks == 20 { assert_eq!(ship.position, start, "waits departTime before moving"); }
        }
        assert_eq!(ship.location, SystemLocation::Coordinate(to));
        assert!(ship.destination.is_none());
        let travel = magnitude(sub(geometry.planet_position(to, time).unwrap(), start));
        let seconds = ticks as f32 * 0.05;
        eprintln!("{from} -> {to}: {seconds:.1} s, ~{travel:.0} units");
        assert!(seconds > config.ship_depart_time, "took departTime plus travel");
    }
}

#[cfg(test)]
mod object_tests {
    use super::*;
    use crate::assets::{AssetDatabase, AssetDatabaseOptions};

    /// Real system objects: a station orbits the star (permanent, solar
    /// orbit), an anomaly gets a generated name, both net-store, disk-store
    /// round trip, and station warps carry the object uuid and threat level.
    #[test]
    #[ignore = "requires FLUX_TEST_ASSETS containing legally supplied packed.pak"]
    fn system_objects_behave_like_vanilla() {
        let assets_path = std::path::PathBuf::from(std::env::var_os("FLUX_TEST_ASSETS").expect("set FLUX_TEST_ASSETS"));
        let assets = Arc::new(AssetDatabase::discover(&[assets_path], AssetDatabaseOptions::default()).unwrap());
        let root = Arc::new(crate::root::RustRoot::build(assets, &crate::config::LuaConfig::default()).unwrap());
        let database = Arc::new(CelestialMasterDatabase::new(root.clone()).unwrap());
        let config = Arc::new(SystemConfig::from_json(&root.assets().read_json("/systemworld.config").unwrap()).unwrap());
        let objects = root.assets().read_json("/system_objects.config").unwrap();
        let geometry = SystemGeometry::new([370321524, -427688776, -216844235], config, database);
        let mut rand = RandomSource::new(7);
        let position = geometry.random_object_spawn_position(&mut rand).unwrap();
        let mut station = SystemObject::new(SystemObjectConfig::load(&objects, "spacestation_electronics").unwrap(), [9; 16], position, 100.0, Default::default());
        station.server_update(&geometry, 100.0, 0.05, &[], false).unwrap();
        assert_eq!(station.orbit_target(), Some(geometry.system()), "stations orbit the star");
        let before = station.position;
        station.server_update(&geometry, 400.0, 0.05, &[], false).unwrap();
        assert_ne!(station.position, before, "and move along the orbit");
        assert!(!station.should_destroy, "permanent");
        assert_eq!(station.warp_world(Some(3.0)).unwrap(), format!("InstanceWorld:spacestation_electronics:{}:1", hex(&[9; 16])));
        let restored = SystemObject::from_disk(&objects, &station.disk_store()).unwrap();
        assert_eq!((restored.uuid, restored.position, restored.orbit), (station.uuid, station.position, station.orbit));
        assert!(!station.net_store().unwrap().is_empty());

        let names = crate::starbound_lua::name_generator::PatternedNameGenerator::compile(root.assets().as_ref()).unwrap();
        let anomaly = SystemObjectConfig::load(&objects, "anomaly").unwrap();
        let (key, rules) = anomaly.generated_parameters.first().cloned().expect("anomaly generates a name");
        let name = names.generate_name(root.assets().as_ref(), &rules, 42).unwrap();
        assert!(!name.is_empty(), "{key} generated");
        let mut anomaly = SystemObject::new(anomaly, [8; 16], position, 100.0, Default::default());
        anomaly.server_update(&geometry, 100.0 + anomaly.config.life_time as f64 + 1.0, 0.05, &[], false).unwrap();
        assert!(anomaly.should_destroy, "temporary objects expire after lifeTime");
    }
}
