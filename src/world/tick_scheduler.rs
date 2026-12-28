use crate::config::EngineConfig;
use std::time::{Duration, Instant};

pub const VANILLA_WORLD_TPS: f64 = 60.0;

/// Per-World real-time tick pacing controller.
///
/// Simulation delta remains Vanilla's fixed 1/60 s. When throttling is enabled
/// this controller only reduces how often that fixed step is executed in wall
/// time. That deliberately trades local World clock speed for stability instead
/// of changing physics delta or stealing time from unrelated World actors.
#[derive(Debug, Clone)]
pub struct WorldTickScheduler {
    enabled: bool,
    target_utilisation: f64,
    trigger_utilisation: f64,
    minimum_tps: f64,
    maximum_downshift_tps_per_second: f64,
    maximum_upshift_tps_per_second: f64,
    adjust_interval: Duration,
    current_tps: f64,
    next_adjust: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickRateAdjustment {
    pub previous_tps: f64,
    pub current_tps: f64,
    pub observed_tick_milliseconds: f64,
    pub observed_utilisation: f64,
}

impl WorldTickScheduler {
    pub fn new(config: &EngineConfig) -> Self {
        let now = Instant::now();
        let adjust_interval = Duration::from_millis(config.throttling_adjust_interval_millis);
        Self {
            enabled: config.allow_throttling,
            target_utilisation: config.throttling_target_utilisation,
            trigger_utilisation: config.throttling_trigger_utilisation,
            minimum_tps: config.minimum_world_tps,
            maximum_downshift_tps_per_second: config.throttling_max_downshift_tps_per_second,
            maximum_upshift_tps_per_second: config.throttling_max_upshift_tps_per_second,
            adjust_interval,
            current_tps: VANILLA_WORLD_TPS,
            next_adjust: now + adjust_interval,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn current_tps(&self) -> f64 {
        self.current_tps
    }

    pub fn tick_interval(&self) -> Duration {
        Duration::from_secs_f64(1.0 / self.current_tps.max(1.0))
    }

    /// Fast guard used by WorldActor before constructing an expensive rolling
    /// percentile snapshot. Disabled throttling therefore has zero percentile
    /// sorting cost in the live tick loop.
    pub fn observation_due(&self, now: Instant) -> bool {
        self.enabled && now >= self.next_adjust
    }

    /// A dormant World has no reason to remain slowed. Its next player starts
    /// from Vanilla 60 TPS and throttling can react again if that World is hot.
    pub fn reset_idle(&mut self, now: Instant) {
        self.current_tps = VANILLA_WORLD_TPS;
        self.next_adjust = now + self.adjust_interval;
    }

    /// Observe a recent tick-cost percentile and optionally adjust wall-clock
    /// pacing. `observed_tick_milliseconds` should be a rolling percentile
    /// (p95 is used by WorldActor), not an all-time average.
    pub fn observe(
        &mut self,
        observed_tick_milliseconds: f64,
        now: Instant,
    ) -> Option<TickRateAdjustment> {
        if !self.enabled || now < self.next_adjust || !observed_tick_milliseconds.is_finite() {
            return None;
        }

        let elapsed = self.adjust_interval.as_secs_f64().max(0.001);
        self.next_adjust = now + self.adjust_interval;
        if observed_tick_milliseconds <= 0.0 {
            return self.recover_to(VANILLA_WORLD_TPS, observed_tick_milliseconds, 0.0, elapsed);
        }

        let current_budget_ms = 1_000.0 / self.current_tps;
        let observed_utilisation = observed_tick_milliseconds / current_budget_ms;

        // At full speed we only throttle once the configured trigger is met.
        // Once already throttled, keep solving for the requested utilisation so
        // the controller can settle (e.g. 16.67 ms at 60 TPS -> ~58.2 TPS for
        // a 97% target) and recover when load falls.
        let should_control = self.current_tps < VANILLA_WORLD_TPS - f64::EPSILON
            || observed_utilisation >= self.trigger_utilisation;
        if !should_control {
            return None;
        }

        let ideal_tps = (self.target_utilisation * 1_000.0 / observed_tick_milliseconds)
            .clamp(self.minimum_tps, VANILLA_WORLD_TPS);
        let previous_tps = self.current_tps;
        if ideal_tps < self.current_tps {
            let maximum_drop = self.maximum_downshift_tps_per_second * elapsed;
            self.current_tps = ideal_tps.max(self.current_tps - maximum_drop);
        } else if ideal_tps > self.current_tps {
            let maximum_rise = self.maximum_upshift_tps_per_second * elapsed;
            self.current_tps = ideal_tps.min(self.current_tps + maximum_rise);
        }
        self.current_tps = self.current_tps.clamp(self.minimum_tps, VANILLA_WORLD_TPS);

        if (self.current_tps - previous_tps).abs() < 0.001 {
            None
        } else {
            Some(TickRateAdjustment {
                previous_tps,
                current_tps: self.current_tps,
                observed_tick_milliseconds,
                observed_utilisation,
            })
        }
    }

    fn recover_to(
        &mut self,
        desired_tps: f64,
        observed_tick_milliseconds: f64,
        observed_utilisation: f64,
        elapsed: f64,
    ) -> Option<TickRateAdjustment> {
        if self.current_tps >= desired_tps {
            return None;
        }
        let previous_tps = self.current_tps;
        self.current_tps = desired_tps
            .min(self.current_tps + self.maximum_upshift_tps_per_second * elapsed)
            .clamp(self.minimum_tps, VANILLA_WORLD_TPS);
        Some(TickRateAdjustment {
            previous_tps,
            current_tps: self.current_tps,
            observed_tick_milliseconds,
            observed_utilisation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> EngineConfig {
        EngineConfig {
            allow_throttling: true,
            throttling_target_utilisation: 0.97,
            throttling_trigger_utilisation: 1.0,
            minimum_world_tps: 30.0,
            throttling_adjust_interval_millis: 1_000,
            throttling_max_downshift_tps_per_second: 10.0,
            throttling_max_upshift_tps_per_second: 10.0,
            ..EngineConfig::default()
        }
    }

    #[test]
    fn full_budget_tick_settles_near_58_tps_for_97_percent_target() {
        let mut scheduler = WorldTickScheduler::new(&config());
        let now = Instant::now() + Duration::from_secs(2);
        scheduler.observe(1_000.0 / 60.0, now).unwrap();
        assert!((scheduler.current_tps() - 58.2).abs() < 0.1);
    }

    #[test]
    fn throttle_never_drops_below_configured_floor() {
        let mut scheduler = WorldTickScheduler::new(&config());
        let mut now = Instant::now() + Duration::from_secs(2);
        for _ in 0..20 {
            let _ = scheduler.observe(100.0, now);
            now += Duration::from_secs(1);
        }
        assert_eq!(scheduler.current_tps(), 30.0);
    }

    #[test]
    fn disabled_scheduler_stays_at_vanilla_rate() {
        let mut config = config();
        config.allow_throttling = false;
        let mut scheduler = WorldTickScheduler::new(&config);
        let now = Instant::now() + Duration::from_secs(2);
        assert!(scheduler.observe(100.0, now).is_none());
        assert_eq!(scheduler.current_tps(), 60.0);
    }
}
