//! Engine-facing Starbound `InteractiveEntity` semantics.
//!
//! This module deliberately owns the semantic action names rather than the
//! packet encoder.  Object/Farmable/Container runtimes can therefore expose
//! Vanilla interaction behavior without depending on the network layer; the
//! protocol adapter performs the final enum conversion.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum VanillaInteractAction {
    None,
    OpenContainer,
    SitDown,
    OpenCraftingInterface,
    OpenSongbookInterface,
    OpenNpcCraftingInterface,
    OpenMerchantInterface,
    OpenAiInterface,
    OpenTeleportDialog,
    ShowPopup,
    ScriptPane,
    Message,
}

impl VanillaInteractAction {
    pub fn parse(name: &str) -> Result<Self> {
        // InteractActionTypeNames is a case-insensitive Vanilla EnumMap.
        Ok(match name.to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "opencontainer" => Self::OpenContainer,
            "sitdown" => Self::SitDown,
            "opencraftinginterface" => Self::OpenCraftingInterface,
            "opensongbookinterface" => Self::OpenSongbookInterface,
            "opennpccraftinginterface" => Self::OpenNpcCraftingInterface,
            "openmerchantinterface" => Self::OpenMerchantInterface,
            "openaiinterface" => Self::OpenAiInterface,
            "openteleportdialog" => Self::OpenTeleportDialog,
            "showpopup" => Self::ShowPopup,
            "scriptpane" => Self::ScriptPane,
            "message" => Self::Message,
            other => bail!("unknown Vanilla InteractActionType '{other}'"),
        })
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::OpenContainer => "OpenContainer",
            Self::SitDown => "SitDown",
            Self::OpenCraftingInterface => "OpenCraftingInterface",
            Self::OpenSongbookInterface => "OpenSongbookInterface",
            Self::OpenNpcCraftingInterface => "OpenNpcCraftingInterface",
            Self::OpenMerchantInterface => "OpenMerchantInterface",
            Self::OpenAiInterface => "OpenAiInterface",
            Self::OpenTeleportDialog => "OpenTeleportDialog",
            Self::ShowPopup => "ShowPopup",
            Self::ScriptPane => "ScriptPane",
            Self::Message => "Message",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityInteractionAction {
    pub action: VanillaInteractAction,
    pub data: JsonValue,
}

impl EntityInteractionAction {
    pub fn none() -> Self {
        Self { action: VanillaInteractAction::None, data: JsonValue::Null }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_interact_action_names_round_trip() {
        for action in [
            VanillaInteractAction::None,
            VanillaInteractAction::OpenContainer,
            VanillaInteractAction::SitDown,
            VanillaInteractAction::OpenCraftingInterface,
            VanillaInteractAction::OpenSongbookInterface,
            VanillaInteractAction::OpenNpcCraftingInterface,
            VanillaInteractAction::OpenMerchantInterface,
            VanillaInteractAction::OpenAiInterface,
            VanillaInteractAction::OpenTeleportDialog,
            VanillaInteractAction::ShowPopup,
            VanillaInteractAction::ScriptPane,
            VanillaInteractAction::Message,
        ] {
            assert_eq!(VanillaInteractAction::parse(action.name()).unwrap(), action);
        }
    }
}
