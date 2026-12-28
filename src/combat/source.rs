//! Vanilla `Damage`: DamageSource (JSON, DataStream, hit geometry).
use super::geometry::{self as geo, Line2, Poly, V};
use super::team::{EntityDamageTeam, TeamType};
use crate::game::WorldGeometry;
use crate::network::protocol::data_stream::DataWriter;
use crate::network::protocol::{DamageRequest, DamageType, EphemeralStatusEffect, HitType};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub const NULL_ENTITY_ID: i32 = 0;

#[derive(Debug, Clone, PartialEq)]
pub enum DamageArea { Poly(Poly), Line(Line2) }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Knockback { Scalar(f32), Directional(V) }

#[derive(Debug, Clone, PartialEq)]
pub struct DamageSource {
    pub damage_type: DamageType,
    pub damage_area: DamageArea,
    pub damage: f32,
    pub track_source_entity: bool,
    pub source_entity_id: i32,
    pub team: EntityDamageTeam,
    pub damage_repeat_group: Option<String>,
    pub damage_repeat_timeout: Option<f32>,
    pub damage_source_kind: String,
    pub status_effects: Vec<EphemeralStatusEffect>,
    pub knockback: Knockback,
    pub ray_check: bool,
}

fn damage_type_from_name(name: &str) -> Result<DamageType> {
    // DamageTypeNames is a case-insensitive Vanilla EnumMap.
    Ok(match name.to_ascii_lowercase().as_str() {
        "nodamage" => DamageType::NoDamage, "damage" => DamageType::Damage,
        "ignoresdef" => DamageType::IgnoresDef, "knockback" => DamageType::Knockback,
        "environment" => DamageType::Environment, "status" => DamageType::Status,
        _ => bail!("unknown DamageType '{name}'"),
    })
}
fn damage_type_name(t: DamageType) -> &'static str {
    match t {
        DamageType::NoDamage => "NoDamage", DamageType::Damage => "Damage",
        DamageType::IgnoresDef => "IgnoresDef", DamageType::Knockback => "Knockback",
        DamageType::Environment => "Environment", DamageType::Status => "Status",
    }
}
fn finite(value: &Value, what: &str) -> Result<f32> {
    let n = value.as_f64().with_context(|| format!("{what} must be a number"))? as f32;
    if !n.is_finite() { bail!("{what} must be finite"); }
    Ok(n)
}

/// Vanilla `jsonToEphemeralStatusEffect`: a string or {effect, duration}.
pub fn ephemeral_effect_from_json(value: &Value) -> Result<EphemeralStatusEffect> {
    if let Some(name) = value.as_str() {
        return Ok(EphemeralStatusEffect { unique_effect: name.to_owned(), duration: None });
    }
    let name = value.get("effect").and_then(Value::as_str).context("status effect requires 'effect'")?;
    let duration = match value.get("duration") { None | Some(Value::Null) => None, Some(d) => Some(finite(d, "effect duration")?) };
    Ok(EphemeralStatusEffect { unique_effect: name.to_owned(), duration })
}

