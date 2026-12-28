#[cfg(feature = "overhauledworldgen")]
pub mod coordinates;
pub mod engine_state;
pub mod settings;
pub mod system_world;
#[cfg(feature = "overhauledworldgen")]
pub mod generator;
#[cfg(feature = "overhauledworldgen")]
pub mod overhaul;
#[cfg(feature = "overhauledworldgen")]
pub mod profile;

use crate::config::FluxConfig;
use anyhow::{bail, Result};
use engine_state::{read_engine_state, EngineStatePhase};
use serde::Serialize;
use std::path::PathBuf;
#[cfg(feature = "overhauledworldgen")]
use std::sync::Arc;

#[cfg(feature = "overhauledworldgen")]
pub use overhaul::OverhaulRuntime;

/// Zero-cost placeholder used by the common application signature when the
/// optional OverhauledWorldGen module is not compiled into this binary.
#[cfg(not(feature = "overhauledworldgen"))]
#[derive(Debug, Clone)]
pub struct OverhaulRuntime;

/// Protects tuned Worlds from accidentally continuing under built-in generator
/// parameters. This guard stays tiny even in lean builds: it only checks the
/// Base64 `engine.nb` marker and never loads JSON profiles or generator code.
pub fn guard_standard_startup(config: &FluxConfig) -> Result<()> {
    let root = PathBuf::from(&config.filesystem.worldgen_tuning_directory);
    let engine_path = root.join("engine.nb");
    if !engine_path.exists() {
        return Ok(());
    }

    let active = match read_engine_state(&engine_path) {
        Ok(state) => state.phase == EngineStatePhase::Active && state.overhauled,
        Err(error) => {
            if config.worldgen.allow_generator_config_mismatch {
                tracing::warn!(
                    path = %engine_path.display(),
                    %error,
                    "cannot verify OverhauledWorldGen engine state; mismatch override permits startup"
                );
                true
            } else {
                return Err(error);
            }
        }
    };
    if !active {
        return Ok(());
    }

    if config.worldgen.allow_generator_config_mismatch {
        tracing::warn!(
            tuning = %root.display(),
            "generator configuration mismatch allowed: new planets will use built-in standard logic; tuned Worlds without their pinned contract remain generation-locked. Restart with --worldoverhaul to continue tuned generation"
        );
        Ok(())
    } else {
        bail!(
            "OverhauledWorldGen state exists in '{}'. Restart with --worldoverhaul, or set worldgen.allow-generator-config-mismatch=true to open generated regions without continuing tuned generation",
            root.display()
        )
    }
}

#[derive(Debug, Clone)]
pub struct UniverseServices {
    #[cfg(feature = "overhauledworldgen")]
    overhaul: Option<Arc<OverhaulRuntime>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UniverseSummary {
    pub overhauled: bool,
    pub profiles: usize,
    pub profile_digest: Option<String>,
    pub tuning_digest: Option<String>,
    pub layout: Option<String>,
}

impl UniverseServices {
    pub fn initialize(overhaul: Option<OverhaulRuntime>) -> Self {
        #[cfg(feature = "overhauledworldgen")]
        if let Some(runtime) = &overhaul {
            tracing::info!(
                profiles = runtime.profiles.len(),
                profile_digest = %runtime.profile_digest,
                tuning_digest = %runtime.tuning_digest,
                universe_layout = ?runtime.universe_generator.config().layout,
                tuning = %runtime.root.display(),
                "Rust Universe initialized with the optional OverhauledWorldGen module"
            );
        }
        if overhaul.is_none() {
            tracing::info!(
                mode = "VanillaCompat",
                overhauledworldgen_compiled = cfg!(feature = "overhauledworldgen"),
                "Rust Universe initialized with built-in generation parameters"
            );
        }
        #[cfg(feature = "overhauledworldgen")]
        {
            Self { overhaul: overhaul.map(Arc::new) }
        }
        #[cfg(not(feature = "overhauledworldgen"))]
        {
            let _ = overhaul;
            Self {}
        }
    }

    pub fn summary(&self) -> UniverseSummary {
        #[cfg(feature = "overhauledworldgen")]
        if let Some(runtime) = &self.overhaul {
            return UniverseSummary {
                overhauled: true,
                profiles: runtime.profiles.len(),
                profile_digest: Some(runtime.profile_digest.clone()),
                tuning_digest: Some(runtime.tuning_digest.clone()),
                layout: Some(format!("{:?}", runtime.universe_generator.config().layout)),
            };
        }
        UniverseSummary {
            overhauled: false,
            profiles: 0,
            profile_digest: None,
            tuning_digest: None,
            layout: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::universe::engine_state::{write_engine_state, EngineState};

    fn temporary_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "flux-universe-{label}-{}-{}",
            crate::runtime::process_id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    #[test]
    fn active_tuning_requires_explicit_startup_policy() {
        let root = temporary_root("mismatch-guard");
        std::fs::create_dir_all(&root).unwrap();
        let mut state = EngineState::bootstrapped("source".into());
        state.activate("profiles".into(), 2, "source".into(), "compiled".into());
        write_engine_state(&root.join("engine.nb"), &state).unwrap();

        let mut config = FluxConfig::default();
        config.filesystem.worldgen_tuning_directory = root.to_string_lossy().into_owned();
        assert!(guard_standard_startup(&config).is_err());
        config.worldgen.allow_generator_config_mismatch = true;
        guard_standard_startup(&config).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }
}
