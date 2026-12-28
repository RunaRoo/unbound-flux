//! Vanilla `DamageTypes`: TeamType and EntityDamageTeam.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum TeamType {
    #[default]
    Null = 0,
    Friendly = 1,
    Enemy = 2,
    Pvp = 3,
    Passive = 4,
    Ghostly = 5,
    Environment = 6,
    Indiscriminate = 7,
    Assistant = 8,
}

impl TeamType {
    pub fn from_u8(value: u8) -> Result<Self> {
        Ok(match value {
            0 => Self::Null, 1 => Self::Friendly, 2 => Self::Enemy, 3 => Self::Pvp,
            4 => Self::Passive, 5 => Self::Ghostly, 6 => Self::Environment,
            7 => Self::Indiscriminate, 8 => Self::Assistant,
            _ => bail!("unknown EntityDamageTeam type {value}"),
        })
    }
    /// Vanilla `TeamTypeNames.getLeft` (EnumMap: case-insensitive).
    pub fn from_name(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "null" => Self::Null, "friendly" => Self::Friendly, "enemy" => Self::Enemy,
            "pvp" => Self::Pvp, "passive" => Self::Passive, "ghostly" => Self::Ghostly,
            "environment" => Self::Environment, "indiscriminate" => Self::Indiscriminate,
            "assistant" => Self::Assistant,
            _ => bail!("unknown team type '{name}'"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Null => "null", Self::Friendly => "friendly", Self::Enemy => "enemy",
            Self::Pvp => "pvp", Self::Passive => "passive", Self::Ghostly => "ghostly",
            Self::Environment => "environment", Self::Indiscriminate => "indiscriminate",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EntityDamageTeam {
    pub team_type: TeamType,
    pub team: u16,
}

impl EntityDamageTeam {
    pub const fn new(team_type: TeamType, team: u16) -> Self { Self { team_type, team } }

    pub fn from_wire(team_type: u8, team: u16) -> Result<Self> {
        Ok(Self { team_type: TeamType::from_u8(team_type)?, team })
    }

    /// Vanilla `EntityDamageTeam(Json)`: `type` required, `team` default 0.
    pub fn from_json(value: &Value) -> Result<Self> {
        let team_type = TeamType::from_name(value.get("type").and_then(Value::as_str)
            .context("damage team requires a 'type' string")?)?;
        let team = match value.get("team") {
            None | Some(Value::Null) => 0,
            Some(t) => u16::try_from(t.as_u64().context("damage team number must be unsigned")?)
                .context("damage team number exceeds u16")?,
        };
        Ok(Self { team_type, team })
    }

    pub fn to_json(self) -> Value { json!({"type": self.team_type.name(), "team": self.team}) }

    /// Vanilla `EntityDamageTeam::canDamage`.
    pub fn can_damage(self, victim: EntityDamageTeam, victim_is_self: bool) -> bool {
        use TeamType::*;
        let vt = victim.team_type;
        if victim_is_self {
            return self.team_type == Indiscriminate;
        }
        match self.team_type {
            Friendly => matches!(vt, Enemy | Passive | Environment | Indiscriminate),
            Enemy => matches!(vt, Friendly | Pvp | Indiscriminate) || (vt == Enemy && self.team != victim.team),
            Pvp => matches!(vt, Enemy | Passive | Environment | Indiscriminate)
                || (vt == Pvp && (self.team == 0 || self.team != victim.team)),
            Passive | Ghostly | Null => false,
            Environment => matches!(vt, Friendly | Pvp | Indiscriminate),
            Indiscriminate => matches!(vt, Friendly | Enemy | Pvp | Passive | Environment | Indiscriminate),
            Assistant => matches!(vt, Enemy | Passive | Environment | Indiscriminate),
        }
    }

    pub fn write(self, w: &mut crate::network::protocol::data_stream::DataWriter) {
        w.write_u8(self.team_type as u8);
        w.write_u16(self.team);
    }
}
