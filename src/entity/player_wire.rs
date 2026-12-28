use crate::network::protocol::data_stream::DataReader;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

const MAX_PLAYER_STRING_BYTES: usize = 64 * 1024;

/// Immutable identity fields carried by Vanilla `Player::netStore()`.
///
/// Nameplates are derived from `identity.name`; there is no independent
/// nickname packet. Flux parses this store for validation but relays the
/// original bytes without rewriting them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerWireIdentity {
    pub unique_id: String,
    pub description: String,
    pub mode: i32,
    pub name: String,
    pub species: String,
    pub gender: u8,
    /// The whole `HumanoidIdentity` in `toJson` form.
    pub humanoid: std::sync::Arc<serde_json::Value>,
}

impl PlayerWireIdentity {
    pub fn decode(store_data: &[u8]) -> Result<Self> {
        let mut reader = DataReader::new(store_data);
        // Vanilla `Player::netStore()` writes Entity::uniqueId() as a
        // length-prefixed Starbound String. It happens to contain the player's
        // hexadecimal UUID, but it is not the 16-byte `Uuid` wire type.
        let unique_id = read_string(&mut reader, "player unique id")?;
        let description = read_string(&mut reader, "player description")?;
        let mode = reader.read_i32()?;
        if !(0..=2).contains(&mode) {
            bail!("unknown PlayerMode {mode}");
        }

        let name = read_string(&mut reader, "HumanoidIdentity.name")?;
        let species = read_string(&mut reader, "HumanoidIdentity.species")?;
        let gender = reader.read_u8()?;
        if gender > 1 {
            bail!("unknown HumanoidIdentity gender {gender}");
        }

        // Remaining HumanoidIdentity fields, kept in toJson form.
        let mut humanoid = serde_json::Map::new();
        humanoid.insert("name".into(), name.clone().into());
        humanoid.insert("species".into(), species.clone().into());
        humanoid.insert("gender".into(), (if gender == 0 { "male" } else { "female" }).into());
        for field in ["hairGroup", "hairType", "hairDirectives", "bodyDirectives", "emoteDirectives", "facialHairGroup",
            "facialHairType", "facialHairDirectives", "facialMaskGroup", "facialMaskType", "facialMaskDirectives",
            "personalityIdle", "personalityArmIdle"] {
            humanoid.insert(field.into(), read_string(&mut reader, field)?.into());
        }
        // Personality headOffset + armOffset (Vec2F each), identity color
        // (Vec4B), and Maybe<String> imagePath.
        for field in ["personalityHeadOffset", "personalityArmOffset"] {
            let (x, y) = (reader.read_f32()?, reader.read_f32()?);
            if !x.is_finite() || !y.is_finite() {
                bail!("HumanoidIdentity {field} is non-finite");
            }
            humanoid.insert(field.into(), serde_json::json!([x, y]));
        }
        let color = [reader.read_u8()?, reader.read_u8()?, reader.read_u8()?, reader.read_u8()?];
        humanoid.insert("color".into(), serde_json::json!(color));
        if reader.read_bool()? {
            humanoid.insert("imagePath".into(), read_string(&mut reader, "HumanoidIdentity.imagePath")?.into());
        }
        reader.finish()?;

        if unique_id.trim().is_empty() {
            bail!("Player netStore unique id is empty");
        }
        if name.trim().is_empty() {
            bail!("Player netStore identity name is empty");
        }
        if species.trim().is_empty() {
            bail!("Player netStore species is empty");
        }

        Ok(Self { unique_id, description, mode, name, species, gender, humanoid: std::sync::Arc::new(humanoid.into()) })
    }

    pub fn validate_session(&self, player_uuid: &str, player_name: &str, species: &str) -> Result<()> {
        if !self.unique_id.eq_ignore_ascii_case(player_uuid) {
            bail!(
                "Player netStore UUID '{}' does not match authenticated session UUID '{}'",
                self.unique_id,
                player_uuid
            );
        }
        if self.name != player_name {
            bail!(
                "Player netStore name '{}' does not match ClientConnect name '{}'",
                self.name,
                player_name
            );
        }
        if self.species != species {
            bail!(
                "Player netStore species '{}' does not match ClientConnect species '{}'",
                self.species,
                species
            );
        }
        Ok(())
    }
}


fn read_string(reader: &mut DataReader<'_>, field: &str) -> Result<String> {
    let bytes = reader
        .read_bytes_limited(MAX_PLAYER_STRING_BYTES)
        .with_context(|| format!("read {field}"))?;
    String::from_utf8(bytes).with_context(|| format!("invalid UTF-8 in {field}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::protocol::data_stream::DataWriter;

    fn fixture() -> Vec<u8> {
        let mut writer = DataWriter::new();
        writer.write_string("00112233445566778899aabbccddeeff");
        writer.write_string("A test player");
        writer.write_i32(0);
        writer.write_string("Zaray");
        writer.write_string("human");
        writer.write_u8(1);
        for value in [
            "hair", "1", "", "", "", "", "", "", "", "", "", "idle.1", "idle.1",
        ] {
            writer.write_string(value);
        }
        for value in [0.0, 0.0, 0.0, 0.0] {
            writer.write_f32(value);
        }
        for value in [255, 255, 255, 255] {
            writer.write_u8(value);
        }
        writer.write_bool(false);
        writer.into_inner()
    }

    #[test]
    fn decodes_complete_player_net_store_identity() {
        let identity = PlayerWireIdentity::decode(&fixture()).unwrap();
        assert_eq!(identity.name, "Zaray");
        assert_eq!(identity.species, "human");
        identity
            .validate_session("00112233445566778899AABBCCDDEEFF", "Zaray", "human")
            .unwrap();
    }
}
