//! Unified, low-overhead metrics API.
//!
//! Hot World loops keep actor-local counters and publish compact snapshots at
//! a bounded cadence.  Readers never synchronously interrogate a World merely
//! to render a dashboard.  This keeps observability from becoming load.

use crate::world::w2::WorldPerformanceStats;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::Instant,
};

pub const DEFAULT_WORLD_STALL_CAPACITY: usize = 128;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsSnapshot {
    pub players: u32,
    pub active_worlds: u32,
    pub active_system_worlds: u32,
    pub average_world_tps: f64,
    pub minimum_world_tps: f64,
    pub average_ping_millis: u32,
    pub max_ping_millis: u32,
    pub native_running: bool,
    pub bridge_connections: u32,
    pub active_tcp_connections: usize,
    pub accepted_connections: u64,
    pub rejected_connections: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub received_bytes_per_sec: u64,
    pub sent_bytes_per_sec: u64,
    pub tracked_async_tasks: usize,
    pub plugins: usize,
    pub uptime_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldStallEvent {
    pub timestamp_utc: String,
    pub world: String,
    pub world_step: u64,
    pub tick_milliseconds: f64,
    pub budget_milliseconds: f64,
    pub target_tps: f64,
    pub scheduler_lag_milliseconds: f64,
    pub queue_depth: usize,
    pub attached_clients: usize,
    pub entities: usize,
    pub phases: Vec<crate::world::w2::WorldPhaseStats>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldMetricsAggregate {
    pub worlds: usize,
    pub attached_clients: usize,
    pub entities: usize,
    pub average_target_tps: f64,
    pub minimum_target_tps: f64,
    pub maximum_p95_tick_milliseconds: f64,
    pub maximum_scheduler_lag_milliseconds: f64,
    pub catchup_limit_hits: u64,
    pub dropped_tick_debt: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsReport {
    pub generated_at_utc: String,
    pub process: MetricsSnapshot,
    pub world_aggregate: WorldMetricsAggregate,
    pub worlds: BTreeMap<String, WorldPerformanceStats>,
    pub recent_world_stalls: Vec<WorldStallEvent>,
}

struct MetricsState {
    process: MetricsSnapshot,
    worlds: BTreeMap<String, WorldPerformanceStats>,
    stalls: VecDeque<WorldStallEvent>,
}

#[derive(Clone)]
pub struct MetricsApi {
    inner: Arc<RwLock<MetricsState>>,
    started: Instant,
    report_path: Arc<PathBuf>,
    report_write_lock: Arc<Mutex<()>>,
    stall_capacity: usize,
}

impl MetricsApi {
    pub fn new(reports_directory: impl AsRef<Path>, world_stall_capacity: usize) -> Self {
        let report_path = reports_directory.as_ref().join("PerformanceReport.json");
        Self {
            inner: Arc::new(RwLock::new(MetricsState {
                process: MetricsSnapshot::default(),
                worlds: BTreeMap::new(),
                stalls: VecDeque::with_capacity(world_stall_capacity.max(1)),
            })),
            started: Instant::now(),
            report_path: Arc::new(report_path),
            report_write_lock: Arc::new(Mutex::new(())),
            stall_capacity: world_stall_capacity.max(1),
        }
    }

    pub fn update(&self, update: impl FnOnce(&mut MetricsSnapshot)) {
        let mut state = self.inner.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.process.uptime_secs = self.started.elapsed().as_secs();
        update(&mut state.process);
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .process
            .clone()
    }

    pub fn publish_world(&self, snapshot: WorldPerformanceStats) {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .worlds
            .insert(snapshot.world.clone(), snapshot);
    }

    pub fn remove_world(&self, world: &str) {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .worlds
            .remove(world);
    }

    pub fn record_world_stall(&self, event: WorldStallEvent) {
        let mut state = self.inner.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.stalls.len() >= self.stall_capacity {
            state.stalls.pop_front();
        }
        state.stalls.push_back(event);
    }

    pub fn world_snapshot(&self, world: &str) -> Option<WorldPerformanceStats> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .worlds
            .get(world)
            .cloned()
    }

    pub fn world_snapshots(&self) -> BTreeMap<String, WorldPerformanceStats> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .worlds
            .clone()
    }

    pub fn aggregate_worlds(&self) -> WorldMetricsAggregate {
        let state = self.inner.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        aggregate_worlds(state.worlds.values())
    }

    pub fn report(&self) -> MetricsReport {
        let state = self.inner.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        MetricsReport {
            generated_at_utc: crate::runtime::utc_now_rfc3339(),
            process: state.process.clone(),
            world_aggregate: aggregate_worlds(state.worlds.values()),
            worlds: state.worlds.clone(),
            recent_world_stalls: state.stalls.iter().cloned().collect(),
        }
    }

    /// Write a crash-safe point-in-time report.  The caller chooses cadence;
    /// World threads never perform this filesystem operation.
    pub fn write_report(&self) -> Result<PathBuf> {
        let _write_guard = self
            .report_write_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let report = self.report();
        let parent = self
            .report_path
            .parent()
            .context("PerformanceReport path has no parent")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("create metrics report directory {}", parent.display()))?;
        let bytes = serde_json::to_vec_pretty(&report).context("serialize PerformanceReport")?;
        let temporary = self.report_path.with_extension("json.tmp");
        fs::write(&temporary, bytes)
            .with_context(|| format!("write temporary PerformanceReport {}", temporary.display()))?;
        if self.report_path.exists() {
            fs::remove_file(self.report_path.as_ref())
                .with_context(|| format!("replace PerformanceReport {}", self.report_path.display()))?;
        }
        fs::rename(&temporary, self.report_path.as_ref())
            .with_context(|| format!("commit PerformanceReport {}", self.report_path.display()))?;

        let text_path = self.report_path.with_extension("txt");
        fs::write(&text_path, render_text_report(&report))
            .with_context(|| format!("write PerformanceReport text {}", text_path.display()))?;
        Ok(self.report_path.as_ref().clone())
    }
}

