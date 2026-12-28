//! The server side of Vanilla `Sky` flight: startFlying,
//! stopFlyingAt, jumpTo and the Disembarking → Warp (SpeedingUp → Maintain →
//! SlowingDown) → Arriving → None state machine, ticked at WorldTimestep.
//! Clients follow the authoritative flyingType / warpPhase / skyType /
//! skyParameters from the Sky net state; offsets are only read when a client
//! first loads the Sky.

use crate::network::protocol::data_stream::DataWriter;
use anyhow::Result;
use serde_json::Value as JsonValue;
use std::sync::Arc;

pub const SKY_ORBITAL: i64 = 3;
pub const SKY_WARP: i64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlyingType { None = 0, Disembarking = 1, Warp = 2, Arriving = 3 }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpPhase { SlowingDown = -1, Maintain = 0, SpeedingUp = 1 }

#[derive(Debug, Clone)]
pub struct FlightSky {
    settings: Arc<JsonValue>,
    pub sky_parameters: JsonValue,
    pub sky_type: i64,
    flying_type: FlyingType,
    last_flying_type: FlyingType,
    warp_phase: WarpPhase,
    last_warp_phase: WarpPhase,
    flying_timer: f32,
    enter_hyperspace: bool,
    start_in_warp: bool,
    world_move_offset: [f32; 2],
    star_move_offset: [f32; 2],
    path_rotation: f32,
    dest_world: Option<JsonValue>,
    /// Bumped whenever a net-visible element changes.
    pub revision: u64,
}

fn q(settings: &JsonValue, key: &str) -> f32 { settings.get(key).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 }
fn with_angle(angle: f32, magnitude: f32) -> [f32; 2] { [angle.cos() * magnitude, angle.sin() * magnitude] }

impl FlightSky {
    /// `Sky(skyParameters, inOrbit = true)`.
    pub fn orbital(settings: Arc<JsonValue>, sky_parameters: JsonValue) -> Self {
        Self {
            settings, sky_parameters, sky_type: SKY_ORBITAL,
            flying_type: FlyingType::None, last_flying_type: FlyingType::None,
            warp_phase: WarpPhase::Maintain, last_warp_phase: WarpPhase::Maintain,
            flying_timer: 0.0, enter_hyperspace: false, start_in_warp: false,
            world_move_offset: [0.0; 2], star_move_offset: [0.0; 2], path_rotation: 0.0,
            dest_world: None, revision: 1,
        }
    }

