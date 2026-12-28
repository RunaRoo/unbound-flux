use crate::assets::star_json::StarJsonExt;
use crate::game::math::Vec3;
use anyhow::{anyhow, bail, Context, Result};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use std::{fmt, str::FromStr};

#[cfg(feature = "128bit")]
pub type UniverseCoord = i128;
#[cfg(not(feature = "128bit"))]
pub type UniverseCoord = i32;

#[cfg(feature = "128bit")]
pub const UNIVERSE_COORD_BITS: u32 = 128;
#[cfg(not(feature = "128bit"))]
pub const UNIVERSE_COORD_BITS: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CelestialCoordinate {
    pub location: Vec3<UniverseCoord>,
    pub planetary_orbit: i32,
    pub satellite_orbit: i32,
}

impl Default for CelestialCoordinate {
    fn default() -> Self {
        Self {
            location: Vec3::new(0, 0, 0),
            planetary_orbit: 0,
            satellite_orbit: 0,
        }
    }
}

impl CelestialCoordinate {
    pub const fn new(
        location: Vec3<UniverseCoord>,
        planetary_orbit: i32,
        satellite_orbit: i32,
    ) -> Self {
        Self { location, planetary_orbit, satellite_orbit }
    }

    pub const fn system(location: Vec3<UniverseCoord>) -> Self { Self::new(location, 0, 0) }

    pub fn validate(self) -> Result<()> {
        if self.planetary_orbit < 0 {
            bail!("planetary orbit cannot be negative");
        }
        if self.satellite_orbit < 0 {
            bail!("satellite orbit cannot be negative");
        }
        if self.satellite_orbit != 0 && self.planetary_orbit == 0 {
            bail!("satellite orbit requires a planetary orbit");
        }
        Ok(())
    }

    pub const fn is_null(self) -> bool {
        self.location.x == 0
            && self.location.y == 0
            && self.location.z == 0
            && self.planetary_orbit == 0
            && self.satellite_orbit == 0
    }

    pub const fn is_system(self) -> bool { !self.is_null() && self.planetary_orbit == 0 }
    pub const fn is_planetary_body(self) -> bool {
        !self.is_null() && self.planetary_orbit != 0 && self.satellite_orbit == 0
    }
    pub const fn is_satellite_body(self) -> bool {
        !self.is_null() && self.planetary_orbit != 0 && self.satellite_orbit != 0
    }

    pub fn parent(self) -> Result<Self> {
        if self.is_satellite_body() {
            Ok(Self::new(self.location, self.planetary_orbit, 0))
        } else if self.is_planetary_body() {
            Ok(Self::system(self.location))
        } else {
            bail!("null or system coordinates do not have a parent")
        }
    }

    pub fn child(self, orbit: i32) -> Result<Self> {
        if orbit <= 0 {
            bail!("child orbit must be positive");
        }
        if self.is_system() {
            Ok(Self::new(self.location, orbit, 0))
        } else if self.is_planetary_body() {
            Ok(Self::new(self.location, self.planetary_orbit, orbit))
        } else {
            bail!("null or satellite coordinates cannot create a child")
        }
    }

    /// Converts to the original Starbound representation.  Extended coordinates
    /// fail explicitly instead of truncating or wrapping at the native boundary.
    pub fn try_vanilla_location(self) -> Result<[i32; 3]> {
        Ok([
            i32::try_from(self.location.x).context("celestial x is outside Vanilla i32 range")?,
            i32::try_from(self.location.y).context("celestial y is outside Vanilla i32 range")?,
            i32::try_from(self.location.z).context("celestial z is outside Vanilla i32 range")?,
        ])
    }

    pub fn is_vanilla_compatible(self) -> bool { self.try_vanilla_location().is_ok() }

    /// Flux storage JSON uses decimal strings for coordinates.  This remains
    /// lossless in JavaScript tooling and works identically in 32- and 128-bit builds.
    pub fn to_flux_json(self) -> Value {
        if self.is_null() {
            Value::Null
        } else {
            json!({
                "location": [
                    self.location.x.to_string(),
                    self.location.y.to_string(),
                    self.location.z.to_string()
                ],
                "planet": self.planetary_orbit,
                "satellite": self.satellite_orbit,
                "coordinateBits": UNIVERSE_COORD_BITS,
            })
        }
    }


