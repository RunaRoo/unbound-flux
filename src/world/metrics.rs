use crate::world::w2::{WorldBackend, WorldPerformanceStats, WorldPhaseStats};
use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

const VANILLA_TARGET_TPS: f64 = 60.0;
const TICK_SAMPLE_CAPACITY: usize = 512;

#[derive(Default)]
struct PhaseAccumulator {
    calls: u64,
    total_nanos: u128,
    maximum_nanos: u64,
}

/// Actor-local runtime measurements. The structure is mutated only by the
/// World owner, so the simulation hot path needs no atomics or locks.
///
/// The unified MetricsAPI receives snapshots at a bounded cadence; it never
/// owns the hot counters themselves.
pub struct WorldRuntimeMetrics {
    started_at: Instant,
    tick_steps: u64,
    total_tick_nanos: u128,
    last_tick_nanos: u64,
    maximum_tick_nanos: u64,
    tick_samples: VecDeque<u64>,
    processed_commands: u64,
    command_errors: u64,
    total_command_nanos: u128,
    maximum_command_nanos: u64,
    queue_high_water: usize,
    tile_mutations: u64,
    sector_loads: u64,
    sector_cache_hits: u64,
    sector_cache_misses: u64,
    storage_flushes: u64,
    persisted_sector_writes: u64,
    phases: BTreeMap<&'static str, PhaseAccumulator>,
    last_tick_phases: BTreeMap<&'static str, u64>,
    last_scheduler_lag_nanos: u64,
    maximum_scheduler_lag_nanos: u64,
    catchup_ticks: u64,
    catchup_limit_hits: u64,
    dropped_tick_debt: u64,
    stall_count: u64,
    trace: crate::world::tick_trace::TickTrace,
    tick_attributed_nanos: u64,
}