    pub fn flying(&self) -> bool { self.flying_type != FlyingType::None }
    /// FlyingTypeNames.getRight(flyingType()).
    pub fn flying_type_name(&self) -> &'static str {
        match self.flying_type { FlyingType::None => "none", FlyingType::Disembarking => "disembarking",
            FlyingType::Warp => "warp", FlyingType::Arriving => "arriving" }
    }
    /// WarpPhaseNames.getRight(warpPhase()).
    pub fn warp_phase_name(&self) -> &'static str {
        match self.warp_phase { WarpPhase::SlowingDown => "slowingdown", WarpPhase::Maintain => "maintain",
            WarpPhase::SpeedingUp => "speedingup" }
    }

    /// `Sky::startFlying(enterHyperspace, startInWarp)`.
    pub fn start_flying(&mut self, enter_hyperspace: bool, start_in_warp: bool) {
        self.flying_type = if start_in_warp { FlyingType::Warp } else { FlyingType::Disembarking };
        self.flying_timer = 0.0;
        self.enter_hyperspace = enter_hyperspace;
        self.start_in_warp = start_in_warp;
        self.state_update();
        self.revision += 1;
    }

    /// `WorldServer::stopFlyingSkyAt`: `stopFlyingAt(dest)` + Orbital.
    pub fn stop_flying_at(&mut self, destination: JsonValue) {
        self.dest_world = Some(destination);
        if self.sky_type != SKY_ORBITAL { self.sky_type = SKY_ORBITAL; self.revision += 1; }
    }

    /// `WorldServer::setOrbitalSky`: `jumpTo` + Orbital.
    pub fn jump_to(&mut self, sky_parameters: JsonValue) {
        self.sky_parameters = sky_parameters;
        self.sky_type = SKY_ORBITAL;
        self.revision += 1;
    }

    fn speedup_time(&self) -> f32 { q(&self.settings, if self.enter_hyperspace { "hyperspaceSpeedupTime" } else { "speedupTime" }) }
    fn slowdown_time(&self) -> f32 { q(&self.settings, if self.enter_hyperspace { "hyperspaceSlowdownTime" } else { "slowdownTime" }) }
    fn space(&self) -> bool { self.sky_parameters.get("skyType").and_then(JsonValue::as_str) == Some("space") }

    /// `controlledMovement(path, origin, timeOffset)`: true when finished.
    fn controlled_movement(&mut self, path_key: &str, origin_key: &str, time: f32) -> bool {
        let path = self.settings.get(path_key).and_then(JsonValue::as_array).cloned().unwrap_or_default();
        let origin = self.settings.get(origin_key).cloned().unwrap_or_default();
        let deg = |v: &JsonValue| v.get("rotation").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32 * std::f32::consts::PI / 180.0;
        let mut previous_time = 0.0f32;
        let mut previous_rotation = deg(&origin);
        let mut step_time = 0.0f32;
        for entry in &path {
            let rotation = deg(entry);
            step_time += entry.get("time").and_then(JsonValue::as_f64).unwrap_or(0.0) as f32;
            if time <= step_time {
                let t = (time - previous_time) / (step_time - previous_time);
                self.path_rotation = previous_rotation + (rotation - previous_rotation) * t;
                return false;
            }
            previous_time = step_time;
            previous_rotation = rotation;
        }
        true
    }

    /// `Sky::update()` (server: flight timers and transitions).
    pub fn update(&mut self, dt: f32) {
        let before = (self.flying_type, self.warp_phase, self.sky_type, self.revision);
        if self.flying() {
            self.flying_timer += dt;
            match self.flying_type {
                FlyingType::Disembarking => {
                    let (path, origin) = if self.space() { ("spaceDisembarkPath", "spaceDisembarkOrigin") } else { ("disembarkPath", "disembarkOrigin") };
                    if self.controlled_movement(path, origin, self.flying_timer) { self.flying_type = FlyingType::Warp; }
                }
                FlyingType::Arriving => {
                    let (path, origin) = if self.space() { ("spaceArrivalPath", "spaceArrivalOrigin") } else { ("arrivalPath", "arrivalOrigin") };
                    if self.controlled_movement(path, origin, self.flying_timer) { self.flying_type = FlyingType::None; }
                }
                FlyingType::Warp => {
                    let speedup = self.speedup_time();
                    if self.warp_phase == WarpPhase::SpeedingUp && self.flying_timer >= speedup && !self.enter_hyperspace && self.dest_world.is_some() {
                        let dest = self.dest_world.take().unwrap_or_default();
                        self.sky_parameters = dest;
                        self.revision += 1;
                        self.warp_phase = WarpPhase::SlowingDown;
                    } else if self.warp_phase == WarpPhase::SpeedingUp && self.flying_timer >= speedup && self.enter_hyperspace {
                        self.warp_phase = WarpPhase::Maintain;
                    } else if self.warp_phase == WarpPhase::Maintain && self.flying_timer >= q(&self.settings, "flyingTimer") && self.dest_world.is_some() {
                        let dest = self.dest_world.take().unwrap_or_default();
                        self.sky_parameters = dest;
                        self.revision += 1;
                        self.warp_phase = WarpPhase::SlowingDown;
                    } else if self.warp_phase == WarpPhase::SlowingDown && self.flying_timer >= self.slowdown_time() {
                        self.flying_type = FlyingType::Arriving;
                    }
                }
                FlyingType::None => {}
            }
        } else {
            self.path_rotation = 0.0;
        }
        self.state_update();
        if (self.flying_type, self.warp_phase, self.sky_type) != (before.0, before.1, before.2) && self.revision == before.3 {
            self.revision += 1;
        }
    }

    /// `Sky::stateUpdate`.
    fn state_update(&mut self) {
        if self.last_flying_type != self.flying_type {
            self.flying_timer = 0.0;
            if self.flying_type == FlyingType::Warp {
                self.warp_phase = WarpPhase::SpeedingUp;
                if self.start_in_warp {
                    if self.enter_hyperspace { self.warp_phase = WarpPhase::Maintain; } else { self.flying_timer = self.speedup_time(); }
                    self.last_warp_phase = self.warp_phase;
                }
                let max_velocity = q(&self.settings, "flyMaxVelocity");
                self.world_move_offset = with_angle(self.path_rotation, max_velocity / 2.0 * self.speedup_time());
                self.star_move_offset = with_angle(0.0, (max_velocity * q(&self.settings, "starVelocityFactor")) / 2.0 * self.speedup_time());
            }
        }
        if self.last_warp_phase != self.warp_phase {
            self.flying_timer = 0.0;
            match self.warp_phase {
                WarpPhase::Maintain => self.sky_type = SKY_WARP, // enterHyperspace
                WarpPhase::SlowingDown => {
                    // exitHyperspace
                    self.sky_type = SKY_ORBITAL;
                    let origin = if self.space() { "spaceArrivalOrigin" } else { "arrivalOrigin" };
                    self.path_rotation = self.settings.get(origin).and_then(|o| o.get("rotation")).and_then(JsonValue::as_f64).unwrap_or(0.0) as f32
                        * std::f32::consts::PI / 180.0;
                    let max_velocity = q(&self.settings, "flyMaxVelocity");
                    self.world_move_offset = with_angle(0.0, max_velocity / 2.0 * self.slowdown_time());
                    self.star_move_offset = with_angle(0.0, (max_velocity * q(&self.settings, "starVelocityFactor")) / 2.0 * self.slowdown_time());
                }
                WarpPhase::SpeedingUp => {}
            }
        }
        self.last_flying_type = self.flying_type;
        self.last_warp_phase = self.warp_phase;
    }

    /// Full `Sky` NetElementTopGroup state (`writeNetStates`) at epoch `time`.
    pub fn full_net_state(&self, time: f64) -> Result<Vec<u8>> {
        write_sky_state(&self.sky_parameters, self.sky_type, time, self.flying_type as u64, self.enter_hyperspace, self.start_in_warp,
            self.world_move_offset, self.star_move_offset, self.warp_phase as i64, self.flying_timer)
    }
}

