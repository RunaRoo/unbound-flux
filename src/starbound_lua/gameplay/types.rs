use crate::scripting::value::ScriptValue;
use std::{error::Error, fmt};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec2F {
    pub x: f64,
    pub y: f64,
}

impl Vec2F {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn into_script_value(self) -> ScriptValue {
        ScriptValue::Array(vec![ScriptValue::Number(self.x), ScriptValue::Number(self.y)])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorldId(String);

impl WorldId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorldId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScriptContextKind {
    Generic,
    World,
    Player,
    Npc,
    Monster,
    Object,
    Projectile,
    Vehicle,
    Stagehand,
    Tech,
    Quest,
    Status,
    ActiveItem,
}

impl ScriptContextKind {
    pub const fn has_entity(self) -> bool {
        matches!(
            self,
            Self::Player
                | Self::Npc
                | Self::Monster
                | Self::Object
                | Self::Projectile
                | Self::Vehicle
                | Self::Stagehand
                | Self::ActiveItem
        )
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::World => "world",
            Self::Player => "player",
            Self::Npc => "npc",
            Self::Monster => "monster",
            Self::Object => "object",
            Self::Projectile => "projectile",
            Self::Vehicle => "vehicle",
            Self::Stagehand => "stagehand",
            Self::Tech => "tech",
            Self::Quest => "quest",
            Self::Status => "status",
            Self::ActiveItem => "activeItem",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptIdentity {
    pub asset_path: String,
    pub context: ScriptContextKind,
    pub entity_id: Option<i64>,
    pub unique_id: Option<String>,
    pub player_name: Option<String>,
    pub world_id: Option<WorldId>,
}

impl ScriptIdentity {
    pub fn new(asset_path: impl Into<String>, context: ScriptContextKind) -> Self {
        Self {
            asset_path: asset_path.into(),
            context,
            entity_id: None,
            unique_id: None,
            player_name: None,
            world_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityTarget {
    Id(i64),
    UniqueId(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PromiseId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModLogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModApiErrorKind {
    UnknownFunction,
    InvalidArgument,
    InvalidContext,
    UnsupportedProfile,
    MissingService,
    MissingEntity,
    MissingAsset,
    HostRejected,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModApiError {
    pub kind: ModApiErrorKind,
    pub message: String,
}

impl ModApiError {
    pub fn new(kind: ModApiErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ModApiErrorKind::InvalidArgument, message)
    }

    pub fn missing_service(service: &'static str) -> Self {
        Self::new(
            ModApiErrorKind::MissingService,
            format!("Mod API service '{service}' is unavailable in this script context"),
        )
    }

    pub const fn code(&self) -> &'static str {
        match self.kind {
            ModApiErrorKind::UnknownFunction => "FLX-MOD-3101",
            ModApiErrorKind::InvalidArgument => "FLX-MOD-3102",
            ModApiErrorKind::InvalidContext => "FLX-MOD-3103",
            ModApiErrorKind::UnsupportedProfile => "FLX-MOD-3104",
            ModApiErrorKind::MissingService => "FLX-MOD-3105",
            ModApiErrorKind::MissingEntity => "FLX-MOD-3106",
            ModApiErrorKind::MissingAsset => "FLX-MOD-3107",
            ModApiErrorKind::HostRejected => "FLX-MOD-3108",
            ModApiErrorKind::Internal => "FLX-MOD-3199",
        }
    }
}

impl fmt::Display for ModApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for ModApiError {}
