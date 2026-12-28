use crate::game::{SimulationClock, WorldId, WorldStep};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

pub type TimerId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTimer {
    pub id: TimerId,
    pub label: String,
    pub due_step: WorldStep,
    pub repeat_every_steps: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorldEvent {
    Advanced { from: WorldStep, to: WorldStep },
    PropertyChanged { key: String, previous: Option<Value>, current: Option<Value> },
    TimerScheduled { timer: ScheduledTimer },
    TimerCancelled { timer_id: TimerId },
    TimerFired { timer_id: TimerId, label: String, step: WorldStep },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub world_id: WorldId,
    pub clock: SimulationClock,
    pub properties: BTreeMap<String, Value>,
    pub timers: Vec<ScheduledTimer>,
    pub state_hash: String,
}

/// Minimal deterministic World state for W1.
///
/// The kernel has no network, native, Lua, entity, tile, or plugin dependency.
/// It is single-owner by design and becomes the state held by `WorldActor`.
pub struct WorldKernel {
    world_id: WorldId,
    clock: SimulationClock,
    /// Shared so gameplay Lua snapshots can reference it without a per-tick
    /// deep copy; mutation clones only when a snapshot still holds it.
    properties: Arc<BTreeMap<String, Value>>,
    /// Bumped on every property change (persistence tracking).
    properties_revision: u64,
    timers: BTreeMap<(u64, TimerId), ScheduledTimer>,
    timer_locations: BTreeMap<TimerId, u64>,
    next_timer_id: TimerId,
    max_timer_callbacks_per_advance: usize,
}

impl WorldKernel {
    pub fn new(world_id: WorldId) -> Self {
        Self {
            world_id,
            clock: SimulationClock::default(),
            properties: Arc::new(BTreeMap::new()),
            properties_revision: 0,
            timers: BTreeMap::new(),
            timer_locations: BTreeMap::new(),
            next_timer_id: 1,
            max_timer_callbacks_per_advance: 100_000,
        }
    }

    pub fn world_id(&self) -> &WorldId { &self.world_id }
    pub fn clock(&self) -> SimulationClock { self.clock }
    pub fn property(&self, key: &str) -> Option<&Value> { self.properties.get(key) }
    pub(crate) fn properties_snapshot(&self) -> Arc<BTreeMap<String, Value>> { self.properties.clone() }
    pub(crate) fn properties_revision(&self) -> u64 { self.properties_revision }
    /// Restore persisted properties without counting as a change.
    pub(crate) fn restore_properties(&mut self, properties: BTreeMap<String, Value>) {
        self.properties = Arc::new(properties);
    }

    pub fn set_max_timer_callbacks_per_advance(&mut self, maximum: usize) -> Result<()> {
        if maximum == 0 {
            bail!("maximum timer callbacks per advance must be greater than zero");
        }
        self.max_timer_callbacks_per_advance = maximum;
        Ok(())
    }

    pub fn set_property(&mut self, key: impl Into<String>, value: Value) -> WorldEvent {
        let key = key.into();
        let previous = Arc::make_mut(&mut self.properties).insert(key.clone(), value.clone());
        self.properties_revision = self.properties_revision.wrapping_add(1);
        WorldEvent::PropertyChanged { key, previous, current: Some(value) }
    }

    pub fn remove_property(&mut self, key: &str) -> Option<WorldEvent> {
        let removed = Arc::make_mut(&mut self.properties).remove(key);
        if removed.is_some() { self.properties_revision = self.properties_revision.wrapping_add(1); }
        removed.map(|previous| WorldEvent::PropertyChanged {
            key: key.to_owned(),
            previous: Some(previous),
            current: None,
        })
    }

    pub fn schedule_timer(
        &mut self,
        label: impl Into<String>,
        after_steps: u64,
        repeat_every_steps: Option<u64>,
    ) -> Result<(TimerId, WorldEvent)> {
        if repeat_every_steps == Some(0) {
            bail!("repeating timer interval must be greater than zero");
        }
        let id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.checked_add(1).context("World timer id space exhausted")?;
        let due_step = WorldStep(self.clock.step().0.saturating_add(after_steps));
        let timer = ScheduledTimer { id, label: label.into(), due_step, repeat_every_steps };
        self.timers.insert((due_step.0, id), timer.clone());
        self.timer_locations.insert(id, due_step.0);
        Ok((id, WorldEvent::TimerScheduled { timer }))
    }

    pub fn cancel_timer(&mut self, timer_id: TimerId) -> Option<WorldEvent> {
        let due = self.timer_locations.remove(&timer_id)?;
        self.timers.remove(&(due, timer_id));
        Some(WorldEvent::TimerCancelled { timer_id })
    }

    /// Advance atomically. A timer-budget or validation failure cannot leave the
    /// clock advanced with only part of the due timer set processed. Only the
    /// scheduling state is checkpointed; future tile/entity state is not cloned.
    pub fn advance(&mut self, steps: u64) -> Result<Vec<WorldEvent>> {
        let previous_clock = self.clock;
        let previous_timers = self.timers.clone();
        let previous_locations = self.timer_locations.clone();
        match self.advance_in_place(steps) {
            Ok(events) => Ok(events),
            Err(error) => {
                self.clock = previous_clock;
                self.timers = previous_timers;
                self.timer_locations = previous_locations;
                Err(error)
            }
        }
    }

    fn advance_in_place(&mut self, steps: u64) -> Result<Vec<WorldEvent>> {
        let from = self.clock.step();
        let to = self.clock.advance_by(steps);
        let mut events = vec![WorldEvent::Advanced { from, to }];
        let mut callbacks = 0usize;

        loop {
            let Some((&key, _)) = self.timers.first_key_value() else { break; };
            if key.0 > to.0 {
                break;
            }
            callbacks += 1;
            if callbacks > self.max_timer_callbacks_per_advance {
                bail!(
                    "World timer callback budget {} exceeded while advancing from {} to {}",
                    self.max_timer_callbacks_per_advance,
                    from.0,
                    to.0
                );
            }
            let mut timer = self
                .timers
                .remove(&key)
                .expect("timer disappeared during deterministic iteration");
            self.timer_locations.remove(&timer.id);
            events.push(WorldEvent::TimerFired {
                timer_id: timer.id,
                label: timer.label.clone(),
                step: timer.due_step,
            });
            if let Some(interval) = timer.repeat_every_steps {
                timer.due_step = WorldStep(timer.due_step.0.saturating_add(interval));
                self.timer_locations.insert(timer.id, timer.due_step.0);
                self.timers.insert((timer.due_step.0, timer.id), timer);
            }
        }
        Ok(events)
    }

    pub fn snapshot(&self) -> Result<WorldSnapshot> {
        let timers = self.timers.values().cloned().collect::<Vec<_>>();
        let state_hash = state_hash(&self.world_id, self.clock, &self.properties, &timers)?;
        Ok(WorldSnapshot {
            world_id: self.world_id.clone(),
            clock: self.clock,
            properties: (*self.properties).clone(),
            timers,
            state_hash,
        })
    }
}

fn state_hash(
    world_id: &WorldId,
    clock: SimulationClock,
    properties: &BTreeMap<String, Value>,
    timers: &[ScheduledTimer],
) -> Result<String> {
    #[derive(Serialize)]
    struct HashState<'a> {
        world_id: &'a WorldId,
        clock: SimulationClock,
        properties: &'a BTreeMap<String, Value>,
        timers: &'a [ScheduledTimer],
    }
    let encoded = serde_json::to_vec(&HashState { world_id, clock, properties, timers })?;
    let digest = Sha256::digest(encoded);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::InstanceWorldId;
    use serde_json::json;

    fn kernel() -> WorldKernel {
        WorldKernel::new(WorldId::Instance(InstanceWorldId {
            instance: "w1test".into(),
            uuid_hex: None,
            level: Some(1.0),
        }))
    }

    #[test]
    fn failed_advance_rolls_back_clock_and_timers() {
        let mut world = kernel();
        world.set_max_timer_callbacks_per_advance(1).unwrap();
        world.schedule_timer("pulse", 1, Some(1)).unwrap();
        let before = world.snapshot().unwrap();
        assert!(world.advance(10).is_err());
        let after = world.snapshot().unwrap();
        assert_eq!(after, before);
    }

    #[test]
    fn replay_is_deterministic() {
        fn run() -> (Vec<WorldEvent>, WorldSnapshot) {
            let mut world = kernel();
            let mut events = Vec::new();
            events.push(world.set_property("weather", json!("clear")));
            events.push(world.schedule_timer("pulse", 2, Some(3)).unwrap().1);
            events.extend(world.advance(10).unwrap());
            (events, world.snapshot().unwrap())
        }
        let first = run();
        let second = run();
        assert_eq!(first, second);
    }
}
