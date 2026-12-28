use super::{sector::CompactSector, types::WorldTopology};
use crate::{
    game::{SectorPos, TilePos, Vec2, WorldGeometry, WorldId},
    worldgen::WorldGenerationManifest,
};
use crate::world::{packed::{self, HEADER_BYTES}, writeback::Durability};
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

const METADATA_MAGIC: &[u8; 8] = b"FLXW2M\0\x01";
const SECTOR_MAGIC: &[u8; 8] = b"FLXW2S\0\x01";
const MAX_METADATA_BYTES: usize = 16 * 1024 * 1024;
const MAX_SECTOR_BYTES: usize = 16 * 1024 * 1024;
const WORLD_METADATA_FILE: &str = "World.wld";
const LEGACY_WORLD_METADATA_FILE: &str = "world.w2m";
const GENERATION_MANIFEST_FILE: &str = "Generation.json";
/// WorldServer metadata `worldProperties`.
const WORLD_PROPERTIES_FILE: &str = "Properties.json";
const MAX_WORLD_PROPERTIES_BYTES: usize = 16 * 1024 * 1024;
/// A guard against corrupt files, not a content limit: big planets with many
/// dungeons exceed 8 MiB.
const MAX_GENERATION_MANIFEST_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RustWorldMetadata {
    pub world_key: String,
    pub generation: u64,
    pub geometry: WorldGeometry,
    pub topology: WorldTopology,
    pub spawn: Vec2<f32>,
    pub respawn_in_world: bool,
    pub clock_scale: f32,
    pub epoch_time: f64,
    pub protected_dungeon_ids: BTreeSet<u16>,
    /// Positions with foreground/background damage that must keep recovering
    /// after a restart. Alpha checkpoints own one exact metadata schema.
    pub active_damaged_blocks: BTreeSet<TilePos>,
    /// Vanilla WorldServer dungeon-region environment overrides. Missing keys
    /// inherit the generated World's base environment.
    pub dungeon_gravity: BTreeMap<u16, f32>,
    pub dungeon_breathable: BTreeMap<u16, bool>,
}



impl RustWorldMetadata {
    pub fn new(world_key: impl Into<String>, geometry: WorldGeometry) -> Result<Self> {
        geometry.validate()?;
        if geometry.width() == 0 || geometry.height() == 0 {
            bail!("Rust World geometry must have non-zero width and height");
        }
        let world_key = world_key.into();
        let world_id = WorldId::parse(&world_key).context("parse Rust World id")?;
        if matches!(&world_id, WorldId::Nowhere) {
            bail!("Nowhere cannot be persisted as a Rust World");
        }
        Ok(Self {
            world_key: world_id.to_string(),
            generation: 1,
            geometry,
            topology: WorldTopology::Cyclic,
            spawn: Vec2::new(0.0, 0.0),
            respawn_in_world: false,
            clock_scale: 1.0,
            epoch_time: 0.0,
            protected_dungeon_ids: BTreeSet::new(),
            active_damaged_blocks: BTreeSet::new(),
            dungeon_gravity: BTreeMap::new(),
            dungeon_breathable: BTreeMap::new(),
        })
    }

    pub fn validate(&self) -> Result<()> {
        let world_id = WorldId::parse(&self.world_key).context("parse persisted Rust World id")?;
        if matches!(&world_id, WorldId::Nowhere) {
            bail!("Nowhere cannot be persisted as a Rust World");
        }
        if world_id.to_string() != self.world_key {
            bail!("Rust World id is not stored in canonical form");
        }
        self.geometry.validate()?;
        if self.geometry.width() == 0 || self.geometry.height() == 0 {
            bail!("Rust World geometry must have non-zero width and height");
        }
        if !self.spawn.x.is_finite() || !self.spawn.y.is_finite() {
            bail!("Rust World spawn must contain finite coordinates");
        }
        if !self.clock_scale.is_finite() || !(0.0..=1024.0).contains(&self.clock_scale) {
            bail!("Rust World clock scale must be finite and inside [0, 1024]");
        }
        if !self.epoch_time.is_finite() {
            bail!("Rust World epoch time must be finite");
        }
        if self.protected_dungeon_ids.contains(&u16::MAX) {
            bail!("NoDungeonId 65535 cannot appear in protectedDungeonIds");
        }
        for (&dungeon_id, &gravity) in &self.dungeon_gravity {
            if !gravity.is_finite() {
                bail!("dungeon gravity for id {dungeon_id} must be finite");
            }
        }
        for position in &self.active_damaged_blocks {
            if position.y < 0 || position.y >= self.geometry.height() as i32 {
                bail!("persisted gameplay position ({}, {}) is outside World height", position.x, position.y);
            }
            if self.topology == WorldTopology::Barriered
                && (position.x < 0 || position.x >= self.geometry.width() as i32)
            {
                bail!("persisted gameplay position ({}, {}) is outside barriered World width", position.x, position.y);
            }
        }
        Ok(())
    }
}

