use super::{
    coordinates::WorldCoordinateModel,
    engine_state::{
        digest_file, digest_tuning_sources, read_engine_state, write_engine_state, EngineState,
        EngineStatePhase,
    },
    generator::{UniverseGenerator, UniverseGeneratorConfig},
    profile::{
        canonical_profiles_digest, load_profiles, CaveParameters, LiquidParameters,
        LiquidSimulationMode, LoadedWorldProfile, SeedMode, SeedPolicy, TerrainParameters,
        UniversePlacementParameters, WorldDimensions, WorldProfileDocument, WorldProfileMetadata,
        WORLD_PROFILE_FORMAT,
    },
};
use crate::config::FluxConfig;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompiledProfile {
    world_id: String,
    digest: String,
    path: String,
    coordinate_model: WorldCoordinateModel,
    width: String,
    height: String,
    generator: String,
    generator_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CompiledManifest {
    format_version: u32,
    compiled_at_utc: String,
    profile_digest: String,
    tuning_digest: String,
    profiles: Vec<CompiledProfile>,
    universe: UniverseGeneratorConfig,
}

#[derive(Debug, Clone)]
pub struct OverhaulRuntime {
    pub root: PathBuf,
    pub profiles: Vec<LoadedWorldProfile>,
    pub profile_digest: String,
    pub tuning_digest: String,
    pub universe_generator: UniverseGenerator,
}

#[derive(Debug, Clone)]
pub enum OverhaulStartup {
    Bootstrapped { root: PathBuf },
    Active(OverhaulRuntime),
}

pub fn prepare(config: &FluxConfig) -> Result<OverhaulStartup> {
    let root = PathBuf::from(&config.filesystem.worldgen_tuning_directory);
    let worlds = root.join("worlds");
    let engine_path = root.join("engine.nb");

    if !engine_path.exists() {
        create_tuning_directory(&root, &worlds)?;
        let tuning_digest = digest_tuning_sources(&root)?;
        write_engine_state(&engine_path, &EngineState::bootstrapped(tuning_digest))?;
        tracing::info!(
            tuning = %root.display(),
            profiles = %worlds.display(),
            engine_state = %engine_path.display(),
            "OverhauledWorldGen tuning directory created; edit World JSON files and run again with --worldoverhaul"
        );
        return Ok(OverhaulStartup::Bootstrapped { root });
    }

    let mut state = read_engine_state(&engine_path)?;
    let loaded_profiles = load_profiles(&worlds)?;
    let profile_digest = canonical_profiles_digest(&loaded_profiles);
    let tuning_digest = digest_tuning_sources(&root)?;
    let universe_config = load_universe_config(&root.join("Universe.json"))?;
    let universe_generator = UniverseGenerator::new(universe_config)?;
    let manifest_path = root.join("compiled/worldgen.lock.json");

    classify_changes(
        &manifest_path,
        &loaded_profiles,
        universe_generator.config(),
    )?;
    archive_profile_contracts(&root, &loaded_profiles)?;
    write_compiled_manifest(
        &root,
        &loaded_profiles,
        &profile_digest,
        &tuning_digest,
        &universe_generator,
    )?;
    let compiled_manifest_digest = digest_file(&manifest_path)?;

    let changed = state.profile_digest != profile_digest || state.tuning_digest != tuning_digest;
    if state.phase == EngineStatePhase::Active && changed {
        tracing::warn!(
            old_profile_digest = %state.profile_digest,
            new_profile_digest = %profile_digest,
            old_tuning_digest = %state.tuning_digest,
            new_tuning_digest = %tuning_digest,
            "OverhauledWorldGen parameters changed; existing Worlds retain archived generation contracts"
        );
    }
    state.activate(
        profile_digest.clone(),
        loaded_profiles.len(),
        tuning_digest.clone(),
        compiled_manifest_digest,
    );
    write_engine_state(&engine_path, &state)?;

    Ok(OverhaulStartup::Active(OverhaulRuntime {
        root,
        profiles: loaded_profiles,
        profile_digest,
        tuning_digest,
        universe_generator,
    }))
}

fn create_tuning_directory(root: &Path, worlds: &Path) -> Result<()> {
    for directory in [
        root.to_path_buf(),
        worlds.to_path_buf(),
        root.join("compiled"),
        root.join("contracts"),
        root.join("reports"),
    ] {
        fs::create_dir_all(&directory)
            .with_context(|| format!("create {}", directory.display()))?;
    }
    write_if_missing(&worlds.join("DesertWorld.json"), desert_profile())?;
    write_if_missing(&worlds.join("MoonWorld.json"), moon_profile())?;
    write_if_missing(&root.join("Universe.json"), universe_profile())?;
    Ok(())
}

fn load_universe_config(path: &Path) -> Result<UniverseGeneratorConfig> {
    let bytes = fs::read(path)
        .with_context(|| format!("read Universe generator {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Universe generator {}", path.display()))
}

fn archive_profile_contracts(root: &Path, profiles: &[LoadedWorldProfile]) -> Result<()> {
    let contracts = root.join("contracts");
    fs::create_dir_all(&contracts)?;
    for profile in profiles {
        let target = contracts.join(format!("{}.json", profile.digest_hex));
        if target.exists() {
            continue;
        }
        let bytes = fs::read(&profile.path)
            .with_context(|| format!("read WorldGen contract {}", profile.path.display()))?;
        let temporary = target.with_extension("json.tmp");
        fs::write(&temporary, bytes)
            .with_context(|| format!("write WorldGen contract {}", temporary.display()))?;
        replace_file(&temporary, &target)?;
    }
    Ok(())
}

fn write_compiled_manifest(
    root: &Path,
    profiles: &[LoadedWorldProfile],
    profile_digest: &str,
    tuning_digest: &str,
    universe: &UniverseGenerator,
) -> Result<()> {
    let manifest = CompiledManifest {
        format_version: 1,
        compiled_at_utc: crate::runtime::utc_now_rfc3339(),
        profile_digest: profile_digest.into(),
        tuning_digest: tuning_digest.into(),
        profiles: profiles
            .iter()
            .map(|profile| CompiledProfile {
                world_id: profile.document.world_id.clone(),
                digest: profile.digest_hex.clone(),
                path: profile
                    .path
                    .strip_prefix(root)
                    .unwrap_or(&profile.path)
                    .to_string_lossy()
                    .replace('\\', "/"),
                coordinate_model: profile.document.coordinate_model,
                width: profile.document.dimensions.width.clone(),
                height: profile.document.dimensions.height.clone(),
                generator: profile.document.terrain.generator.clone(),
                generator_version: profile.document.terrain.generator_version,
            })
            .collect(),
        universe: universe.config().clone(),
    };
    let compiled = root.join("compiled");
    fs::create_dir_all(&compiled)?;
    let path = compiled.join("worldgen.lock.json");
    let temporary = path.with_extension("json.tmp");
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    fs::write(&temporary, bytes)?;
    replace_file(&temporary, &path)
}

fn classify_changes(
    path: &Path,
    profiles: &[LoadedWorldProfile],
    universe: &UniverseGeneratorConfig,
) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let bytes = fs::read(path)
        .with_context(|| format!("read previous WorldGen manifest {}", path.display()))?;
    let previous: CompiledManifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse previous WorldGen manifest {}", path.display()))?;
    let previous_profiles = previous
        .profiles
        .iter()
        .map(|profile| (profile.world_id.as_str(), profile))
        .collect::<std::collections::BTreeMap<_, _>>();
    let current_ids = profiles
        .iter()
        .map(|profile| profile.document.world_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();

    for profile in profiles {
        let current = &profile.document;
        let Some(old) = previous_profiles.get(current.world_id.as_str()) else {
            tracing::warn!(
                world_id = %current.world_id,
                change_class = "NewWorldOnly",
                "WorldGen profile added"
            );
            continue;
        };
        if old.coordinate_model != current.coordinate_model {
            anyhow::bail!(
                "WorldGen profile '{}' changed coordinateModel from {:?} to {:?}; this is EngineBreaking and requires a new World/profile id",
                current.world_id,
                old.coordinate_model,
                current.coordinate_model
            );
        }
        if old.width != current.dimensions.width || old.height != current.dimensions.height {
            tracing::warn!(
                world_id = %current.world_id,
                old_width = %old.width,
                old_height = %old.height,
                new_width = %current.dimensions.width,
                new_height = %current.dimensions.height,
                change_class = "NewWorldOnly",
                "World dimensions changed; existing Worlds retain their pinned dimensions"
            );
        }
        if old.generator != current.terrain.generator
            || old.generator_version != current.terrain.generator_version
        {
            tracing::warn!(
                world_id = %current.world_id,
                old_generator = %old.generator,
                new_generator = %current.terrain.generator,
                change_class = "NewWorldOnly",
                "World generator changed; existing Worlds retain their archived generation contract"
            );
        } else if old.digest != profile.digest_hex {
            tracing::warn!(
                world_id = %current.world_id,
                change_class = "NewWorldOnly",
                "WorldGen parameters changed"
            );
        }
    }
    for old in &previous.profiles {
        if !current_ids.contains(old.world_id.as_str()) {
            tracing::warn!(
                world_id = %old.world_id,
                change_class = "NewWorldOnly",
                "WorldGen profile removed; archived contracts remain available to existing Worlds"
            );
        }
    }
    if previous.universe.layout != universe.layout
        || previous.universe.universe_seed != universe.universe_seed
    {
        tracing::warn!(
            old_layout = ?previous.universe.layout,
            new_layout = ?universe.layout,
            change_class = "UniverseMigration",
            "Universe layout or seed changed; discovered systems must remain in the persistence overlay"
        );
    }
    Ok(())
}

fn write_if_missing(path: &Path, bytes: impl AsRef<[u8]>) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn replace_file(source: &Path, destination: &Path) -> Result<()> {
    #[cfg(windows)]
    if destination.exists() {
        fs::remove_file(destination)
            .with_context(|| format!("remove {}", destination.display()))?;
    }
    fs::rename(source, destination).with_context(|| {
        format!("replace {} with {}", destination.display(), source.display())
    })
}

fn ordered_json<T: Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .expect("serialize built-in WorldGen profile");
    bytes.push(b'\n');
    bytes
}