    pub fn from_flux_json(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(Self::default()),
            Value::String(value) => Self::parse_body_id(&value),
            Value::Object(mut object) => {
                let location = object
                    .remove("location")
                    .and_then(|value| value.as_array().cloned())
                    .ok_or_else(|| anyhow!("celestial location must be a three-element array"))?;
                if location.len() != 3 {
                    bail!("celestial location must contain exactly three axes");
                }
                let coordinate = Self::new(
                    Vec3::new(
                        parse_json_coord(&location[0])?,
                        parse_json_coord(&location[1])?,
                        parse_json_coord(&location[2])?,
                    ),
                    parse_json_i32(object.remove("planet"), "planet")?,
                    parse_json_i32(object.remove("satellite"), "satellite")?,
                );
                coordinate.validate()?;
                Ok(coordinate)
            }
            other => bail!("unsupported celestial coordinate JSON type: {other}"),
        }
    }

    pub fn parse_body_id(value: &str) -> Result<Self> {
        if value.is_empty() || value.eq_ignore_ascii_case("null") {
            return Ok(Self::default());
        }
        let parts = value
            .split(|character: char| matches!(character, ' ' | '_' | ':'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        if !(4..=5).contains(&parts.len()) {
            bail!("celestial body id must contain x:y:z:planet[:satellite]");
        }
        let location = Vec3::new(
            parse_coord(parts[0])?,
            parse_coord(parts[1])?,
            parse_coord(parts[2])?,
        );
        let planetary_orbit = parts[3].parse::<i32>().context("parse planetary orbit")?;
        let satellite_orbit = parts.get(4).map_or(Ok(0), |part| {
            part.parse::<i32>().context("parse satellite orbit")
        })?;
        let coordinate = Self::new(location, planetary_orbit, satellite_orbit);
        coordinate.validate()?;
        if planetary_orbit <= 0 {
            bail!("planetary body number out of range");
        }
        Ok(coordinate)
    }

    pub fn filename(self) -> String { self.to_string().replace(':', "_") }
}

fn parse_coord(value: &str) -> Result<UniverseCoord> {
    UniverseCoord::from_str(value).map_err(|_| anyhow!("invalid universe coordinate '{value}'"))
}

fn parse_json_coord(value: &Value) -> Result<UniverseCoord> {
    match value {
        Value::String(value) => parse_coord(value),
        Value::Number(value) => parse_coord(&value.to_string()),
        _ => bail!("universe coordinate axes must be decimal strings or integers"),
    }
}

fn parse_json_i32(value: Option<Value>, field: &str) -> Result<i32> {
    match value {
        None => Ok(0),
        Some(value @ Value::Number(_)) => value
            .star_i32()
            .with_context(|| format!("celestial {field} must fit i32")),
        Some(Value::String(value)) => value
            .parse::<i32>()
            .with_context(|| format!("parse celestial {field}")),
        Some(_) => bail!("celestial {field} must be an integer"),
    }
}

impl Serialize for CelestialCoordinate {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.to_flux_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CelestialCoordinate {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Self::from_flux_json(value).map_err(D::Error::custom)
    }
}

impl fmt::Display for CelestialCoordinate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_null() {
            return formatter.write_str("null");
        }
        write!(formatter, "{}:{}:{}", self.location.x, self.location.y, self.location.z)?;
        if self.planetary_orbit != 0 {
            write!(formatter, ":{}", self.planetary_orbit)?;
            if self.satellite_orbit != 0 {
                write!(formatter, ":{}", self.satellite_orbit)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_ids_round_trip() {
        let coordinate = CelestialCoordinate::parse_body_id("12:-30:4:2:1").unwrap();
        assert!(coordinate.is_satellite_body());
        assert_eq!(coordinate.to_string(), "12:-30:4:2:1");
        assert_eq!(coordinate.filename(), "12_-30_4_2_1");
    }

    #[cfg(feature = "128bit")]
    #[test]
    fn extended_coordinates_never_silently_downcast() {
        let coordinate = CelestialCoordinate::new(
            Vec3::new(i32::MAX as i128 + 1, 0, 0),
            1,
            0,
        );
        assert!(!coordinate.is_vanilla_compatible());
    }

    #[cfg(feature = "128bit")]
    #[test]
    fn extended_coordinates_round_trip_as_decimal_strings() {
        let coordinate = CelestialCoordinate::new(
            Vec3::new(i128::MAX - 7, i128::MIN + 9, 42),
            3,
            2,
        );
        let encoded = serde_json::to_value(coordinate).unwrap();
        assert!(encoded["location"][0].is_string());
        let decoded: CelestialCoordinate = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, coordinate);
    }
}