/// One World's file lock, and the sectors stored for it once they were listed
/// (`None` before that): reading a folder of thousands of files is too slow to
/// repeat for every client update.
type WorldLock = Arc<RwLock<Option<BTreeSet<SectorPos>>>>;

/// Crash-safe Rust-owned W2 storage.
///
/// Metadata and sectors are committed independently. Updating one sector never
/// serializes or rewrites the rest of the World. Locks are scoped per World so
/// unrelated planets can save concurrently.
pub struct RustWorldRepository {
    root: PathBuf,
    writeback: Option<Arc<crate::world::writeback::WriteBackStore>>,
    world_locks: Mutex<BTreeMap<String, WorldLock>>,
}

/// Transactional staging area for creating a Rust-owned World.
///
/// The final World directory does not appear until `commit`. Dropping an
/// unfinished transaction removes the staging directory, so generation errors
/// and interrupted commands cannot publish partial authoritative state.
pub struct RustWorldTransaction {
    world_key: String,
    staging_directory: PathBuf,
    final_directory: PathBuf,
    committed: bool,
    staged: std::sync::Mutex<Vec<PathBuf>>,
    /// fsync staged files at commit (durability full/batch).
    sync_files: bool,
}

impl RustWorldTransaction {
    pub fn save_sector(&self, sector: &CompactSector) -> Result<()> {
        sector.validate()?;
        if sector.dirty_count() != 0 {
            bail!("refusing to stage generated sector {:?} with dirty tiles", sector.position);
        }
        // The staging directory is published atomically by `commit`, which
        // fsyncs the staged files in parallel; per-file temp+rename+fsync
        // here made generation I/O-bound (thousands of serial fsyncs).
        let path = self.staging_directory.join("sectors").join(format!("{}_{}.w2s", sector.position.x, sector.position.y));
        fs::write(&path, encode_file(SECTOR_MAGIC, sector, MAX_SECTOR_BYTES)?)
            .with_context(|| format!("stage {}", path.display()))?;
        if let Ok(mut staged) = self.staged.lock() { staged.push(path); }
        Ok(())
    }

    pub fn save_generation_manifest(&self, manifest: &WorldGenerationManifest) -> Result<()> {
        manifest.validate()?;
        if manifest.world_id != self.world_key {
            bail!(
                "World transaction targets '{}', generation manifest targets '{}'",
                self.world_key,
                manifest.world_id
            );
        }
        write_world_json(
            &self.staging_directory.join(GENERATION_MANIFEST_FILE),
            manifest,
            MAX_GENERATION_MANIFEST_BYTES,
        )
    }

    pub fn commit(mut self, metadata: &RustWorldMetadata) -> Result<()> {
        metadata.validate()?;
        if metadata.world_key != self.world_key {
            bail!(
                "World transaction targets '{}', metadata targets '{}'",
                self.world_key,
                metadata.world_key
            );
        }
        write_record_atomic(
            &self.staging_directory.join(WORLD_METADATA_FILE),
            METADATA_MAGIC,
            metadata,
            MAX_METADATA_BYTES,
        )?;
        if self.sync_files {
            let staged = std::mem::take(&mut *self.staged.lock().map_err(|_| anyhow::anyhow!("staged list poisoned"))?);
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
            let chunk = staged.len().div_ceil(threads).max(1);
            std::thread::scope(|scope| -> Result<()> {
                let handles: Vec<_> = staged.chunks(chunk).map(|paths| scope.spawn(move || -> Result<()> {
                    // Windows FlushFileBuffers needs a handle with write access
                    // (a read-only handle fails with os error 5).
                    for path in paths {
                        fs::OpenOptions::new().write(true).open(path)
                            .and_then(|file| file.sync_all())
                            .with_context(|| format!("fsync staged {}", path.display()))?;
                    }
                    Ok(())
                })).collect();
                for handle in handles { handle.join().map_err(|_| anyhow::anyhow!("staged fsync worker panicked"))??; }
                Ok(())
            })?;
        }
        sync_directory(&self.staging_directory.join("sectors"))?;
        sync_directory(&self.staging_directory)?;
        if self.final_directory.exists() {
            bail!("Rust World '{}' appeared while creation was running", self.world_key);
        }
        rename_directory_with_retry(&self.staging_directory, &self.final_directory).with_context(|| {
            format!(
                "publish generated Rust World {} as {}",
                self.world_key,
                self.final_directory.display()
            )
        })?;
        sync_parent(&self.final_directory)?;
        self.committed = true;
        Ok(())
    }
}

/// Windows refuses a directory rename with "Access is denied" while another
/// process (virus scanner, indexer) briefly holds a handle inside it; retry
/// for about three seconds before failing the creation.
fn rename_directory_with_retry(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut delay = std::time::Duration::from_millis(25);
    let mut waited = std::time::Duration::ZERO;
    loop {
        match fs::rename(from, to) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && waited < std::time::Duration::from_secs(3) => {
                tracing::debug!(from = %from.display(), %error, "World directory rename denied; retrying");
                std::thread::sleep(delay);
                waited += delay;
                delay = (delay * 2).min(std::time::Duration::from_millis(400));
            }
            result => return result,
        }
    }
}