fn render_text_report(report: &MetricsReport) -> String {
    let mut out = String::new();
    out.push_str("Unbound: Flux PerformanceReport\n");
    out.push_str(&format!("Generated: {}\n", report.generated_at_utc));
    out.push_str(&format!("Uptime: {} s\n", report.process.uptime_secs));
    out.push_str(&format!("Players: {}  TCP: {}  Worlds: {}\n",
        report.process.players, report.process.active_tcp_connections, report.world_aggregate.worlds));
    out.push_str(&format!("World TPS: avg {:.2}  min {:.2}\n",
        report.world_aggregate.average_target_tps, report.world_aggregate.minimum_target_tps));
    out.push_str(&format!("Worst p95 tick: {:.3} ms  max scheduler lag: {:.3} ms\n",
        report.world_aggregate.maximum_p95_tick_milliseconds,
        report.world_aggregate.maximum_scheduler_lag_milliseconds));
    out.push_str(&format!("Catch-up limits: {}  dropped tick debt: {}\n",
        report.world_aggregate.catchup_limit_hits, report.world_aggregate.dropped_tick_debt));
    out.push_str(&format!("Network: rx={} B ({} B/s) tx={} B ({} B/s)\n\n",
        report.process.received_bytes, report.process.received_bytes_per_sec,
        report.process.sent_bytes, report.process.sent_bytes_per_sec));

    out.push_str("Worlds:\n");
    for world in report.worlds.values() {
        out.push_str(&format!(
            "  {}: clients={} entities={} target={:.2} TPS tick={:.3}ms tick_budget={:.1}% p95={:.3}ms p99={:.3}ms lag={:.3}ms stalls(count)={} catchup={} dropped={}\n",
            world.world, world.attached_clients, world.entities, world.target_tps,
            world.last_tick_milliseconds, world.last_tick_milliseconds * world.target_tps / 10.0,
            world.p95_tick_milliseconds, world.p99_tick_milliseconds,
            world.last_scheduler_lag_milliseconds, world.stall_count, world.catchup_limit_hits,
            world.dropped_tick_debt
        ));
        let mut phases = world.phases.clone();
        phases.sort_by(|a, b| {
            b.maximum_milliseconds
                .partial_cmp(&a.maximum_milliseconds)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for phase in phases.into_iter().take(8) {
            out.push_str(&format!(
                "    {:<20} last={:>8.3}ms avg={:>8.3}ms max={:>8.3}ms calls={}\n",
                phase.phase, phase.last_milliseconds, phase.average_milliseconds,
                phase.maximum_milliseconds, phase.calls
            ));
        }
        // TickTracing breakdown (feature `reporter`).
        if let Some(trace) = &world.tick_trace {
            out.push_str(&format!("    tickTrace: ticks={} avg_tick={:.3}ms unattributed={:.3}ms
",
                trace.traced_ticks, trace.average_tick_milliseconds, trace.average_unattributed_milliseconds));
            for span in trace.average_spans.iter().take(16) {
                out.push_str(&format!("      {:<44} {:>8.3}ms/tick calls={}
", span.name, span.milliseconds, span.calls.unwrap_or(0)));
            }
            if !trace.hot_keys.is_empty() { out.push_str("    hot content (total):
"); }
            for hot in trace.hot_keys.iter().take(12) {
                out.push_str(&format!("      {:<9} {:<34} total={:>9.3}ms calls={:<7} avg={:>8.2}us max={:>8.2}us
",
                    hot.kind, hot.key, hot.total_milliseconds, hot.calls, hot.average_microseconds, hot.maximum_microseconds));
            }
            for slow in trace.slowest_ticks.iter().take(8) {
                let spans: Vec<String> = slow.spans.iter().take(5).map(|s| format!("{}={:.2}", s.name, s.milliseconds)).collect();
                let hot: Vec<String> = slow.hot.iter().take(3).map(|s| format!("{}={:.2}", s.name, s.milliseconds)).collect();
                out.push_str(&format!("    slowest step={} tick={:.2}ms unattributed={:.2}ms [{}] hot[{}]\n",
                    slow.world_step, slow.tick_milliseconds, slow.unattributed_milliseconds, spans.join(" "), hot.join(" ")));
            }
        }
    }

    if !report.recent_world_stalls.is_empty() {
        out.push_str("\nRecent slow ticks:\n");
        for stall in report.recent_world_stalls.iter().rev().take(16) {
            let slowest = stall.phases.first();
            out.push_str(&format!(
                "  {} step={} tick={:.3}ms budget={:.3}ms lag={:.3}ms phase={}({:.3}ms)\n",
                stall.world, stall.world_step, stall.tick_milliseconds, stall.budget_milliseconds,
                stall.scheduler_lag_milliseconds,
                slowest.map_or("<none>", |p| p.phase.as_str()),
                slowest.map_or(0.0, |p| p.last_milliseconds)
            ));
        }
    }
    out
}

fn aggregate_worlds<'a>(worlds: impl Iterator<Item = &'a WorldPerformanceStats>) -> WorldMetricsAggregate {
    let mut aggregate = WorldMetricsAggregate::default();
    let mut target_tps_total = 0.0;
    for world in worlds {
        aggregate.worlds = aggregate.worlds.saturating_add(1);
        aggregate.attached_clients = aggregate.attached_clients.saturating_add(world.attached_clients);
        aggregate.entities = aggregate.entities.saturating_add(world.entities);
        target_tps_total += world.target_tps;
        aggregate.minimum_target_tps = if aggregate.worlds == 1 {
            world.target_tps
        } else {
            aggregate.minimum_target_tps.min(world.target_tps)
        };
        aggregate.maximum_p95_tick_milliseconds = aggregate
            .maximum_p95_tick_milliseconds
            .max(world.p95_tick_milliseconds);
        aggregate.maximum_scheduler_lag_milliseconds = aggregate
            .maximum_scheduler_lag_milliseconds
            .max(world.maximum_scheduler_lag_milliseconds);
        aggregate.catchup_limit_hits = aggregate
            .catchup_limit_hits
            .saturating_add(world.catchup_limit_hits);
        aggregate.dropped_tick_debt = aggregate
            .dropped_tick_debt
            .saturating_add(world.dropped_tick_debt);
    }
    if aggregate.worlds > 0 {
        aggregate.average_target_tps = target_tps_total / aggregate.worlds as f64;
    }
    aggregate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_world_aggregate_is_zeroed() {
        let worlds = BTreeMap::<String, WorldPerformanceStats>::new();
        let aggregate = aggregate_worlds(worlds.values());
        assert_eq!(aggregate.worlds, 0);
        assert_eq!(aggregate.average_target_tps, 0.0);
    }
}
