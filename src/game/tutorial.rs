//! Server-side tutorial world policy shared by the native bridge and the future
//! Rust Universe implementation.
//!
//! Rendering cinematics is intentionally not part of this module. Flux owns
//! progression, world routing and cinematic trigger state; Magma owns visual
//! playback and user-interface presentation.

use crate::game::InstanceWorldId;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntroInstanceMode {
    /// Vanilla-compatible: the player's UUID is part of the instance ID.
    Isolated,
    /// Experimental: all incomplete players using the same intro template join
    /// one UUID-less temporary instance.
    Shared,
}

impl IntroInstanceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::Shared => "shared",
        }
    }

    pub const fn is_multiplayer(self) -> bool { matches!(self, Self::Shared) }

    pub fn world_id(self, template: impl Into<String>, player_uuid_hex: &str) -> InstanceWorldId {
        InstanceWorldId {
            instance: template.into(),
            uuid_hex: match self {
                Self::Isolated => Some(player_uuid_hex.to_ascii_lowercase()),
                Self::Shared => None,
            },
            level: None,
        }
    }
}

impl FromStr for IntroInstanceMode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "isolated" => Ok(Self::Isolated),
            "shared" => Ok(Self::Shared),
            other => bail!("unknown intro instance mode '{other}'"),
        }
    }
}

impl fmt::Display for IntroInstanceMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "00112233445566778899aabbccddeeff";

    #[test]
    fn isolated_intro_uses_player_uuid() {
        let world = IntroInstanceMode::Isolated.world_id("protectorate", UUID);
        assert_eq!(world.uuid_hex.as_deref(), Some(UUID));
    }

    #[test]
    fn shared_intro_uses_one_uuid_less_instance() {
        let world = IntroInstanceMode::Shared.world_id("protectorate", UUID);
        assert_eq!(world.uuid_hex, None);
    }
}