impl Drop for RustWorldTransaction {
    fn drop(&mut self) {
        if !self.committed {
            if let Err(error) = fs::remove_dir_all(&self.staging_directory) {
                if self.staging_directory.exists() {
                    tracing::warn!(
                        path = %self.staging_directory.display(),
                        %error,
                        "failed to remove incomplete Rust World transaction"
                    );
                }
            }
        }
    }
}

impl RustWorldRepository {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)
            .with_context(|| format!("create Rust World repository {}", root.display()))?;
        Ok(Self {
            root,
            writeback: None,
            world_locks: Mutex::new(BTreeMap::new()),
        })
    }


    pub fn with_writeback(mut self, storage: Arc<crate::world::writeback::WriteBackStore>) -> Self {
        self.writeback = Some(storage); self
    }
    pub fn root(&self) -> &Path { &self.root }
    pub fn writeback(&self) -> Option<&Arc<crate::world::writeback::WriteBackStore>> { self.writeback.as_ref() }
    fn cached_record<T: DeserializeOwned>(&self, path: &Path, magic: &[u8; 8], max: usize) -> Result<Option<T>> {
        if let Some(storage) = &self.writeback {
            if let Some(bytes) = storage.cached(path)? {
                match decode_record(&bytes, magic, max) {
                    Ok(value) => return Ok(Some(value)),
                    Err(error) => { if !storage.discard_clean(path)? { return Err(error); } }
                }
            }
            // A corrupt/missing primary still follows the existing recovery path.
            if path.is_file() && fs::metadata(path)?.len() <= (max as u64).saturating_add(48) { if let Ok(bytes) = storage.read(path) {
                if let Ok(value) = decode_record(&bytes, magic, max) { return Ok(Some(value)); }
                storage.discard_clean(path)?;
            } }
        }
        Ok(None)
    }

    /// Stable per-World directory for entity/runtime sidecar stores. The path
    /// uses the same canonical digest-based directory as metadata and sectors.
    pub fn runtime_directory(&self, world_key: &str) -> PathBuf {
        self.world_directory(world_key).join("runtime")
    }


    /// Delete a World's whole directory (expired temporary instance World).
    /// The caller guarantees the World is not loaded.
    pub fn delete_world(&self, world_key: &str) -> Result<()> {
        let directory = self.world_directory(world_key);
        if let Some(storage) = &self.writeback { storage.discard_prefix(&directory)?; }
        let lock = self.lock_for(world_key)?;
        let mut stored = lock.write().map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        *stored = None;
        if directory.exists() {
            fs::remove_dir_all(&directory).with_context(|| format!("delete World directory {}", directory.display()))?;
        }
        let legacy = self.legacy_metadata_path(world_key);
        if legacy.exists() { let _ = fs::remove_file(legacy); }
        Ok(())
    }

    /// UniverseServer::instanceWorldPromise: a stored World that cannot be
    /// loaded is renamed to `<storage>.<ms>.fail` so a fresh one can be
    /// created. Returns the new path. The caller guarantees it is not loaded.
    pub fn quarantine_world(&self, world_key: &str, millis: u64) -> Result<PathBuf> {
        let directory = self.world_directory(world_key);
        if let Some(storage) = &self.writeback { storage.discard_prefix(&directory)?; }
        let lock = self.lock_for(world_key)?;
        let mut stored = lock.write().map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        *stored = None;
        let name = directory.file_name().and_then(|value| value.to_str()).unwrap_or("world");
        let failed = directory.with_file_name(format!("{name}.{millis}.fail"));
        fs::rename(&directory, &failed)
            .with_context(|| format!("move unloadable World {} to {}", directory.display(), failed.display()))?;
        sync_parent(&failed)?;
        Ok(failed)
    }

    pub fn exists(&self, world_key: &str) -> bool {
        record_exists(&self.metadata_path(world_key))
            || record_exists(&self.legacy_metadata_path(world_key))
    }

    pub fn begin_create_transaction(&self, world_key: &str) -> Result<RustWorldTransaction> {
        let world_id = WorldId::parse(world_key).context("parse generated Rust World id")?;
        if matches!(&world_id, WorldId::Nowhere) {
            bail!("Nowhere cannot be imported as a persistent Rust World");
        }
        let world_key = world_id.to_string();
        let lock = self.lock_for(&world_key)?;
        let _guard = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let final_directory = self.world_directory(&world_key);
        if final_directory.exists()
            || record_exists(&final_directory.join(WORLD_METADATA_FILE))
            || record_exists(&final_directory.join(LEGACY_WORLD_METADATA_FILE))
        {
            bail!("Rust World '{world_key}' already exists");
        }
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let file_name = final_directory
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("world");
        let staging_directory = self.root.join(format!(
            ".{file_name}.create-{}-{nonce}",
            crate::runtime::process_id()
        ));
        if staging_directory.exists() {
            fs::remove_dir_all(&staging_directory)?;
        }
        fs::create_dir_all(staging_directory.join("sectors"))?;
        Ok(RustWorldTransaction {
            world_key,
            staging_directory,
            final_directory,
            committed: false,
            staged: std::sync::Mutex::new(Vec::new()),
            sync_files: self.writeback.as_ref()
                .map_or(true, |w| w.durability() != crate::world::writeback::Durability::Os),
        })
    }

    pub fn create_world(&self, metadata: &RustWorldMetadata) -> Result<()> {
        metadata.validate()?;
        let lock = self.lock_for(&metadata.world_key)?;
        let _guard = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let path = self.metadata_path(&metadata.world_key);
        if record_exists(&path) || record_exists(&self.legacy_metadata_path(&metadata.world_key)) {
            bail!("Rust World '{}' already exists", metadata.world_key);
        }
        fs::create_dir_all(self.sector_directory(&metadata.world_key))?;
        write_record_atomic(&path, METADATA_MAGIC, metadata, MAX_METADATA_BYTES)
    }

    pub fn save_metadata(&self, metadata: &RustWorldMetadata) -> Result<()> {
        metadata.validate()?;
        let lock = self.lock_for(&metadata.world_key)?;
        let _guard = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        if let Some(storage) = &self.writeback { return storage.write(&self.metadata_path(&metadata.world_key), encode_record(METADATA_MAGIC, metadata, MAX_METADATA_BYTES)?); }
        fs::create_dir_all(self.sector_directory(&metadata.world_key))?;
        write_record_atomic(
            &self.metadata_path(&metadata.world_key),
            METADATA_MAGIC,
            metadata,
            MAX_METADATA_BYTES,
        )
    }

    pub fn load_metadata(&self, world_key: &str) -> Result<RustWorldMetadata> {
        let lock = self.lock_for(world_key)?;
        let _guard = lock
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let primary = self.metadata_path(world_key);
        let path = if self.writeback.as_ref().is_some_and(|storage| storage.contains(&primary)) || record_exists(&primary) {
            primary
        } else {
            let legacy = self.legacy_metadata_path(world_key);
            if record_exists(&legacy) {
                tracing::warn!(
                    world = %world_key,
                    path = %legacy.display(),
                    replacement = WORLD_METADATA_FILE,
                    "loading legacy Rust World metadata filename; the next metadata save will publish World.wld"
                );
            }
            legacy
        };
        if let Some(value) = self.cached_record(&path, METADATA_MAGIC, MAX_METADATA_BYTES)? { return Ok(value); }
        read_metadata_with_fallback(&path)
    }

    pub fn list_worlds(&self) -> Result<Vec<RustWorldMetadata>> {
        let mut worlds = Vec::new();
        for entry in fs::read_dir(&self.root)
            .with_context(|| format!("scan Rust World repository {}", self.root.display()))?
        {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let directory = entry.path();
            let primary = directory.join(WORLD_METADATA_FILE);
            let legacy = directory.join(LEGACY_WORLD_METADATA_FILE);
            let path = if self.writeback.as_ref().is_some_and(|storage| storage.contains(&primary)) || record_exists(&primary) {
                primary
            } else if record_exists(&legacy) {
                legacy
            } else {
                continue;
            };
            match read_metadata_with_fallback(&path) {
                Ok(metadata) => worlds.push(metadata),
                Err(error) => tracing::error!(path = %path.display(), %error, "failed to load Rust World metadata"),
            }
        }
        worlds.sort_by(|left, right| left.world_key.cmp(&right.world_key));
        Ok(worlds)
    }

    pub fn sector_exists(&self, world_key: &str, position: SectorPos) -> bool {
        self.writeback.as_ref().is_some_and(|store| store.contains(&self.sector_path(world_key, position))) || record_exists(&self.sector_path(world_key, position))
    }

    pub fn save_sector(&self, world_key: &str, sector: &CompactSector) -> Result<()> {
        sector.validate()?;
        if sector.dirty_count() != 0 {
            bail!("refusing to persist sector {:?} with uncommitted dirty tiles", sector.position);
        }
        if !self.exists(world_key) {
            bail!("Rust World '{world_key}' does not exist");
        }
        let lock = self.lock_for(world_key)?;
        let mut stored = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let path = self.sector_path(world_key, sector.position);
        if let Some(storage) = &self.writeback {
            storage.write_record(&path, encode_record(SECTOR_MAGIC, sector, MAX_SECTOR_BYTES)?)?;
        } else {
            fs::create_dir_all(self.sector_directory(world_key))?;
            write_record_atomic(&path, SECTOR_MAGIC, sector, MAX_SECTOR_BYTES)?;
        }
        if let Some(stored) = stored.as_mut() { stored.insert(sector.position); }
        Ok(())
    }

    pub fn load_sector(&self, world_key: &str, position: SectorPos) -> Result<CompactSector> {
        let lock = self.lock_for(world_key)?;
        let _guard = lock
            .read()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let path = self.sector_path(world_key, position);
        let sector: CompactSector = match self.cached_record(&path, SECTOR_MAGIC, MAX_SECTOR_BYTES)? {
            Some(value) => value, None => read_record_with_fallback(&path, SECTOR_MAGIC, MAX_SECTOR_BYTES)?,
        };
        if sector.position != position {
            bail!(
                "Rust World sector path {:?} contains sector {:?}",
                position,
                sector.position
            );
        }
        sector.validate()?;
        Ok(sector)
    }


    pub fn load_generation_manifest(
        &self,
        world_key: &str,
    ) -> Result<Option<WorldGenerationManifest>> {
        let lock = self.lock_for(world_key)?;
        let _guard = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let path = self.world_directory(world_key).join(GENERATION_MANIFEST_FILE);
        if !packed::json_exists(&path) {
            return Ok(None);
        }
        let bytes = packed::read_json(&path)
            .with_context(|| format!("read generation manifest {}", path.display()))?;
        if bytes.len() > MAX_GENERATION_MANIFEST_BYTES {
            bail!(
                "generation manifest exceeds safety limit: {} > {} bytes",
                bytes.len(),
                MAX_GENERATION_MANIFEST_BYTES
            );
        }
        let mut manifest: WorldGenerationManifest = serde_json::from_slice(&bytes)
            .with_context(|| format!("parse generation manifest {}", path.display()))?;
        let normalized_client_stores = manifest.normalize_client_stores()?;
        manifest.validate()?;
        if manifest.world_id != world_key {
            bail!(
                "generation manifest belongs to '{}', repository lookup requested '{}'",
                manifest.world_id,
                world_key
            );
        }
        if normalized_client_stores {
            write_world_json(&path, &manifest, MAX_GENERATION_MANIFEST_BYTES)?;
            tracing::info!(
                world = %world_key,
                path = %path.display(),
                "normalized persisted client-facing World stores without regenerating terrain"
            );
        }
        Ok(Some(manifest))
    }

    pub fn save_generation_manifest(
        &self,
        world_key: &str,
        manifest: &WorldGenerationManifest,
    ) -> Result<()> {
        manifest.validate()?;
        if manifest.world_id != world_key {
            bail!(
                "generation manifest belongs to '{}', repository save requested '{}'",
                manifest.world_id,
                world_key
            );
        }
        if !self.exists(world_key) {
            bail!("Rust World '{world_key}' does not exist");
        }
        let lock = self.lock_for(world_key)?;
        let _guard = lock
            .write()
            .map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        write_world_json(
            &self.world_directory(world_key).join(GENERATION_MANIFEST_FILE),
            manifest,
            MAX_GENERATION_MANIFEST_BYTES,
        )
    }

    /// Persisted `worldProperties` (WorldServer::readMetadata); empty when
    /// the World never stored any.
    pub fn load_world_properties(&self, world_key: &str) -> Result<BTreeMap<String, serde_json::Value>> {
        let lock = self.lock_for(world_key)?;
        let _guard = lock.read().map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        let path = self.world_directory(world_key).join(WORLD_PROPERTIES_FILE);
        if !packed::json_exists(&path) { return Ok(BTreeMap::new()); }
        let bytes = packed::read_json(&path).with_context(|| format!("read world properties {}", path.display()))?;
        if bytes.len() > MAX_WORLD_PROPERTIES_BYTES { bail!("world properties exceed safety limit: {} bytes", bytes.len()); }
        serde_json::from_slice(&bytes).with_context(|| format!("parse world properties {}", path.display()))
    }

    /// WorldServer::writeMetadata `worldProperties`.
    pub fn save_world_properties(&self, world_key: &str, properties: &BTreeMap<String, serde_json::Value>) -> Result<()> {
        if !self.exists(world_key) { bail!("Rust World '{world_key}' does not exist"); }
        let lock = self.lock_for(world_key)?;
        let _guard = lock.write().map_err(|_| anyhow::anyhow!("Rust World repository lock poisoned"))?;
        write_world_json(&self.world_directory(world_key).join(WORLD_PROPERTIES_FILE), properties, MAX_WORLD_PROPERTIES_BYTES)
    }

    /// The stored sectors, sorted.
    pub fn list_sectors(&self, world_key: &str) -> Result<Vec<SectorPos>> {
        self.with_stored_sectors(world_key, |stored| stored.iter().copied().collect())
    }

    pub fn sector_count(&self, world_key: &str) -> Result<usize> {
        self.with_stored_sectors(world_key, BTreeSet::len)
    }

    fn with_stored_sectors<T>(&self, world_key: &str, read: impl FnOnce(&BTreeSet<SectorPos>) -> T) -> Result<T> {
        let lock = self.lock_for(world_key)?;
        let poisoned = || anyhow::anyhow!("Rust World repository lock poisoned");
        if let Some(stored) = lock.read().map_err(|_| poisoned())?.as_ref() { return Ok(read(stored)); }
        let mut known = lock.write().map_err(|_| poisoned())?;
        let directory = self.sector_directory(world_key);
        let on_disk = directory.exists();
        let stored = self.read_sector_directory(&directory, on_disk)?;
        let result = read(&stored);
        // Without its directory the World may still be created by a transaction.
        if on_disk { *known = Some(stored); }
        Ok(result)
    }

    fn read_sector_directory(&self, directory: &Path, on_disk: bool) -> Result<BTreeSet<SectorPos>> {
        let mut paths = if on_disk {
            fs::read_dir(directory)?.map(|entry| entry.map(|entry| entry.path())).collect::<std::io::Result<Vec<_>>>()?
        } else { Vec::new() };
        if let Some(storage) = &self.writeback { paths.extend(storage.cached_paths()?.into_iter().filter(|path| path.parent() == Some(directory))); }
        Ok(paths.iter().filter_map(|path| {
            let (x, y) = path.file_name()?.to_str()?.strip_suffix(".w2s")?.split_once('_')?;
            Some(SectorPos::new(x.parse().ok()?, y.parse().ok()?))
        }).collect())
    }

    fn lock_for(&self, world_key: &str) -> Result<WorldLock> {
        let mut locks = self
            .world_locks
            .lock()
            .map_err(|_| anyhow::anyhow!("Rust World lock registry poisoned"))?;
        Ok(locks
            .entry(world_key.to_owned())
            .or_default()
            .clone())
    }

    fn world_directory(&self, world_key: &str) -> PathBuf {
        let digest = Sha256::digest(world_key.as_bytes());
        self.root.join(format!("{}-{}", slug(world_key), &hex(&digest)[..16]))
    }

    fn metadata_path(&self, world_key: &str) -> PathBuf {
        self.world_directory(world_key).join(WORLD_METADATA_FILE)
    }

    fn legacy_metadata_path(&self, world_key: &str) -> PathBuf {
        self.world_directory(world_key).join(LEGACY_WORLD_METADATA_FILE)
    }

    fn sector_directory(&self, world_key: &str) -> PathBuf {
        self.world_directory(world_key).join("sectors")
    }

    fn sector_path(&self, world_key: &str, position: SectorPos) -> PathBuf {
        self.sector_directory(world_key)
            .join(format!("{}_{}.w2s", position.x, position.y))
    }
}