impl WorldRuntimeMetrics {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            tick_steps: 0,
            total_tick_nanos: 0,
            last_tick_nanos: 0,
            maximum_tick_nanos: 0,
            tick_samples: VecDeque::with_capacity(TICK_SAMPLE_CAPACITY),
            processed_commands: 0,
            command_errors: 0,
            total_command_nanos: 0,
            maximum_command_nanos: 0,
            queue_high_water: 0,
            tile_mutations: 0,
            sector_loads: 0,
            sector_cache_hits: 0,
            sector_cache_misses: 0,
            storage_flushes: 0,
            persisted_sector_writes: 0,
            phases: BTreeMap::new(),
            last_tick_phases: BTreeMap::new(),
            last_scheduler_lag_nanos: 0,
            maximum_scheduler_lag_nanos: 0,
            catchup_ticks: 0,
            catchup_limit_hits: 0,
            dropped_tick_debt: 0,
            stall_count: 0,
            trace: Default::default(),
            tick_attributed_nanos: 0,
        }
    }

    pub fn begin_tick(&mut self) {
        self.last_tick_phases.clear();
        self.tick_attributed_nanos = 0;
    }

    /// TickTracing: a split of a top-level phase (not counted as attributed).
    #[inline]
    pub fn record_tick_subphase(&mut self, phase: &'static str, duration: Duration) {
        self.trace.span(phase, duration_nanos(duration));
    }

    /// TickTracing: cost of one piece of content (archetype, object type).
    #[inline]
    pub fn record_hot(&mut self, kind: &'static str, key: &std::sync::Arc<str>, nanos: u64) {
        self.trace.hot(kind, key, nanos);
    }

    /// Close the traced simulation frame started by `begin_tick`.
    pub fn finish_trace(&mut self, world_step: u64, duration: Duration) {
        self.trace.finish_tick(world_step, duration_nanos(duration), self.tick_attributed_nanos);
    }

    pub fn observe_queue_depth(&mut self, depth: usize) {
        self.queue_high_water = self.queue_high_water.max(depth);
    }

    pub fn record_command(&mut self, duration: Duration, succeeded: bool) {
        let nanos = duration_nanos(duration);
        self.processed_commands = self.processed_commands.saturating_add(1);
        if !succeeded {
            self.command_errors = self.command_errors.saturating_add(1);
        }
        self.total_command_nanos = self.total_command_nanos.saturating_add(nanos as u128);
        self.maximum_command_nanos = self.maximum_command_nanos.max(nanos);
    }

    pub fn record_tick(&mut self, steps: u64, duration: Duration) {
        if steps == 0 {
            return;
        }
        let total_nanos = duration_nanos(duration);
        let per_tick_nanos = total_nanos / steps;
        self.tick_steps = self.tick_steps.saturating_add(steps);
        self.total_tick_nanos = self
            .total_tick_nanos
            .saturating_add((per_tick_nanos as u128).saturating_mul(steps as u128));
        self.last_tick_nanos = per_tick_nanos;
        self.maximum_tick_nanos = self.maximum_tick_nanos.max(per_tick_nanos);
        let retained = usize::try_from(steps)
            .unwrap_or(usize::MAX)
            .min(TICK_SAMPLE_CAPACITY);
        while self.tick_samples.len().saturating_add(retained) > TICK_SAMPLE_CAPACITY {
            self.tick_samples.pop_front();
        }
        self.tick_samples
            .extend(std::iter::repeat(per_tick_nanos).take(retained));
    }

    pub fn record_phase(&mut self, phase: &'static str, duration: Duration) {
        let nanos = duration_nanos(duration);
        let accumulator = self.phases.entry(phase).or_default();
        accumulator.calls = accumulator.calls.saturating_add(1);
        accumulator.total_nanos = accumulator.total_nanos.saturating_add(nanos as u128);
        accumulator.maximum_nanos = accumulator.maximum_nanos.max(nanos);
    }

    /// Record a phase that belongs to the current simulation tick.  The same
    /// duration is accumulated historically and retained separately for stall
    /// attribution.
    pub fn record_tick_phase(&mut self, phase: &'static str, duration: Duration) {
        let nanos = duration_nanos(duration);
        self.record_phase(phase, duration);
        let current = self.last_tick_phases.entry(phase).or_insert(0);
        *current = current.saturating_add(nanos);
        self.tick_attributed_nanos = self.tick_attributed_nanos.saturating_add(nanos);
        self.trace.span(phase, nanos);
    }

    pub fn record_scheduler_lag(&mut self, lag: Duration) {
        let nanos = duration_nanos(lag);
        self.last_scheduler_lag_nanos = nanos;
        self.maximum_scheduler_lag_nanos = self.maximum_scheduler_lag_nanos.max(nanos);
    }

    pub fn record_catchup_ticks(&mut self, ticks: usize) {
        self.catchup_ticks = self.catchup_ticks.saturating_add(ticks as u64);
    }

    pub fn record_catchup_limit(&mut self, dropped_tick_debt: u64) {
        self.catchup_limit_hits = self.catchup_limit_hits.saturating_add(1);
        self.dropped_tick_debt = self.dropped_tick_debt.saturating_add(dropped_tick_debt);
    }

    pub fn record_stall(&mut self) {
        self.stall_count = self.stall_count.saturating_add(1);
    }

    pub fn record_tile_mutation(&mut self) {
        self.tile_mutations = self.tile_mutations.saturating_add(1);
    }

    pub fn record_sector_load(&mut self, cache_hit: bool) {
        self.sector_loads = self.sector_loads.saturating_add(1);
        if cache_hit {
            self.sector_cache_hits = self.sector_cache_hits.saturating_add(1);
        } else {
            self.sector_cache_misses = self.sector_cache_misses.saturating_add(1);
        }
    }

    pub fn record_flush(&mut self, persisted_sector_writes: usize) {
        self.storage_flushes = self.storage_flushes.saturating_add(1);
        self.persisted_sector_writes = self
            .persisted_sector_writes
            .saturating_add(persisted_sector_writes as u64);
    }

    pub fn p95_tick_milliseconds(&self) -> f64 {
        let mut samples = self.tick_samples.iter().copied().collect::<Vec<_>>();
        samples.sort_unstable();
        nanos_to_milliseconds(percentile(&samples, 0.95) as f64)
    }

    pub fn snapshot(
        &self,
        world: String,
        backend: WorldBackend,
        world_step: u64,
        attached_clients: usize,
        queue_capacity: usize,
        queue_depth: usize,
        target_tps: f64,
    ) -> WorldPerformanceStats {
        let average_tick_nanos = if self.tick_steps == 0 {
            0.0
        } else {
            self.total_tick_nanos as f64 / self.tick_steps as f64
        };
        let average_command_nanos = if self.processed_commands == 0 {
            0.0
        } else {
            self.total_command_nanos as f64 / self.processed_commands as f64
        };
        let mut samples = self.tick_samples.iter().copied().collect::<Vec<_>>();
        samples.sort_unstable();
        let p95 = percentile(&samples, 0.95);
        let p99 = percentile(&samples, 0.99);
        let phases = self
            .phases
            .iter()
            .map(|(phase, accumulator)| {
                let total_milliseconds = nanos_to_milliseconds(accumulator.total_nanos as f64);
                WorldPhaseStats {
                    phase: (*phase).to_owned(),
                    calls: accumulator.calls,
                    total_milliseconds,
                    average_milliseconds: if accumulator.calls == 0 {
                        0.0
                    } else {
                        total_milliseconds / accumulator.calls as f64
                    },
                    maximum_milliseconds: nanos_to_milliseconds(accumulator.maximum_nanos as f64),
                    last_milliseconds: nanos_to_milliseconds(
                        self.last_tick_phases.get(phase).copied().unwrap_or(0) as f64,
                    ),
                }
            })
            .collect();

        WorldPerformanceStats {
            world,
            backend,
            world_step,
            attached_clients,
            target_tps,
            measured_tick_steps: self.tick_steps,
            last_tick_milliseconds: nanos_to_milliseconds(self.last_tick_nanos as f64),
            average_tick_milliseconds: nanos_to_milliseconds(average_tick_nanos),
            p95_tick_milliseconds: nanos_to_milliseconds(p95 as f64),
            p99_tick_milliseconds: nanos_to_milliseconds(p99 as f64),
            maximum_tick_milliseconds: nanos_to_milliseconds(self.maximum_tick_nanos as f64),
            last_tick_utilisation: utilisation(self.last_tick_nanos as f64, target_tps),
            average_tick_utilisation: utilisation(average_tick_nanos, target_tps),
            p95_tick_utilisation: utilisation(p95 as f64, target_tps),
            p99_tick_utilisation: utilisation(p99 as f64, target_tps),
            maximum_tick_utilisation: utilisation(self.maximum_tick_nanos as f64, target_tps),
            last_scheduler_lag_milliseconds: nanos_to_milliseconds(self.last_scheduler_lag_nanos as f64),
            maximum_scheduler_lag_milliseconds: nanos_to_milliseconds(self.maximum_scheduler_lag_nanos as f64),
            catchup_ticks: self.catchup_ticks,
            catchup_limit_hits: self.catchup_limit_hits,
            dropped_tick_debt: self.dropped_tick_debt,
            stall_count: self.stall_count,
            queue_capacity,
            queue_depth,
            queue_high_water: self.queue_high_water,
            processed_commands: self.processed_commands,
            command_errors: self.command_errors,
            average_command_milliseconds: nanos_to_milliseconds(average_command_nanos),
            maximum_command_milliseconds: nanos_to_milliseconds(self.maximum_command_nanos as f64),
            uptime_seconds: self.started_at.elapsed().as_secs_f64(),
            tick_trace: self.trace.report(),
            tile_mutations: self.tile_mutations,
            sector_loads: self.sector_loads,
            sector_cache_hits: self.sector_cache_hits,
            sector_cache_misses: self.sector_cache_misses,
            storage_flushes: self.storage_flushes,
            persisted_sector_writes: self.persisted_sector_writes,
            entities: 0,
            player_entities: 0,
            entity_create_events: 0,
            entity_update_events: 0,
            entity_destroy_events: 0,
            entity_rejected_events: 0,
            phases,
        }
    }
}