impl DamageSource {
    /// Vanilla `DamageSource::DamageSource(Json const&)`.
    pub fn from_json(config: &Value) -> Result<Self> {
        let damage_type = match config.get("damageType").and_then(Value::as_str) {
            Some(name) => damage_type_from_name(name)?,
            None => DamageType::Damage,
        };
        let damage_area = if let Some(poly) = config.get("poly").filter(|v| !v.is_null()) {
            DamageArea::Poly(geo::poly_from_json(poly)?)
        } else if let Some(line) = config.get("line").filter(|v| !v.is_null()) {
            DamageArea::Line(geo::line_from_json(line)?)
        } else {
            bail!("No 'poly' or 'line' key in DamageSource config");
        };
        let damage = finite(config.get("damage").context("DamageSource requires 'damage'")?, "damage")?;
        let track_source_entity = config.get("trackSourceEntity").and_then(Value::as_bool).unwrap_or(true);
        let source_entity_id = match config.get("sourceEntityId") {
            None | Some(Value::Null) => NULL_ENTITY_ID,
            Some(v) => i32::try_from(v.as_i64().context("sourceEntityId must be an integer")?)?,
        };
        let team = if let Some(team) = config.get("team").filter(|v| !v.is_null()) {
            EntityDamageTeam::from_json(team)?
        } else {
            let team_type = TeamType::from_name(config.get("teamType").and_then(Value::as_str).unwrap_or("passive"))?;
            let team = match config.get("teamNumber") { None | Some(Value::Null) => 0,
                Some(v) => u16::try_from(v.as_u64().context("teamNumber must be unsigned")?)? };
            EntityDamageTeam::new(team_type, team)
        };
        let damage_repeat_group = config.get("damageRepeatGroup").and_then(Value::as_str).map(str::to_owned);
        let damage_repeat_timeout = match config.get("damageRepeatTimeout") {
            None | Some(Value::Null) => None, Some(v) => Some(finite(v, "damageRepeatTimeout")?) };
        let damage_source_kind = config.get("damageSourceKind").and_then(Value::as_str).unwrap_or("").to_owned();
        let status_effects = match config.get("statusEffects") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => v.as_array().context("statusEffects must be an array")?
                .iter().map(ephemeral_effect_from_json).collect::<Result<_>>()?,
        };
        let knockback = match config.get("knockback") {
            None | Some(Value::Null) => Knockback::Scalar(0.0),
            Some(v @ Value::Array(_)) => Knockback::Directional(geo::vec_from_json(v)?),
            Some(v) => Knockback::Scalar(finite(v, "knockback")?),
        };
        let ray_check = config.get("rayCheck").and_then(Value::as_bool).unwrap_or(false);
        Ok(Self { damage_type, damage_area, damage, track_source_entity, source_entity_id, team,
            damage_repeat_group, damage_repeat_timeout, damage_source_kind, status_effects, knockback, ray_check })
    }

    /// Vanilla `DamageSource::toJson`.
    pub fn to_json(&self) -> Value {
        let area = match &self.damage_area { DamageArea::Poly(p) => geo::poly_to_json(p), DamageArea::Line(l) => geo::line_to_json(l) };
        let knockback = match self.knockback { Knockback::Scalar(s) => json!(s), Knockback::Directional(v) => geo::vec_to_json(v) };
        json!({
            "damageType": damage_type_name(self.damage_type),
            "damageArea": area,
            "damage": self.damage,
            "trackSourceEntity": self.track_source_entity,
            "sourceEntityId": self.source_entity_id,
            "team": self.team.to_json(),
            "damageRepeatGroup": self.damage_repeat_group,
            "damageRepeatTimeout": self.damage_repeat_timeout,
            "damageSourceKind": self.damage_source_kind,
            "statusEffects": self.status_effects.iter().map(|e| json!({"effect": e.unique_effect, "duration": e.duration})).collect::<Vec<_>>(),
            "knockback": knockback,
            "rayCheck": self.ray_check,
        })
    }

    /// Vanilla `operator<<(DataStream&, DamageSource const&)`.
    pub fn write(&self, w: &mut DataWriter) -> Result<()> {
        w.write_u8(self.damage_type as u8);
        match &self.damage_area {
            DamageArea::Poly(p) => {
                w.write_u8(1);
                w.write_vlq_u64(p.vertexes.len() as u64);
                for q in &p.vertexes { w.write_f32(q.x); w.write_f32(q.y); }
            }
            DamageArea::Line(l) => {
                w.write_u8(2);
                for q in [l.min, l.max] { w.write_f32(q.x); w.write_f32(q.y); }
            }
        }
        w.write_f32(self.damage);
        w.write_bool(self.track_source_entity);
        w.write_i32(self.source_entity_id);
        self.team.write(w);
        w.write_bool(self.damage_repeat_group.is_some());
        if let Some(group) = &self.damage_repeat_group { w.write_string(group); }
        w.write_bool(self.damage_repeat_timeout.is_some());
        if let Some(timeout) = self.damage_repeat_timeout { w.write_f32(timeout); }
        w.write_string(&self.damage_source_kind);
        w.write_vlq_u64(self.status_effects.len() as u64);
        for effect in &self.status_effects { effect.encode(w)?; }
        match self.knockback {
            Knockback::Scalar(s) => { w.write_u8(1); w.write_f32(s); }
            Knockback::Directional(v) => { w.write_u8(2); w.write_f32(v.x); w.write_f32(v.y); }
        }
        w.write_bool(self.ray_check);
        Ok(())
    }

    /// Vanilla `DamageSource::translate`.
    pub fn translate(&mut self, position: V) {
        match &mut self.damage_area { DamageArea::Poly(p) => p.translate(position), DamageArea::Line(l) => l.translate(position) }
    }

    /// Vanilla `DamageSource::intersectsWithPoly`.
    pub fn intersects_with_poly(&self, g: WorldGeometry, target: &Poly) -> bool {
        match &self.damage_area {
            DamageArea::Poly(p) => geo::poly_intersects_poly(g, p, target),
            DamageArea::Line(l) => geo::line_intersects_poly(g, l, target),
        }
    }

    /// Vanilla `DamageSource::knockbackMomentum`.
    pub fn knockback_momentum(&self, g: WorldGeometry, target_center: V) -> V {
        match self.knockback {
            Knockback::Directional(v) => v,
            Knockback::Scalar(s) if s != 0.0 => match &self.damage_area {
                DamageArea::Poly(p) => geo::mul(geo::normalized(geo::diff(g, target_center, p.center())), s),
                DamageArea::Line(l) => geo::mul(geo::normalized(l.diff()), s),
            },
            Knockback::Scalar(_) => geo::v(0.0, 0.0),
        }
    }

    /// Vanilla `DamageRequest(hitType, damageSource fields...)` as built in
    /// `DamageManager::update`.
    pub fn request(&self, hit_type: HitType, g: WorldGeometry, target_position: V) -> DamageRequest {
        let k = self.knockback_momentum(g, target_position);
        DamageRequest {
            hit_type,
            damage_type: self.damage_type,
            damage: self.damage,
            knockback_momentum: [k.x, k.y],
            source_entity_id: self.source_entity_id,
            damage_source_kind: self.damage_source_kind.clone(),
            status_effects: self.status_effects.clone(),
        }
    }
}

/// Vanilla `NetElementData<List<DamageSource>>` value encoding.
pub fn write_damage_source_list(sources: &[DamageSource]) -> Result<Vec<u8>> {
    let mut w = DataWriter::new();
    w.write_vlq_u64(sources.len() as u64);
    for s in sources { s.write(&mut w)?; }
    Ok(w.into_inner())
}