/// World JSON, in the form `packed` chooses.
fn write_world_json<T: Serialize>(path: &Path, value: &T, maximum_bytes: usize) -> Result<()> {
    let text = serde_json::to_vec(value).context("encode World JSON")?;
    if text.len() > maximum_bytes { bail!("{} exceeds the safety limit: {} > {maximum_bytes} bytes", path.display(), text.len()); }
    packed::write_json(path, &text, Durability::Full)?;
    sync_parent(path)
}

/// A JSON file that people read and edit: never compressed.
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T, maximum_bytes: usize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).context("encode Rust World JSON sidecar")?;
    if bytes.len() > maximum_bytes {
        bail!(
            "Rust World JSON sidecar exceeds safety limit: {} > {} bytes",
            bytes.len(),
            maximum_bytes
        );
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(path);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .with_context(|| format!("open {}", temporary.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    replace_file(&temporary, path)?;
    sync_parent(path)
}

fn read_metadata_with_fallback(path: &Path) -> Result<RustWorldMetadata> {
    // Alpha/RC development deliberately has no persisted-schema migration layer.
    // A checkpoint owns one exact W2 metadata layout; incompatible worlds must be
    // regenerated until the persistence contract is frozen for 1.0.
    read_record_with_fallback::<RustWorldMetadata>(path, METADATA_MAGIC, MAX_METADATA_BYTES)
}

fn write_record_atomic<T: Serialize>(
    path: &Path,
    magic: &[u8; 8],
    value: &T,
    maximum_payload: usize,
) -> Result<()> {
    let bytes = encode_file(magic, value, maximum_payload)?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = temporary_path(path);
    let backup = backup_path(path);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .with_context(|| format!("open {}", temporary.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;

    if path.exists() {
        let _ = fs::remove_file(&backup);
        replace_file(path, &backup)?;
    }
    if let Err(error) = replace_file(&temporary, path) {
        if backup.exists() && !path.exists() {
            let _ = replace_file(&backup, path);
        }
        return Err(error).with_context(|| format!("commit {}", path.display()));
    }
    sync_parent(path)
}

fn read_record_with_fallback<T: DeserializeOwned>(
    path: &Path,
    magic: &[u8; 8],
    maximum_payload: usize,
) -> Result<T> {
    match read_record(path, magic, maximum_payload) {
        Ok(value) => Ok(value),
        Err(primary_error) => {
            let temporary = temporary_path(path);
            let backup = backup_path(path);
            // If the process stopped between rotating the primary and renaming
            // the fsynced temporary file, the temporary record is the newest
            // complete commit. Prefer it only while the primary is absent.
            if !path.exists() && temporary.exists() {
                if let Ok(value) = read_record(&temporary, magic, maximum_payload) {
                    tracing::warn!(path = %path.display(), "using valid interrupted Rust World commit");
                    return Ok(value);
                }
            }
            if backup.exists() {
                if let Ok(value) = read_record(&backup, magic, maximum_payload) {
                    tracing::warn!(path = %path.display(), "using valid backup for damaged Rust World record");
                    return Ok(value);
                }
            }
            if temporary.exists() {
                if let Ok(value) = read_record(&temporary, magic, maximum_payload) {
                    tracing::warn!(path = %path.display(), "using valid temporary commit for damaged Rust World record");
                    return Ok(value);
                }
            }
            Err(primary_error)
        }
    }
}

fn read_record<T: DeserializeOwned>(
    path: &Path,
    magic: &[u8; 8],
    maximum_payload: usize,
) -> Result<T> {
    let metadata = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let length = usize::try_from(metadata.len()).context("Rust World record length does not fit usize")?;
    let maximum_file = HEADER_BYTES
        .checked_add(maximum_payload)
        .context("Rust World record size limit overflow")?;
    if length > maximum_file {
        bail!("Rust World record exceeds safety limit: {length} bytes");
    }
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    decode_record(&bytes, magic, maximum_payload)
}

fn decode_record<T: DeserializeOwned>(bytes: &[u8], magic: &[u8; 8], maximum_payload: usize) -> Result<T> {
    bincode::deserialize(&packed::open(bytes, magic, maximum_payload)?).context("decode Rust World record")
}

fn record_exists(path: &Path) -> bool {
    path.is_file() || backup_path(path).is_file() || temporary_path(path).is_file()
}

fn temporary_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|value| value.to_str()).unwrap_or("record")
    ))
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension(format!(
        "{}.bak",
        path.extension().and_then(|value| value.to_str()).unwrap_or("record")
    ))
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

fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        fs::File::open(parent)
            .with_context(|| format!("open {}", parent.display()))?
            .sync_all()
            .with_context(|| format!("sync {}", parent.display()))?;
    }
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .sync_all()
        .with_context(|| format!("sync {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn slug(world_key: &str) -> String {
    let value = world_key
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .take(64)
        .collect::<String>();
    if value.is_empty() {
        "world".into()
    } else {
        value
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "flux-rust-world-repository-{label}-{}-{}",
            crate::runtime::process_id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ))
    }

    #[test]
    fn pending_sector_is_discoverable_and_corrupt_clean_cache_recovers_twice() {
        let directory=root("writeback-recovery");
        let store=crate::world::writeback::WriteBackStore::new(1<<20,true,std::time::Duration::from_secs(3600)).unwrap();
        let repository=RustWorldRepository::new(&directory).unwrap().with_writeback(store.clone());
        let metadata=RustWorldMetadata::new("InstanceWorld:ram-recovery:-:-",WorldGeometry::new(64,64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let sector=CompactSector::new(SectorPos::new(1,0)); repository.save_sector(&metadata.world_key,&sector).unwrap();
        assert_eq!(repository.list_sectors(&metadata.world_key).unwrap(),vec![sector.position]);
        assert_eq!(repository.load_sector(&metadata.world_key,sector.position).unwrap(),sector);
        store.flush().unwrap();
        // Publish a backup (unchanged bytes are never rewritten, so save a
        // real change) then simulate a corrupt primary and clean RAM entry.
        let mut changed=metadata.clone(); changed.spawn=Vec2::new(3.0,4.0);
        repository.save_metadata(&changed).unwrap(); store.flush().unwrap();
        store.discard_clean(&repository.metadata_path(&metadata.world_key)).unwrap();
        std::fs::write(repository.metadata_path(&metadata.world_key),b"corrupt").unwrap();
        assert_eq!(repository.load_metadata(&metadata.world_key).unwrap(),metadata);
        assert_eq!(repository.load_metadata(&metadata.world_key).unwrap(),metadata);
        drop(repository);drop(store);std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn metadata_constructor_canonicalizes_valid_world_ids() {
        let metadata = RustWorldMetadata::new(
            "InstanceWorld:canonical-test",
            WorldGeometry::new(128, 128),
        )
        .unwrap();
        assert_eq!(
            metadata.world_key,
            "InstanceWorld:canonical-test:-:-"
        );
    }

    #[test]
    fn stored_sectors_stay_current_without_reading_the_folder_again() {
        let root = root("stored-sectors");
        let repository = RustWorldRepository::new(&root).unwrap();
        let metadata = RustWorldMetadata::new("InstanceWorld:stored:-:-", WorldGeometry::new(128, 128)).unwrap();
        let world = metadata.world_key.clone();
        let save = |x| {
            let sector = CompactSector::new(SectorPos::new(x, 0));
            repository.save_sector(&world, &sector).unwrap();
        };
        assert_eq!(repository.sector_count(&world).unwrap(), 0);
        repository.create_world(&metadata).unwrap();
        save(1);
        assert_eq!(repository.sector_count(&world).unwrap(), 1);
        save(0);
        save(1);
        assert_eq!(repository.list_sectors(&world).unwrap(), vec![SectorPos::new(0, 0), SectorPos::new(1, 0)]);
        repository.delete_world(&world).unwrap();
        assert_eq!(repository.sector_count(&world).unwrap(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn backup_only_metadata_remains_discoverable() {
        let root = root("backup-only");
        let repository = RustWorldRepository::new(&root).unwrap();
        let metadata = RustWorldMetadata::new("InstanceWorld:recoverable:-:-", WorldGeometry::new(128, 128)).unwrap();
        repository.create_world(&metadata).unwrap();
        let primary = repository.metadata_path("InstanceWorld:recoverable:-:-");
        let backup = backup_path(&primary);
        fs::rename(&primary, &backup).unwrap();
        assert!(repository.exists("InstanceWorld:recoverable:-:-"));
        assert_eq!(repository.load_metadata("InstanceWorld:recoverable:-:-").unwrap(), metadata);
        assert_eq!(repository.list_worlds().unwrap(), vec![metadata]);
        let _ = fs::remove_dir_all(root);
    }


    #[test]
    fn legacy_metadata_filename_remains_readable() {
        let root = root("legacy-name");
        let repository = RustWorldRepository::new(&root).unwrap();
        let metadata = RustWorldMetadata::new(
            "InstanceWorld:legacy-name:-:-",
            WorldGeometry::new(128, 128),
        )
        .unwrap();
        repository.create_world(&metadata).unwrap();
        let current = repository.metadata_path(&metadata.world_key);
        let legacy = repository.legacy_metadata_path(&metadata.world_key);
        fs::rename(&current, &legacy).unwrap();
        assert!(repository.exists(&metadata.world_key));
        assert_eq!(repository.load_metadata(&metadata.world_key).unwrap(), metadata);
        assert_eq!(repository.list_worlds().unwrap(), vec![metadata.clone()]);
        let mut updated = metadata;
        updated.generation += 1;
        repository.save_metadata(&updated).unwrap();
        assert!(current.is_file());
        assert_eq!(repository.load_metadata(&updated.world_key).unwrap(), updated);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn quarantine_moves_a_world_aside() {
        let directory = root("quarantine");
        let repository = RustWorldRepository::new(&directory).unwrap();
        let metadata = RustWorldMetadata::new("InstanceWorld:broken:-:-", WorldGeometry::new(64, 64)).unwrap();
        repository.create_world(&metadata).unwrap();
        let moved = repository.quarantine_world(&metadata.world_key, 42).unwrap();
        assert!(moved.to_string_lossy().ends_with(".42.fail"));
        assert!(moved.join(WORLD_METADATA_FILE).is_file());
        assert!(!repository.exists(&metadata.world_key));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn metadata_and_sectors_are_independent_records() {
        let root = root("independent");
        let repository = RustWorldRepository::new(&root).unwrap();
        let metadata = RustWorldMetadata::new("InstanceWorld:test-world:-:-", WorldGeometry::new(1024, 512)).unwrap();
        repository.create_world(&metadata).unwrap();
        let mut sector = CompactSector::new(SectorPos::new(-1, 2));
        sector.generation_level = 3;
        repository.save_sector("InstanceWorld:test-world:-:-", &sector).unwrap();
        assert_eq!(repository.load_metadata("InstanceWorld:test-world:-:-").unwrap(), metadata);
        assert_eq!(repository.load_sector("InstanceWorld:test-world:-:-", sector.position).unwrap(), sector);
        assert_eq!(repository.list_sectors("InstanceWorld:test-world:-:-").unwrap(), vec![sector.position]);
        let _ = fs::remove_dir_all(root);
    }
}

/// A plain record; the storage thread compresses it.
fn encode_record<T: Serialize>(magic: &[u8; 8], value: &T, maximum_payload: usize) -> Result<Vec<u8>> {
    let payload = bincode::serialize(value).context("encode Rust World record")?;
    if payload.len() > maximum_payload {
        bail!(
            "Rust World record payload exceeds safety limit: {} > {} bytes",
            payload.len(),
            maximum_payload
        );
    }
    Ok(packed::seal(magic, &payload))
}

/// The bytes for a file that is written right here. World metadata is tiny
/// and stays plain.
fn encode_file<T: Serialize>(magic: &[u8; 8], value: &T, maximum_payload: usize) -> Result<Vec<u8>> {
    let record = encode_record(magic, value, maximum_payload)?;
    let level = if magic == METADATA_MAGIC { None } else { packed::level() };
    Ok(packed::pack(&record, level).unwrap_or(record))
}
