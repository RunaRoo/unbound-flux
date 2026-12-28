use super::{
    data_stream::{DataReader, DataWriter},
    PacketGroup, PacketType,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const MAX_STATUS_EFFECTS: usize = 256;
const MAX_DAMAGE_STRING_BYTES: usize = 4 * 1024;
const MAX_ABSOLUTE_DAMAGE: f32 = 1.0e9;
const POSITION_QUANTUM: f32 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum HitType {
    Hit = 0,
    StrongHit = 1,
    WeakHit = 2,
    ShieldHit = 3,
    Kill = 4,
}

impl HitType {
    fn decode(value: i32) -> Result<Self> {
        match value {
            0 => Ok(Self::Hit),
            1 => Ok(Self::StrongHit),
            2 => Ok(Self::WeakHit),
            3 => Ok(Self::ShieldHit),
            4 => Ok(Self::Kill),
            _ => bail!("unknown Starbound HitType {value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum DamageType {
    NoDamage = 0,
    Damage = 1,
    IgnoresDef = 2,
    Knockback = 3,
    Environment = 4,
    Status = 5,
}

impl DamageType {
    fn decode(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::NoDamage),
            1 => Ok(Self::Damage),
            2 => Ok(Self::IgnoresDef),
            3 => Ok(Self::Knockback),
            4 => Ok(Self::Environment),
            5 => Ok(Self::Status),
            _ => bail!("unknown Starbound DamageType {value}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EphemeralStatusEffect {
    pub unique_effect: String,
    pub duration: Option<f32>,
}

impl EphemeralStatusEffect {
    fn decode(reader: &mut DataReader<'_>) -> Result<Self> {
        let unique_effect = read_bounded_string(reader, "status effect")?;
        let duration = if reader.read_bool()? {
            let value = reader.read_f32()?;
            if !value.is_finite() || value < 0.0 {
                bail!("status effect duration must be finite and non-negative");
            }
            Some(value)
        } else {
            None
        };
        Ok(Self { unique_effect, duration })
    }

    pub(crate) fn encode(&self, writer: &mut DataWriter) -> Result<()> {
        validate_string(&self.unique_effect, "status effect")?;
        writer.write_string(&self.unique_effect);
        writer.write_bool(self.duration.is_some());
        if let Some(duration) = self.duration {
            if !duration.is_finite() || duration < 0.0 {
                bail!("status effect duration must be finite and non-negative");
            }
            writer.write_f32(duration);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageRequest {
    pub hit_type: HitType,
    pub damage_type: DamageType,
    pub damage: f32,
    pub knockback_momentum: [f32; 2],
    pub source_entity_id: i32,
    pub damage_source_kind: String,
    pub status_effects: Vec<EphemeralStatusEffect>,
}

impl DamageRequest {
    fn decode(reader: &mut DataReader<'_>) -> Result<Self> {
        let hit_type = HitType::decode(reader.read_i32()?)?;
        let damage_type = DamageType::decode(reader.read_u8()?)?;
        let damage = reader.read_f32()?;
        let knockback_momentum = [reader.read_f32()?, reader.read_f32()?];
        let source_entity_id = reader.read_i32()?;
        let damage_source_kind = read_bounded_string(reader, "damage source kind")?;
        let count = reader.read_length()?;
        if count > MAX_STATUS_EFFECTS {
            bail!("damage request status effect count {count} exceeds {MAX_STATUS_EFFECTS}");
        }
        let mut status_effects = Vec::with_capacity(count);
        for _ in 0..count {
            status_effects.push(EphemeralStatusEffect::decode(reader)?);
        }
        let value = Self {
            hit_type,
            damage_type,
            damage,
            knockback_momentum,
            source_entity_id,
            damage_source_kind,
            status_effects,
        };
        value.validate()?;
        Ok(value)
    }

    fn encode(&self, writer: &mut DataWriter) -> Result<()> {
        self.validate()?;
        writer.write_i32(self.hit_type as i32);
        writer.write_u8(self.damage_type as u8);
        writer.write_f32(self.damage);
        writer.write_f32(self.knockback_momentum[0]);
        writer.write_f32(self.knockback_momentum[1]);
        writer.write_i32(self.source_entity_id);
        writer.write_string(&self.damage_source_kind);
        writer.write_vlq_u64(self.status_effects.len() as u64);
        for effect in &self.status_effects {
            effect.encode(writer)?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if !self.damage.is_finite() || self.damage.abs() > MAX_ABSOLUTE_DAMAGE {
            bail!("damage request amount must be finite and within safety bounds");
        }
        if self
            .knockback_momentum
            .iter()
            .any(|value| !value.is_finite() || value.abs() > MAX_ABSOLUTE_DAMAGE)
        {
            bail!("damage request knockback contains a non-finite or unreasonable value");
        }
        validate_string(&self.damage_source_kind, "damage source kind")?;
        if self.status_effects.len() > MAX_STATUS_EFFECTS {
            bail!("damage request has too many status effects");
        }
        for effect in &self.status_effects {
            validate_string(&effect.unique_effect, "status effect")?;
            if effect.duration.is_some_and(|value| !value.is_finite() || value < 0.0) {
                bail!("status effect duration must be finite and non-negative");
            }
        }
        Ok(())
    }

    /// Damage that can be applied by Flux to a server-mastered entity.
    /// NoDamage, Knockback and Status do not reduce the health resource.
    pub fn health_damage(&self) -> f32 {
        match self.damage_type {
            DamageType::Damage | DamageType::IgnoresDef | DamageType::Environment => {
                self.damage.max(0.0)
            }
            DamageType::NoDamage | DamageType::Knockback | DamageType::Status => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHitRequest {
    pub causing_entity_id: i32,
    pub target_entity_id: i32,
    pub damage_request: DamageRequest,
}

impl RemoteHitRequest {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self {
            causing_entity_id: reader.read_i32()?,
            target_entity_id: reader.read_i32()?,
            damage_request: DamageRequest::decode(reader)?,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> Result<PacketGroup> {
        let mut writer = DataWriter::new();
        writer.write_i32(self.causing_entity_id);
        writer.write_i32(self.target_entity_id);
        self.damage_request.encode(&mut writer)?;
        Ok(PacketGroup { packet_type: PacketType::HitRequest, payload: writer.into_inner() })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDamageRequest {
    pub causing_entity_id: i32,
    pub target_entity_id: i32,
    pub damage_request: DamageRequest,
}

impl RemoteDamageRequest {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self {
            causing_entity_id: reader.read_i32()?,
            target_entity_id: reader.read_i32()?,
            damage_request: DamageRequest::decode(reader)?,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> Result<PacketGroup> {
        let mut writer = DataWriter::new();
        writer.write_i32(self.causing_entity_id);
        writer.write_i32(self.target_entity_id);
        self.damage_request.encode(&mut writer)?;
        Ok(PacketGroup { packet_type: PacketType::DamageRequest, payload: writer.into_inner() })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageNotification {
    pub source_entity_id: i32,
    pub target_entity_id: i32,
    pub position: [f32; 2],
    pub damage_dealt: f32,
    pub health_lost: f32,
    pub hit_type: HitType,
    pub damage_source_kind: String,
    pub target_material_kind: String,
}

impl DamageNotification {
    fn decode(reader: &mut DataReader<'_>) -> Result<Self> {
        let source_entity_id = i32::try_from(reader.read_vlq_i64()?)
            .context("damage source entity id does not fit i32")?;
        let target_entity_id = i32::try_from(reader.read_vlq_i64()?)
            .context("damage target entity id does not fit i32")?;
        let position = [
            read_quantized_f32(reader, POSITION_QUANTUM)?,
            read_quantized_f32(reader, POSITION_QUANTUM)?,
        ];
        let damage_dealt = reader.read_f32()?;
        let health_lost = reader.read_f32()?;
        let hit_type = HitType::decode(reader.read_i32()?)?;
        let damage_source_kind = read_bounded_string(reader, "damage source kind")?;
        let target_material_kind = read_bounded_string(reader, "target material kind")?;
        let value = Self {
            source_entity_id,
            target_entity_id,
            position,
            damage_dealt,
            health_lost,
            hit_type,
            damage_source_kind,
            target_material_kind,
        };
        value.validate()?;
        Ok(value)
    }

    fn encode(&self, writer: &mut DataWriter) -> Result<()> {
        self.validate()?;
        writer.write_vlq_i64(i64::from(self.source_entity_id));
        writer.write_vlq_i64(i64::from(self.target_entity_id));
        write_quantized_f32(writer, self.position[0], POSITION_QUANTUM)?;
        write_quantized_f32(writer, self.position[1], POSITION_QUANTUM)?;
        writer.write_f32(self.damage_dealt);
        writer.write_f32(self.health_lost);
        writer.write_i32(self.hit_type as i32);
        writer.write_string(&self.damage_source_kind);
        writer.write_string(&self.target_material_kind);
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.position.iter().any(|value| !value.is_finite()) {
            bail!("damage notification position must be finite");
        }
        for (name, value) in [
            ("damageDealt", self.damage_dealt),
            ("healthLost", self.health_lost),
        ] {
            if !value.is_finite() || value < 0.0 || value > MAX_ABSOLUTE_DAMAGE {
                bail!("damage notification {name} must be finite, non-negative, and within safety bounds");
            }
        }
        validate_string(&self.damage_source_kind, "damage source kind")?;
        validate_string(&self.target_material_kind, "target material kind")?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteDamageNotification {
    /// Entity whose master should receive `damagedOther`; this is a fixed i32
    /// outside the quantized DamageNotification body in Vanilla.
    pub source_entity_id: i32,
    pub damage_notification: DamageNotification,
}

impl RemoteDamageNotification {
    pub fn decode_from(reader: &mut DataReader<'_>) -> Result<Self> {
        Ok(Self {
            source_entity_id: reader.read_i32()?,
            damage_notification: DamageNotification::decode(reader)?,
        })
    }

    pub fn decode(payload: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(payload);
        let value = Self::decode_from(&mut reader)?;
        reader.finish()?;
        Ok(value)
    }

    pub fn encode(&self) -> Result<PacketGroup> {
        let mut writer = DataWriter::new();
        writer.write_i32(self.source_entity_id);
        self.damage_notification.encode(&mut writer)?;
        Ok(PacketGroup { packet_type: PacketType::DamageNotification, payload: writer.into_inner() })
    }
}

fn read_bounded_string(reader: &mut DataReader<'_>, name: &str) -> Result<String> {
    let bytes = reader.read_bytes_limited(MAX_DAMAGE_STRING_BYTES)?;
    String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {name}"))
}

fn validate_string(value: &str, name: &str) -> Result<()> {
    if value.len() > MAX_DAMAGE_STRING_BYTES {
        bail!("{name} exceeds {MAX_DAMAGE_STRING_BYTES} bytes");
    }
    Ok(())
}

fn read_quantized_f32(reader: &mut DataReader<'_>, quantum: f32) -> Result<f32> {
    let ticks = reader.read_vlq_i64()?;
    let value = ticks as f64 * quantum as f64;
    if !value.is_finite() || value > f32::MAX as f64 || value < f32::MIN as f64 {
        bail!("quantized floating-point value is out of range");
    }
    Ok(value as f32)
}

fn write_quantized_f32(writer: &mut DataWriter, value: f32, quantum: f32) -> Result<()> {
    if !value.is_finite() || !quantum.is_finite() || quantum <= 0.0 {
        bail!("cannot encode non-finite quantized floating-point value");
    }
    let ticks = (value as f64 / quantum as f64).round();
    if ticks < i64::MIN as f64 || ticks > i64::MAX as f64 {
        bail!("quantized floating-point value exceeds signed VLQ range");
    }
    writer.write_vlq_i64(ticks as i64);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> DamageRequest {
        DamageRequest {
            hit_type: HitType::StrongHit,
            damage_type: DamageType::Environment,
            damage: 12.5,
            knockback_momentum: [1.0, -2.0],
            source_entity_id: -7,
            damage_source_kind: "falling".to_owned(),
            status_effects: vec![EphemeralStatusEffect {
                unique_effect: "burning".to_owned(),
                duration: Some(2.5),
            }],
        }
    }

    #[test]
    fn hit_and_damage_requests_round_trip() {
        let hit = RemoteHitRequest {
            causing_entity_id: -7,
            target_entity_id: -7,
            damage_request: request(),
        };
        let hit_packet = hit.encode().unwrap();
        assert_eq!(RemoteHitRequest::decode(&hit_packet.payload).unwrap(), hit);

        let damage = RemoteDamageRequest {
            causing_entity_id: 4,
            target_entity_id: -7,
            damage_request: request(),
        };
        let damage_packet = damage.encode().unwrap();
        assert_eq!(RemoteDamageRequest::decode(&damage_packet.payload).unwrap(), damage);
    }

    #[test]
    fn notification_uses_vanilla_fixed_point_position() {
        let remote = RemoteDamageNotification {
            source_entity_id: -7,
            damage_notification: DamageNotification {
                source_entity_id: -7,
                target_entity_id: -7,
                position: [123.456, 78.901],
                damage_dealt: 10.0,
                health_lost: 9.0,
                hit_type: HitType::Hit,
                damage_source_kind: "falling".to_owned(),
                target_material_kind: "flesh".to_owned(),
            },
        };
        let packet = remote.encode().unwrap();
        let decoded = RemoteDamageNotification::decode(&packet.payload).unwrap();
        assert_eq!(decoded.damage_notification.position, [123.46, 78.9]);
        assert_eq!(decoded.damage_notification.health_lost, 9.0);
    }

    #[test]
    fn rejects_nan_and_infinite_damage() {
        let mut value = request();
        value.damage = f32::NAN;
        assert!(value.validate().is_err());
        value.damage = f32::INFINITY;
        assert!(value.validate().is_err());
    }
}

impl DamageRequest {
    pub fn to_gameplay_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).expect("finite validated DamageRequest");
        value["hitType"] = serde_json::json!(match self.hit_type {
            HitType::Hit => "Hit", HitType::StrongHit => "StrongHit", HitType::WeakHit => "WeakHit",
            HitType::ShieldHit => "ShieldHit", HitType::Kill => "Kill",
        });
        value["damageType"] = serde_json::json!(match self.damage_type {
            DamageType::NoDamage => "NoDamage", DamageType::Damage => "Damage",
            DamageType::IgnoresDef => "IgnoresDef", DamageType::Knockback => "Knockback",
            DamageType::Environment => "Environment", DamageType::Status => "Status",
        });
        value["statusEffects"] = serde_json::json!(self.status_effects.iter().map(|effect|
            serde_json::json!({"effect": effect.unique_effect, "duration": effect.duration})).collect::<Vec<_>>());
        value
    }
    pub fn from_gameplay_json(value: &serde_json::Value) -> Result<Self> {
        let mut value = value.clone();
        let object = value.as_object_mut().context("damage request must be an object")?;
        for (key, default) in [("hitType", serde_json::json!("Hit")), ("damageType", serde_json::json!("Damage")),
            ("knockbackMomentum", serde_json::json!([0,0])), ("sourceEntityId", serde_json::json!(0)),
            ("damageSourceKind", serde_json::json!("")), ("statusEffects", serde_json::json!([]))] {
            let value = object.entry(key).or_insert(serde_json::Value::Null);
            if value.is_null() { *value = default; }
        }
        value["hitType"] = serde_json::json!(gameplay_hit_type(value.get("hitType"))?);
        // HitTypeNames / DamageTypeNames are case-insensitive Vanilla EnumMaps
        // (status scripts return e.g. "kill").
        value["damageType"] = serde_json::json!(match value.get("damageType").and_then(serde_json::Value::as_str).map(str::to_ascii_lowercase).as_deref() {
            Some("nodamage") => DamageType::NoDamage, Some("damage") => DamageType::Damage,
            Some("ignoresdef") => DamageType::IgnoresDef, Some("knockback") => DamageType::Knockback,
            Some("environment") => DamageType::Environment, Some("status") => DamageType::Status,
            _ => bail!("unknown gameplay damage type"),
        });
        // Vanilla allows statusEffects entries to be strings as well as objects.
        if let Some(effects) = value.get_mut("statusEffects").and_then(serde_json::Value::as_array_mut) {
            for effect in effects { if let Some(name) = effect.as_str() {
                *effect = serde_json::json!({"uniqueEffect": name, "duration": null});
            } else if let Some(object) = effect.as_object_mut() {
                if let Some(name) = object.remove("effect") { object.insert("uniqueEffect".into(), name); }
            } }
        }
        let request: Self = serde_json::from_value(value)?;
        request.validate()?;
        Ok(request)
    }
}
fn gameplay_hit_type(value: Option<&serde_json::Value>) -> Result<HitType> {
    Ok(match value.and_then(serde_json::Value::as_str).map(str::to_ascii_lowercase).as_deref() {
        Some("hit") => HitType::Hit, Some("stronghit") => HitType::StrongHit,
        Some("weakhit") => HitType::WeakHit, Some("shieldhit") => HitType::ShieldHit,
        Some("kill") => HitType::Kill, other => bail!("unknown gameplay hit type {other:?}"),
    })
}
impl DamageNotification {
    pub fn from_gameplay_json(value: &serde_json::Value) -> Result<Self> {
        let mut value = value.clone();
        value["hitType"] = serde_json::json!(gameplay_hit_type(value.get("hitType"))?);
        let notification: Self = serde_json::from_value(value)?;
        // Reuse the bounded wire validator, including finite positions and quantities.
        RemoteDamageNotification { source_entity_id: notification.source_entity_id,
            damage_notification: notification.clone() }.encode()?;
        Ok(notification)
    }
    pub fn to_gameplay_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).expect("finite validated notification");
        value["hitType"] = serde_json::json!(match self.hit_type {
            HitType::Hit => "Hit", HitType::StrongHit => "StrongHit", HitType::WeakHit => "WeakHit",
            HitType::ShieldHit => "ShieldHit", HitType::Kill => "Kill",
        });
        value
    }
}

#[cfg(test)]
mod native_reference_tests {
    use super::*;
    #[test]
    fn original_cpp_damage_wire_is_byte_exact() {
        let bytes = include_bytes!("../../../tests/fixtures/damage-request-747.bin");
        let value = RemoteDamageRequest::decode(bytes).unwrap();
        assert_eq!(value.causing_entity_id,-65535);
        assert_eq!(value.target_entity_id,37);
        assert_eq!(value.damage_request.source_entity_id,-65536);
        assert_eq!(value.damage_request.damage,25.0);
        assert_eq!(value.damage_request.status_effects[0].unique_effect,"burning");
        assert_eq!(value.encode().unwrap().payload,bytes);
    }
    #[test]
    fn gameplay_damage_uses_original_effect_key_and_defaults() {
        let value = serde_json::json!({"damage":25,"statusEffects":["poison",{"effect":"burning","duration":2.5}]});
        let request = DamageRequest::from_gameplay_json(&value).unwrap();
        assert_eq!(request.hit_type,HitType::Hit);
        assert_eq!(request.damage_type,DamageType::Damage);
        assert_eq!(request.to_gameplay_json()["statusEffects"][1]["effect"],"burning");
        assert_eq!(DamageRequest::from_gameplay_json(&request.to_gameplay_json()).unwrap(),request);
        assert!(DamageRequest::from_gameplay_json(&serde_json::json!({"damage":1e100})).is_err());
    }
}