/// The ten Sky net elements as a full NetElementTop store.
#[allow(clippy::too_many_arguments)]
pub fn write_sky_state(sky_parameters: &JsonValue, sky_type: i64, time: f64, flying_type: u64, enter_hyperspace: bool, start_in_warp: bool,
    world_move: [f32; 2], star_move: [f32; 2], warp_phase: i64, flying_timer: f32) -> Result<Vec<u8>> {
    let mut parameters = DataWriter::new();
    parameters.write_json(sky_parameters)?;
    let mut w = DataWriter::new();
    w.write_bool(true); // full NetElementTop state
    w.write_bytes(&parameters.into_inner());
    w.write_vlq_i64(sky_type);
    w.write_f64(time);
    w.write_vlq_u64(flying_type);
    w.write_bool(enter_hyperspace);
    w.write_bool(start_in_warp);
    w.write_f32(world_move[0]);
    w.write_f32(world_move[1]);
    w.write_f32(star_move[0]);
    w.write_f32(star_move[1]);
    w.write_vlq_i64(warp_phase);
    w.write_f32(flying_timer);
    Ok(w.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings() -> Arc<JsonValue> {
        Arc::new(json!({"flyMaxVelocity": 5000, "starVelocityFactor": 0.2, "speedupTime": 1.0, "hyperspaceSpeedupTime": 2.4,
            "flyingTimer": 4.0, "slowdownTime": 1.0, "hyperspaceSlowdownTime": 2.0,
            "disembarkOrigin": {"offset": [0, 0], "rotation": 0}, "disembarkPath": [{"offset": [0, 0], "rotation": 10, "time": 1.0}],
            "arrivalOrigin": {"offset": [0, 0], "rotation": 0}, "arrivalPath": [{"offset": [0, 0], "rotation": 0, "time": 2.0}]}))
    }

    /// Interstellar flight: disembark, speed up into hyperspace (Warp sky),
    /// hold until a destination exists and flyingTimer passed, slow down
    /// (Orbital sky, destination parameters), arrive, stop.
    #[test]
    fn interstellar_flight_follows_vanilla_phases() {
        let mut sky = FlightSky::orbital(settings(), json!({"seed": 1}));
        sky.start_flying(true, false);
        let dt = 1.0 / 60.0;
        let mut seen = Vec::new();
        for tick in 0..60 * 20 {
            // arriveShips runs right after flyShips for an existing World.
            if tick == 30 { sky.stop_flying_at(json!({"seed": 2})); }
            sky.update(dt);
            let state = (sky.flying_type, sky.warp_phase, sky.sky_type);
            if seen.last() != Some(&state) { seen.push(state); }
        }
        assert_eq!(seen, vec![
            (FlyingType::Disembarking, WarpPhase::Maintain, SKY_ORBITAL),
            (FlyingType::Warp, WarpPhase::SpeedingUp, SKY_ORBITAL),
            (FlyingType::Warp, WarpPhase::Maintain, SKY_WARP),
            (FlyingType::Warp, WarpPhase::SlowingDown, SKY_ORBITAL),
            (FlyingType::Arriving, WarpPhase::SlowingDown, SKY_ORBITAL),
            (FlyingType::None, WarpPhase::SlowingDown, SKY_ORBITAL),
        ]);
        assert_eq!(sky.sky_parameters, json!({"seed": 2}));
    }
}
