//! Bounded readers for the original NetElement/DataStream encodings.
//! No byte scanning: every skipped component has an explicit schema.
use crate::{
    combat::{
        DamageArea, DamageSource, EntityDamageTeam, Knockback,
        geometry::{self as geo, Poly},
    },
    network::protocol::{DamageType, EphemeralStatusEffect, data_stream::DataReader},
};
use super::state::{State, StateReader};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub fn count(r: &mut DataReader<'_>, max: usize) -> Result<usize> {
    let n = r.read_length()?;
    if n > max {
        bail!("client NetElement count {n} exceeds {max}");
    }
    Ok(n)
}
/// A Starbound String is raw bytes. OpenStarbound clients keep binary keys in
/// animator tags, so odd bytes are replaced instead of rejecting the entity.
pub fn string(r: &mut DataReader<'_>) -> Result<String> {
    let bytes = r.read_bytes_limited(64 * 1024)?;
    Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}
pub fn float(r: &mut DataReader<'_>) -> Result<f32> {
    let n = r.read_f32()?;
    if !n.is_finite() {
        bail!("non-finite client wire float");
    }
    Ok(n)
}
pub fn fixed(r: &mut DataReader<'_>, quantum: f32) -> Result<f32> {
    let n = r.read_vlq_i64()? as f32 * quantum;
    if !n.is_finite() {
        bail!("non-finite client fixed point");
    }
    Ok(n)
}
pub fn team(r: &mut DataReader<'_>) -> Result<EntityDamageTeam> {
    EntityDamageTeam::from_wire(r.read_u8()?, r.read_u16()?)
}
pub fn poly(r: &mut DataReader<'_>) -> Result<Poly> {
    let n = count(r, 1024)?;
    let mut points = Vec::with_capacity(n);
    for _ in 0..n {
        points.push(geo::v(float(r)?, float(r)?));
    }
    Ok(Poly::new(points))
}
pub fn polys(r: &mut DataReader<'_>) -> Result<Vec<Vec<[f32; 2]>>> {
    let n = count(r, 1024)?;
    (0..n)
        .map(|_| Ok(poly(r)?.vertexes.iter().map(|p| [p.x, p.y]).collect()))
        .collect()
}
pub fn optional<T>(
    r: &mut DataReader<'_>,
    read: impl FnOnce(&mut DataReader<'_>) -> Result<T>,
) -> Result<Option<T>> {
    if r.read_bool()? {
        Ok(Some(read(r)?))
    } else {
        Ok(None)
    }
}
/// Vanilla NetElementGroup: singleton groups omit their index framing.
pub fn group(
    r: &mut StateReader<'_>,
    full: bool,
    fields: usize,
    mut read: impl FnMut(usize, bool, &mut StateReader<'_>) -> Result<()>,
) -> Result<()> {
    let mut parts = r.take_group(fields, full);
    if full {
        for (i, part) in parts.iter_mut().enumerate() {
            r.part(part, |r| read(i, true, r)).with_context(|| format!("field {i}"))?;
        }
    } else if fields == 1 {
        r.part(&mut parts[0], |r| read(0, false, r))?;
    } else {
        let mut previous = 0;
        for _ in 0..=fields {
            let index = r.read_length()?;
            if index == 0 {
                r.set(State::Group(parts));
                return Ok(());
            }
            if index <= previous || index > fields {
                bail!("invalid client NetElementGroup index {index}");
            }
            previous = index;
            r.part(&mut parts[index - 1], |r| read(index - 1, false, r)).with_context(|| format!("field {}", index - 1))?;
        }
        bail!("unterminated client NetElementGroup");
    }
    r.set(State::Group(parts));
    Ok(())
}
/// NetElementMapWrapper full changes and delta opcodes 1/reset, 2/change.
/// `key` reads just the key of an entry.
pub fn map(
    r: &mut StateReader<'_>,
    full: bool,
    key: fn(&mut DataReader<'_>) -> Result<()>,
    mut read: impl FnMut(Option<u8>, &mut DataReader<'_>) -> Result<()>,
) -> Result<()> {
    let mut entries = r.take_map();
    let mut change = |kind: Option<u8>, r: &mut StateReader<'_>| -> Result<()> {
        if !matches!(kind, Some(0 | 1)) {
            entries.clear();
            return read(kind, r);
        }
        let (start, length) = (r.position(), r.peek_length(key)?);
        read(kind, r)?;
        let entry = r.since(start);
        entries.retain(|(old, bytes)| bytes[..*old] != entry[..length]);
        if kind == Some(0) { entries.push((length, entry)); }
        Ok(())
    };
    if full {
        change(None, r)?;
        let n = count(r, 65536)?;
        for _ in 0..n {
            let kind = r.read_u8()?;
            change(Some(kind), r)?;
        }
    } else {
        for _ in 0..65536 {
            match r.read_vlq_u64()? {
                0 => {
                    r.set(State::Map(entries));
                    return Ok(());
                }
                1 => {
                    change(None, r)?;
                    let n = count(r, 65536)?;
                    for _ in 0..n {
                        let kind = r.read_u8()?;
                        change(Some(kind), r)?;
                    }
                }
                2 => {
                    let kind = r.read_u8()?;
                    change(Some(kind), r)?;
                }
                other => bail!("invalid client map delta code {other}"),
            }
        }
        bail!("unterminated client map delta");
    }
    r.set(State::Map(entries));
    Ok(())
}

#[derive(Debug, Clone)]
pub enum Skip {
    Bool,
    UInt,
    Int,
    Float,
    Bytes(usize),
    String,
    Json,
    Strings,
    StringMap,
    JsonMap,
    Signal,
    Optional(Box<Skip>),
    Group(Vec<Skip>),
}
impl Skip {
    pub fn read(&self, r: &mut StateReader<'_>, full: bool) -> Result<()> {
        match self {
            Self::Bool => {
                r.read_bool()?;
            }
            Self::UInt => {
                r.read_vlq_u64()?;
            }
            Self::Int => {
                r.read_vlq_i64()?;
            }
            Self::Float => {
                float(r)?;
            }
            Self::Bytes(n) => {
                r.skip(*n)?;
            }
            Self::String => {
                string(r)?;
            }
            Self::Json => {
                r.read_json()?;
            }
            Self::Strings => {
                let n = count(r, 65536)?;
                for _ in 0..n {
                    string(r)?;
                }
            }
            // Something that happens once: not part of a full state.
            Self::Signal => {
                if !full {
                    let n = count(r, 65536)?;
                    r.skip(n * 4)?;
                }
                r.set(State::default());
            }
            Self::Optional(kind) => {
                if r.read_bool()? {
                    kind.read(r, full)?;
                }
            }
            Self::Group(fields) => skip_group(r, full, fields)?,
            Self::StringMap | Self::JsonMap => map(r, full, |r| string(r).map(drop), |kind, r| {
                match kind {
                    None | Some(2) => {}
                    Some(0) => {
                        string(r)?;
                        if matches!(self, Self::JsonMap) {
                            r.read_json()?;
                        } else {
                            string(r)?;
                        }
                    }
                    Some(1) => {
                        string(r)?;
                    }
                    _ => bail!("invalid map change"),
                }
                Ok(())
            })?,
        }
        Ok(())
    }
}

/// NetworkedAnimator::setupNetStates. Counts come from the same asset
/// config as the client; values are presentation-only and are not retained.
pub fn animator_schema(config: &Value) -> Vec<Skip> {
    use Skip::*;
    let n = |v: &Value| v.as_object().map_or(0, |o| o.len());
    let mut fields = vec![String, Float, Bool, Float, Float, StringMap];
    fields.extend((0..n(&config["animatedParts"]["parts"])).map(|_| StringMap));
    for _ in 0..n(&config["animatedParts"]["stateTypes"]) {
        fields.extend([UInt, UInt]);
    }
    for _ in 0..n(&config["transformationGroups"]) {
        fields.extend(vec![Float; 6]);
    }
    for _ in 0..n(&config["rotationGroups"]) {
        fields.extend([Float, UInt]);
    }
    for _ in 0..n(&config["particleEmitters"]) {
        fields.extend([Float, UInt, UInt, Bytes(16), Bool, UInt]);
    }
    for _ in 0..n(&config["lights"]) {
        fields.extend([Bool, Int, Int, Bytes(16), Int]);
    }
    for _ in 0..n(&config["sounds"]) {
        fields.extend([Strings, Int, Int, Float, Float, Float, Float, Int, Signal]);
    }
    fields.extend((0..n(&config["effects"])).map(|_| Bool));
    fields
}
pub fn skip_group(r: &mut StateReader<'_>, full: bool, schema: &[Skip]) -> Result<()> {
    group(r, full, schema.len(), |i, full, r| schema[i].read(r, full))
}

/// Damage operator>>(DamageSource): inverse of DamageSource::write.
pub fn sources(r: &mut DataReader<'_>) -> Result<Vec<DamageSource>> {
    let n = count(r, 4096)?;
    (0..n)
        .map(|_| {
            let damage_type = match r.read_u8()? {
                0 => DamageType::NoDamage,
                1 => DamageType::Damage,
                2 => DamageType::IgnoresDef,
                3 => DamageType::Knockback,
                4 => DamageType::Environment,
                5 => DamageType::Status,
                n => bail!("unknown damage type {n}"),
            };
            let damage_area = match r.read_u8()? {
                1 => DamageArea::Poly(poly(r)?),
                2 => DamageArea::Line(geo::Line2::new(
                    geo::v(float(r)?, float(r)?),
                    geo::v(float(r)?, float(r)?),
                )),
                n => bail!("unknown damage area {n}"),
            };
            let damage = float(r)?;
            let track_source_entity = r.read_bool()?;
            let source_entity_id = r.read_i32()?;
            let team = team(r)?;
            let damage_repeat_group = optional(r, string)?;
            let damage_repeat_timeout = optional(r, float)?;
            let damage_source_kind = string(r)?;
            let effects = count(r, 256)?;
            let mut status_effects = Vec::with_capacity(effects);
            for _ in 0..effects {
                status_effects.push(EphemeralStatusEffect {
                    unique_effect: string(r)?,
                    duration: optional(r, float)?,
                });
            }
            let knockback = match r.read_u8()? {
                1 => Knockback::Scalar(float(r)?),
                2 => Knockback::Directional(geo::v(float(r)?, float(r)?)),
                n => bail!("unknown knockback variant {n}"),
            };
            Ok(DamageSource {
                damage_type,
                damage_area,
                damage,
                track_source_entity,
                source_entity_id,
                team,
                damage_repeat_group,
                damage_repeat_timeout,
                damage_source_kind,
                status_effects,
                knockback,
                ray_check: r.read_bool()?,
            })
        })
        .collect()
}

pub fn forces(r: &mut DataReader<'_>) -> Result<Vec<Value>> {
    let n = count(r, 4096)?;
    (0..n).map(|_| {
        let mut value = match r.read_u8()? {
            0 => json!({"type":"DirectionalForceRegion","polyRegion":poly(r)?.vertexes.iter().map(|p| [p.x,p.y]).collect::<Vec<_>>(),
                "xTargetVelocity":optional(r,float)?,"yTargetVelocity":optional(r,float)?,"controlForce":float(r)?}),
            1 => json!({"type":"RadialForceRegion","center":[float(r)?,float(r)?],"outerRadius":float(r)?,
                "innerRadius":float(r)?,"targetRadialVelocity":float(r)?,"controlForce":float(r)?}),
            2 => json!({"type":"GradientForceRegion","polyRegion":poly(r)?.vertexes.iter().map(|p| [p.x,p.y]).collect::<Vec<_>>(),
                "gradient":[[float(r)?,float(r)?],[float(r)?,float(r)?]],"baseTargetVelocity":float(r)?,"baseControlForce":float(r)?}),
            n => bail!("unknown force variant {n}"),
        };
        let kind = r.read_u32()?;
        let n = count(r, 4096)?;
        let mut categories = Vec::with_capacity(n);
        for _ in 0..n { categories.push(string(r)?); }
        let key = match kind { 0 => "categoryWhitelist", 1 => "categoryBlacklist", _ => bail!("invalid category filter") };
        value[key] = json!(categories);
        Ok(value)
    }).collect()
}
