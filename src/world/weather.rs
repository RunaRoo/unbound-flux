//! Vanilla-compatible terrestrial weather authority.
//!
//! Semantic reference: `StarWeather::{ServerWeather, ClientWeather}` and
//! `BiomeDatabase::biomeWeathers`. The stock client renders weather particles
//! from its patched assets; Flux owns selection, timing, intensity and wind.

use crate::{
    network::protocol::data_stream::DataWriter,
    root::RustRoot,
    worldgen::{random, WeatherPoolEntry, WorldGenerationManifest},
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

const DEFAULT_NETWORK_PERIOD_STEPS: u64 = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeatherSnapshot {
    pub current: Option<String>,
    pub intensity: f32,
    pub wind: f32,
    pub raw_wind: f32,
    pub underground_level: f32,
    pub natural_pool: Vec<WeatherPoolEntry>,
    pub status_effects: Vec<String>,
    pub projectile_configs: usize,
    pub override_weather: Option<String>,
    pub override_remaining_ticks: Option<u64>,
    pub network_revision: u64,
}

#[derive(Debug, Clone)]
struct WeatherOverride {
    /// None means explicit clear sky.
    weather: Option<Arc<str>>,
    remaining_ticks: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WeatherAuthority {
    pool: Vec<WeatherPoolEntry>,
    underground_level: f32,
    warmup_time: f64,
    cooldown_time: f64,
    current_index: Option<usize>,
    current_name: Option<Arc<str>>,
    current_intensity: f32,
    current_wind: f32,
    current_status_effects: Vec<String>,
    current_projectile_configs: usize,
    current_time: f64,
    last_change_time: f64,
    next_change_time: f64,
    override_state: Option<WeatherOverride>,
    network_revision: u64,
    last_network_step: u64,
    /// Values of the last network revision (NetElements only send changes).
    last_network_values: Option<(Option<usize>, u32, u32)>,
    /// `/weather.config` weatherRayCheckDistance / weatherRayCheckWindInfluence.
    ray_check_distance: f32,
    ray_check_wind_influence: f32,
}

impl WeatherAuthority {
    pub fn from_generation(
        root: &RustRoot,
        manifest: Option<&WorldGenerationManifest>,
        underground_level: f32,
    ) -> Result<Self> {
        let (pool, seed, threat, biome) = if let Some(manifest) = manifest {
            // WorldParameters is the authoritative result of
            // BiomeDatabase::biomeWeathers. ServerWeather consumes that exact
            // pool rather than selecting it a second time. This also keeps the
            // authority ready for future terraformed/modded WorldParameters.
            let pool = manifest.client_world_parameters.get("weatherPool")
                .cloned()
                .map(serde_json::from_value::<Vec<WeatherPoolEntry>>)
                .transpose()
                .context("decode generated WorldParameters.weatherPool")?
                .unwrap_or_default();
            (pool, manifest.seeds.root, manifest.threat_level, manifest.primary_biome.as_str())
        } else {
            (Vec::new(), 0, 1.0, "")
        };
        let weather_config = root.assets().read_json("/weather.config")
            .context("read /weather.config for ServerWeather")?;
        let warmup_time = weather_config.get("weatherWarmupTime").and_then(serde_json::Value::as_f64)
            .context("/weather.config.weatherWarmupTime must be numeric")?;
        let cooldown_time = weather_config.get("weatherCooldownTime").and_then(serde_json::Value::as_f64)
            .context("/weather.config.weatherCooldownTime must be numeric")?;
        if !warmup_time.is_finite() || !cooldown_time.is_finite() || warmup_time <= 0.0 || cooldown_time <= 0.0 {
            bail!("/weather.config warmup/cooldown times must be finite and positive");
        }
        let ray_check_distance = weather_config.get("weatherRayCheckDistance").and_then(serde_json::Value::as_f64)
            .context("/weather.config.weatherRayCheckDistance must be numeric")? as f32;
        let ray_check_wind_influence = weather_config.get("weatherRayCheckWindInfluence").and_then(serde_json::Value::as_f64)
            .context("/weather.config.weatherRayCheckWindInfluence must be numeric")? as f32;
        tracing::info!(
            biome,
            seed,
            threat,
            pool_entries = pool.len(),
            weather_types = pool.iter().map(|entry| entry.name.as_ref()).collect::<Vec<_>>().join(","),
            underground_level,
            "Vanilla ServerWeather authority configured"
        );
        Ok(Self {
            pool,
            underground_level,
            warmup_time,
            cooldown_time,
            current_index: None,
            current_name: None,
            current_intensity: 0.0,
            current_wind: 0.0,
            current_status_effects: Vec::new(),
            current_projectile_configs: 0,
            current_time: 0.0,
            last_change_time: 0.0,
            next_change_time: 0.0,
            override_state: None,
            network_revision: 1,
            last_network_step: 0,
            last_network_values: None,
            ray_check_distance,
            ray_check_wind_influence,
        })
    }

    pub fn update(&mut self, root: &RustRoot, dt: f64, world_step: u64) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("weather delta must be finite and non-negative"); }
        self.current_time += dt;

        let mut override_expired = false;
        if let Some(override_state) = self.override_state.as_mut() {
            if let Some(remaining) = override_state.remaining_ticks.as_mut() {
                *remaining = remaining.saturating_sub(1);
                override_expired = *remaining == 0;
            }
        }
        if override_expired {
            self.override_state = None;
            // Administrative overrides are outside Vanilla's natural weather
            // state machine. Returning to natural mode makes the next Vanilla
            // selection boundary immediate and deterministic with respect to
            // the process RNG from that point onward.
            self.next_change_time = self.current_time;
            self.current_name = None;
            self.current_index = None;
            self.current_intensity = 0.0;
            self.current_wind = 0.0;
            self.current_status_effects.clear();
            self.current_projectile_configs = 0;
            self.network_revision = self.network_revision.saturating_add(1);
        }
        if let Some(active) = self.override_state.clone() {
            self.current_name = active.weather.clone();
            self.current_index = active.weather.as_ref().and_then(|name| {
                self.effective_pool().iter().position(|entry| entry.name.as_ref().eq_ignore_ascii_case(name.as_ref()))
            });
            self.current_intensity = if active.weather.is_some() { 1.0 } else { 0.0 };
            self.mark_network_step(world_step);
            return Ok(());
        }

        if self.pool.is_empty() {
            self.current_index = None;
            self.current_name = None;
            self.current_intensity = 0.0;
            self.current_wind = 0.0;
            self.current_status_effects.clear();
            self.current_projectile_configs = 0;
            self.mark_network_step(world_step);
            return Ok(());
        }

        if self.current_time >= self.next_change_time {
            let index = select_weighted_index(&self.pool).context("select weather from natural pool")?;
            let name = self.pool[index].name.clone();
            let weather = root.worldgen().biomes().weather_type(name.as_ref())
                .with_context(|| format!("natural weather pool selected invalid weather '{name}'"))?;
            self.current_index = Some(index);
            self.current_name = Some(name);
            self.last_change_time = self.next_change_time;
            let duration = random::process_f64() * f64::from(weather.duration[1] - weather.duration[0])
                + f64::from(weather.duration[0]);
            self.next_change_time = self.current_time + duration;
            self.current_wind = weather.maximum_wind * if random::process_f64() < 0.5 { -1.0 } else { 1.0 };
            self.current_status_effects = weather.status_effects.iter().cloned().collect();
            self.current_projectile_configs = weather.projectile_count;
            self.network_revision = self.network_revision.saturating_add(1);
        }

        let warm = ((self.current_time - self.last_change_time) / self.warmup_time).clamp(0.0, 1.0);
        let cool = ((self.next_change_time - self.current_time) / self.cooldown_time).clamp(0.0, 1.0);
        self.current_intensity = warm.min(cool) as f32;
        self.mark_network_step(world_step);
        Ok(())
    }

    /// NetElements send only changed values; the period bounds how often a
    /// continuously changing intensity (warmup/cooldown) is resent.
    fn mark_network_step(&mut self, world_step: u64) {
        let values = (self.current_index, self.current_intensity.to_bits(), self.current_wind.to_bits());
        if self.last_network_values == Some(values) { return; }
        if world_step.saturating_sub(self.last_network_step) >= DEFAULT_NETWORK_PERIOD_STEPS {
            self.last_network_step = world_step;
            self.last_network_values = Some(values);
            self.network_revision = self.network_revision.saturating_add(1);
        }
    }

    /// `/weather.config` (weatherRayCheckDistance, weatherRayCheckWindInfluence)
    /// for `WorldServer::exposedToWeather`.
    /// `ServerWeather::wind`.
    pub fn wind(&self) -> f32 { self.current_wind * self.current_intensity }

    pub fn ray_check(&self) -> (f32, f32) { (self.ray_check_distance, self.ray_check_wind_influence) }

    /// `ServerWeather::statusEffects`: the weather's effects only while the
    /// weather is at full intensity.
    pub fn active_status_effects(&self) -> Vec<String> {
        if self.current_name.is_some() && self.current_intensity == 1.0 { self.current_status_effects.clone() } else { Vec::new() }
    }

    pub fn set_override(&mut self, root: &RustRoot, weather: &str, duration_ticks: Option<u64>) -> Result<()> {
        let normalized = weather.trim().to_ascii_lowercase();
        if normalized == "natural" {
            self.override_state = None;
            self.next_change_time = self.current_time;
            self.current_name = None;
            self.current_index = None;
            self.current_intensity = 0.0;
            self.current_wind = 0.0;
            self.current_status_effects.clear();
            self.current_projectile_configs = 0;
            self.network_revision = self.network_revision.saturating_add(1);
            return Ok(());
        }
        let selected = if normalized == "clear" {
            None
        } else {
            let definition = root.worldgen().biomes().weather_type(&normalized)
                .with_context(|| format!("invalid weather type '{weather}'"))?;
            Some(definition.name.clone())
        };
        if matches!(duration_ticks, Some(0)) { bail!("weather override duration must be at least one tick"); }
        self.override_state = Some(WeatherOverride { weather: selected.clone(), remaining_ticks: duration_ticks });
        self.current_name = selected.clone();
        self.current_index = selected.as_ref().and_then(|name| {
            self.effective_pool().iter().position(|entry| entry.name.as_ref().eq_ignore_ascii_case(name.as_ref()))
        });
        self.current_intensity = if self.current_name.is_some() { 1.0 } else { 0.0 };
        self.current_wind = if let Some(name) = selected.as_ref() {
            let definition = root.worldgen().biomes().weather_type(name.as_ref())?;
            self.current_status_effects = definition.status_effects.iter().cloned().collect();
            self.current_projectile_configs = definition.projectile_count;
            definition.maximum_wind * if random::process_f64() < 0.5 { -1.0 } else { 1.0 }
        } else {
            self.current_status_effects.clear();
            self.current_projectile_configs = 0;
            0.0
        };
        self.network_revision = self.network_revision.saturating_add(1);
        Ok(())
    }

    pub fn snapshot(&self) -> WeatherSnapshot {
        WeatherSnapshot {
            current: self.current_name.as_ref().map(ToString::to_string),
            intensity: self.current_intensity,
            wind: self.current_wind * self.current_intensity,
            raw_wind: self.current_wind,
            underground_level: self.underground_level,
            natural_pool: self.pool.clone(),
            status_effects: self.current_status_effects.clone(),
            projectile_configs: self.current_projectile_configs,
            override_weather: self.override_state.as_ref().map(|state| {
                state.weather.as_ref().map(ToString::to_string).unwrap_or_else(|| "clear".to_owned())
            }),
            override_remaining_ticks: self.override_state.as_ref().and_then(|state| state.remaining_ticks),
            network_revision: self.network_revision,
        }
    }

    fn effective_pool(&self) -> Vec<WeatherPoolEntry> {
        let mut pool = self.pool.clone();
        if let Some(forced) = self.override_state.as_ref().and_then(|state| state.weather.as_ref()) {
            if !pool.iter().any(|entry| entry.name.as_ref().eq_ignore_ascii_case(forced.as_ref())) {
                pool.push(WeatherPoolEntry { weight: 1.0, name: forced.clone() });
            }
        }
        pool
    }

    pub fn full_net_state(&self) -> Vec<u8> {
        // WeatherPool::ItemsList == List<pair<double, String>>. A forced admin
        // weather that is not in the natural pool is appended only to the wire
        // view so the stock ClientWeather can resolve its index without
        // mutating the world's natural biome-driven pool.
        let effective_pool = self.effective_pool();
        let mut pool = DataWriter::new();
        pool.write_vlq_u64(effective_pool.len() as u64);
        for entry in &effective_pool {
            pool.write_f64(entry.weight);
            pool.write_string(entry.name.as_ref());
        }

        let mut writer = DataWriter::new();
        writer.write_bool(true); // NetElementTop full store
        writer.write_bytes(&pool.into_inner()); // NetElementBytes weather pool
        writer.write_f32(self.underground_level);
        match self.current_index {
            Some(index) => writer.write_vlq_u64(index as u64 + 1), // NetElementSize
            None => writer.write_vlq_u64(0), // NPos
        }
        writer.write_f32(self.current_intensity);
        writer.write_f32(self.current_wind);
        writer.into_inner()
    }
}

fn select_weighted_index(pool: &[WeatherPoolEntry]) -> Option<usize> {
    let total = pool.iter().map(|entry| entry.weight.max(0.0)).sum::<f64>();
    if total <= 0.0 { return None; }
    let target = random::process_f64();
    let mut accumulated = 0.0;
    for (index, entry) in pool.iter().enumerate() {
        accumulated += entry.weight / total;
        if target <= accumulated { return Some(index); }
    }
    Some(pool.len().saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_selector_rejects_empty_pool() {
        assert_eq!(select_weighted_index(&[]), None);
    }
}
