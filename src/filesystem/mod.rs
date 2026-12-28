use crate::config::FluxConfig;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn bootstrap(config_path: &Path, config: &FluxConfig) -> Result<()> {
    warn_about_stranded_worlds(&config.worlds.directory);
    if !config.filesystem.create_missing {
        return Ok(());
    }

    if let Some(parent) = config_path.parent() {
        create_directory(parent, "configuration")?;
    }

    let fs_config = &config.filesystem;
    for (path, purpose) in [
        (&fs_config.storage_directory, "storage"),
        (&fs_config.universe_directory, "universe"),
        (&fs_config.player_directory, "player"),
        (&fs_config.assets_directory, "assets"),
        (&fs_config.mods_directory, "mods"),
        (&fs_config.plugins_directory, "plugins"),
        (&fs_config.logs_directory, "logs"),
        (&fs_config.reports_directory, "reports"),
    ] {
        if purpose == "reports" && !cfg!(feature = "debug") { continue; }
        if matches!(purpose, "assets" | "mods") && !fs_config.asset_directories.is_empty() { continue; }
        create_directory(Path::new(path), purpose)?;
    }


    tracing::debug!(
        storage = %fs_config.storage_directory,
        universe = %fs_config.universe_directory,
        "filesystem bootstrap complete"
    );
    Ok(())
}

/// Before alpha59 the World directory was "storage/flux-worlds" relative to
/// the working directory even when `storage_directory` pointed elsewhere.
/// If Worlds are still there and the configured directory has none, say so
/// loudly instead of starting with an empty universe.
fn warn_about_stranded_worlds(world_directory: &str) {
    let legacy = Path::new("storage/flux-worlds");
    let configured = Path::new(world_directory);
    let same = match (fs::canonicalize(legacy), fs::canonicalize(configured)) {
        (Ok(a), Ok(b)) => a == b,
        (Err(_), _) => return,
        _ => false,
    };
    if same {
        return;
    }
    let has_worlds = |path: &Path| fs::read_dir(path).map(|mut entries| entries.any(|entry| {
        entry.map(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)
            && !entry.file_name().to_string_lossy().starts_with('.')).unwrap_or(false)
    })).unwrap_or(false);
    if has_worlds(legacy) && !has_worlds(configured) {
        let message = format!(
            "Worlds exist in {} but the configured World directory {} has none. \
             Since alpha59 the World directory follows [filesystem] storage_directory. \
             Move the Worlds, or set [worlds] directory.",
            legacy.display(), configured.display());
        eprintln!("Flux: WARNING: {message}");
        tracing::warn!("{message}");
    }
}

/// Vanilla's own start file, which Flux does not use.

fn create_directory(path: &Path, purpose: &str) -> Result<()> {
    fs::create_dir_all(path)
        .with_context(|| format!("create {purpose} directory {}", path.display()))
}
