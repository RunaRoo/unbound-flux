use crate::game::ids::WorldStep;
use serde::{Deserialize, Serialize};

pub const WORLD_TIMESTEP: f32 = 1.0 / 60.0;
pub const SYSTEM_WORLD_TIMESTEP: f32 = 1.0 / 20.0;

/// Integer-step simulation clock.  World state is indexed by steps so replay
/// and persistence do not accumulate floating-point wall-clock drift.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimulationClock {
    step: WorldStep,
}

impl SimulationClock {
    pub const fn new(step: WorldStep) -> Self { Self { step } }
    pub const fn step(self) -> WorldStep { self.step }

    pub fn advance(&mut self) -> WorldStep {
        self.step.0 = self.step.0.wrapping_add(1);
        self.step
    }

    pub fn advance_by(&mut self, steps: u64) -> WorldStep {
        self.step.0 = self.step.0.wrapping_add(steps);
        self.step
    }

    pub fn world_seconds(self) -> f64 { self.step.0 as f64 / 60.0 }
    pub fn system_seconds(self) -> f64 { self.step.0 as f64 / 20.0 }
}