fn desert_profile() -> Vec<u8> {
    ordered_json(&WorldProfileDocument {
        world_id: "vanilla.world.desert".into(),
        metadata: WorldProfileMetadata {
            format_version: WORLD_PROFILE_FORMAT,
            display_name: "Desert World".into(),
            source_asset: "/terrestrial_worlds.config:desert".into(),
            description: "Editable Vanilla32 desert generator parameters.".into(),
            mod_origin: None,
        },
        coordinate_model: WorldCoordinateModel::Vanilla32,
        dimensions: WorldDimensions {
            width: "1000".into(),
            height: "1000".into(),
            region_size: 4096,
        },
        seed: SeedPolicy {
            mode: SeedMode::VanillaDerived,
            value: "0".into(),
        },
        terrain: TerrainParameters {
            generator: "vanilla.compat.v1".into(),
            generator_version: 1,
            surface_height: 560.0,
            surface_amplitude: 70.0,
            horizontal_scale: 320.0,
            vertical_scale: 120.0,
            octaves: 5,
            persistence: 0.5,
            lacunarity: 2.0,
            domain_warp: 0.0,
            erosion: 0.0,
        },
        caves: CaveParameters {
            enabled: true,
            frequency: 0.018,
            threshold: 0.32,
            octaves: 4,
        },
        liquids: LiquidParameters {
            initial_generation: true,
            simulation: LiquidSimulationMode::VanillaCompat,
            maximum_active_cells_per_tick: 65_536,
            pressure_iterations: 8,
        },
        universe: UniversePlacementParameters {
            layout: "vanilla.scatter.v1".into(),
            density: 0.08,
            galaxy_arm_count: 4,
            galaxy_core_density: 0.9,
            galaxy_arm_density: 0.6,
            galaxy_radius: "250000".into(),
        },
        custom: Default::default(),
    })
}

