use crate::{
    assets::{AssetDatabase, AssetDatabaseOptions},
    config::FluxConfig,
    game::{InstanceWorldId, WorldId},
    item::{CraftingService, PlayerInventoryService},
    root::RustRoot,
    world::{actor::WorldActor, kernel::WorldEvent},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

pub const W1_SCHEMA_VERSION: u32 = 1;

/// Nothing is broken: the admin has yet to add the game's own files.
#[derive(Debug)]
pub struct AssetsNotInstalled(String);

impl std::fmt::Display for AssetsNotInstalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Assets not installed: packed.pak is missing in the folder \"{}\"", self.0)
    }
}

impl std::error::Error for AssetsNotInstalled {}

#[derive(Clone)]
pub struct W1Services {
    pub assets: Arc<AssetDatabase>,
    pub root: Arc<RustRoot>,
    pub inventories: Arc<PlayerInventoryService>,
    pub crafting: Arc<CraftingService>,
}

impl W1Services {
    pub fn initialize(config: &FluxConfig) -> Result<Self> {
        let asset_started = Instant::now();
        let roots = config.filesystem.asset_roots();
        let subject = roots
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(",");
        tracing::info!(
            roots = ?roots,
            "Loading Assets: discovering packed assets, directories, and mod overlays"
        );
        let mut callback = crate::diagnostics::callback_scope("assets", "discover", subject);
        let assets = match AssetDatabase::discover(
            &roots,
            AssetDatabaseOptions {
                path_ignore: config.assets.path_ignore.clone(),
                digest_ignore: config.assets.digest_ignore.clone(),
                strict_dependencies: config.assets.strict_dependencies,
                cache_json: config.assets.cache_json,
                maximum_json_cache_entries: config.assets.maximum_json_cache_entries,
            },
        ) {
            Ok(assets) => {
                callback.finish_ok();
                Arc::new(assets)
            }
            Err(error) => {
                callback.finish_error(format!("{error:#}"));
                return Err(error).context("initialize W1 Rust asset database");
            }
        };
        let texture_assets = assets.scan_suffix(".png").len();
        tracing::info!(
            sources = assets.source_count(),
            assets = assets.asset_count(),
            texture_assets,
            json_cache_limit = assets.maximum_json_cache_entries(),
            digest = %assets.digest_hex(),
            elapsed_seconds = asset_started.elapsed().as_secs_f64(),
            "Asset index loaded; texture assets indexed without decoding server-side pixels"
        );
        for source in assets.source_summaries() {
            tracing::info!(
                path = %source.path,
                name = source.name.as_deref().unwrap_or("<unnamed>"),
                priority = source.priority,
                assets = source.asset_count,
                requires = ?source.requires,
                includes = ?source.includes,
                "Asset source loaded"
            );
        }
        if !assets.contains("/metamaterials.config") {
            return Err(AssetsNotInstalled(config.filesystem.assets_directory.clone()).into());
        }
        let compile_started = Instant::now();
        tracing::info!("Compiling asset-driven gameplay and world-generation databases");
        let root = Arc::new(RustRoot::build(assets.clone(), &config.lua)?);
        // Now, not on a World's thread at the first shot.
        crate::entity::projectile::ProjectileDatabase::shared(assets.as_ref())?;
        crate::diagnostics::heap::log_load_step("projectiles");
        let inventory_directory = Path::new(&config.filesystem.player_directory).join("inventories");
        let inventories = Arc::new(PlayerInventoryService::compile(
            assets.as_ref(), root.items().clone(), inventory_directory,
        ).context("compile Player inventory authority")?);
        crate::diagnostics::heap::log_load_step("player inventories");
        let crafting = Arc::new(CraftingService::new(root.items().clone(), inventories.clone()));
        tracing::info!(
            elapsed_seconds = compile_started.elapsed().as_secs_f64(),
            items = root.item_count(),
            recipes = root.item_database_report().recipes,
            treasure_pools = root.treasure_database_report().pools,
            "Asset database and item gameplay services compilation completed"
        );
        Ok(Self { assets, root, inventories, crafting })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct W1Check {
    pub name: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct W1ValidationReport {
    pub schema: u32,
    pub flux_version: String,
    pub native_oracle_used: bool,
    pub asset_sources: usize,
    pub assets: usize,
    pub asset_digest: String,
    pub checks: Vec<W1Check>,
    pub deterministic_world_hash: String,
}

impl W1ValidationReport {
    pub fn passed(&self) -> bool { self.checks.iter().all(|check| check.passed) }
    pub fn failed_count(&self) -> usize { self.checks.iter().filter(|check| !check.passed).count() }
    pub fn write_json(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("create W1 report directory {}", parent.display()))?;
        }
        fs::write(path, serde_json::to_vec_pretty(self)?)
            .with_context(|| format!("write W1 report {}", path.display()))
    }
}


struct TemporaryDirectory {
    path: PathBuf,
}

impl TemporaryDirectory {
    fn new(path: PathBuf) -> Self { Self { path } }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_world_replay(steps: u64, queue_capacity: usize) -> Result<(Vec<WorldEvent>, String)> {
    let actor = WorldActor::spawn(
        WorldId::Instance(InstanceWorldId {
            instance: "fluxw1test".into(),
            uuid_hex: None,
            level: Some(1.0),
        }),
        queue_capacity,
    )?;
    let mut events = Vec::new();
    events.push(actor.set_property("weather", json!("clear"))?);
    events.push(actor.set_property("seed", json!(12345))?);
    events.push(actor.schedule_timer("one-shot", 1, None)?.1);
    events.push(actor.schedule_timer("repeating", 2, Some(5))?.1);
    events.extend(actor.advance(steps)?);
    let snapshot = actor.shutdown()?;
    Ok((events, snapshot.state_hash))
}

fn check(checks: &mut Vec<W1Check>, name: &str, passed: bool, detail: String) {
    checks.push(W1Check { name: name.into(), passed, detail });
}
