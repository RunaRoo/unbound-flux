//! Rust-native Vanilla-compatible StatCollection / StatusController substrate.
//!
//! This module owns generic stats, resources, persistent modifier categories,
//! and unique-effect lifetime. It deliberately does not assign gameplay meaning
//! to effect names such as poison, burning, drowning, or EPP protection. Those
//! semantics remain data/script driven through `.statuseffect` assets and the
//! entity/status Lua runtimes.

use crate::assets::{AssetDatabase, AssetReference};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum StatModifier {
    BaseMultiplier { stat: String, base_multiplier: f32 },
    Amount { stat: String, amount: f32 },
    EffectiveMultiplier { stat: String, effective_multiplier: f32 },
}

impl StatModifier {
    pub fn from_json(value: &JsonValue) -> Result<Self> {
        let object = value.as_object().context("stat modifier must be an object")?;
        let stat = required_string(object, "stat", "stat modifier")?.to_owned();
        if let Some(value) = object.get("baseMultiplier") {
            return Ok(Self::BaseMultiplier {
                stat,
                base_multiplier: finite_f32(value, "stat modifier.baseMultiplier")?,
            });
        }
        if let Some(value) = object.get("amount") {
            return Ok(Self::Amount {
                stat,
                amount: finite_f32(value, "stat modifier.amount")?,
            });
        }
        if let Some(value) = object.get("effectiveMultiplier") {
            return Ok(Self::EffectiveMultiplier {
                stat,
                effective_multiplier: finite_f32(value, "stat modifier.effectiveMultiplier")?,
            });
        }
        bail!("stat modifier requires baseMultiplier, amount, or effectiveMultiplier")
    }