fn duration_nanos(duration: Duration) -> u64 {
    duration.as_nanos().min(u64::MAX as u128) as u64
}

fn percentile(sorted: &[u64], quantile: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() - 1) as f64 * quantile).ceil() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn nanos_to_milliseconds(nanos: f64) -> f64 {
    nanos / 1_000_000.0
}

fn utilisation(nanos: f64, target_tps: f64) -> f64 {
    if nanos <= 0.0 || !target_tps.is_finite() || target_tps <= 0.0 {
        0.0
    } else {
        let target_tick_nanos = 1_000_000_000.0 / target_tps;
        nanos / target_tick_nanos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_advance_weights_the_percentile_window_by_tick_count() {
        let mut metrics = WorldRuntimeMetrics::new();
        metrics.record_tick(4, Duration::from_millis(4));
        let snapshot = metrics.snapshot(
            "InstanceWorld:metrics:-:-".into(),
            WorldBackend::Rust,
            4,
            0,
            32,
            0,
            VANILLA_TARGET_TPS,
        );
        assert_eq!(snapshot.measured_tick_steps, 4);
        assert!((snapshot.average_tick_milliseconds - 1.0).abs() < 0.000_001);
        assert!((snapshot.p95_tick_milliseconds - 1.0).abs() < 0.000_001);
        assert!(snapshot.average_tick_utilisation > 0.0);
    }

    #[test]
    fn rolling_tick_window_is_bounded() {
        let mut metrics = WorldRuntimeMetrics::new();
        metrics.record_tick(10_000, Duration::from_secs(10));
        assert_eq!(metrics.tick_samples.len(), TICK_SAMPLE_CAPACITY);
    }

    #[test]
    fn scheduler_debt_is_observable() {
        let mut metrics = WorldRuntimeMetrics::new();
        metrics.record_scheduler_lag(Duration::from_millis(7));
        metrics.record_catchup_ticks(3);
        metrics.record_catchup_limit(2);
        let snapshot = metrics.snapshot(
            "InstanceWorld:metrics:-:-".into(),
            WorldBackend::Rust,
            0,
            0,
            32,
            0,
            VANILLA_TARGET_TPS,
        );
        assert_eq!(snapshot.catchup_ticks, 3);
        assert_eq!(snapshot.catchup_limit_hits, 1);
        assert_eq!(snapshot.dropped_tick_debt, 2);
        assert!(snapshot.maximum_scheduler_lag_milliseconds >= 7.0);
    }
}
