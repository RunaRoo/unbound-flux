//! TickTracing: per-tick attribution of the World owner's simulation time.
//!
//! Top-level phases (`record_tick_phase`) explain where a tick went; the
//! remainder is reported as `unattributed`. Sub-phases (`phase.sub`) split
//! big phases (entity simulation, object scripts, ...), and "hot" keys
//! (entity archetype, object type, projectile type) find the individual
//! content that costs the most. The slowest ticks keep their own breakdown
//! so a stall can be explained after the fact.
//!
//! Everything is actor-local (no atomics/locks); with the `reporter` feature
//! disabled the recorder compiles to no-ops.

use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

const SLOW_TICKS_KEPT: usize = 8;
const HOT_KEYS_REPORTED: usize = 20;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceSpan {
    pub name: String,
    pub milliseconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calls: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceHotKey {
    pub kind: String,
    pub key: String,
    pub calls: u64,
    pub total_milliseconds: f64,
    pub average_microseconds: f64,
    pub maximum_microseconds: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceSlowTick {
    pub world_step: u64,
    pub tick_milliseconds: f64,
    pub unattributed_milliseconds: f64,
    pub spans: Vec<TraceSpan>,
    pub hot: Vec<TraceSpan>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickTraceReport {
    pub traced_ticks: u64,
    /// Average per tick over the whole run.
    pub average_tick_milliseconds: f64,
    pub average_unattributed_milliseconds: f64,
    /// Average per tick of every phase and sub-phase, largest first.
    pub average_spans: Vec<TraceSpan>,
    pub hot_keys: Vec<TraceHotKey>,
    pub slowest_ticks: Vec<TraceSlowTick>,
}

#[derive(Default)]
struct Acc { calls: u64, nanos: u128, max: u64 }

#[derive(Default)]
pub struct TickTrace {
    ticks: u64,
    tick_nanos: u128,
    unattributed_nanos: u128,
    spans: HashMap<&'static str, Acc>,
    hot: HashMap<(&'static str, Arc<str>), Acc>,
    current_spans: Vec<(&'static str, u64)>,
    current_hot: Vec<(&'static str, Arc<str>, u64)>,
    slow: Vec<TraceSlowTick>,
}

impl TickTrace {
    #[inline]
    pub fn span(&mut self, name: &'static str, nanos: u64) {
        #[cfg(feature = "debug")]
        {
            let acc = self.spans.entry(name).or_default();
            acc.calls += 1;
            acc.nanos += nanos as u128;
            acc.max = acc.max.max(nanos);
            self.current_spans.push((name, nanos));
        }
        #[cfg(not(feature = "debug"))]
        let _ = (name, nanos);
    }

    #[inline]
    pub fn hot(&mut self, kind: &'static str, key: &Arc<str>, nanos: u64) {
        #[cfg(feature = "debug")]
        {
            let acc = self.hot.entry((kind, key.clone())).or_default();
            acc.calls += 1;
            acc.nanos += nanos as u128;
            acc.max = acc.max.max(nanos);
            self.current_hot.push((kind, key.clone(), nanos));
        }
        #[cfg(not(feature = "debug"))]
        let _ = (kind, key, nanos);
    }

    /// Close one simulation tick. `attributed` is the sum of top-level phases.
    pub fn finish_tick(&mut self, world_step: u64, tick_nanos: u64, attributed_nanos: u64) {
        #[cfg(feature = "debug")]
        {
            let unattributed = tick_nanos.saturating_sub(attributed_nanos);
            self.ticks += 1;
            self.tick_nanos += tick_nanos as u128;
            self.unattributed_nanos += unattributed as u128;
            let keep = self.slow.len() < SLOW_TICKS_KEPT
                || self.slow.last().is_some_and(|s| ms(tick_nanos as f64) > s.tick_milliseconds);
            if keep {
                let mut spans: HashMap<&'static str, u64> = HashMap::new();
                for (name, n) in self.current_spans.drain(..) { *spans.entry(name).or_default() += n; }
                let mut spans: Vec<TraceSpan> = spans.into_iter()
                    .map(|(name, n)| TraceSpan { name: name.to_owned(), milliseconds: ms(n as f64), calls: None }).collect();
                spans.sort_by(|a, b| b.milliseconds.total_cmp(&a.milliseconds));
                let mut hot: HashMap<(&'static str, Arc<str>), (u64, u64)> = HashMap::new();
                for (kind, key, n) in self.current_hot.drain(..) {
                    let e = hot.entry((kind, key)).or_default(); e.0 += 1; e.1 += n;
                }
                let mut hot: Vec<TraceSpan> = hot.into_iter().map(|((kind, key), (calls, n))| TraceSpan {
                    name: format!("{kind}:{key}"), milliseconds: ms(n as f64), calls: Some(calls) }).collect();
                hot.sort_by(|a, b| b.milliseconds.total_cmp(&a.milliseconds));
                hot.truncate(HOT_KEYS_REPORTED);
                self.slow.push(TraceSlowTick { world_step, tick_milliseconds: ms(tick_nanos as f64),
                    unattributed_milliseconds: ms(unattributed as f64), spans, hot });
                self.slow.sort_by(|a, b| b.tick_milliseconds.total_cmp(&a.tick_milliseconds));
                self.slow.truncate(SLOW_TICKS_KEPT);
            }
            self.current_spans.clear();
            self.current_hot.clear();
        }
        #[cfg(not(feature = "debug"))]
        let _ = (world_step, tick_nanos, attributed_nanos);
    }

    pub fn report(&self) -> Option<TickTraceReport> {
        if self.ticks == 0 { return None; }
        let per_tick = |n: u128| ms(n as f64 / self.ticks as f64);
        let mut average_spans: Vec<TraceSpan> = self.spans.iter()
            .map(|(name, acc)| TraceSpan { name: (*name).to_owned(), milliseconds: per_tick(acc.nanos), calls: Some(acc.calls) })
            .collect();
        average_spans.sort_by(|a, b| b.milliseconds.total_cmp(&a.milliseconds));
        let mut hot_keys: Vec<TraceHotKey> = self.hot.iter().map(|((kind, key), acc)| TraceHotKey {
            kind: (*kind).to_owned(), key: key.to_string(), calls: acc.calls,
            total_milliseconds: ms(acc.nanos as f64),
            average_microseconds: acc.nanos as f64 / acc.calls.max(1) as f64 / 1_000.0,
            maximum_microseconds: acc.max as f64 / 1_000.0,
        }).collect();
        hot_keys.sort_by(|a, b| b.total_milliseconds.total_cmp(&a.total_milliseconds));
        hot_keys.truncate(HOT_KEYS_REPORTED);
        Some(TickTraceReport {
            traced_ticks: self.ticks,
            average_tick_milliseconds: per_tick(self.tick_nanos),
            average_unattributed_milliseconds: per_tick(self.unattributed_nanos),
            average_spans,
            hot_keys,
            slowest_ticks: self.slow.clone(),
        })
    }
}

fn ms(nanos: f64) -> f64 { nanos / 1_000_000.0 }

#[cfg(all(test, feature = "debug"))]
mod tests {
    use super::*;
    #[test]
    fn attributes_unaccounted_time_and_hot_keys() {
        let mut trace = TickTrace::default();
        let key: Arc<str> = Arc::from("poptop");
        trace.span("entity_simulation", 3_000_000);
        trace.hot("monster", &key, 2_000_000);
        trace.finish_tick(1, 4_000_000, 3_000_000);
        let report = trace.report().unwrap();
        assert_eq!(report.average_unattributed_milliseconds, 1.0);
        assert_eq!(report.hot_keys[0].key, "poptop");
        assert_eq!(report.slowest_ticks[0].hot[0].calls, Some(1));
    }
}
