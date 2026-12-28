//! Experimental deep engine extension registry.
//!
//! SpinAPI is intentionally descriptor-only during W1. It does not patch Rust
//! functions, expose raw pointers, or install hooks into the native Vanilla
//! library. Hook points become executable only as their owning systems migrate
//! to Rust.

#![allow(dead_code)]

use std::{collections::BTreeMap, error::Error, fmt};

pub const SPIN_API_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SpinHookPoint {
    AssetResolved,
    WorldCreated,
    WorldTickBegin,
    WorldTickEnd,
    SectorGenerated,
    WorldGenProfileResolved,
    WorldGenPlanCreated,
    WorldGenSectorBefore,
    WorldGenSectorAfter,
    WorldGenContractCommitted,
    EntitySpawnRequested,
    PacketInbound,
    PacketOutbound,
}

impl SpinHookPoint {
    pub const fn name(self) -> &'static str {
        match self {
            Self::AssetResolved => "asset.resolved",
            Self::WorldCreated => "world.created",
            Self::WorldTickBegin => "world.tick.begin",
            Self::WorldTickEnd => "world.tick.end",
            Self::SectorGenerated => "generation.sector",
            Self::WorldGenProfileResolved => "worldgen.profile.resolved",
            Self::WorldGenPlanCreated => "worldgen.plan.created",
            Self::WorldGenSectorBefore => "worldgen.sector.before",
            Self::WorldGenSectorAfter => "worldgen.sector.after",
            Self::WorldGenContractCommitted => "worldgen.contract.committed",
            Self::EntitySpawnRequested => "entity.spawn.requested",
            Self::PacketInbound => "network.packet.inbound",
            Self::PacketOutbound => "network.packet.outbound",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SpinCapability {
    Observe,
    Transform,
    Reject,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpinExtensionDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub api_version: u32,
    pub hooks: Vec<SpinHookPoint>,
    pub capabilities: Vec<SpinCapability>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpinRegistryError {
    InvalidId(String),
    DuplicateId(String),
    UnsupportedApiVersion { extension: String, requested: u32 },
}

impl SpinRegistryError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidId(_) => "FLX-SPIN-8101",
            Self::DuplicateId(_) => "FLX-SPIN-8102",
            Self::UnsupportedApiVersion { .. } => "FLX-SPIN-8103",
        }
    }
}

impl fmt::Display for SpinRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(formatter, "invalid SpinAPI extension id '{id}'"),
            Self::DuplicateId(id) => write!(formatter, "duplicate SpinAPI extension id '{id}'"),
            Self::UnsupportedApiVersion { extension, requested } => write!(
                formatter,
                "SpinAPI extension '{extension}' requests API {requested}, server supports {SPIN_API_VERSION}",
            ),
        }
    }
}

impl Error for SpinRegistryError {}

#[derive(Debug, Default)]
pub struct SpinRegistry {
    extensions: BTreeMap<String, SpinExtensionDescriptor>,
}

impl SpinRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        descriptor: SpinExtensionDescriptor,
    ) -> Result<(), SpinRegistryError> {
        validate_id(&descriptor.id)?;
        if descriptor.api_version != SPIN_API_VERSION {
            return Err(SpinRegistryError::UnsupportedApiVersion {
                extension: descriptor.id,
                requested: descriptor.api_version,
            });
        }
        if self.extensions.contains_key(&descriptor.id) {
            return Err(SpinRegistryError::DuplicateId(descriptor.id));
        }
        tracing::info!(
            target: "spin_api",
            extension = %descriptor.id,
            version = %descriptor.version,
            hooks = descriptor.hooks.len(),
            "SpinAPI extension descriptor registered"
        );
        self.extensions.insert(descriptor.id.clone(), descriptor);
        Ok(())
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &SpinExtensionDescriptor> {
        self.extensions.values()
    }
}

fn validate_id(id: &str) -> Result<(), SpinRegistryError> {
    let valid = !id.is_empty()
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_')
        });
    if valid {
        Ok(())
    } else {
        Err(SpinRegistryError::InvalidId(id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(id: &str) -> SpinExtensionDescriptor {
        SpinExtensionDescriptor {
            id: id.to_owned(),
            name: "Test extension".to_owned(),
            version: "1.0.0".to_owned(),
            api_version: SPIN_API_VERSION,
            hooks: vec![SpinHookPoint::WorldTickBegin],
            capabilities: vec![SpinCapability::Observe],
        }
    }

    #[test]
    fn validates_and_rejects_duplicate_ids() {
        let mut registry = SpinRegistry::new();
        registry.register(descriptor("flux.test")).unwrap();
        let error = registry.register(descriptor("flux.test")).unwrap_err();
        assert_eq!(error.code(), "FLX-SPIN-8102");
    }

    #[test]
    fn rejects_non_canonical_id() {
        let mut registry = SpinRegistry::new();
        let error = registry.register(descriptor("Flux.Test")).unwrap_err();
        assert_eq!(error.code(), "FLX-SPIN-8101");
    }
}
