use crate::game::CelestialCoordinate;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceWorldId {
    pub instance: String,
    pub uuid_hex: Option<String>,
    pub level: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorldId {
    Nowhere,
    Celestial(CelestialCoordinate),
    ClientShip { uuid_hex: String },
    Instance(InstanceWorldId),
}

impl WorldId {
    pub fn parse(value: &str) -> Result<Self> {
        if value.is_empty() || value.eq_ignore_ascii_case("Nowhere") {
            return Ok(Self::Nowhere);
        }
        let (kind, remainder) = value
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("world id is missing type separator"))?;
        if kind.eq_ignore_ascii_case("CelestialWorld") {
            return Ok(Self::Celestial(CelestialCoordinate::parse_body_id(remainder)?));
        }
        if kind.eq_ignore_ascii_case("ClientShipWorld") {
            validate_uuid_hex(remainder)?;
            return Ok(Self::ClientShip { uuid_hex: remainder.to_ascii_lowercase() });
        }
        if kind.eq_ignore_ascii_case("InstanceWorld") {
            let parts = remainder.splitn(3, ':').collect::<Vec<_>>();
            if parts.is_empty() || parts[0].is_empty() {
                bail!("instance world name is empty");
            }
            let uuid_hex = parts.get(1).filter(|part| !part.is_empty() && **part != "-")
                .map(|part| {
                    validate_uuid_hex(part)?;
                    Ok::<_, anyhow::Error>(part.to_ascii_lowercase())
                })
                .transpose()?;
            let level = parts.get(2).filter(|part| !part.is_empty() && **part != "-")
                .map(|part| part.parse::<f32>().context("parse instance world level"))
                .transpose()?;
            if level.is_some_and(|value| value < 0.0 || !value.is_finite()) {
                bail!("instance world level must be finite and non-negative");
            }
            return Ok(Self::Instance(InstanceWorldId {
                instance: parts[0].to_owned(),
                uuid_hex,
                level,
            }));
        }
        bail!("improper WorldId type '{kind}'")
    }

    pub fn is_vanilla_compatible(&self) -> bool {
        match self {
            Self::Celestial(coordinate) => coordinate.is_vanilla_compatible(),
            _ => true,
        }
    }
}

fn validate_uuid_hex(value: &str) -> Result<()> {
    if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("UUID must contain exactly 32 hexadecimal characters");
    }
    Ok(())
}

impl fmt::Display for WorldId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nowhere => formatter.write_str("Nowhere"),
            Self::Celestial(coordinate) => write!(formatter, "CelestialWorld:{coordinate}"),
            Self::ClientShip { uuid_hex } => write!(formatter, "ClientShipWorld:{uuid_hex}"),
            Self::Instance(instance) => {
                let uuid = instance.uuid_hex.as_deref().unwrap_or("-");
                let level = instance.level.map(|value| value.to_string()).unwrap_or_else(|| "-".into());
                write!(formatter, "InstanceWorld:{}:{uuid}:{level}", instance.instance)
            }
        }
    }
}

impl FromStr for WorldId {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> { Self::parse(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_world_ids() {
        let celestial = WorldId::parse("CelestialWorld:1:2:3:4").unwrap();
        assert_eq!(celestial.to_string(), "CelestialWorld:1:2:3:4");
        let ship = WorldId::parse("ClientShipWorld:00112233445566778899aabbccddeeff").unwrap();
        assert_eq!(ship.to_string(), "ClientShipWorld:00112233445566778899aabbccddeeff");
        let instance = WorldId::parse("InstanceWorld:arena:-:5").unwrap();
        assert_eq!(instance.to_string(), "InstanceWorld:arena:-:5");

        let plain_instance = WorldId::parse("InstanceWorld:arena").unwrap();
        assert_eq!(plain_instance.to_string(), "InstanceWorld:arena:-:-");

        let identified_instance = WorldId::parse(
            "InstanceWorld:arena:00112233445566778899aabbccddeeff:-",
        )
        .unwrap();
        assert_eq!(
            identified_instance.to_string(),
            "InstanceWorld:arena:00112233445566778899aabbccddeeff:-",
        );
    }
}