    fn stat_name(&self) -> &str {
        match self {
            Self::BaseMultiplier { stat, .. }
            | Self::Amount { stat, .. }
            | Self::EffectiveMultiplier { stat, .. } => stat,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum StatOrValue {
    Stat(String),
    Value(f32),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ResourceDefault {
    Value(f32),
    Percentage(f32),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceState {
    pub maximum: Option<StatOrValue>,
    pub delta: Option<StatOrValue>,
    pub locked: bool,
    pub value: f32,
    pub maximum_value: Option<f32>,
    pub default: ResourceDefault,
}

impl ResourceState {
    fn set_value(&mut self, value: f32) -> f32 {
        self.value = match self.maximum_value {
            Some(maximum) => value.clamp(0.0, maximum),
            None => value.max(0.0),
        };
        self.value
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct EffectiveStat {
    base_value: f32,
    base_modified_value: f32,
    effective_modified_value: f32,
}

// Default is only a transient placeholder while gameplay Lua holds the
// live state (ExecutionFrame::take_from_entity); it is never observable.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatCollectionState {
    base_stats: Arc<BTreeMap<String, f32>>,
    effective_stats: Arc<BTreeMap<String, EffectiveStat>>,
    modifier_groups: BTreeMap<u32, Vec<StatModifier>>,
    next_modifier_group: u32,
    resources: BTreeMap<String, ResourceState>,
}

impl StatCollectionState {
    pub fn from_config(config: &JsonValue) -> Result<Self> {
        let object = config.as_object().context("StatusController settings must be an object")?;
        let mut state = Self {
            base_stats: Arc::new(BTreeMap::new()),
            effective_stats: Arc::new(BTreeMap::new()),
            modifier_groups: BTreeMap::new(),
            next_modifier_group: 1,
            resources: BTreeMap::new(),
        };

        if let Some(stats) = object.get("stats") {
            let stats = stats.as_object().context("StatusController.stats must be an object")?;
            for (name, definition) in stats {
                let base = definition
                    .get("baseValue")
                    .map(|value| finite_f32(value, &format!("StatusController.stats.{name}.baseValue")))
                    .transpose()?
                    .unwrap_or(0.0);
                if Arc::make_mut(&mut state.base_stats).insert(name.clone(), base).is_some() {
                    bail!("duplicate StatusController stat '{name}'");
                }
            }
        }
        state.recalculate(0.0)?;

        if let Some(resources) = object.get("resources") {
            let resources = resources.as_object().context("StatusController.resources must be an object")?;
            for (name, definition) in resources {
                let definition = definition.as_object()
                    .with_context(|| format!("StatusController.resources.{name} must be an object"))?;
                let maximum = stat_or_value(definition, "maxStat", "maxValue", &format!("StatusController.resources.{name}"))?;
                let delta = stat_or_value(definition, "deltaStat", "deltaValue", &format!("StatusController.resources.{name}"))?;
                let default = if let Some(value) = definition.get("initialValue") {
                    ResourceDefault::Value(finite_f32(value, &format!("StatusController.resources.{name}.initialValue"))?)
                } else if let Some(value) = definition.get("initialPercentage") {
                    ResourceDefault::Percentage(finite_f32(value, &format!("StatusController.resources.{name}.initialPercentage"))?)
                } else if maximum.is_some() {
                    ResourceDefault::Percentage(1.0)
                } else {
                    ResourceDefault::Value(0.0)
                };
                if state.resources.insert(name.clone(), ResourceState {
                    maximum,
                    delta,
                    locked: false,
                    value: 0.0,
                    maximum_value: None,
                    default,
                }).is_some() {
                    bail!("duplicate StatusController resource '{name}'");
                }
                // Vanilla StatSet::addResource calls update(0) before the
                // StatCollection constructor applies the default value.
                state.recalculate(0.0)?;
                state.reset_resource(name)?;
            }
        }
        Ok(state)
    }

    pub fn stat_names(&self) -> impl Iterator<Item = &str> {
        self.effective_stats.keys().map(String::as_str)
    }

    pub fn stat(&self, name: &str) -> f32 {
        self.effective_stats.get(name).map_or(0.0, |value| value.effective_modified_value)
    }

    pub fn stat_positive(&self, name: &str) -> bool { self.stat(name) > 0.0 }

    pub fn resource_names(&self) -> impl Iterator<Item = &str> {
        self.resources.keys().map(String::as_str)
    }

    pub fn is_resource(&self, name: &str) -> bool { self.resources.contains_key(name) }
    pub fn resource(&self, name: &str) -> f32 { self.resources.get(name).map_or(0.0, |value| value.value) }
    pub fn resource_positive(&self, name: &str) -> bool { self.resource(name) > 0.0 }

    pub fn set_resource(&mut self, name: &str, value: f32) -> Result<f32> {
        if !value.is_finite() { bail!("resource value must be finite"); }
        Ok(self.resource_mut(name)?.set_value(value))
    }

    pub fn modify_resource(&mut self, name: &str, amount: f32) -> Result<f32> {
        if !amount.is_finite() { bail!("resource modification must be finite"); }
        let resource = self.resource_mut(name)?;
        Ok(resource.set_value(resource.value + amount))
    }

    pub fn give_resource(&mut self, name: &str, amount: f32) -> Result<f32> {
        if !amount.is_finite() { bail!("resource give amount must be finite"); }
        let Some(resource) = self.resources.get_mut(name) else { return Ok(0.0); };
        let previous = resource.value;
        resource.set_value(resource.value + amount);
        Ok(resource.value - previous)
    }

    pub fn consume_resource(&mut self, name: &str, amount: f32) -> Result<bool> {
        self.consume_resource_inner(name, amount, false)
    }

    pub fn over_consume_resource(&mut self, name: &str, amount: f32) -> Result<bool> {
        self.consume_resource_inner(name, amount, true)
    }

    pub fn resource_locked(&self, name: &str) -> Result<bool> { Ok(self.resource_ref(name)?.locked) }
    pub fn set_resource_locked(&mut self, name: &str, locked: bool) -> Result<()> {
        self.resource_mut(name)?.locked = locked;
        Ok(())
    }

    pub fn resource_max(&self, name: &str) -> Result<Option<f32>> { Ok(self.resource_ref(name)?.maximum_value) }
    pub fn resource_percentage(&self, name: &str) -> Result<Option<f32>> {
        let resource = self.resource_ref(name)?;
        Ok(resource.maximum_value.map(|maximum| resource.value / maximum))
    }

    pub fn set_resource_percentage(&mut self, name: &str, percentage: f32) -> Result<f32> {
        if !percentage.is_finite() { bail!("resource percentage must be finite"); }
        let resource = self.resource_mut(name)?;
        let maximum = resource.maximum_value
            .with_context(|| format!("setResourcePercentage called on resource '{name}' without a maximum"))?;
        Ok(resource.set_value(percentage * maximum))
    }

    pub fn modify_resource_percentage(&mut self, name: &str, percentage: f32) -> Result<f32> {
        if !percentage.is_finite() { bail!("resource percentage must be finite"); }
        let resource = self.resource_mut(name)?;
        let maximum = resource.maximum_value
            .with_context(|| format!("modifyResourcePercentage called on resource '{name}' without a maximum"))?;
        Ok(resource.set_value(resource.value + percentage * maximum))
    }

    pub fn reset_resource(&mut self, name: &str) -> Result<()> {
        let default = self.resource_ref(name)?.default;
        self.resource_mut(name)?.locked = false;
        match default {
            ResourceDefault::Value(value) => { self.set_resource(name, value)?; }
            ResourceDefault::Percentage(value) => { self.set_resource_percentage(name, value)?; }
        }
        Ok(())
    }

    pub fn reset_all_resources(&mut self) -> Result<()> {
        let names = self.resources.keys().cloned().collect::<Vec<_>>();
        for name in names { self.reset_resource(&name)?; }
        Ok(())
    }

    pub fn add_modifier_group(&mut self, modifiers: Vec<StatModifier>) -> Result<u32> {
        let id = self.next_modifier_group.max(1);
        self.next_modifier_group = id.checked_add(1).context("status modifier group id overflow")?;
        self.modifier_groups.insert(id, modifiers);
        self.recalculate(0.0)?;
        Ok(id)
    }

    pub fn set_modifier_group(&mut self, id: u32, modifiers: Vec<StatModifier>) -> Result<()> {
        self.modifier_groups.insert(id, modifiers);
        self.recalculate(0.0)
    }

    pub fn remove_modifier_group(&mut self, id: u32) -> Result<bool> {
        let removed = self.modifier_groups.remove(&id).is_some();
        if removed { self.recalculate(0.0)?; }
        Ok(removed)
    }

    pub fn clear_modifiers(&mut self) -> Result<()> {
        if !self.modifier_groups.is_empty() {
            self.modifier_groups.clear();
            self.recalculate(0.0)?;
        }
        Ok(())
    }

    pub fn tick(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("StatCollection dt must be finite and non-negative"); }
        // Every modifier mutation rebuilds effective stats synchronously. A
        // resource tick cannot change them, so retain the shared immutable map.
        self.update_resources(dt);
        Ok(())
    }

    fn recalculate(&mut self, dt: f32) -> Result<()> {
        if !dt.is_finite() || dt < 0.0 { bail!("StatCollection dt must be finite and non-negative"); }
        let mut effective = BTreeMap::<String, EffectiveStat>::new();
        for (name, base) in self.base_stats.iter() {
            effective.insert(name.clone(), EffectiveStat {
                base_value: *base,
                base_modified_value: *base,
                effective_modified_value: *base,
            });
        }
        for modifiers in self.modifier_groups.values() {
            for modifier in modifiers {
                match modifier {
                    StatModifier::BaseMultiplier { stat, base_multiplier } => {
                        let value = effective.entry(stat.clone()).or_default();
                        value.base_modified_value += (*base_multiplier - 1.0) * value.base_value;
                    }
                    StatModifier::Amount { stat, amount } => {
                        effective.entry(stat.clone()).or_default().base_modified_value += *amount;
                    }
                    StatModifier::EffectiveMultiplier { .. } => {}
                }
            }
        }
        for value in effective.values_mut() { value.effective_modified_value = value.base_modified_value; }
        for modifiers in self.modifier_groups.values() {
            for modifier in modifiers {
                if let StatModifier::EffectiveMultiplier { stat, effective_multiplier } = modifier {
                    effective.entry(stat.clone()).or_default().effective_modified_value *= *effective_multiplier;
                }
            }
        }
        self.effective_stats = Arc::new(effective);
        self.update_resources(dt);
        Ok(())
    }

    fn update_resources(&mut self, dt: f32) {
        // Disjoint field borrows avoid copying names and StatOrValue strings.
        let stats = &self.effective_stats;
        let resolve = |value: &StatOrValue| match value {
            StatOrValue::Stat(name) => stats.get(name).map_or(0.0, |stat| stat.effective_modified_value),
            StatOrValue::Value(value) => *value,
        };
        for resource in self.resources.values_mut() {
            let new_max = resource.maximum.as_ref().map(&resolve);
            let delta = resource.delta.as_ref().map(&resolve).unwrap_or(0.0);
            if let (Some(old_max), Some(new_max)) = (resource.maximum_value, new_max) {
                // Match StatSet operation order: multiply by the ratio.
                // value * new_max / old_max introduces rounding even when max
                // is unchanged, and can overflow before the division.
                if old_max > 0.0 { resource.value *= new_max / old_max; }
            }
            resource.maximum_value = new_max;
            resource.set_value(resource.value);
            if dt != 0.0 { resource.set_value(resource.value + delta * dt); }
        }
    }

    fn consume_resource_inner(&mut self, name: &str, amount: f32, over: bool) -> Result<bool> {
        if !amount.is_finite() || amount < 0.0 { bail!("resource consumption must be finite and non-negative"); }
        let Some(resource) = self.resources.get_mut(name) else { return Ok(false); };
        if resource.locked { return Ok(false); }
        if resource.value >= amount {
            resource.set_value(resource.value - amount);
            return Ok(true);
        }
        if resource.value > 0.0 && over {
            resource.set_value(0.0);
            return Ok(true);
        }
        Ok(false)
    }

    fn resource_ref(&self, name: &str) -> Result<&ResourceState> {
        self.resources.get(name).with_context(|| format!("no such status resource '{name}'"))
    }

    fn resource_mut(&mut self, name: &str) -> Result<&mut ResourceState> {
        self.resources.get_mut(name).with_context(|| format!("no such status resource '{name}'"))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusEffectDefinition {
    pub name: Arc<str>,
    pub source_path: Arc<str>,
    pub blocking_stat: Option<Arc<str>>,
    pub effect_config: Arc<JsonValue>,
    pub default_duration: f32,
    pub scripts: Arc<[String]>,
    pub script_delta: u32,
    pub animation_config: Option<Arc<str>>,
    pub label: Arc<str>,
    pub description: Arc<str>,
    pub icon: Option<Arc<str>>,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusEffectDatabaseReport {
    pub effects: usize,
    pub rejected_effects: usize,
}

#[derive(Debug, Clone, Default)]
pub struct StatusEffectDatabase {
    effects: Arc<BTreeMap<String, StatusEffectDefinition>>,
    report: StatusEffectDatabaseReport,
}

impl StatusEffectDatabase {
    #[cfg(test)]
    pub(crate) fn test_effect(name: &str) -> Self {
        let definition = StatusEffectDefinition {
            name: name.into(), source_path: "".into(), blocking_stat: None,
            effect_config: Arc::new(serde_json::json!({})), default_duration: 2.0,
            scripts: Arc::from([]), script_delta: 1, animation_config: None,
            label: "".into(), description: "".into(), icon: None,
        };
        Self { effects: Arc::new(BTreeMap::from([(name.to_ascii_lowercase(), definition)])), ..Self::default() }
    }

    pub fn compile(assets: &AssetDatabase) -> Result<Self> {
        let mut effects = BTreeMap::new();
        let mut report = StatusEffectDatabaseReport::default();
        for path in assets.scan_suffix(".statuseffect") {
            match compile_status_effect(assets, &path) {
                Ok(effect) => {
                    let key = effect.name.to_ascii_lowercase();
                    if let Some(previous) = effects.insert(key, effect) {
                        bail!("status effect '{}' is defined by both '{}' and '{}'", previous.name, previous.source_path, path);
                    }
                }
                Err(error) => {
                    report.rejected_effects = report.rejected_effects.saturating_add(1);
                    tracing::warn!(asset = %path, error = %format!("{error:#}"), "status effect asset rejected");
                }
            }
        }
        report.effects = effects.len();
        Ok(Self { effects: Arc::new(effects), report })
    }

    pub fn report(&self) -> StatusEffectDatabaseReport { self.report }
    pub fn get(&self, name: &str) -> Option<&StatusEffectDefinition> {
        self.effects.get(name.trim().to_ascii_lowercase().as_str())
    }
    pub fn names(&self) -> impl Iterator<Item = &str> { self.effects.values().map(|effect| effect.name.as_ref()) }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PersistentStatusEffect {
    Modifier(StatModifier),
    Unique(String),
}

impl PersistentStatusEffect {
    pub fn from_json(value: &JsonValue) -> Result<Self> {
        if let Some(name) = value.as_str() {
            if name.trim().is_empty() { bail!("persistent unique status effect cannot be empty"); }
            return Ok(Self::Unique(name.to_owned()));
        }
        Ok(Self::Modifier(StatModifier::from_json(value)?))
    }

    /// `jsonFromPersistentStatusEffect`.
    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::Unique(name) => serde_json::json!(name),
            Self::Modifier(StatModifier::BaseMultiplier { stat, base_multiplier }) => serde_json::json!({"stat": stat, "baseMultiplier": base_multiplier}),
            Self::Modifier(StatModifier::Amount { stat, amount }) => serde_json::json!({"stat": stat, "amount": amount}),
            Self::Modifier(StatModifier::EffectiveMultiplier { stat, effective_multiplier }) => serde_json::json!({"stat": stat, "effectiveMultiplier": effective_multiplier}),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralStatusEffect {
    pub effect: String,
    pub duration: Option<f32>,
}

impl EphemeralStatusEffect {
    pub fn from_json(value: &JsonValue) -> Result<Self> {
        if let Some(name) = value.as_str() {
            if name.trim().is_empty() { bail!("ephemeral status effect cannot be empty"); }
            return Ok(Self { effect: name.to_owned(), duration: None });
        }
        let object = value.as_object().context("ephemeral status effect must be a string or object")?;
        let effect = required_string(object, "effect", "ephemeral status effect")?.to_owned();
        let duration = object.get("duration").map(|value| finite_f32(value, "ephemeral status effect.duration")).transpose()?;
        Ok(Self { effect, duration })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveUniqueEffect {
    pub definition: StatusEffectDefinition,
    pub duration: Option<f32>,
    pub maximum_duration: f32,
    pub source_entity_id: Option<i32>,
    /// Directives contributed by this unique effect to the parent actor.
    pub parent_directives: String,
    /// Stat modifier groups created through effect.addStatModifierGroup.
    pub modifier_groups: BTreeSet<u32>,
    /// Two-phase retirement keeps the effect script/config alive through
    /// Vanilla onExpire() -> uninit() before modifier groups are removed.
    pub retiring: bool,
    // OpenSB uses compatibility version 12 for the network field.
    // Protocol 747 keeps this local to server-controlled actors.
    #[serde(skip)]
    pub tool_usage_suppressed: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistentEffectCategory {
    modifiers: Vec<StatModifier>,
    unique_effects: BTreeSet<String>,
    modifier_group_id: Option<u32>,
}

// Default is only a transient placeholder while gameplay Lua holds the
// live state (ExecutionFrame::take_from_entity); it is never observable.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DamageHistory {
    next: u64,
    limit: u64,
    values: std::collections::VecDeque<(u64, JsonValue)>,
}
impl DamageHistory {
    fn new(limit: u64) -> Self { Self { next: 0, limit, values: Default::default() } }
    pub fn tick(&mut self) {
        self.next = self.next.saturating_add(1);
        let before = self.next.saturating_sub(self.limit);
        while self.values.front().is_some_and(|(sequence, _)| *sequence < before) { self.values.pop_front(); }
    }
    pub fn add(&mut self, value: JsonValue) { self.values.push_back((self.next, value)); self.tick(); }
    pub fn query(&self, since: u64) -> JsonValue {
        serde_json::json!([self.values.iter().filter(|(sequence, _)| *sequence >= since)
            .map(|(_, value)| value.clone()).collect::<Vec<_>>(), self.next])
    }
}

// Default is only a transient placeholder while gameplay Lua holds the
// live state (ExecutionFrame::take_from_entity); it is never observable.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusControllerState {
    pub stats: StatCollectionState,
    pub status_properties: JsonMap<String, JsonValue>,
    pub minimum_liquid_status_effect_percentage: f32,
    pub applies_environment_status_effects: bool,
    pub applies_weather_status_effects: bool,
    pub environment_status_effect_update_timer: f32,
    /// `m_environmentStatusEffectUpdateTimer.timer` (remaining time).
    pub environment_timer_remaining: f32,
    pub primary_animation_config: Option<String>,
    pub primary_script_sources: Arc<[String]>,
    pub primary_script_delta: u32,
    pub primary_directives: String,
    #[serde(skip)]
    pub damage_taken: DamageHistory,
    #[serde(skip)]
    pub inflicted_hits: DamageHistory,
    #[serde(skip)]
    pub inflicted_damage: DamageHistory,
    #[serde(skip)]
    pub self_damage_notifications: Vec<crate::network::protocol::DamageNotification>,
    persistent_categories: BTreeMap<String, PersistentEffectCategory>,
    unique_effects: BTreeMap<String, ActiveUniqueEffect>,
}

impl StatusControllerState {
    /// Complete StatusController prefix through unique-effect metadata. The
    /// owning creature appends its persistent dynamic animator group.
    pub(crate) fn wire_fields(&self) -> Result<Vec<super::net_state::NetState>> {
        use super::net_state::{self as net, NetState};
        use crate::network::protocol::data_stream::DataWriter;
        let mut modifiers = DataWriter::new();
        modifiers.write_vlq_u64(self.stats.modifier_groups.len() as u64);
        for (id, group) in &self.stats.modifier_groups {
            modifiers.write_u8(0); // NetElementMap SetChange
            modifiers.write_u32(*id);
            modifiers.write_vlq_u64(group.len() as u64);
            for modifier in group {
                let (kind, name, value) = match modifier {
                    StatModifier::Amount {stat, amount} => (1, stat, *amount),
                    StatModifier::BaseMultiplier {stat, base_multiplier} => (2, stat, *base_multiplier),
                    StatModifier::EffectiveMultiplier {stat, effective_multiplier} => (3, stat, *effective_multiplier),
                };
                modifiers.write_u8(kind); // MVariant includes empty index zero.
                modifiers.write_string(name);
                modifiers.write_f32(value);
            }
        }
        let mut stats = vec![NetState::Map(modifiers.into_inner().into())];
        for resource in self.stats.resources.values() {
            stats.push(net::float(resource.value));
            stats.push(net::boolean(resource.locked));
        }
        let mut properties = DataWriter::new();
        // NetElementData<JsonObject>, not a tagged Json or NetElementMap.
        properties.write_vlq_u64(self.status_properties.len() as u64);
        for (name, value) in &self.status_properties {
            properties.write_string(name); properties.write_json(value)?;
        }
        let directives = self.parent_directives();
        let mut metadata = DataWriter::new();
        metadata.write_vlq_u64(self.unique_effects.len() as u64);
        for (i, effect) in self.unique_effects.values().enumerate() {
            metadata.write_vlq_u64(i as u64 + 1);
            let mut item = DataWriter::new();
            super::actor_wire::write_fixed(&mut item, effect.duration.unwrap_or(-1.0), 0.01)?;
            item.write_f32(effect.maximum_duration);
            item.write_bool(effect.source_entity_id.is_some());
            if let Some(id) = effect.source_entity_id { item.write_i32(id); }
            metadata.write_bytes(&item.into_inner());
        }
        Ok(vec![NetState::Group(stats), NetState::scalar(properties.into_inner()),
            net::string(&directives), NetState::Dynamic(metadata.into_inner().into())])
    }

    pub fn from_config(config: &JsonValue) -> Result<Self> {
        let object = config.as_object().context("StatusController settings must be an object")?;
        let status_properties = object.get("statusProperties")
            .map(|value| value.as_object().cloned().context("StatusController.statusProperties must be an object"))
            .transpose()?.unwrap_or_default();
        let minimum_liquid_status_effect_percentage = object.get("minimumLiquidStatusEffectPercentage")
            .map(|value| finite_f32(value, "StatusController.minimumLiquidStatusEffectPercentage"))
            .transpose()?.unwrap_or(0.0);
        let environment_status_effect_update_timer = object.get("environmentStatusEffectUpdateTimer")
            .map(|value| finite_f32(value, "StatusController.environmentStatusEffectUpdateTimer"))
            .transpose()?.unwrap_or(0.15);
        Ok(Self {
            stats: StatCollectionState::from_config(config)?,
            status_properties,
            minimum_liquid_status_effect_percentage,
            applies_environment_status_effects: object.get("appliesEnvironmentStatusEffects").and_then(JsonValue::as_bool).unwrap_or(false),
            applies_weather_status_effects: object.get("appliesWeatherStatusEffects").and_then(JsonValue::as_bool).unwrap_or(false),
            environment_status_effect_update_timer,
            environment_timer_remaining: environment_status_effect_update_timer,
            primary_animation_config: object.get("primaryAnimationConfig").and_then(JsonValue::as_str).map(str::to_owned),
            primary_script_sources: string_array(object.get("primaryScriptSources"), "StatusController.primaryScriptSources")?.into(),
            primary_script_delta: u32_from_json(object.get("primaryScriptDelta"), 1, "StatusController.primaryScriptDelta")?,
            primary_directives: String::new(),
            damage_taken: DamageHistory::new(object.get("keepDamageNotificationSteps").and_then(JsonValue::as_u64).unwrap_or(120)),
            inflicted_hits: DamageHistory::new(object.get("keepDamageNotificationSteps").and_then(JsonValue::as_u64).unwrap_or(120)),
            inflicted_damage: DamageHistory::new(object.get("keepDamageNotificationSteps").and_then(JsonValue::as_u64).unwrap_or(120)),
            self_damage_notifications: Vec::new(),
            persistent_categories: BTreeMap::new(),
            unique_effects: BTreeMap::new(),
        })
    }

    pub fn status_property(&self, name: &str, default: JsonValue) -> JsonValue {
        self.status_properties.get(name).cloned().unwrap_or(default)
    }
    pub fn set_status_property(&mut self, name: impl Into<String>, value: JsonValue) { self.status_properties.insert(name.into(), value); }

    pub(crate) fn persistent_effect_categories(&self) -> impl Iterator<Item = &str> {
        self.persistent_categories.keys().map(String::as_str)
    }

    pub fn get_persistent_effects(&self, category: &str) -> Vec<PersistentStatusEffect> {
        let Some(category) = self.persistent_categories.get(category) else { return Vec::new(); };
        let mut effects = category.modifiers.iter().cloned().map(PersistentStatusEffect::Modifier).collect::<Vec<_>>();
        effects.extend(category.unique_effects.iter().cloned().map(PersistentStatusEffect::Unique));
        effects
    }

    pub fn add_persistent_effects(
        &mut self,
        database: &StatusEffectDatabase,
        category: &str,
        effects: impl IntoIterator<Item = PersistentStatusEffect>,
    ) -> Result<()> {
        let category_name = category.to_owned();
        let mut current = self.persistent_categories.remove(&category_name).unwrap_or_default();
        for effect in effects {
            match effect {
                PersistentStatusEffect::Modifier(modifier) => current.modifiers.push(modifier),
                PersistentStatusEffect::Unique(name) => { current.unique_effects.insert(name); }
            }
        }
        let group_id = match current.modifier_group_id {
            Some(id) => { self.stats.set_modifier_group(id, current.modifiers.clone())?; id }
            None => self.stats.add_modifier_group(current.modifiers.clone())?,
        };
        current.modifier_group_id = Some(group_id);
        self.persistent_categories.insert(category_name, current);
        self.update_persistent_unique_effects(database)
    }

    pub fn set_persistent_effects(
        &mut self,
        database: &StatusEffectDatabase,
        category: &str,
        effects: Vec<PersistentStatusEffect>,
    ) -> Result<()> {
        if let Some(existing) = self.persistent_categories.remove(category) {
            if let Some(group) = existing.modifier_group_id { self.stats.remove_modifier_group(group)?; }
        }
        if !effects.is_empty() { self.add_persistent_effects(database, category, effects)?; }
        self.update_persistent_unique_effects(database)
    }

    pub fn clear_all_persistent_effects(&mut self, database: &StatusEffectDatabase) -> Result<()> {
        let categories = self.persistent_categories.keys().cloned().collect::<Vec<_>>();
        for category in categories { self.set_persistent_effects(database, &category, Vec::new())?; }
        Ok(())
    }

    /// Vanilla `StatusController::diskStore`.
    pub fn disk_store(&self) -> JsonValue {
        let mut values = JsonMap::new();
        let mut locked = JsonMap::new();
        for name in self.stats.resource_names().map(str::to_owned).collect::<Vec<_>>() {
            values.insert(name.clone(), serde_json::json!(self.stats.resource(&name)));
            locked.insert(name.clone(), serde_json::json!(self.stats.resource_locked(&name).unwrap_or(false)));
        }
        let mut categories = JsonMap::new();
        for (name, category) in &self.persistent_categories {
            let mut list: Vec<JsonValue> = category.modifiers.iter().map(|m| match m {
                StatModifier::BaseMultiplier { stat, base_multiplier } => serde_json::json!({"stat": stat, "baseMultiplier": base_multiplier}),
                StatModifier::Amount { stat, amount } => serde_json::json!({"stat": stat, "amount": amount}),
                StatModifier::EffectiveMultiplier { stat, effective_multiplier } => serde_json::json!({"stat": stat, "effectiveMultiplier": effective_multiplier}),
            }).collect();
            list.extend(category.unique_effects.iter().map(|e| serde_json::json!(e)));
            categories.insert(name.clone(), JsonValue::Array(list));
        }
        let ephemeral: Vec<JsonValue> = self.unique_effects.iter()
            .filter_map(|(name, effect)| effect.duration.map(|d| serde_json::json!({"effect": name, "duration": d})))
            .collect();
        serde_json::json!({
            "statusProperties": self.status_properties,
            "persistentEffectCategories": categories,
            "ephemeralEffects": ephemeral,
            "resourceValues": values,
            "resourcesLocked": locked,
        })
    }

    /// Vanilla `StatusController::diskLoad` (categories replace the
    /// regenerated ones; unknown effects and resources are skipped).
    pub fn disk_load(&mut self, database: &StatusEffectDatabase, store: &JsonValue) -> Result<()> {
        if let Some(properties) = store.get("statusProperties").and_then(JsonValue::as_object) {
            self.status_properties = properties.clone();
        }
        if let Some(categories) = store.get("persistentEffectCategories").and_then(JsonValue::as_object) {
            for (name, list) in categories {
                let effects = list.as_array().map(|l| l.iter().filter_map(|e| PersistentStatusEffect::from_json(e).ok()).collect()).unwrap_or_default();
                if let Err(error) = self.set_persistent_effects(database, name, effects) {
                    tracing::warn!(category = %name, %error, "stored persistent status effects skipped");
                }
            }
        }
        if let Some(list) = store.get("ephemeralEffects").and_then(JsonValue::as_array) {
            for effect in list {
                if let Ok(effect) = EphemeralStatusEffect::from_json(effect) {
                    if database.get(&effect.effect).is_some() { let _ = self.add_ephemeral_effect(database, effect, None); }
                }
            }
        }
        if let Some(values) = store.get("resourceValues").and_then(JsonValue::as_object) {
            for (name, value) in values {
                if let Some(v) = value.as_f64() { let _ = self.stats.set_resource(name, v as f32); }
            }
        }
        if let Some(values) = store.get("resourcesLocked").and_then(JsonValue::as_object) {
            for (name, value) in values {
                if let Some(v) = value.as_bool() { let _ = self.stats.set_resource_locked(name, v); }
            }
        }
        Ok(())
    }

    pub fn add_ephemeral_effect(
        &mut self,
        database: &StatusEffectDatabase,
        effect: EphemeralStatusEffect,
        source_entity_id: Option<i32>,
    ) -> Result<bool> {
        let Some(definition) = database.get(&effect.effect).cloned() else {
            // defaultUniqueEffectDuration is asked, and throws, even when a
            // duration was given.
            bail!("No such unique stat effect '{}'", effect.effect);
        };
        let duration = effect.duration.unwrap_or(definition.default_duration);
        if !duration.is_finite() { bail!("status effect duration must be finite"); }
        let key = definition.name.to_ascii_lowercase();
        let blocked = self.stats.stat_positive("statusImmunity")
            || definition.blocking_stat.as_deref().is_some_and(|stat| self.stats.stat_positive(stat));
        if let Some(existing) = self.unique_effects.get_mut(&key) {
            if existing.retiring {
                // Vanilla removed this effect already, so this is a fresh
                // addUniqueEffect: new duration, or nothing when blocked.
                if blocked { return Ok(false); }
                existing.retiring = false;
                existing.duration = Some(duration);
                existing.maximum_duration = duration;
                existing.source_entity_id = source_entity_id;
                return Ok(false);
            }
            if let Some(current_duration) = existing.duration {
                if duration > current_duration {
                    existing.duration = Some(duration);
                    existing.source_entity_id = source_entity_id;
                }
                existing.maximum_duration = existing.maximum_duration.max(duration);
            }
            return Ok(false);
        }
        if blocked { return Ok(false); }
        self.unique_effects.insert(key, ActiveUniqueEffect {
            definition,
            duration: Some(duration),
            maximum_duration: duration,
            source_entity_id,
            parent_directives: String::new(),
            modifier_groups: BTreeSet::new(),
            tool_usage_suppressed: false, retiring: false,
        });
        Ok(true)
    }

    pub fn remove_ephemeral_effect(&mut self, name: &str) -> bool {
        let key = name.trim().to_ascii_lowercase();
        if let Some(effect) = self.unique_effects.get_mut(&key) {
            if effect.duration.is_some() && !effect.retiring {
                effect.retiring = true;
                return true;
            }
        }
        false
    }

    pub fn clear_ephemeral_effects(&mut self) {
        for effect in self.unique_effects.values_mut() {
            if effect.duration.is_some() { effect.retiring = true; }
        }
    }

    pub fn unique_status_effect_active(&self, name: &str) -> bool {
        self.unique_effects
            .get(name.trim().to_ascii_lowercase().as_str())
            .is_some_and(|effect| !effect.retiring)
    }

    pub fn active_unique_effect_summary(&self) -> Vec<(String, Option<f32>)> {
        self.unique_effects.values().filter(|effect| !effect.retiring).map(|effect| {
            let ratio = effect.duration.map(|duration| {
                if effect.maximum_duration == 0.0 { 0.0 } else { duration / effect.maximum_duration }
            });
            (effect.definition.name.to_string(), ratio)
        }).collect()
    }

    /// Vanilla tickMaster phase 1: update StatCollection/resources. Status Lua
    /// executes *after* this and before unique-effect durations are decremented.
    /// `m_environmentStatusEffectUpdateTimer.wrapTick()`.
    pub fn environment_timer_wrap_tick(&mut self, dt: f32) -> bool {
        let t = self.environment_timer_remaining;
        self.environment_timer_remaining = if t > 0.0 { (t - dt).max(0.0) } else { (t + dt).min(0.0) };
        if self.environment_timer_remaining == 0.0 {
            self.environment_timer_remaining = self.environment_status_effect_update_timer;
            true
        } else {
            false
        }
    }

    pub fn tick_stats(&mut self, dt: f32) -> Result<()> {
        self.stats.tick(dt)?;
        self.damage_taken.tick(); self.inflicted_hits.tick(); self.inflicted_damage.tick();
        Ok(())
    }

    /// Vanilla tickMaster phase 3: after primary + unique-effect scripts ran,
    /// decrement ephemeral durations and mark blocked/immune/expired effects for
    /// two-phase retirement. The Lua runtime owns onExpire/uninit ordering.
    pub fn finish_effect_tick(&mut self, dt: f32) -> Result<Vec<String>> {
        if !dt.is_finite() || dt < 0.0 { bail!("StatusController dt must be finite and non-negative"); }
        let status_immune = self.stats.stat_positive("statusImmunity");
        let keys = self.unique_effects.keys().cloned().collect::<Vec<_>>();
        let mut retiring = Vec::new();
        for key in keys {
            let should_retire = {
                let effect = self.unique_effects.get_mut(&key).expect("key came from map");
                if !effect.retiring {
                    if let Some(duration) = effect.duration.as_mut() { *duration -= dt; }
                    let expired = effect.duration.is_some_and(|duration| duration <= 0.0);
                    let immune = effect.duration.is_some() && status_immune;
                    let blocked = effect.definition.blocking_stat.as_deref()
                        .is_some_and(|stat| self.stats.stat_positive(stat));
                    if expired || immune || blocked { effect.retiring = true; }
                }
                effect.retiring
            };
            if should_retire {
                if let Some(effect) = self.unique_effects.get(&key) {
                    retiring.push(effect.definition.name.to_string());
                }
            }
        }
        Ok(retiring)
    }

    pub fn unique_effects(&self) -> impl Iterator<Item = &ActiveUniqueEffect> {
        self.unique_effects.values().filter(|effect| !effect.retiring)
    }

    /// Also those ended since the last tick, whose scripts still get their end.
    pub fn unique_effects_with_ended(&self) -> impl Iterator<Item = &ActiveUniqueEffect> {
        self.unique_effects.values()
    }

    pub fn unique_effect(&self, name: &str) -> Option<&ActiveUniqueEffect> {
        self.unique_effects.get(name.trim().to_ascii_lowercase().as_str())
    }

    pub fn unique_effect_mut(&mut self, name: &str) -> Option<&mut ActiveUniqueEffect> {
        self.unique_effects.get_mut(name.trim().to_ascii_lowercase().as_str())
    }

    pub fn primary_directives(&self) -> &str { &self.primary_directives }
    pub fn set_primary_directives(&mut self, directives: String) { self.primary_directives = directives; }

    pub fn parent_directives(&self) -> String {
        let mut directives = self.primary_directives.clone();
        for effect in self.unique_effects.values().filter(|effect| !effect.retiring) {
            directives.push('?');
            directives.push_str(&effect.parent_directives);
        }
        directives
    }

    pub fn mark_unique_effect_for_retirement(&mut self, name: &str) -> bool {
        let Some(effect) = self.unique_effect_mut(name) else { return false; };
        let changed = !effect.retiring;
        effect.retiring = true;
        changed
    }

    pub fn take_retiring_unique_effect(&mut self, name: &str) -> Option<ActiveUniqueEffect> {
        let key = name.trim().to_ascii_lowercase();
        if self.unique_effects.get(&key).is_some_and(|effect| effect.retiring) {
            self.unique_effects.remove(&key)
        } else {
            None
        }
    }

    pub fn cleanup_unique_effect_modifier_groups(&mut self, effect: &ActiveUniqueEffect) -> Result<()> {
        for group in &effect.modifier_groups { self.stats.remove_modifier_group(*group)?; }
        Ok(())
    }

    pub fn effect_add_modifier_group(&mut self, name: &str, modifiers: Vec<StatModifier>) -> Result<u32> {
        let id = self.stats.add_modifier_group(modifiers)?;
        let effect = self.unique_effect_mut(name)
            .with_context(|| format!("unknown unique status effect '{name}'"))?;
        effect.modifier_groups.insert(id);
        Ok(id)
    }

    pub fn effect_set_modifier_group(&mut self, name: &str, id: u32, modifiers: Vec<StatModifier>) -> Result<()> {
        let owned = self.unique_effect(name).is_some_and(|effect| effect.modifier_groups.contains(&id));
        if !owned { bail!("Cannot set stat modifier group that was not added from this effect"); }
        self.stats.set_modifier_group(id, modifiers)
    }

    pub fn effect_remove_modifier_group(&mut self, name: &str, id: u32) -> Result<()> {
        let effect = self.unique_effect_mut(name)
            .with_context(|| format!("unknown unique status effect '{name}'"))?;
        if !effect.modifier_groups.remove(&id) {
            bail!("Cannot remove stat modifier group that was not added from this effect");
        }
        self.stats.remove_modifier_group(id)?;
        Ok(())
    }

    fn update_persistent_unique_effects(&mut self, database: &StatusEffectDatabase) -> Result<()> {
        let desired = self.persistent_categories.values()
            .flat_map(|category| category.unique_effects.iter())
            .map(|name| name.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        for key in &desired {
            if let Some(existing) = self.unique_effects.get_mut(key) {
                // Vanilla persistent overrides ephemeral by clearing duration.
                existing.duration = None;
                existing.retiring = false;
                continue;
            }
            let Some(definition) = database.get(key).cloned() else {
                // Vanilla: addUniqueEffect warns and carries on.
                tracing::warn!(effect = %key, "Unique status effect not found in status effect database");
                continue;
            };
            if definition.blocking_stat.as_deref().is_some_and(|stat| self.stats.stat_positive(stat)) {
                continue;
            }
            self.unique_effects.insert(key.clone(), ActiveUniqueEffect {
                definition,
                duration: None,
                maximum_duration: 0.0,
                source_entity_id: None,
                parent_directives: String::new(),
                modifier_groups: BTreeSet::new(),
                tool_usage_suppressed: false, retiring: false,
            });
        }
        for (key, effect) in self.unique_effects.iter_mut() {
            if effect.duration.is_none() && !desired.contains(key) { effect.retiring = true; }
        }
        Ok(())
    }
}


fn compile_status_effect(assets: &AssetDatabase, path: &str) -> Result<StatusEffectDefinition> {
    let value = assets.read_json(path).with_context(|| format!("read status effect '{path}'"))?;
    let object = value.as_object().with_context(|| format!("{path} must be an object"))?;
    let name = required_string(object, "name", path)?;
    let scripts = string_array(object.get("scripts"), &format!("{path}.scripts"))?
        .into_iter()
        .map(|script| AssetReference::relative_to(path, &script).map(|reference| reference.join()))
        .collect::<Result<Vec<_>>>()?;
    let animation_config = object.get("animationConfig").and_then(JsonValue::as_str)
        .map(|value| AssetReference::relative_to(path, value).map(|reference| Arc::<str>::from(reference.join())))
        .transpose()?;
    let icon = object.get("icon").and_then(JsonValue::as_str)
        .map(|value| AssetReference::relative_to(path, value).map(|reference| Arc::<str>::from(reference.join())))
        .transpose()?;
    Ok(StatusEffectDefinition {
        name: Arc::from(name),
        source_path: Arc::from(path),
        blocking_stat: object.get("blockingStat").and_then(JsonValue::as_str).map(Arc::<str>::from),
        effect_config: Arc::new(object.get("effectConfig").cloned().unwrap_or_else(|| JsonValue::Object(JsonMap::new()))),
        default_duration: object.get("defaultDuration")
            .map(|value| finite_f32(value, &format!("{path}.defaultDuration"))).transpose()?.unwrap_or(0.0),
        scripts: scripts.into(),
        script_delta: u32_from_json(object.get("scriptDelta"), 1, &format!("{path}.scriptDelta"))?,
        animation_config,
        label: Arc::from(object.get("label").and_then(JsonValue::as_str).unwrap_or("")),
        description: Arc::from(object.get("description").and_then(JsonValue::as_str).unwrap_or("")),
        icon,
    })
}

fn stat_or_value(object: &JsonMap<String, JsonValue>, stat_key: &str, value_key: &str, path: &str) -> Result<Option<StatOrValue>> {
    if let Some(stat) = object.get(stat_key).and_then(JsonValue::as_str) {
        if stat.trim().is_empty() { bail!("{path}.{stat_key} cannot be empty"); }
        return Ok(Some(StatOrValue::Stat(stat.to_owned())));
    }
    object.get(value_key)
        .map(|value| finite_f32(value, &format!("{path}.{value_key}")).map(StatOrValue::Value))
        .transpose()
}

fn required_string<'a>(object: &'a JsonMap<String, JsonValue>, key: &str, path: &str) -> Result<&'a str> {
    let value = object.get(key).and_then(JsonValue::as_str)
        .with_context(|| format!("{path}.{key} must be a string"))?;
    if value.trim().is_empty() { bail!("{path}.{key} cannot be empty"); }
    Ok(value)
}

fn finite_f32(value: &JsonValue, path: &str) -> Result<f32> {
    let number = value.as_f64().with_context(|| format!("{path} must be numeric"))? as f32;
    if !number.is_finite() { bail!("{path} must be finite"); }
    Ok(number)
}

fn u32_from_json(value: Option<&JsonValue>, default: u32, path: &str) -> Result<u32> {
    let Some(value) = value else { return Ok(default); };
    let raw = value.as_u64().with_context(|| format!("{path} must be an unsigned integer"))?;
    u32::try_from(raw).with_context(|| format!("{path} exceeds u32"))
}

fn string_array(value: Option<&JsonValue>, path: &str) -> Result<Vec<String>> {
    let Some(value) = value else { return Ok(Vec::new()); };
    value.as_array().with_context(|| format!("{path} must be an array"))?
        .iter().enumerate().map(|(index, value)| {
            let value = value.as_str().with_context(|| format!("{path}[{index}] must be a string"))?;
            if value.trim().is_empty() { bail!("{path}[{index}] cannot be empty"); }
            Ok(value.to_owned())
        }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vanilla_modifier_stacking_distinguishes_base_and_effective_multipliers() {
        let mut stats = StatCollectionState::from_config(&json!({
            "stats": {"power": {"baseValue": 100.0}}
        })).unwrap();
        stats.add_modifier_group(vec![
            StatModifier::BaseMultiplier { stat: "power".into(), base_multiplier: 0.0 },
            StatModifier::BaseMultiplier { stat: "power".into(), base_multiplier: 2.0 },
            StatModifier::Amount { stat: "power".into(), amount: 25.0 },
        ]).unwrap();
        assert_eq!(stats.stat("power"), 125.0);
        stats.add_modifier_group(vec![
            StatModifier::EffectiveMultiplier { stat: "power".into(), effective_multiplier: 0.5 },
            StatModifier::EffectiveMultiplier { stat: "power".into(), effective_multiplier: 2.0 },
        ]).unwrap();
        assert_eq!(stats.stat("power"), 125.0);
    }

    #[test]
    fn resource_max_change_preserves_percentage() {
        let mut stats = StatCollectionState::from_config(&json!({
            "stats": {"maxHealth": {"baseValue": 100.0}},
            "resources": {"health": {"maxStat": "maxHealth", "initialPercentage": 0.5}}
        })).unwrap();
        assert_eq!(stats.resource("health"), 50.0);
        stats.add_modifier_group(vec![StatModifier::EffectiveMultiplier {
            stat: "maxHealth".into(), effective_multiplier: 2.0,
        }]).unwrap();
        assert_eq!(stats.resource_max("health").unwrap(), Some(200.0));
        assert_eq!(stats.resource("health"), 100.0);
    }

    #[test]
    fn cloned_creatures_share_stat_tables_but_not_mutable_resources() {
        let original = StatCollectionState::from_config(&json!({
            "stats": {"maxHealth": {"baseValue": 100.0}},
            "resources": {"health": {"maxStat": "maxHealth"}}
        })).unwrap();
        let mut clone = original.clone();
        assert!(Arc::ptr_eq(&original.base_stats, &clone.base_stats));
        assert!(Arc::ptr_eq(&original.effective_stats, &clone.effective_stats));
        clone.set_resource("health", 50.0).unwrap();
        clone.tick(1.0 / 60.0).unwrap();
        assert_eq!(original.resource("health"), 100.0);
        assert_eq!(clone.resource("health"), 50.0);
        assert!(Arc::ptr_eq(&original.effective_stats, &clone.effective_stats));
        clone.add_modifier_group(vec![StatModifier::Amount {
            stat: "maxHealth".into(), amount: 100.0,
        }]).unwrap();
        assert!(Arc::ptr_eq(&original.base_stats, &clone.base_stats));
        assert!(!Arc::ptr_eq(&original.effective_stats, &clone.effective_stats));
        assert_eq!(original.stat("maxHealth"), 100.0);
        assert_eq!(clone.stat("maxHealth"), 200.0);
        assert_eq!(clone.resource("health"), 100.0);
    }

    #[test]
    fn resource_ticks_reuse_stats_and_observe_modifier_changes_immediately() {
        let mut stats = StatCollectionState::from_config(&json!({
            "stats": {"regen": {"baseValue": 2.0}},
            "resources": {"health": {"maxValue": 100.0, "initialValue": 10.0, "deltaStat": "regen"}}
        })).unwrap();
        let shared = stats.effective_stats.clone();
        stats.tick(0.5).unwrap();
        assert_eq!(stats.resource("health"), 11.0);
        assert!(Arc::ptr_eq(&shared, &stats.effective_stats));
        let group = stats.add_modifier_group(vec![StatModifier::Amount {
            stat: "regen".into(), amount: 2.0,
        }]).unwrap();
        stats.tick(0.5).unwrap();
        assert_eq!(stats.resource("health"), 13.0);
        stats.remove_modifier_group(group).unwrap();
        stats.tick(0.5).unwrap();
        assert_eq!(stats.resource("health"), 14.0);
    }

    #[test]
    fn unchanged_maximum_does_not_overflow_intermediate_resource_value() {
        let mut stats = StatCollectionState::from_config(&json!({
            "resources": {"health": {"maxValue": 1.0e30, "initialValue": 5.0e29}}
        })).unwrap();
        let before = stats.resource("health");
        for _ in 0..600 { stats.tick(1.0 / 60.0).unwrap(); }
        assert_eq!(stats.resource("health"), before);
        for dt in [f32::NAN, f32::INFINITY, -1.0] {
            assert!(stats.tick(dt).is_err());
            assert_eq!(stats.resource("health"), before);
        }
    }

}