fn moon_profile() -> Vec<u8> {
    ordered_json(&WorldProfileDocument {
        world_id: "vanilla.world.moon".into(),
        metadata: WorldProfileMetadata {
            format_version: WORLD_PROFILE_FORMAT,
            display_name: "Moon World".into(),
            source_asset: "/terrestrial_worlds.config:moon".into(),
            description: "Editable Vanilla32 moon generator parameters.".into(),
            mod_origin: None,
        },
        coordinate_model: WorldCoordinateModel::Vanilla32,
        dimensions: WorldDimensions {
            width: "1000".into(),
            height: "1000".into(),
            region_size: 4096,
        },
        seed: SeedPolicy {
            mode: SeedMode::VanillaDerived,
            value: "0".into(),
        },
        terrain: TerrainParameters {
            generator: "vanilla.compat.v1".into(),
            generator_version: 1,
            surface_height: 540.0,
            surface_amplitude: 45.0,
            horizontal_scale: 260.0,
            vertical_scale: 100.0,
            octaves: 5,
            persistence: 0.5,
            lacunarity: 2.0,
            domain_warp: 0.0,
            erosion: 0.0,
        },
        caves: CaveParameters {
            enabled: true,
            frequency: 0.02,
            threshold: 0.35,
            octaves: 4,
        },
        liquids: LiquidParameters {
            initial_generation: false,
            simulation: LiquidSimulationMode::VanillaCompat,
            maximum_active_cells_per_tick: 32_768,
            pressure_iterations: 8,
        },
        universe: UniversePlacementParameters {
            layout: "vanilla.scatter.v1".into(),
            density: 0.08,
            galaxy_arm_count: 4,
            galaxy_core_density: 0.9,
            galaxy_arm_density: 0.6,
            galaxy_radius: "250000".into(),
        },
        custom: Default::default(),
    })
}

fn universe_profile() -> Vec<u8> {
    ordered_json(&UniverseGeneratorConfig::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_tuning_profiles_are_valid() {
        for bytes in [desert_profile(), moon_profile()] {
            let profile: WorldProfileDocument = serde_json::from_slice(&bytes).unwrap();
            profile.validate().unwrap();
        }
    }
}
